//! The cascaded 8259A interrupt controllers: the master at `0x20`/`0x21` (ISA IRQs 0–7), the
//! slave at `0xa0`/`0xa1` (IRQs 8–15) on the master's IR2, and the PIIX edge/level control
//! registers (ELCR) at `0x4d0`/`0x4d1`.
//!
//! A Linux x86_64 kernel probes it (`probe_8259A`: a mask written reads back), initializes it
//! (`init_8259A`: ICW1–ICW4, vectors 0x30 and 0x38, the slave on IR2) and, once the IOAPIC routes
//! the ISA interrupts, masks every line and never looks at it again. What is modeled is what that
//! takes: fixed priority, edge and ELCR level triggering, specific and non-specific EOI, auto-EOI,
//! IRR/ISR reads (OCW3) and the INTA cycle ([`Pic::acknowledge`]). Rotation, special mask and
//! poll mode are accepted and ignored.
use std::sync::{Arc, Mutex, MutexGuard};

use super::pio::PioDevice;
use crate::irq::IrqLine;

pub const MASTER_CMD: u16 = 0x20;
pub const MASTER_DATA: u16 = 0x21;
pub const SLAVE_CMD: u16 = 0xa0;
pub const SLAVE_DATA: u16 = 0xa1;
/// ELCR1 (IRQs 0–7) and ELCR2 (8–15): a set bit makes that input level-triggered.
pub const ELCR: u16 = 0x4d0;
/// The master input the slave's output drives.
pub const CASCADE_IRQ: u8 = 2;
/// ELCR bits that exist: IRQs 0, 1, 2, 8 and 13 are always edge-triggered on the PIIX.
const ELCR_MASK: [u8; 2] = [0xf8, 0xde];

#[derive(Default)]
struct Chip {
    irr: u8,
    isr: u8,
    imr: u8,
    elcr: u8,
    /// The level on each input, for edge detection.
    lines: u8,
    vector_base: u8,
    /// The initialization word expected next on the data port (2, 3 or 4), or 0 when operating.
    icw: u8,
    icw4: bool,
    single: bool,
    auto_eoi: bool,
    read_isr: bool,
}

fn bit(irq: u8) -> u8 {
    1 << (irq & 7)
}

impl Chip {
    fn set_line(&mut self, irq: u8, level: bool) {
        let m = bit(irq);
        if self.elcr & m != 0 {
            if level { self.irr |= m } else { self.irr &= !m }
        } else if level && self.lines & m == 0 {
            self.irr |= m;
        }
        if level { self.lines |= m } else { self.lines &= !m }
    }

    /// The highest-priority request not masked and above everything in service.
    fn pending(&self) -> Option<u8> {
        let req = self.irr & !self.imr;
        let irq = (0..8).find(|&i| req & bit(i) != 0)?;
        let blocked = (0..=irq).any(|i| self.isr & bit(i) != 0);
        (!blocked).then_some(irq)
    }

    /// The INTA cycle on this chip: moves `irq` from requested to in service.
    fn ack(&mut self, irq: u8) {
        let m = bit(irq);
        if self.elcr & m == 0 {
            self.irr &= !m;
        }
        if !self.auto_eoi {
            self.isr |= m;
        }
    }

    fn command(&mut self, v: u8) {
        if v & 0x10 != 0 {
            // ICW1: the mask, edge requests and in-service bits clear; the ICWs follow. A
            // level-triggered input still held high stays requested (QEMU's `irr &= elcr`).
            self.imr = 0;
            self.irr &= self.elcr;
            self.isr = 0;
            self.auto_eoi = false;
            self.read_isr = false;
            self.icw4 = v & 1 != 0;
            self.single = v & 2 != 0;
            self.icw = 2;
        } else if v & 0x08 != 0 {
            // OCW3: bits 0-1 choose what the command port reads.
            if v & 2 != 0 {
                self.read_isr = v & 1 != 0;
            }
        } else {
            // OCW2: non-specific (1, 5) or specific (3, 7) EOI; the rest is rotation.
            match v >> 5 {
                1 | 5 => {
                    if let Some(i) = (0..8).find(|&i| self.isr & bit(i) != 0) {
                        self.isr &= !bit(i);
                    }
                }
                3 | 7 => self.isr &= !bit(v),
                _ => {}
            }
        }
    }

