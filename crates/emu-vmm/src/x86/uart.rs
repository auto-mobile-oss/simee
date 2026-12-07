//! A 16550A UART: COM1 at `0x3f8`–`0x3ff` on ISA IRQ 4, the x86 board's console (`ttyS0`),
//! written to the console log as the arm64 board's PL011 is.
//!
//! The transmitter is infinitely fast: a byte written to THR is out at once, so LSR always reads
//! THRE and TEMT, and the THRE interrupt is pending again right after each write. Received bytes
//! queue without bound ([`Uart::push_input`]) and the receive interrupt fires for any of them
//! (the FIFO trigger level only picks IIR's data-available or timeout code). Loopback (MCR bit 4)
//! routes THR to RBR and the modem outputs to the modem inputs, which the kernel's
//! `autoconfig` probe checks. The interrupt line isn't gated by OUT2, as in QEMU.
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

use super::pio::PioDevice;
use crate::irq::IrqLine;

/// COM1's ports and IRQ.
pub const COM1: u16 = 0x3f8;
pub const COM1_IRQ: u8 = 4;

const RBR_THR: u16 = 0;
const IER: u16 = 1;
const IIR_FCR: u16 = 2;
const LCR: u16 = 3;
const MCR: u16 = 4;
const LSR: u16 = 5;
const MSR: u16 = 6;
const SCR: u16 = 7;

pub const IER_RDI: u8 = 0x01;
pub const IER_THRI: u8 = 0x02;
pub const IER_RLSI: u8 = 0x04;
pub const IER_MSI: u8 = 0x08;

pub const IIR_NO_INT: u8 = 0x01;
pub const IIR_MSI: u8 = 0x00;
pub const IIR_THRI: u8 = 0x02;
pub const IIR_RDI: u8 = 0x04;
pub const IIR_RLSI: u8 = 0x06;
pub const IIR_RX_TIMEOUT: u8 = 0x0c;
const IIR_FIFO_ENABLED: u8 = 0xc0;

const FCR_ENABLE_FIFO: u8 = 0x01;
const FCR_CLEAR_RCVR: u8 = 0x02;

const LCR_DLAB: u8 = 0x80;

const MCR_DTR: u8 = 0x01;
const MCR_RTS: u8 = 0x02;
const MCR_OUT1: u8 = 0x04;
const MCR_OUT2: u8 = 0x08;
const MCR_LOOP: u8 = 0x10;

pub const LSR_DR: u8 = 0x01;
pub const LSR_THRE: u8 = 0x20;
pub const LSR_TEMT: u8 = 0x40;

const MSR_DCTS: u8 = 0x01;
const MSR_DDSR: u8 = 0x02;
const MSR_TERI: u8 = 0x04;
const MSR_DDCD: u8 = 0x08;
const MSR_CTS: u8 = 0x10;
const MSR_DSR: u8 = 0x20;
const MSR_RI: u8 = 0x40;
const MSR_DCD: u8 = 0x80;

struct State {
    rx: VecDeque<u8>,
    ier: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    fcr: u8,
    dll: u8,
    dlm: u8,
    /// The modem status inputs and their delta bits.
    msr: u8,
    /// THR emptied (or THRI was enabled with it empty) and nothing has acknowledged it yet.
    thre_pending: bool,
    line_buf: Vec<u8>,
    /// The level last driven on the line.
    level: bool,
}

impl State {
    /// The highest-priority pending interrupt, as IIR's low nibble.
    fn iir(&self) -> u8 {
        let trigger = match self.fcr >> 6 {
            0 => 1,
            1 => 4,
            2 => 8,
            _ => 14,
        };
        if self.ier & IER_RDI != 0 && !self.rx.is_empty() {
            let fifo = self.fcr & FCR_ENABLE_FIFO != 0;
            return if !fifo || self.rx.len() >= trigger { IIR_RDI } else { IIR_RX_TIMEOUT };
        }
        if self.ier & IER_THRI != 0 && self.thre_pending {
            return IIR_THRI;
        }
        if self.ier & IER_MSI != 0 && self.msr & 0x0f != 0 {
            return IIR_MSI;
        }
        IIR_NO_INT
    }

