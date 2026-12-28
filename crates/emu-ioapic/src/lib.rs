//! The I/O APIC's inputs (82093AA register model, version 0x20): what the guest's register writes,
//! a device's line and an end of interrupt do to one redirection entry, and when it sends an
//! interrupt. No I/O and no dependencies.
//!
//! The guest writes every register, so every index and value here may be anything. An input's rules
//! are its own: `emu-vmm`'s `x86::ioapic` keeps one [`Pin`] per input and calls these for every
//! register access, line change and EOI, on every x86 hypervisor. Charon and Aeneas translate this
//! crate to Lean, and `verify/` proves, for every pin state and value:
//!
//! - no function panics or overflows, and [`register`] names an input only below the count given;
//! - the guest can't set delivery status or remote IRR ([`write_half`]);
//! - a masked entry never sends, and an edge or level that arrived meanwhile stays pending;
//! - a level input sends, then not again until the EOI of its vector, then again while its line is
//!   raised;
//! - an edge sends once;
//! - an EOI leaves an entry with another vector as it is.
//!
//! Lines follow QEMU's `ioapic.c`: an input's level is kept whether or not its entry is masked.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// Redirection entry bits.
pub const DELIVERY_STATUS: u64 = 1 << 12;
pub const REMOTE_IRR: u64 = 1 << 14;
pub const TRIGGER_LEVEL: u64 = 1 << 15;
pub const MASKED: u64 = 1 << 16;

/// One input: its redirection entry, its line, and whether it has an interrupt to send.
#[derive(Clone, Copy)]
pub struct Pin {
    pub entry: u64,
    /// The line's level, as its device last set it.
    pub line: bool,
    /// A level input's line, or an edge not sent yet.
    pub pending: bool,
}

/// An input after a step, and whether the step sends its entry's interrupt.
#[derive(Clone, Copy)]
pub struct Step {
    pub pin: Pin,
    pub sends: bool,
}

/// What a register index selects.
#[derive(Clone, Copy)]
pub enum Register {
    Id,
    Version,
    Arbitration,
    /// Half of an input's redirection entry; the `high` one has the destination.
    Entry {
        pin: u8,
        high: bool,
    },
    /// No register: reads as 0, and writes do nothing.
    Reserved,
}

/// An input at reset: masked, its line down.
pub fn reset() -> Pin {
    Pin { entry: MASKED, line: false, pending: false }
}

pub fn is_masked(entry: u64) -> bool {
    entry & MASKED != 0
}

pub fn is_level(entry: u64) -> bool {
    entry & TRIGGER_LEVEL != 0
}

/// Whether a level interrupt was sent and its EOI hasn't come.
pub fn awaits_eoi(entry: u64) -> bool {
    entry & REMOTE_IRR != 0
}

/// The register at `index` of an IOAPIC with `pins` inputs.
pub fn register(index: u8, pins: u8) -> Register {
    if index == 0 {
        Register::Id
    } else if index == 1 {
        Register::Version
    } else if index == 2 {
        Register::Arbitration
    } else if index >= 0x10 && (index - 0x10) / 2 < pins {
        Register::Entry { pin: (index - 0x10) / 2, high: index & 1 != 0 }
    } else {
        Register::Reserved
    }
}

/// An entry's high or low half, as the guest reads it.
pub fn half(entry: u64, high: bool) -> u32 {
    if high { (entry >> 32) as u32 } else { entry as u32 }
}

/// The guest's write of `v` to a half of `pin`'s entry. Delivery status and remote IRR stay as they
/// were; an entry made edge-triggered has no EOI to wait for, and a level one is pending exactly
/// while its line is raised. [`service`] then sends what a write unmasked.
pub fn write_half(pin: Pin, high: bool, v: u32) -> Pin {
    let old = pin.entry;
    let new = if high { (old & 0xffff_ffff) | ((v as u64) << 32) } else { (old & 0xffff_ffff_0000_0000) | (v as u64) };
    let read_only = DELIVERY_STATUS | REMOTE_IRR;
    let entry = (new & !read_only) | (old & read_only);
    if is_level(entry) {
        Pin { entry, line: pin.line, pending: pin.line }
    } else {
        Pin { entry: entry & !REMOTE_IRR, line: pin.line, pending: pin.pending }
    }
}

/// Sends what `pin` has pending if its entry allows it: not masked, and no EOI outstanding for a
/// level one, which waits for the EOI from here on. An edge is used up.
pub fn service(pin: Pin) -> Step {
    if !pin.pending || is_masked(pin.entry) {
        return Step { pin, sends: false };
    }
    if is_level(pin.entry) {
        if awaits_eoi(pin.entry) {
            return Step { pin, sends: false };
        }
        Step { pin: Pin { entry: pin.entry | REMOTE_IRR, line: pin.line, pending: true }, sends: true }
    } else {
        Step { pin: Pin { entry: pin.entry, line: pin.line, pending: false }, sends: true }
    }
}

/// `pin`'s device sets its line to `level`: a level input is pending while its line is raised, an
/// edge one from a rising edge until it is sent.
pub fn set_line(pin: Pin, level: bool) -> Step {
    let pending = if is_level(pin.entry) {
        level
    } else if level && !pin.line {
        true
    } else {
        pin.pending
    };
    service(Pin { entry: pin.entry, line: level, pending })
}

/// An end of interrupt for `vector`: an entry with that vector no longer waits for one, and sends
/// again if its line is still raised.
pub fn eoi(pin: Pin, vector: u8) -> Step {
    if awaits_eoi(pin.entry) && pin.entry & 0xff == vector as u64 {
        service(Pin { entry: pin.entry & !REMOTE_IRR, line: pin.line, pending: pin.pending })
    } else {
        Step { pin, sends: false }
    }
}

#[cfg(test)]
mod tests;
