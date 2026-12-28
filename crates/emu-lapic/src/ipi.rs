//! The interrupt command register (SDM 13.6.1 and 13.12.9): the IPI a write of it sends.

/// Physical and logical broadcast, as 32 bits. [`message_destination`] widens the 8-bit one.
pub const BROADCAST: u32 = 0xffff_ffff;

/// How a local APIC takes an interrupt: the delivery mode field.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Delivery {
    Fixed,
    LowestPriority,
    Smi,
    Nmi,
    Init,
    /// A startup IPI. Only the ICR sends it: mode 6 is reserved in an I/O APIC entry and an MSI.
    StartUp,
    /// The 8259's vector. Never from the ICR.
    ExtInt,
}

/// Which local APICs an IPI is for.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Target {
    /// The destination field, for [`Lapic::is_destination`](crate::Lapic::is_destination).
    Apic {
        dest: u32,
        logical: bool,
    },
    Myself,
    All,
    AllButSelf,
}

/// An interprocessor interrupt. Always edge-triggered: the ICR's trigger mode means something only
/// for INIT level de-assert (SDM 13.6.1, "Trigger Mode").
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Ipi {
    pub delivery: Delivery,
    /// A startup IPI's page number; an NMI and an INIT ignore it.
    pub vector: u8,
    pub target: Target,
}

/// What an ICR write asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Command {
    Send(Ipi),
    /// A fixed or lowest-priority IPI with a vector below 16: not sent, and logged in the ESR.
    IllegalVector,
    /// A reserved delivery mode, a shorthand its mode doesn't allow, or INIT level de-assert, which
    /// processors since the Pentium 4 don't support.
    Nothing,
}

const LOGICAL: u64 = 1 << 11;
const ASSERT: u64 = 1 << 14;
const LEVEL: u64 = 1 << 15;

/// The 32-bit form of an 8-bit destination (an xAPIC ICR's, an I/O APIC entry's or an MSI's):
/// all ones is a broadcast in both (SDM 13.6.2.1, 13.6.2.2 and 13.12.9).
pub fn message_destination(dest: u8) -> u32 {
    if dest == 0xff { BROADCAST } else { dest as u32 }
}

/// The ICR's delivery mode field, bits 10:8; `None` for the reserved ones, which lowest priority is in
/// x2APIC mode (SDM figure 13-28, AMD 16.13).
pub fn delivery(icr: u64, x2apic: bool) -> Option<Delivery> {
    let mode = (icr >> 8) & 7;
    if mode == 0 {
        Some(Delivery::Fixed)
    } else if mode == 1 {
        if x2apic { None } else { Some(Delivery::LowestPriority) }
    } else if mode == 2 {
        Some(Delivery::Smi)
    } else if mode == 4 {
        Some(Delivery::Nmi)
    } else if mode == 5 {
        Some(Delivery::Init)
    } else if mode == 6 {
        Some(Delivery::StartUp)
    } else {
        None
    }
}

/// Who the ICR value `icr` is for: its shorthand, bits 19:18, or its destination, in bits 63:32 in
/// x2APIC mode and 63:56 in xAPIC mode.
pub fn target(icr: u64, x2apic: bool) -> Target {
    let shorthand = (icr >> 18) & 3;
    let logical = icr & LOGICAL != 0;
    if shorthand == 1 {
        Target::Myself
    } else if shorthand == 2 {
        Target::All
    } else if shorthand == 3 {
        Target::AllButSelf
    } else if x2apic {
        Target::Apic { dest: (icr >> 32) as u32, logical }
    } else {
        Target::Apic { dest: message_destination((icr >> 56) as u8), logical }
    }
}

/// Whether `delivery` may go to `target`: the two shorthands that include the sender are for fixed
/// IPIs only (SDM table 13-3).
pub fn allowed(delivery: Delivery, target: Target) -> bool {
    match target {
        Target::Myself | Target::All => matches!(delivery, Delivery::Fixed),
        Target::Apic { .. } | Target::AllButSelf => true,
    }
}

/// Whether `icr` is an INIT level de-assert: trigger mode level, level flag 0.
pub fn is_deassert(icr: u64, delivery: Delivery) -> bool {
    matches!(delivery, Delivery::Init) && icr & LEVEL != 0 && icr & ASSERT == 0
}

/// What a write of the ICR value `icr` sends.
pub fn decode(icr: u64, x2apic: bool) -> Command {
    let vector = (icr & 0xff) as u8;
    match delivery(icr, x2apic) {
        Some(delivery) => {
            let target = target(icr, x2apic);
            if vector < 16 && matches!(delivery, Delivery::Fixed | Delivery::LowestPriority) {
                Command::IllegalVector
            } else if is_deassert(icr, delivery) || !allowed(delivery, target) {
                Command::Nothing
            } else {
                Command::Send(Ipi { delivery, vector, target })
            }
        }
        None => Command::Nothing,
    }
}