    /// The modem inputs: CTS, DSR, RI and DCD wired from RTS, DTR, OUT1 and OUT2 in loopback;
    /// outside it, a connected terminal (CTS, DSR and DCD up).
    fn inputs(&self) -> u8 {
        if self.mcr & MCR_LOOP != 0 {
            let m = self.mcr;
            (if m & MCR_RTS != 0 { MSR_CTS } else { 0 })
                | (if m & MCR_DTR != 0 { MSR_DSR } else { 0 })
                | (if m & MCR_OUT1 != 0 { MSR_RI } else { 0 })
                | (if m & MCR_OUT2 != 0 { MSR_DCD } else { 0 })
        } else {
            MSR_CTS | MSR_DSR | MSR_DCD
        }
    }

    fn set_inputs(&mut self) {
        let old = self.msr & 0xf0;
        let new = self.inputs();
        let changed = old ^ new;
        let mut delta = self.msr & 0x0f;
        if changed & MSR_CTS != 0 {
            delta |= MSR_DCTS;
        }
        if changed & MSR_DSR != 0 {
            delta |= MSR_DDSR;
        }
        // Trailing edge of RI only.
        if old & MSR_RI != 0 && new & MSR_RI == 0 {
            delta |= MSR_TERI;
        }
        if changed & MSR_DCD != 0 {
            delta |= MSR_DDCD;
        }
        self.msr = new | delta;
    }
}

pub struct Uart {
    state: Mutex<State>,
    irq: Arc<dyn IrqLine>,
    out: Mutex<Box<dyn Write + Send>>,
}

