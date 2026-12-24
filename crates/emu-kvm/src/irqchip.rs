//! The x86 split interrupt controller: the local APICs in the kernel, the IOAPIC in the VMM, and
//! the table of GSI routes that ties them together.
//!
//! A GSI below [`IOAPIC_PINS`] is an input of the VMM's IOAPIC. KVM never raises those itself. It
//! reads their routes for one thing: a level-triggered vector found there exits to the VMM when the
//! guest ends it ([`Exit::IoapicEoi`](crate::Exit::IoapicEoi)). The GSIs above carry the messages of
//! irqfds ([`MsiLine`]).
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{MutexGuard, PoisonError};

use kvm_bindings::{
    KVM_CAP_SPLIT_IRQCHIP, KVM_IRQ_ROUTING_MSI, KvmIrqRouting, kvm_enable_cap, kvm_irq_routing_entry, kvm_irq_routing_entry__bindgen_ty_1,
    kvm_irq_routing_msi, kvm_irq_routing_msi__bindgen_ty_1, kvm_msi,
};

use crate::{Error, Notifier, Result, Vm, kvm_err};

/// Inputs of the VMM's IOAPIC, whose GSIs KVM keeps for it.
pub const IOAPIC_PINS: u32 = 24;
/// GSIs KVM routes (`KVM_MAX_IRQ_ROUTES`).
const MAX_GSIS: u32 = 4096;

/// An interrupt message, as a PCI function or an IOAPIC entry sends it to the local APICs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msi {
    pub addr: u64,
    pub data: u32,
}

/// What each GSI sends. The kernel takes the table whole, so every change is a commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Routes {
    messages: BTreeMap<u32, Msi>,
    /// GSIs [`MsiLine`]s hold, routed or not.
    lines: BTreeSet<u32>,
}

impl Routes {
    /// The lowest free GSI past the IOAPIC's.
    fn claim(&mut self) -> Result<u32> {
        let gsi = (IOAPIC_PINS..MAX_GSIS).find(|g| !self.lines.contains(g)).ok_or(Error::Invalid("out of KVM interrupt routes"))?;
        self.lines.insert(gsi);
        Ok(gsi)
    }

    /// Routes `gsi` to `msi`, or nowhere; true if that changed the table.
    fn set(&mut self, gsi: u32, msi: Option<Msi>) -> bool {
        match msi {
            Some(m) => self.messages.insert(gsi, m) != Some(m),
            None => self.messages.remove(&gsi).is_some(),
        }
    }

    fn entries(&self) -> Vec<kvm_irq_routing_entry> {
        let entry = |(&gsi, m): (&u32, &Msi)| kvm_irq_routing_entry {
            gsi,
            type_: KVM_IRQ_ROUTING_MSI,
            u: kvm_irq_routing_entry__bindgen_ty_1 {
                msi: kvm_irq_routing_msi {
                    address_lo: m.addr as u32,
                    address_hi: (m.addr >> 32) as u32,
                    data: m.data,
                    __bindgen_anon_1: kvm_irq_routing_msi__bindgen_ty_1 { pad: 0 },
                },
            },
            ..Default::default()
        };
        self.messages.iter().map(entry).collect()
    }
}

/// An eventfd whose signal sends an interrupt message inside the kernel, with no vCPU or VMM
/// thread involved. [`Vm::route_msi`] sets the message.
///
/// Having no route is not a mask. KVM hands a signal it finds no route for to a kernel worker, which
/// looks again: a route set in the meantime gets the interrupt. A device whose vector is masked
/// must keep the interrupt pending itself and not signal.
pub struct MsiLine {
    gsi: u32,
    notifier: Notifier,
}

impl MsiLine {
    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }
}

impl Vm {
    /// Gives KVM four pages of guest address space at `at`, outside RAM and devices. An Intel host
    /// runs real-mode code from them (an identity map, then a TSS) where the CPU can't run it
    /// directly. Before the first vCPU.
    pub fn reserve_real_mode_pages(&self, at: u64) -> Result<()> {
        self.fd.set_identity_map_address(at).map_err(kvm_err("KVM_SET_IDENTITY_MAP_ADDR"))?;
        self.fd.set_tss_address(at as usize + 0x1000).map_err(kvm_err("KVM_SET_TSS_ADDR"))
    }

    /// Puts the local APICs in the kernel and leaves the IOAPIC, PIC and PIT to the VMM. Before the
    /// first vCPU: KVM gives each vCPU its local APIC when it creates it. vCPU 0 starts runnable,
    /// the others wait for the guest's INIT and SIPI, all in the kernel, which also waits out `hlt`.
    pub fn split_irqchip(&self) -> Result<()> {
        let mut cap = kvm_enable_cap { cap: KVM_CAP_SPLIT_IRQCHIP, ..Default::default() };
        cap.args[0] = u64::from(IOAPIC_PINS);
        self.fd.enable_cap(&cap).map_err(|e| match e.errno() {
            libc::EINVAL => Error::Unsupported("local APICs in the kernel with the IOAPIC outside (KVM_CAP_SPLIT_IRQCHIP)"),
            _ => kvm_err("KVM_ENABLE_CAP(split irqchip)")(e),
        })
    }

