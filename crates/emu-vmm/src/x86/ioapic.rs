//! The I/O APIC (82093AA register model, version 0x20): 24 inputs at
//! [`IOAPIC_BASE`](super::layout::IOAPIC_BASE), each routed by a redirection entry to a vector
//! and a destination and delivered as an [`Interrupt`] through [`Inject`].
//!
//! Registers are reached indirectly: the guest writes a register index to `IOREGSEL` (+0x00)
//! and reads or writes it through `IOWIN` (+0x10). Version 0x20 also has the direct EOI register
//! (+0x40) Linux uses when present; a local APIC that sees the EOI of a level-triggered vector
//! calls [`Ioapic::eoi`] instead (WHPX reports it as an APIC EOI exit).
//!
//! Lines follow QEMU's `ioapic.c`, which Linux has run on for years: an input's level is kept
//! (`irr`) whether or not its entry is masked, so unmasking an entry whose line is asserted (or
//! whose edge arrived while masked) delivers it then. Polarity is stored but not applied: a
//! device's [`IrqLine::set(true)`](IrqLine::set) means asserted, whatever the pin's electrical
//! sense, as in QEMU. What a register write, a line or an EOI does to an input, and when it sends, is
//! `emu-ioapic`'s, proved in Lean (docs/verification.md).
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use emu_ioapic::{Pin, REMOTE_IRR, Register, Step};

use super::inject::{Delivery, Inject, Interrupt};
use super::layout::{IOAPIC_GSIS, IOAPIC_ID};
use crate::bus::{MmioDevice, le_value, set_le};
use crate::irq::IrqLine;

/// The register window's length.
pub const IOAPIC_SIZE: u64 = 0x1000;
const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;
const EOI: u64 = 0x40;

/// The version register's version field: 0x20 has the EOI register.
const VERSION: u32 = 0x20;

const PINS: usize = IOAPIC_GSIS as usize;

// Redirection entry bits the entry's message is made of.
const VECTOR: u64 = 0xff;
const DEST_LOGICAL: u64 = 1 << 11;

struct State {
    id: u8,
    regsel: u8,
    pins: [Pin; PINS],
    sends: [Sends; PINS],
}

/// What an input needs to know when a CPU's no to its interrupt arrives, which others may have overtaken.
#[derive(Clone, Copy, Default)]
struct Sends {
    count: u64,
    /// The guest wrote the entry or the device set the line since the last send.
    changed: bool,
}

/// An interrupt on its way to a CPU: the `nth` of input `pin`.
struct Sent {
    pin: usize,
    nth: u64,
    irq: Interrupt,
}

/// The IOAPIC. Shared by the MMIO bus and every [`gsi`](Ioapic::gsi) line into it.
pub struct Ioapic {
    state: Mutex<State>,
    out: Arc<dyn Inject>,
}