impl Uart {
    pub fn new(irq: Arc<dyn IrqLine>, out: Box<dyn Write + Send>) -> Uart {
        let mut s = State {
            rx: VecDeque::new(),
            ier: 0,
            lcr: 0,
            mcr: 0,
            scr: 0,
            fcr: 0,
            dll: 0x0c, // 9600 baud, as a BIOS leaves it
            dlm: 0,
            msr: 0,
            thre_pending: false,
            line_buf: Vec::with_capacity(256),
            level: false,
        };
        s.msr = s.inputs();
        Uart { state: Mutex::new(s), irq, out: Mutex::new(out) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues host input for the guest.
    pub fn push_input(&self, bytes: &[u8]) {
        let mut s = self.lock();
        s.rx.extend(bytes);
        self.update(&mut s);
    }

    /// Drives the line to whether an interrupt is pending, only when that changes it.
    fn update(&self, s: &mut State) {
        let level = s.iir() != IIR_NO_INT;
        if level != s.level {
            s.level = level;
            self.irq.set(level);
        }
    }

    fn emit(&self, s: &mut State, b: u8) {
        // Line-buffer so concurrent writers to the host stream don't interleave mid-line.
        s.line_buf.push(b);
        if b == b'\n' || s.line_buf.len() >= 1024 {
            let mut out = self.out.lock().unwrap_or_else(|p| p.into_inner());
            let _ = out.write_all(&s.line_buf);
            let _ = out.flush();
            s.line_buf.clear();
        }
    }

    fn read_reg(s: &mut State, reg: u16) -> u8 {
        let dlab = s.lcr & LCR_DLAB != 0;
        match reg {
            RBR_THR if dlab => s.dll,
            RBR_THR => s.rx.pop_front().unwrap_or(0),
            IER if dlab => s.dlm,
            IER => s.ier,
            IIR_FCR => {
                let iir = s.iir();
                // Reading IIR with THRE the source acknowledges it.
                if iir == IIR_THRI {
                    s.thre_pending = false;
                }
                let fifo = if s.fcr & FCR_ENABLE_FIFO != 0 { IIR_FIFO_ENABLED } else { 0 };
                iir | fifo
            }
            LCR => s.lcr,
            MCR => s.mcr,
            LSR => LSR_THRE | LSR_TEMT | if s.rx.is_empty() { 0 } else { LSR_DR },
            MSR => {
                let v = s.msr;
                s.msr &= 0xf0;
                v
            }
            SCR => s.scr,
            _ => 0xff,
        }
    }

    fn write_reg(&self, s: &mut State, reg: u16, v: u8) {
        let dlab = s.lcr & LCR_DLAB != 0;
        match reg {
            RBR_THR if dlab => s.dll = v,
            RBR_THR => {
                if s.mcr & MCR_LOOP != 0 {
                    s.rx.push_back(v);
                } else {
                    self.emit(s, v);
                }
                // Sent at once: THR is empty again.
                s.thre_pending = true;
            }
            IER if dlab => s.dlm = v,
            IER => {
                let was = s.ier;
                s.ier = v & 0x0f;
                // Enabling THRI with THR empty raises it at once.
                if s.ier & IER_THRI != 0 && was & IER_THRI == 0 {
                    s.thre_pending = true;
                }
            }
            IIR_FCR => {
                if v & FCR_CLEAR_RCVR != 0 {
                    s.rx.clear();
                }
                s.fcr = v & 0xc9;
                if v & FCR_ENABLE_FIFO == 0 {
                    s.fcr = 0;
                }
            }
            LCR => s.lcr = v,
            MCR => {
                s.mcr = v & 0x1f;
                s.set_inputs();
            }
            SCR => s.scr = v,
            _ => {}
        }
    }
}

impl PioDevice for Uart {
    fn read(&self, port: u16, data: &mut [u8]) {
        let mut s = self.lock();
        let v = Self::read_reg(&mut s, port.wrapping_sub(COM1) & 7);
        self.update(&mut s);
        data.fill(0);
        if let Some(b) = data.first_mut() {
            *b = v;
        }
    }

    fn write(&self, port: u16, data: &[u8]) {
        let Some(&v) = data.first() else { return };
        let mut s = self.lock();
        self.write_reg(&mut s, port.wrapping_sub(COM1) & 7, v);
        self.update(&mut s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::CountLine;
    use crate::x86::pio::PioBus;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn board() -> (PioBus, Arc<Uart>, Arc<CountLine>, Sink) {
        let irq = Arc::new(CountLine::default());
        let sink = Sink::default();
        let uart = Arc::new(Uart::new(irq.clone(), Box::new(sink.clone())));
        let mut bus = PioBus::new();
        bus.insert(COM1, 8, uart.clone());
        (bus, uart, irq, sink)
    }

    fn inb(bus: &PioBus, reg: u16) -> u8 {
        let mut d = [0u8];
        bus.read(COM1 + reg, &mut d);
        d[0]
    }

    fn outb(bus: &PioBus, reg: u16, v: u8) {
        bus.write(COM1 + reg, &[v]);
    }

    /// `autoconfig` (drivers/tty/serial/8250/8250_port.c): IER reads back, the FIFO identifies a
    /// 16550A, scratch holds, and loopback carries the modem lines.
    #[test]
    fn the_kernels_probe_finds_a_16550a() {
        let (bus, _, _, _) = board();
        outb(&bus, IER, 0);
        assert_eq!(inb(&bus, IER) & 0x0f, 0);
        outb(&bus, IER, 0x0f);
        assert_eq!(inb(&bus, IER) & 0x0f, 0x0f);
        outb(&bus, IER, 0);
        outb(&bus, SCR, 0xa5);
        assert_eq!(inb(&bus, SCR), 0xa5);
        outb(&bus, IIR_FCR, FCR_ENABLE_FIFO);
        assert_eq!(inb(&bus, IIR_FCR) >> 6, 3, "FIFO enabled: a 16550A");
        // The loopback test: MCR_LOOP | OUT2 | RTS shows up as DCD | CTS.
        outb(&bus, MCR, MCR_LOOP | 0x0a);
        assert_eq!(inb(&bus, MSR) & 0xf0, MSR_DCD | MSR_CTS);
        // The divisor latch behind DLAB.
        outb(&bus, LCR, LCR_DLAB);
        outb(&bus, RBR_THR, 1);
        outb(&bus, IER, 0);
        outb(&bus, LCR, 0x03);
        outb(&bus, LCR, LCR_DLAB);
        assert_eq!((inb(&bus, RBR_THR), inb(&bus, IER)), (1, 0));
    }

    /// The console writes THR after polling LSR's THRE (`serial8250_console_write`); the tty
    /// path enables THRI and writes from the THRE interrupt; the startup test enables THRI and
    /// expects IIR to report it at once.
    #[test]
    fn thr_lsr_and_the_thre_interrupt() {
        let (bus, _, irq, sink) = board();
        assert_eq!(inb(&bus, LSR) & (LSR_THRE | LSR_TEMT), LSR_THRE | LSR_TEMT);
        assert_eq!(inb(&bus, IIR_FCR) & 0x0f, IIR_NO_INT);
        for b in b"ok\n" {
            assert_ne!(inb(&bus, LSR) & LSR_THRE, 0);
            outb(&bus, RBR_THR, *b);
        }
        assert_eq!(sink.0.lock().expect("lock").as_slice(), b"ok\n");
        assert!(!irq.level(), "THRI is off");
        outb(&bus, IER, IER_THRI);
        assert!(irq.level(), "enabling THRI with THR empty raises it");
        assert_eq!(inb(&bus, IIR_FCR) & 0x0f, IIR_THRI);
        assert!(!irq.level(), "reading IIR acknowledged it");
        assert_eq!(inb(&bus, IIR_FCR) & 0x0f, IIR_NO_INT);
        outb(&bus, RBR_THR, b'x');
        assert!(irq.level(), "THR emptied again");
        outb(&bus, IER, 0);
        assert!(!irq.level());
        assert_eq!(irq.calls(), irq.transitions());
    }

    #[test]
    fn received_bytes_raise_the_data_interrupt_until_read() {
        let (bus, uart, irq, _) = board();
        outb(&bus, IER, IER_RDI | IER_THRI);
        assert_eq!(inb(&bus, IIR_FCR) & 0x0f, IIR_THRI);
        uart.push_input(b"ab");
        assert!(irq.level());
        assert_eq!(inb(&bus, LSR) & LSR_DR, LSR_DR);
        assert_eq!(inb(&bus, IIR_FCR) & 0x0f, IIR_RDI);
        assert_eq!(inb(&bus, RBR_THR), b'a');
        assert_eq!(inb(&bus, RBR_THR), b'b');
        assert_eq!(inb(&bus, LSR) & LSR_DR, 0);
        assert!(!irq.level());
        // With the FIFO's trigger at 8, a single byte reports a character timeout.
        outb(&bus, IIR_FCR, FCR_ENABLE_FIFO | 0x80);
        uart.push_input(b"c");
        assert_eq!(inb(&bus, IIR_FCR), IIR_FIFO_ENABLED | IIR_RX_TIMEOUT);
        outb(&bus, IIR_FCR, FCR_ENABLE_FIFO | FCR_CLEAR_RCVR);
        assert_eq!(inb(&bus, LSR) & LSR_DR, 0);
    }

    #[test]
    fn loopback_routes_thr_to_rbr() {
        let (bus, _, _, sink) = board();
        outb(&bus, MCR, MCR_LOOP);
        outb(&bus, RBR_THR, 0x55);
        assert_eq!(inb(&bus, RBR_THR), 0x55);
        assert!(sink.0.lock().expect("lock").is_empty());
    }
}