    fn data(&mut self, v: u8) {
        match self.icw {
            2 => {
                self.vector_base = v & 0xf8;
                self.icw = match (self.single, self.icw4) {
                    (false, _) => 3,
                    (true, true) => 4,
                    (true, false) => 0,
                };
            }
            // ICW3: the cascade wiring is fixed on this board.
            3 => self.icw = if self.icw4 { 4 } else { 0 },
            4 => {
                self.auto_eoi = v & 2 != 0;
                self.icw = 0;
            }
            _ => self.imr = v,
        }
    }
}

struct State {
    chips: [Chip; 2],
    /// The level last driven on the CPU's interrupt input.
    out: bool,
}

pub struct Pic {
    state: Mutex<State>,
    out: Arc<dyn IrqLine>,
}

impl Pic {
    /// A PIC pair whose output (INTR, the local APIC's LINT0 in ExtINT mode) is `out`. It comes
    /// up as the BIOS leaves it: every line masked.
    pub fn new(out: Arc<dyn IrqLine>) -> Pic {
        let chip = || Chip { imr: 0xff, ..Chip::default() };
        Pic { state: Mutex::new(State { chips: [chip(), chip()], out: false }), out }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Drives ISA input `irq` (0–15).
    pub fn set_irq(&self, irq: u8, level: bool) {
        let mut s = self.lock();
        s.chips[usize::from(irq >= 8)].set_line(irq, level);
        self.update(&mut s);
    }

    /// A line into ISA input `irq`, for a device's interrupt.
    pub fn line(self: &Arc<Self>, irq: u8) -> Arc<dyn IrqLine> {
        Arc::new(IsaLine { pic: self.clone(), irq })
    }

    /// Whether the CPU's interrupt input is asserted.
    pub fn output(&self) -> bool {
        self.lock().out
    }

    /// The INTA cycle: the vector of the highest-priority pending interrupt, which goes in
    /// service; the chip's IRQ 7 vector (spurious) when nothing is pending.
    pub fn acknowledge(&self) -> u8 {
        let mut s = self.lock();
        let [master, slave] = &mut s.chips;
        let vector = match master.pending() {
            Some(CASCADE_IRQ) => {
                master.ack(CASCADE_IRQ);
                match slave.pending() {
                    Some(irq) => {
                        slave.ack(irq);
                        slave.vector_base + irq
                    }
                    None => slave.vector_base + 7,
                }
            }
            Some(irq) => {
                master.ack(irq);
                master.vector_base + irq
            }
            None => master.vector_base + 7,
        };
        self.update(&mut s);
        vector
    }

    /// Carries the slave's output to the master's IR2 and the master's to the CPU, calling the
    /// CPU's line only when its level changes.
    fn update(&self, s: &mut State) {
        let slave = s.chips[1].pending().is_some();
        s.chips[0].set_line(CASCADE_IRQ, slave);
        let out = s.chips[0].pending().is_some();
        if out != s.out {
            s.out = out;
            self.out.set(out);
        }
    }
}

impl PioDevice for Pic {
    fn read(&self, port: u16, data: &mut [u8]) {
        let s = self.lock();
        let v = match port {
            MASTER_CMD | SLAVE_CMD => {
                let c = &s.chips[usize::from(port == SLAVE_CMD)];
                if c.read_isr { c.isr } else { c.irr }
            }
            MASTER_DATA | SLAVE_DATA => s.chips[usize::from(port == SLAVE_DATA)].imr,
            0x4d0 | 0x4d1 => s.chips[usize::from(port - ELCR)].elcr,
            _ => 0xff,
        };
        data.fill(0);
        if let Some(b) = data.first_mut() {
            *b = v;
        }
    }

