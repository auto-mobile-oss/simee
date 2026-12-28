//! Which register an offset or an MSR names (SDM tables 13-1 and 13-6), and which bits of each the
//! guest may write (the register figures: 13-8 for the LVT, 13-10 for the divide configuration, 13-12
//! and 13-28 for the ICR, 13-23 for the SVR).

/// A register, by its offset into the xAPIC page divided by 16, which is its MSR less 0x800. Not named
/// `Register`: Aeneas names an enum's Lean instances by its last name alone, and `emu-ioapic` has one.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Reg {
    Id,
    Version,
    Tpr,
    /// Arbitration priority: not supported since the Pentium 4. Reads 0.
    Arbitration,
    Ppr,
    Eoi,
    /// Remote read: not supported since the Pentium 4. Reads 0.
    RemoteRead,
    Ldr,
    /// Destination format: xAPIC only.
    Dfr,
    Svr,
    /// Word 0 to 7 of the in-service register.
    Isr(u8),
    Tmr(u8),
    Irr(u8),
    Esr,
    /// The ICR; its low half in xAPIC mode.
    Icr,
    /// xAPIC only.
    IcrHigh,
    LvtTimer,
    LvtThermal,
    LvtPerformance,
    LvtLint0,
    LvtLint1,
    LvtError,
    InitialCount,
    CurrentCount,
    Divide,
    /// x2APIC only.
    SelfIpi,
    Reserved,
}

/// The bits the guest can change. The read-only ones aren't here: delivery status, bit 12, reads 0, as
/// every interrupt is delivered at once, and so does LINT1's remote IRR, as it is edge-triggered only.
/// [`REMOTE_IRR`] is LINT0's.
pub const ICR_LOW: u32 = 0x000c_cfff;
pub const SVR: u32 = 0x13ff;
pub const LVT_TIMER: u32 = 0x0007_00ff;
/// The thermal and performance entries.
pub const LVT_THERMAL: u32 = 0x0001_07ff;
pub const LVT_LINT: u32 = 0x0001_a7ff;
pub const LVT_ERROR: u32 = 0x0001_00ff;

const DELIVERY_STATUS: u32 = 1 << 12;
/// A LINT entry's remote IRR: a level-triggered interrupt was accepted and had no EOI yet.
pub const REMOTE_IRR: u32 = 1 << 14;

pub fn register(index: u8) -> Reg {
    if index >= 0x10 && index < 0x28 {
        let word = (index - 0x10) % 8;
        return if index < 0x18 {
            Reg::Isr(word)
        } else if index < 0x20 {
            Reg::Tmr(word)
        } else {
            Reg::Irr(word)
        };
    }
    match index {
        0x02 => Reg::Id,
        0x03 => Reg::Version,
        0x08 => Reg::Tpr,
        0x09 => Reg::Arbitration,
        0x0a => Reg::Ppr,
        0x0b => Reg::Eoi,
        0x0c => Reg::RemoteRead,
        0x0d => Reg::Ldr,
        0x0e => Reg::Dfr,
        0x0f => Reg::Svr,
        0x28 => Reg::Esr,
        0x30 => Reg::Icr,
        0x31 => Reg::IcrHigh,
        0x32 => Reg::LvtTimer,
        0x33 => Reg::LvtThermal,
        0x34 => Reg::LvtPerformance,
        0x35 => Reg::LvtLint0,
        0x36 => Reg::LvtLint1,
        0x37 => Reg::LvtError,
        0x38 => Reg::InitialCount,
        0x39 => Reg::CurrentCount,
        0x3e => Reg::Divide,
        0x3f => Reg::SelfIpi,
        _ => Reg::Reserved,
    }
}

/// Whether `RDMSR` reads the register: it exists in x2APIC mode and isn't write-only.
pub fn x2apic_readable(register: Reg) -> bool {
    !matches!(register, Reg::Arbitration | Reg::RemoteRead | Reg::Dfr | Reg::IcrHigh | Reg::Eoi | Reg::SelfIpi | Reg::Reserved)
}

/// The bits `WRMSR` may set without a fault; `None` for a register it can't write. The ICR's
/// delivery status bit is gone in x2APIC mode, so it is reserved (SDM 13.12.9).
pub fn x2apic_writable(register: Reg) -> Option<u64> {
    match register {
        Reg::Tpr | Reg::SelfIpi => Some(0xff),
        // Only 0 may be written to these two.
        Reg::Eoi | Reg::Esr => Some(0),
        Reg::Svr => Some(SVR as u64),
        Reg::Icr => Some(0xffff_ffff_0000_0000 | ICR_LOW as u64),
        Reg::LvtTimer => Some((LVT_TIMER | DELIVERY_STATUS) as u64),
        Reg::LvtThermal | Reg::LvtPerformance => Some((LVT_THERMAL | DELIVERY_STATUS) as u64),
        Reg::LvtLint0 | Reg::LvtLint1 => Some((LVT_LINT | DELIVERY_STATUS | REMOTE_IRR) as u64),
        Reg::LvtError => Some((LVT_ERROR | DELIVERY_STATUS) as u64),
        Reg::InitialCount => Some(0xffff_ffff),
        Reg::Divide => Some(crate::timer::DIVIDE_BITS as u64),
        _ => None,
    }
}

/// Whether `WRMSR` may write `value` to the register: it is writable, and no reserved bit is set.
pub fn x2apic_accepts(register: Reg, value: u64) -> bool {
    match x2apic_writable(register) {
        Some(allowed) => value & !allowed == 0,
        None => false,
    }
}