fn locked(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The interrupt redirection entry `e` sends.
fn message(e: u64) -> Interrupt {
    Interrupt {
        vector: (e & VECTOR) as u8,
        dest: (e >> 56) as u8,
        logical: e & DEST_LOGICAL != 0,
        delivery: Delivery::from_bits((e >> 8) as u8),
        level: emu_ioapic::is_level(e),
    }
}

impl State {
    /// The register `IOREGSEL` selects.
    fn selected(&self) -> Register {
        emu_ioapic::register(self.regsel, PINS as u8)
    }

    fn read_reg(&self) -> u32 {
        match self.selected() {
            Register::Id | Register::Arbitration => u32::from(self.id & 0xf) << 24,
            Register::Version => VERSION | ((PINS as u32 - 1) << 16),
            Register::Entry { pin, high } => emu_ioapic::half(self.pins[usize::from(pin)].entry, high),
            Register::Reserved => 0,
        }
    }

    /// Keeps input `pin` as `step` left it; the interrupt it sends, if it does.
    fn take(&mut self, pin: usize, step: Step) -> Option<Sent> {
        self.pins[pin] = step.pin;
        if !step.sends {
            return None;
        }
        let nth = self.sends[pin].count + 1;
        self.sends[pin] = Sends { count: nth, changed: false };
        Some(Sent { pin, nth, irq: message(step.pin.entry) })
    }

    /// [`State::take`] for a step of the guest's or the device's.
    fn change(&mut self, pin: usize, step: Step) -> Option<Sent> {
        self.sends[pin].changed = true;
        self.take(pin, step)
    }

    /// No CPU took the level interrupt `sent`, so no EOI will come and its input stops waiting for one. A change that came
    /// meanwhile found it waiting, and may send now.
    fn refused(&mut self, sent: &Sent) -> Option<Sent> {
        let Sends { count, changed } = self.sends[sent.pin];
        if count != sent.nth {
            // Remote IRR is a later interrupt's.
            return None;
        }
        self.pins[sent.pin].entry &= !REMOTE_IRR;
        if !changed {
            return None;
        }
        self.take(sent.pin, emu_ioapic::service(self.pins[sent.pin]))
    }

    /// The EOI of `vector`, on every input; what they send again.
    fn eoi(&mut self, vector: u8) -> Vec<Sent> {
        (0..PINS).filter_map(|pin| self.take(pin, emu_ioapic::eoi(self.pins[pin], vector))).collect()
    }
}

impl Ioapic {
    /// An IOAPIC with every entry masked (its reset state), delivering through `out`.
    pub fn new(out: Arc<dyn Inject>) -> Ioapic {
        Ioapic {
            state: Mutex::new(State { id: IOAPIC_ID, regsel: 0, pins: [emu_ioapic::reset(); PINS], sends: [Sends::default(); PINS] }),
            out,
        }
    }

    /// A device's line into input `n`: the x86 counterpart of the GIC's `spi(intid)`.
    ///
    /// Panics if `n` is not one of the [`IOAPIC_GSIS`] inputs (a board wiring mistake).
    pub fn gsi(self: &Arc<Self>, n: u32) -> Arc<dyn IrqLine> {
        assert!(n < IOAPIC_GSIS, "GSI {n} is past the IOAPIC's {IOAPIC_GSIS} inputs");
        Arc::new(Gsi { ioapic: self.clone(), pin: n as usize })
    }

    /// Sets input `pin`'s level: a raised edge input delivers once, a raised level input
    /// delivers and then again after each EOI while it stays raised.
    pub fn set_irq(&self, pin: usize, level: bool) {
        let out = {
            let mut s = locked(&self.state);
            let step = emu_ioapic::set_line(s.pins[pin], level);
            s.change(pin, step)
        };
        self.deliver(out);
    }

    /// The end of interrupt for `vector`, from a local APIC or the EOI register: clears remote
    /// IRR on the level entries that delivered it, and delivers again any whose line is still
    /// raised.
    pub fn eoi(&self, vector: u8) {
        let out = locked(&self.state).eoi(vector);
        self.deliver(out);
    }

    /// Redirection entry `pin`, as the guest reads it (for tests and inspection).
    pub fn entry(&self, pin: usize) -> u64 {
        locked(&self.state).pins[pin].entry
    }

    /// Injects outside the lock, so an injector may call back into the IOAPIC and no vCPU waits for another's hypervisor call.
    ///
    /// No EOI comes for a level interrupt that no CPU took, so its input doesn't wait for one: remote IRR says that a local
    /// APIC accepted it (82093AA data sheet, 3.2.4). The input stays pending, and sends again when its device next sets the
    /// line or the guest writes its entry, or now if that came before the CPU's no did. Each send again takes such a change,
    /// so a CPU that keeps refusing doesn't keep this going.
    fn deliver(&self, out: impl IntoIterator<Item = Sent>) {
        for sent in out {
            let mut next = Some(sent);
            while let Some(sent) = next {
                let taken = self.out.inject(sent.irq);
                next = if taken || !sent.irq.level { None } else { locked(&self.state).refused(&sent) };
            }
        }
    }
}

impl MmioDevice for Ioapic {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let s = locked(&self.state);
        let v = match offset {
            IOREGSEL => u32::from(s.regsel),
            IOWIN => s.read_reg(),
            _ => 0,
        };
        set_le(data, u64::from(v));
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let v = le_value(data) as u32;
        let mut s = locked(&self.state);
        match offset {
            IOREGSEL => s.regsel = v as u8,
            IOWIN => match s.selected() {
                Register::Id => s.id = ((v >> 24) & 0xf) as u8,
                Register::Entry { pin, high } => {
                    let i = usize::from(pin);
                    let written = emu_ioapic::write_half(s.pins[i], high, v);
                    if !emu_ioapic::is_masked(written.entry) {
                        let irq = message(written.entry);
                        self.out.route(u32::from(pin), irq.level.then_some(irq));
                    }
                    // Unmasking can send what is pending.
                    let out = s.change(i, emu_ioapic::service(written));
                    drop(s);
                    self.deliver(out);
                }
                Register::Version | Register::Arbitration | Register::Reserved => {}
            },
            EOI => {
                let out = s.eoi(v as u8);
                drop(s);
                self.deliver(out);
            }
            _ => {}
        }
    }
}