    fn write(&self, port: u16, data: &[u8]) {
        let Some(&v) = data.first() else { return };
        let mut s = self.lock();
        match port {
            MASTER_CMD | SLAVE_CMD => s.chips[usize::from(port == SLAVE_CMD)].command(v),
            MASTER_DATA | SLAVE_DATA => s.chips[usize::from(port == SLAVE_DATA)].data(v),
            0x4d0 | 0x4d1 => {
                let i = usize::from(port - ELCR);
                s.chips[i].elcr = v & ELCR_MASK[i];
            }
            _ => {}
        }
        self.update(&mut s);
    }
}

struct IsaLine {
    pic: Arc<Pic>,
    irq: u8,
}

impl IrqLine for IsaLine {
    fn set(&self, level: bool) {
        self.pic.set_irq(self.irq, level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::CountLine;
    use crate::x86::pio::PioBus;

    fn board() -> (PioBus, Arc<Pic>, Arc<CountLine>) {
        let out = Arc::new(CountLine::default());
        let pic = Arc::new(Pic::new(out.clone()));
        let mut bus = PioBus::new();
        bus.insert(MASTER_CMD, 2, pic.clone());
        bus.insert(SLAVE_CMD, 2, pic.clone());
        bus.insert(ELCR, 2, pic.clone());
        (bus, pic, out)
    }

    fn inb(bus: &PioBus, port: u16) -> u8 {
        let mut d = [0u8];
        bus.read(port, &mut d);
        d[0]
    }

    fn outb(bus: &PioBus, port: u16, v: u8) {
        bus.write(port, &[v]);
    }

    /// `probe_8259A` then `init_8259A(0)` (arch/x86/kernel/i8259.c), unmasking as drivers
    /// request IRQs.
    fn linux_init(bus: &PioBus) {
        let probe = !(1u8 << CASCADE_IRQ);
        outb(bus, SLAVE_DATA, 0xff);
        outb(bus, MASTER_DATA, probe);
        assert_eq!(inb(bus, MASTER_DATA), probe, "the probe's mask reads back");
        outb(bus, MASTER_DATA, 0xff);
        outb(bus, SLAVE_DATA, 0xff);
        outb(bus, MASTER_CMD, 0x11); // ICW1: edge, cascade, ICW4 follows
        outb(bus, MASTER_DATA, 0x30); // ICW2: ISA_IRQ_VECTOR(0)
        outb(bus, MASTER_DATA, 1 << CASCADE_IRQ); // ICW3: a slave on IR2
        outb(bus, MASTER_DATA, 0x01); // ICW4: 8086 mode, normal EOI
        outb(bus, SLAVE_CMD, 0x11);
        outb(bus, SLAVE_DATA, 0x38);
        outb(bus, SLAVE_DATA, CASCADE_IRQ);
        outb(bus, SLAVE_DATA, 0x01);
        outb(bus, MASTER_DATA, probe); // cached masks: everything but the cascade
        outb(bus, SLAVE_DATA, 0xff);
    }

    #[test]
    fn init_then_an_unmasked_irq_is_delivered_and_eoied() {
        let (bus, pic, out) = board();
        linux_init(&bus);
        pic.set_irq(4, true);
        assert!(!out.level(), "IRQ 4 is still masked");
        outb(&bus, MASTER_DATA, inb(&bus, MASTER_DATA) & !(1 << 4));
        assert!(out.level());
        outb(&bus, MASTER_CMD, 0x0a); // OCW3: read IRR
        assert_eq!(inb(&bus, MASTER_CMD), 1 << 4);
        assert_eq!(pic.acknowledge(), 0x34);
        assert!(!out.level());
        outb(&bus, MASTER_CMD, 0x0b); // OCW3: read ISR
        assert_eq!(inb(&bus, MASTER_CMD), 1 << 4);
        // A lower-priority request waits for the EOI; a higher one preempts.
        outb(&bus, MASTER_DATA, 0);
        pic.set_irq(4, false);
        pic.set_irq(6, true);
        assert!(!out.level());
        pic.set_irq(1, true);
        assert!(out.level());
        assert_eq!(pic.acknowledge(), 0x31);
        outb(&bus, MASTER_CMD, 0x20); // non-specific EOI: IRQ 1
        outb(&bus, MASTER_CMD, 0x64); // specific EOI: IRQ 4
        assert!(out.level());
        assert_eq!(pic.acknowledge(), 0x36);
        assert_eq!(out.calls(), out.transitions(), "the CPU line is driven on changes only");
    }

    #[test]
    fn slave_irqs_cascade_through_ir2() {
        let (bus, pic, out) = board();
        linux_init(&bus);
        outb(&bus, SLAVE_DATA, !(1 << 0)); // the RTC, IRQ 8
        let rtc = pic.line(8);
        rtc.set(true);
        assert!(out.level());
        assert_eq!(pic.acknowledge(), 0x38);
        outb(&bus, SLAVE_CMD, 0x20);
        outb(&bus, MASTER_CMD, 0x20);
        assert!(!out.level());
        assert_eq!(pic.acknowledge(), 0x37, "nothing pending: spurious IRQ 7");
    }

    /// After the IOAPIC takes over the kernel masks both chips (`mask_8259A`): nothing reaches
    /// the CPU through them again.
    #[test]
    fn the_guest_masking_it_after_boot_silences_it() {
        let (bus, pic, out) = board();
        linux_init(&bus);
        outb(&bus, MASTER_DATA, 0);
        outb(&bus, SLAVE_DATA, 0);
        outb(&bus, SLAVE_DATA, 0xff);
        outb(&bus, MASTER_DATA, 0xff);
        for irq in 0..16 {
            pic.set_irq(irq, true);
        }
        assert!(!out.level());
        assert_eq!(out.calls(), 0);
    }

    #[test]
    fn elcr_makes_an_input_level_triggered() {
        let (bus, pic, out) = board();
        linux_init(&bus);
        outb(&bus, ELCR + 1, 0xff);
        assert_eq!(inb(&bus, ELCR + 1), 0xde, "IRQs 8 and 13 stay edge");
        outb(&bus, ELCR, 1 << 1 | 1 << 3);
        assert_eq!(inb(&bus, ELCR), 1 << 3);
        outb(&bus, MASTER_DATA, !(1 << 3));
        pic.set_irq(3, true);
        assert_eq!(pic.acknowledge(), 0x33);
        outb(&bus, MASTER_CMD, 0x20);
        assert!(out.level(), "a level input still asserted requests again after EOI");
        pic.set_irq(3, false);
        assert!(!out.level());
    }

    /// ICW1 drops edge requests but not a level input still held high (QEMU's `irr &= elcr`): a
    /// re-initialization doesn't lose a shared PCI interrupt that is asserted.
    #[test]
    fn icw1_keeps_level_triggered_requests() {
        let (bus, pic, out) = board();
        outb(&bus, ELCR, 1 << 5);
        pic.set_irq(5, true);
        pic.set_irq(4, true);
        outb(&bus, MASTER_CMD, 0x0a); // OCW3: read IRR
        assert_eq!(inb(&bus, MASTER_CMD), 1 << 5 | 1 << 4);
        linux_init(&bus);
        outb(&bus, MASTER_CMD, 0x0a);
        assert_eq!(inb(&bus, MASTER_CMD), 1 << 5, "the edge request is gone, the level one stays");
        outb(&bus, MASTER_DATA, !(1 << 5));
        assert!(out.level());
        assert_eq!(pic.acknowledge(), 0x35);
    }
}
