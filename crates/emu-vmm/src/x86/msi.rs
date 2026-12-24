//! PCI message-signaled interrupts on x86: a function's MSI-X entry writes `data` to `addr` in the
//! local APIC's window, and this turns the pair into an [`Interrupt`] for [`Inject`].
//!
//! Address (Intel SDM vol. 3, "Message Address Register Format"): bits 31-20 are `0xfee`, bits
//! 19-12 the destination ID, bit 3 the redirection hint and bit 2 the
//! destination mode (logical). The delivery mode is the data's alone: QEMU and KVM don't turn the
//! hint into lowest-priority delivery, and neither does this. Data: bits 7-0 the vector, 10-8 the delivery mode, bit 14 the level
//! and bit 15 the trigger mode (set: level).
use std::sync::Arc;

use super::inject::{Delivery, Inject, Interrupt};
use super::layout::LAPIC_BASE;
use crate::irq::MsiSink;

/// Writes below this window's base or above its end aren't interrupt messages.
const WINDOW: u64 = 0x10_0000;

/// What a message means as an interrupt, or `None` for an address outside the local APIC's window.
pub fn decode(addr: u64, data: u32) -> Option<Interrupt> {
    if !(LAPIC_BASE..LAPIC_BASE + WINDOW).contains(&addr) {
        return None;
    }
    Some(Interrupt {
        vector: data as u8,
        dest: (addr >> 12) as u8,
        logical: addr & 0x4 != 0,
        delivery: Delivery::from_bits((data >> 8) as u8),
        level: data & (1 << 15) != 0,
    })
}

/// The address and data that send `irq`: [`decode`]'s inverse, for a hypervisor that takes messages
/// (KVM).
pub fn encode(irq: Interrupt) -> (u64, u32) {
    let addr = LAPIC_BASE | u64::from(irq.dest) << 12 | u64::from(irq.logical) << 2;
    let trigger = if irq.level { 1 << 15 | 1 << 14 } else { 0 };
    (addr, u32::from(irq.vector) | u32::from(irq.delivery.bits()) << 8 | trigger)
}

/// The [`MsiSink`] a PCI function raises into: messages go to the local APICs through `inject`.
pub struct MsiInject(pub Arc<dyn Inject>);

impl MsiSink for MsiInject {
    fn msi(&self, addr: u64, data: u32) {
        if let Some(irq) = decode(addr, data) {
            self.0.inject(irq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86::inject::Recorder;

    #[test]
    fn a_physical_fixed_message_decodes() {
        let irq = decode(0xfee0_0000 | (3 << 12), 0x41).expect("in the window");
        assert_eq!(irq, Interrupt { vector: 0x41, dest: 3, logical: false, delivery: Delivery::Fixed, level: false });
    }

    #[test]
    fn the_hint_and_mode_bits_and_the_trigger_decode() {
        // The redirection hint doesn't change the delivery mode the data names.
        let irq = decode(0xfee0_0000 | 0xc, 0x8000 | 0x4000 | 0x31).expect("in the window");
        assert_eq!((irq.logical, irq.delivery, irq.level, irq.vector), (true, Delivery::Fixed, true, 0x31));
        assert_eq!(decode(0xfee0_0008, 0x100 | 0x31).expect("hint").delivery, Delivery::LowestPriority);
        assert_eq!(decode(0xfee0_0000, 0x200 | 0x02).expect("smi").delivery, Delivery::Smi);
    }

    #[test]
    fn a_message_decodes_to_what_it_was_encoded_from() {
        for bits in 0..8 {
            for (logical, level) in [(false, false), (false, true), (true, false), (true, true)] {
                let irq = Interrupt { vector: 0x31 + bits, dest: 0xa5, logical, delivery: Delivery::from_bits(bits), level };
                let (addr, data) = encode(irq);
                assert_eq!(decode(addr, data), Some(irq));
            }
        }
    }

    #[test]
    fn a_write_outside_the_window_is_dropped() {
        let rec = Arc::new(Recorder::default());
        let sink = MsiInject(rec.clone());
        sink.msi(0xfef0_0000, 0x40);
        sink.msi(0x1000, 0x40);
        assert!(rec.take().is_empty());
        sink.msi(0xfee0_0000, 0x40);
        assert_eq!(rec.take(), vec![0x40]);
    }
}