/// A line into one IOAPIC input.
struct Gsi {
    ioapic: Arc<Ioapic>,
    pin: usize,
}

impl IrqLine for Gsi {
    fn set(&self, level: bool) {
        self.ioapic.set_irq(self.pin, level);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{OnceLock, Weak};

    use emu_ioapic::{DELIVERY_STATUS, MASKED, TRIGGER_LEVEL};

    use super::super::inject::Recorder;
    use super::*;

    const REG_ID: u8 = 0x00;
    const REG_VER: u8 = 0x01;
    const REG_ARB: u8 = 0x02;
    const REG_REDTBL: u8 = 0x10;
    const READ_ONLY: u64 = DELIVERY_STATUS | REMOTE_IRR;

    fn ioapic() -> (Arc<Ioapic>, Arc<Recorder>) {
        let rec = Arc::new(Recorder::default());
        (Arc::new(Ioapic::new(rec.clone())), rec)
    }

    fn write_reg(io: &Ioapic, reg: u8, v: u32) {
        io.write(IOREGSEL, &[reg]);
        io.write(IOWIN, &v.to_le_bytes());
    }

    fn read_reg(io: &Ioapic, reg: u8) -> u32 {
        io.write(IOREGSEL, &[reg]);
        let mut b = [0u8; 4];
        io.read(IOWIN, &mut b);
        u32::from_le_bytes(b)
    }

    /// Programs input `pin` the way Linux does: high dword (destination) first, then the low.
    fn program(io: &Ioapic, pin: u8, low: u32, dest: u8) {
        write_reg(io, REG_REDTBL + 2 * pin + 1, u32::from(dest) << 24);
        write_reg(io, REG_REDTBL + 2 * pin, low);
    }

    #[test]
    fn id_version_and_arbitration_read_through_the_window() {
        let (io, _) = ioapic();
        assert_eq!(read_reg(&io, REG_ID), u32::from(IOAPIC_ID) << 24);
        let ver = read_reg(&io, REG_VER);
        assert_eq!(ver & 0xff, 0x20);
        assert_eq!((ver >> 16) & 0xff, 23, "max redirection entry: 24 inputs");
        write_reg(&io, REG_ID, 5 << 24);
        assert_eq!(read_reg(&io, REG_ID), 5 << 24);
        assert_eq!(read_reg(&io, REG_ARB), 5 << 24);
        let mut b = [0u8; 4];
        io.read(IOREGSEL, &mut b);
        assert_eq!(b[0], REG_ARB);
    }

    #[test]
    fn entries_reset_masked_and_program_through_both_halves() {
        let (io, _) = ioapic();
        assert_eq!(read_reg(&io, REG_REDTBL), MASKED as u32);
        program(&io, 4, 0x8000 | (1 << 11) | 0x31, 3);
        let e = io.entry(4);
        assert_eq!(e & VECTOR, 0x31);
        assert_eq!(e >> 56, 3);
        assert_ne!(e & TRIGGER_LEVEL, 0);
        assert_eq!(read_reg(&io, REG_REDTBL + 9), 3 << 24);
        // Polarity is kept as written; remote IRR and delivery status are read-only.
        program(&io, 6, 0x31 | (1 << 13), 0);
        assert_ne!(io.entry(6) & (1 << 13), 0);
        program(&io, 5, 0x31 | REMOTE_IRR as u32 | DELIVERY_STATUS as u32, 0);
        assert_eq!(io.entry(5) & READ_ONLY, 0);
    }

    #[test]
    fn an_unmasked_edge_line_delivers_once_per_rising_edge() {
        let (io, rec) = ioapic();
        program(&io, 4, 0x24 | (1 << 11), 1);
        let line = io.gsi(4);
        line.set(true);
        line.set(true);
        assert_eq!(
            *rec.0.lock().expect("recorder lock"),
            vec![Interrupt { vector: 0x24, dest: 1, logical: true, delivery: Delivery::Fixed, level: false }]
        );
        rec.take();
        line.set(false);
        assert!(rec.take().is_empty());
        line.set(true);
        line.set(false);
        assert_eq!(rec.take(), vec![0x24]);
        // An edge that arrives while masked is delivered on unmask (QEMU's behavior).
        program(&io, 4, MASKED as u32 | 0x24, 1);
        line.set(true);
        line.set(false);
        assert!(rec.take().is_empty());
        program(&io, 4, 0x24, 1);
        assert_eq!(rec.take(), vec![0x24]);
    }

    #[test]
    fn a_masked_entry_does_not_deliver_until_unmasked() {
        let (io, rec) = ioapic();
        program(&io, 9, MASKED as u32 | TRIGGER_LEVEL as u32 | 0x29, 0);
        let line = io.gsi(9);
        line.set(true);
        assert!(rec.take().is_empty());
        // Unmasking with the line still raised delivers it.
        program(&io, 9, TRIGGER_LEVEL as u32 | 0x29, 0);
        assert_eq!(rec.take(), vec![0x29]);
        // A level line lowered while masked delivers nothing on unmask.
        let (io, rec) = ioapic();
        program(&io, 9, MASKED as u32 | TRIGGER_LEVEL as u32 | 0x29, 0);
        io.gsi(9).set(true);
        io.gsi(9).set(false);
        program(&io, 9, TRIGGER_LEVEL as u32 | 0x29, 0);
        assert!(rec.take().is_empty());
    }

    #[test]
    fn a_level_interrupt_that_no_cpu_took_is_sent_again_without_an_eoi() {
        let (io, rec) = ioapic();
        program(&io, 11, TRIGGER_LEVEL as u32 | 0x41, 0);
        let line = io.gsi(11);
        rec.2.store(true, Ordering::Relaxed);
        line.set(true);
        assert_eq!(rec.take(), vec![0x41], "sent once, not over and over");
        assert_eq!(io.entry(11) & REMOTE_IRR, 0, "nobody has it, so nobody ends it");
        // A CPU's APIC is on now, and the guest writes the entry.
        rec.2.store(false, Ordering::Relaxed);
        program(&io, 11, TRIGGER_LEVEL as u32 | 0x41, 0);
        assert_eq!(rec.take(), vec![0x41]);
        assert_ne!(io.entry(11) & REMOTE_IRR, 0);
        line.set(true);
        assert!(rec.take().is_empty(), "taken, so it waits for the EOI again");
        // The device sets its line again, with the CPU's APIC on in between; one that is lowered is forgotten.
        rec.2.store(true, Ordering::Relaxed);
        io.eoi(0x41);
        assert_eq!(rec.take(), vec![0x41]);
        rec.2.store(false, Ordering::Relaxed);
        line.set(true);
        assert_eq!(rec.take(), vec![0x41]);
        rec.2.store(true, Ordering::Relaxed);
        io.eoi(0x41);
        rec.take();
        line.set(false);
        program(&io, 11, TRIGGER_LEVEL as u32 | 0x41, 0);
        assert!(rec.take().is_empty());
    }

    type During = Box<dyn FnOnce(&Gap, &Ioapic) + Send>;

    /// A CPU whose APIC is `on` or not. What `during` has happens after it refused a message and before the IOAPIC hears of it.
    #[derive(Default)]
    struct Gap {
        io: OnceLock<Weak<Ioapic>>,
        on: AtomicBool,
        sent: Mutex<Vec<u8>>,
        during: Mutex<Option<During>>,
    }

    impl Inject for Gap {
        fn inject(&self, irq: Interrupt) -> bool {
            self.sent.lock().expect("sent").push(irq.vector);
            if self.on.load(Ordering::Relaxed) {
                return true;
            }
            let during = self.during.lock().expect("during").take();
            if let Some(during) = during {
                during(self, &self.io.get().and_then(Weak::upgrade).expect("the IOAPIC"));
            }
            false
        }
    }

    impl Gap {
        fn turn(&self, on: bool) {
            self.on.store(on, Ordering::Relaxed);
        }

        fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.sent.lock().expect("sent"))
        }
    }

    const LEVEL_41: u32 = TRIGGER_LEVEL as u32 | 0x41;

    /// Raises level input 11 with the APIC off, and `during` in the gap.
    fn refused(during: impl FnOnce(&Gap, &Ioapic) + Send + 'static) -> (Arc<Ioapic>, Arc<Gap>) {
        let gap = Arc::new(Gap::default());
        let io = Arc::new(Ioapic::new(gap.clone()));
        gap.io.set(Arc::downgrade(&io)).expect("set once");
        program(&io, 11, LEVEL_41, 0);
        *gap.during.lock().expect("during") = Some(Box::new(during));
        io.set_irq(11, true);
        (io, gap)
    }

    /// The last interrupt was taken: its EOI, with the line still up, sends the next one.
    fn assert_its_eoi_counts(io: &Ioapic, gap: &Gap) {
        gap.take();
        assert_ne!(io.entry(11) & REMOTE_IRR, 0, "a CPU has it");
        io.eoi(0x41);
        assert_eq!(gap.take(), vec![0x41], "the line is still up");
    }

    #[test]
    fn an_entry_written_while_a_send_is_refused_sends_again() {
        let (io, gap) = refused(|gap, io| {
            gap.turn(true);
            program(io, 11, LEVEL_41, 0);
        });
        assert_eq!(gap.take(), vec![0x41, 0x41], "refused, then taken");
        assert_its_eoi_counts(&io, &gap);
    }

    #[test]
    fn a_line_set_while_a_send_is_refused_sends_again() {
        let (io, gap) = refused(|gap, io| {
            io.set_irq(11, false);
            gap.turn(true);
            io.set_irq(11, true);
        });
        assert_eq!(gap.take(), vec![0x41, 0x41], "refused, then taken");
        assert_its_eoi_counts(&io, &gap);
    }

    #[test]
    fn a_late_refusal_leaves_the_next_sends_remote_irr() {
        let (io, gap) = refused(|gap, io| {
            gap.turn(true);
            program(io, 11, 0x41, 0);
            program(io, 11, LEVEL_41, 0);
        });
        assert_eq!(gap.take(), vec![0x41; 3], "refused, then an edge and a level one taken");
        assert_its_eoi_counts(&io, &gap);
    }

    #[test]
    fn a_refusal_that_a_later_send_overtook_is_ignored_and_the_later_ones_counts() {
        let (io, _) = ioapic();
        program(&io, 11, LEVEL_41, 0);
        let mut s = locked(&io.state);
        let level = |s: &mut State, on: bool| {
            let low = if on { LEVEL_41 } else { 0x41 };
            let step = emu_ioapic::service(emu_ioapic::write_half(s.pins[11], false, low));
            s.change(11, step).expect("the line is up")
        };
        let step = emu_ioapic::set_line(s.pins[11], true);
        let first = s.change(11, step).expect("sent");
        level(&mut s, false);
        let second = level(&mut s, true);
        // Both are with a CPU, and the first answers first.
        assert!(s.refused(&first).is_none());
        assert_ne!(s.pins[11].entry & REMOTE_IRR, 0);
        assert!(s.refused(&second).is_none());
        assert_eq!(s.pins[11].entry & REMOTE_IRR, 0);
    }

    #[test]
    fn a_refused_send_is_not_repeated_without_a_reason() {
        // Nothing for this input: the APIC comes on, and another vector's EOI arrives.
        let (io, gap) = refused(|gap, io| {
            gap.turn(true);
            io.eoi(0x42);
        });
        assert_eq!(gap.take(), vec![0x41]);
        assert_eq!(io.entry(11) & REMOTE_IRR, 0);
        // Written, but the APIC stays off: one more, refused too.
        let (io, gap) = refused(|_, io| program(io, 11, LEVEL_41, 0));
        assert_eq!(gap.take(), vec![0x41, 0x41]);
        assert_eq!(io.entry(11) & REMOTE_IRR, 0);
        // The line went down, or the entry was masked: nothing to send.
        let (_, gap) = refused(|gap, io| {
            gap.turn(true);
            io.set_irq(11, false);
        });
        assert_eq!(gap.take(), vec![0x41]);
        let (io, gap) = refused(|gap, io| {
            gap.turn(true);
            program(io, 11, MASKED as u32 | LEVEL_41, 0);
        });
        assert_eq!(gap.take(), vec![0x41]);
        program(&io, 11, LEVEL_41, 0);
        assert_eq!(gap.take(), vec![0x41]);
    }

    #[test]
    fn a_level_line_holds_remote_irr_until_eoi_and_redelivers_while_raised() {
        let (io, rec) = ioapic();
        program(&io, 11, TRIGGER_LEVEL as u32 | 0x41, 0);
        let line = io.gsi(11);
        line.set(true);
        assert_eq!(rec.take(), vec![0x41]);
        assert_ne!(io.entry(11) & REMOTE_IRR, 0);
        // Still raised, remote IRR outstanding: nothing more.
        line.set(true);
        assert!(rec.take().is_empty());
        // EOI with the line still raised: delivered again.
        io.eoi(0x41);
        assert_eq!(rec.take(), vec![0x41]);
        // Through the EOI register, after the device lowered its line: cleared, not delivered.
        line.set(false);
        io.write(EOI, &0x41u32.to_le_bytes());
        assert!(rec.take().is_empty());
        assert_eq!(io.entry(11) & REMOTE_IRR, 0);
        // An EOI for another vector leaves remote IRR alone.
        line.set(true);
        assert_eq!(rec.take(), vec![0x41]);
        io.eoi(0x42);
        assert_ne!(io.entry(11) & REMOTE_IRR, 0);
        assert!(rec.take().is_empty());
    }

    #[test]
    fn an_unmasked_level_entry_is_routed_and_masking_keeps_its_route() {
        let (io, rec) = ioapic();
        program(&io, 9, MASKED as u32 | TRIGGER_LEVEL as u32 | 0x29, 0);
        assert!(rec.take_routes().is_empty(), "masked: nothing to expect yet");
        program(&io, 9, TRIGGER_LEVEL as u32 | 0x29, 0);
        assert_eq!(rec.take_routes(), vec![(9, Some(0x29))]);
        // Masked with the interrupt in service: its EOI must still come back.
        io.gsi(9).set(true);
        write_reg(&io, REG_REDTBL + 18, MASKED as u32 | TRIGGER_LEVEL as u32 | 0x29);
        assert!(rec.take_routes().is_empty());
        // An edge entry has no EOI to report.
        program(&io, 4, 0x24, 0);
        assert_eq!(rec.take_routes().last(), Some(&(4, None)));
    }

    #[test]
    #[should_panic(expected = "GSI 24")]
    fn a_gsi_past_the_inputs_is_a_wiring_mistake() {
        let (io, _) = ioapic();
        io.gsi(24);
    }
}
