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
//! sense, as in QEMU.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::inject::{Delivery, Inject, Interrupt};
use super::layout::{IOAPIC_GSIS, IOAPIC_ID};
use crate::bus::{MmioDevice, le_value, set_le};
use crate::irq::IrqLine;

/// The register window's length.
pub const IOAPIC_SIZE: u64 = 0x1000;
const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;
const EOI: u64 = 0x40;

const REG_ID: u8 = 0x00;
const REG_VER: u8 = 0x01;
const REG_ARB: u8 = 0x02;
const REG_REDTBL: u8 = 0x10;
/// The version register's version field: 0x20 has the EOI register.
const VERSION: u32 = 0x20;

const PINS: usize = IOAPIC_GSIS as usize;

// Redirection entry bits.
const VECTOR: u64 = 0xff;
const DEST_LOGICAL: u64 = 1 << 11;
const DELIVERY_STATUS: u64 = 1 << 12;
const REMOTE_IRR: u64 = 1 << 14;
const TRIGGER_LEVEL: u64 = 1 << 15;
const MASKED: u64 = 1 << 16;
/// Bits the guest cannot write: delivery status and remote IRR.
const READ_ONLY: u64 = DELIVERY_STATUS | REMOTE_IRR;

struct State {
    id: u8,
    regsel: u8,
    /// Each input line's level, as its device last set it.
    lines: u32,
    /// Pending inputs: a level line's level, or an edge not yet delivered.
    irr: u32,
    redtbl: [u64; PINS],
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
        level: e & TRIGGER_LEVEL != 0,
    }
}

impl State {
    /// Delivers what is pending and deliverable: an unmasked input with its line raised, and
    /// for a level entry no remote IRR outstanding. Edge inputs are consumed; level entries
    /// set remote IRR until the EOI.
    fn service(&mut self, out: &mut Vec<Interrupt>) {
        for pin in 0..PINS {
            let bit = 1u32 << pin;
            if self.irr & bit == 0 {
                continue;
            }
            let e = self.redtbl[pin];
            if e & MASKED != 0 {
                continue;
            }
            let level = e & TRIGGER_LEVEL != 0;
            if level {
                if e & REMOTE_IRR != 0 {
                    continue;
                }
                self.redtbl[pin] |= REMOTE_IRR;
            } else {
                self.irr &= !bit;
            }
            out.push(message(e));
        }
    }

    fn read_reg(&self) -> u32 {
        match self.regsel {
            REG_ID | REG_ARB => u32::from(self.id & 0xf) << 24,
            REG_VER => VERSION | ((PINS as u32 - 1) << 16),
            r if r >= REG_REDTBL && usize::from(r - REG_REDTBL) < 2 * PINS => {
                let e = self.redtbl[usize::from(r - REG_REDTBL) / 2];
                if (r - REG_REDTBL).is_multiple_of(2) { e as u32 } else { (e >> 32) as u32 }
            }
            _ => 0,
        }
    }

    /// Writes the selected register; the input whose redirection entry that was, if one.
    fn write_reg(&mut self, v: u32) -> Option<usize> {
        match self.regsel {
            REG_ID => {
                self.id = ((v >> 24) & 0xf) as u8;
                None
            }
            r if r >= REG_REDTBL && usize::from(r - REG_REDTBL) < 2 * PINS => {
                let pin = usize::from(r - REG_REDTBL) / 2;
                let old = self.redtbl[pin];
                let new = if (r - REG_REDTBL).is_multiple_of(2) {
                    (old & !0xffff_ffff) | u64::from(v)
                } else {
                    (old & 0xffff_ffff) | (u64::from(v) << 32)
                };
                let mut e = (new & !READ_ONLY) | (old & READ_ONLY);
                let bit = 1u32 << pin;
                if e & TRIGGER_LEVEL == 0 {
                    // An entry switched to edge has no EOI to wait for.
                    e &= !REMOTE_IRR;
                } else {
                    // A level entry is pending exactly while its line is raised.
                    self.irr = (self.irr & !bit) | (self.lines & bit);
                }
                self.redtbl[pin] = e;
                Some(pin)
            }
            _ => None,
        }
    }

    fn eoi(&mut self, vector: u8) {
        for e in &mut self.redtbl {
            if *e & VECTOR == u64::from(vector) && *e & REMOTE_IRR != 0 {
                *e &= !REMOTE_IRR;
            }
        }
    }
}

impl Ioapic {
    /// An IOAPIC with every entry masked (its reset state), delivering through `out`.
    pub fn new(out: Arc<dyn Inject>) -> Ioapic {
        Ioapic { state: Mutex::new(State { id: IOAPIC_ID, regsel: 0, lines: 0, irr: 0, redtbl: [MASKED; PINS] }), out }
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
        let mut out = Vec::new();
        {
            let mut s = locked(&self.state);
            let bit = 1u32 << pin;
            let was = s.lines & bit != 0;
            s.lines = if level { s.lines | bit } else { s.lines & !bit };
            if s.redtbl[pin] & TRIGGER_LEVEL != 0 {
                s.irr = if level { s.irr | bit } else { s.irr & !bit };
            } else if level && !was {
                // A rising edge; an edge input's pending bit stays until delivered.
                s.irr |= bit;
            } else {
                return;
            }
            s.service(&mut out);
        }
        self.deliver(out);
    }

    /// The end of interrupt for `vector`, from a local APIC or the EOI register: clears remote
    /// IRR on the level entries that delivered it, and delivers again any whose line is still
    /// raised.
    pub fn eoi(&self, vector: u8) {
        let mut out = Vec::new();
        {
            let mut s = locked(&self.state);
            s.eoi(vector);
            s.service(&mut out);
        }
        self.deliver(out);
    }

    /// Redirection entry `pin`, as the guest reads it (for tests and inspection).
    pub fn entry(&self, pin: usize) -> u64 {
        locked(&self.state).redtbl[pin]
    }

    /// Injects outside the lock, so an injector may call back into the IOAPIC.
    fn deliver(&self, out: Vec<Interrupt>) {
        for irq in out {
            self.out.inject(irq);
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
        let mut out = Vec::new();
        {
            let mut s = locked(&self.state);
            match offset {
                IOREGSEL => s.regsel = v as u8,
                IOWIN => {
                    if let Some(pin) = s.write_reg(v)
                        && s.redtbl[pin] & MASKED == 0
                    {
                        let irq = message(s.redtbl[pin]);
                        self.out.route(pin as u32, irq.level.then_some(irq));
                    }
                }
                EOI => s.eoi(v as u8),
                _ => return,
            }
            // Unmasking, or an EOI, can deliver what is pending.
            s.service(&mut out);
        }
        self.deliver(out);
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
    use super::super::inject::Recorder;
    use super::*;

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