    /// Sends an interrupt message to the local APICs. False if no local APIC took it. Callable from
    /// any thread; a halted target wakes up.
    pub fn signal_msi(&self, msi: Msi) -> Result<bool> {
        let m = kvm_msi { address_lo: msi.addr as u32, address_hi: (msi.addr >> 32) as u32, data: msi.data, ..Default::default() };
        self.fd.signal_msi(m).map(|delivered| delivered > 0).map_err(kvm_err("KVM_SIGNAL_MSI"))
    }

    /// Tells KVM what IOAPIC input `pin` sends when it is level-triggered, so that the guest ending
    /// that interrupt is an [`Exit::IoapicEoi`](crate::Exit::IoapicEoi). Set it before sending the
    /// interrupt, and keep it while one may be in service. Without it the EOI never reaches the
    /// VMM, whose IOAPIC then holds the line back for good.
    pub fn route_ioapic(&self, pin: u32, msi: Option<Msi>) -> Result<()> {
        if pin >= IOAPIC_PINS {
            return Err(Error::Invalid("not an IOAPIC input"));
        }
        self.route(pin, msi)
    }

    /// A new [`MsiLine`], not routed yet.
    pub fn msi_line(&self) -> Result<MsiLine> {
        let gsi = self.routes().claim()?;
        match self.irqfd(gsi) {
            Ok(notifier) => Ok(MsiLine { gsi, notifier }),
            Err(e) => {
                self.routes().lines.remove(&gsi);
                Err(e)
            }
        }
    }

    /// Sets the message `line` sends, or none. Not a way to mask it: see [`MsiLine`].
    pub fn route_msi(&self, line: &MsiLine, msi: Option<Msi>) -> Result<()> {
        self.route(line.gsi, msi)
    }

    /// Gives `line`'s route back.
    pub fn free_msi_line(&self, line: MsiLine) -> Result<()> {
        self.fd.unregister_irqfd(&line.notifier.0, line.gsi).map_err(kvm_err("KVM_IRQFD(deassign)"))?;
        self.route(line.gsi, None)?;
        self.routes().lines.remove(&line.gsi);
        Ok(())
    }

    fn routes(&self) -> MutexGuard<'_, Routes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes one route. The commit makes every vCPU look at the table again, so a change that
    /// isn't one is skipped. The lock is held across it: the kernel's table is always the last one
    /// built here.
    fn route(&self, gsi: u32, msi: Option<Msi>) -> Result<()> {
        let mut routes = self.routes();
        let before = routes.messages.get(&gsi).copied();
        if !routes.set(gsi, msi) {
            return Ok(());
        }
        let table = KvmIrqRouting::from_entries(&routes.entries()).map_err(|_| Error::Invalid("too many interrupt routes"))?;
        self.fd.set_gsi_routing(&table).map_err(|e| {
            routes.set(gsi, before);
            kvm_err("KVM_SET_GSI_ROUTING")(e)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Msi = Msi { addr: 0xfee0_1000, data: 0x41 };
    const B: Msi = Msi { addr: 0xfee0_2000, data: 0x42 };

    #[test]
    fn only_a_real_change_needs_a_commit() {
        let mut r = Routes::default();
        assert!(!r.set(9, None), "nothing to remove");
        assert!(r.set(9, Some(A)));
        assert!(!r.set(9, Some(A)), "the same message");
        assert!(r.set(9, Some(B)));
        assert!(r.set(9, None));
        assert_eq!(r, Routes::default());
    }

    #[test]
    fn lines_take_the_lowest_free_gsi_past_the_ioapics() {
        let mut r = Routes::default();
        assert_eq!([r.claim().expect("gsi"), r.claim().expect("gsi")], [24, 25]);
        r.lines.remove(&24);
        assert_eq!(r.claim().expect("gsi"), 24);
        r.lines = (IOAPIC_PINS..MAX_GSIS).collect();
        assert!(r.claim().is_err(), "every GSI is held");
    }

    #[test]
    fn entries_carry_the_message() {
        let mut r = Routes::default();
        r.set(24, Some(Msi { addr: 0x1_fee0_0000, data: 7 }));
        r.set(9, Some(A));
        let e = r.entries();
        assert_eq!(e.iter().map(|e| (e.gsi, e.type_)).collect::<Vec<_>>(), [(9, KVM_IRQ_ROUTING_MSI), (24, KVM_IRQ_ROUTING_MSI)]);
        // SAFETY: `entries` builds MSI routes only.
        let m = unsafe { e[1].u.msi };
        assert_eq!((m.address_hi, m.address_lo, m.data), (1, 0xfee0_0000, 7));
    }
}
