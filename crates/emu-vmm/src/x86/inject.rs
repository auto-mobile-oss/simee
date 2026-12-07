//! The x86 interrupt seam: what the IOAPIC (and the HPET through it) hands to whatever delivers
//! an interrupt to a local APIC. WHPX implements [`Inject`] with `WHvRequestInterrupt`; a VMM
//! local APIC (#242, VMX on Intel Macs) implements it the same way, so neither the IOAPIC nor the
//! HPET changes when the local APIC moves from the hypervisor into the VMM.

/// How the local APIC accepts the interrupt: the redirection entry's (and an MSI's) delivery
/// mode field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Fixed,
    LowestPriority,
    Smi,
    Nmi,
    Init,
    ExtInt,
    /// Modes 3 and 6, reserved: passed through as written.
    Reserved(u8),
}

impl Delivery {
    /// From the 3-bit field.
    pub fn from_bits(bits: u8) -> Delivery {
        match bits & 7 {
            0 => Delivery::Fixed,
            1 => Delivery::LowestPriority,
            2 => Delivery::Smi,
            4 => Delivery::Nmi,
            5 => Delivery::Init,
            7 => Delivery::ExtInt,
            other => Delivery::Reserved(other),
        }
    }
}

/// One interrupt message, MSI-shaped: what an IOAPIC redirection entry or a PCI MSI says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupt {
    pub vector: u8,
    /// The destination APIC ID (physical) or logical destination set (logical).
    pub dest: u8,
    /// Logical destination mode (`false`: physical).
    pub logical: bool,
    pub delivery: Delivery,
    /// Level-triggered: the local APIC must report this vector's EOI back to the IOAPIC
    /// ([`super::ioapic::Ioapic::eoi`]).
    pub level: bool,
}

/// Delivers interrupt messages to the local APICs.
pub trait Inject: Send + Sync {
    fn inject(&self, irq: Interrupt);
}

/// Test double: records every injection.
#[cfg(test)]
#[derive(Default)]
pub struct Recorder(pub std::sync::Mutex<Vec<Interrupt>>);

#[cfg(test)]
impl Inject for Recorder {
    fn inject(&self, irq: Interrupt) {
        self.0.lock().expect("recorder lock").push(irq);
    }
}

#[cfg(test)]
impl Recorder {
    /// The vectors injected since the last call.
    pub fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().expect("recorder lock")).into_iter().map(|i| i.vector).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_modes_decode_from_their_field() {
        assert_eq!(Delivery::from_bits(0), Delivery::Fixed);
        assert_eq!(Delivery::from_bits(1), Delivery::LowestPriority);
        assert_eq!(Delivery::from_bits(4), Delivery::Nmi);
        assert_eq!(Delivery::from_bits(7), Delivery::ExtInt);
        assert_eq!(Delivery::from_bits(3), Delivery::Reserved(3));
    }
}
