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

    /// The 3-bit field.
    pub fn bits(self) -> u8 {
        match self {
            Delivery::Fixed => 0,
            Delivery::LowestPriority => 1,
            Delivery::Smi => 2,
            Delivery::Nmi => 4,
            Delivery::Init => 5,
            Delivery::ExtInt => 7,
            Delivery::Reserved(other) => other & 7,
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
    /// Whether a CPU took it: an IOAPIC input waits for the EOI of a level-triggered one only then. An injector that
    /// doesn't know says yes.
    fn inject(&self, irq: Interrupt) -> bool;

    /// The guest set IOAPIC input `pin` to send the level-triggered `irq`, or something that needs
    /// no EOI (`None`). For a hypervisor that reports only the EOIs it was told to expect (KVM).
    /// Called before that input delivers, with the IOAPIC locked so calls arrive in the order of the
    /// guest's writes: don't call back into it. Masking an input isn't reported, since an interrupt
    /// it sent before may still be in service.
    fn route(&self, _pin: u32, _irq: Option<Interrupt>) {}
}

/// Test double: records every injection, and takes them unless told to refuse.
#[cfg(test)]
#[derive(Default)]
pub struct Recorder(pub std::sync::Mutex<Vec<Interrupt>>, pub std::sync::Mutex<Vec<(u32, Option<u8>)>>, pub std::sync::atomic::AtomicBool);

#[cfg(test)]
impl Inject for Recorder {
    fn inject(&self, irq: Interrupt) -> bool {
        self.0.lock().expect("recorder lock").push(irq);
        !self.2.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn route(&self, pin: u32, irq: Option<Interrupt>) {
        self.1.lock().expect("recorder lock").push((pin, irq.map(|i| i.vector)));
    }
}

#[cfg(test)]
impl Recorder {
    /// The vectors injected since the last call.
    pub fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().expect("recorder lock")).into_iter().map(|i| i.vector).collect()
    }

    /// The routes reported since the last call: the input and its level-triggered vector.
    pub fn take_routes(&self) -> Vec<(u32, Option<u8>)> {
        std::mem::take(&mut *self.1.lock().expect("recorder lock"))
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
