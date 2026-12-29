//! Host memory the VMM doesn't own, mapped into the running KVM guest: the GPU renderer's
//! host-visible blobs. Each is a memory slot of its own ([`Vm::map_raw`]). Both KVM backends
//! (`super::kvm` on arm64, `super::kvm_x86`) share it. And the running VM's halt polling.
use std::sync::{Arc, Mutex, PoisonError};

use emu_hvf::HostRange;
use emu_kvm::{Error, Vm};

/// The running VM, for [`map_raw`] / [`unmap_raw`] (callable from any thread, like HVF's).
static CURRENT: Mutex<Option<Arc<Vm>>> = Mutex::new(None);

pub(super) fn set_current(vm: &Arc<Vm>) {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(vm.clone());
}

/// Forgets `vm`, unless another took its place.
pub(super) fn clear_current(vm: &Arc<Vm>) {
    let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, vm)) {
        *current = None;
    }
}

/// Maps host memory the VMM doesn't own (a GPU renderer's host-visible allocation) at `ipa`.
/// Callable from any thread while the VM exists.
pub fn map_raw(host: HostRange, ipa: u64) -> Result<(), Error> {
    let vm = current()?;
    vm.map_raw(host, ipa)?;
    // The guest usually fills a new buffer at once.
    #[cfg(hv_kvm_x86)]
    vm.make_ready(host, ipa);
    Ok(())
}

pub fn unmap_raw(ipa: u64, len: usize) -> Result<(), Error> {
    current()?.unmap_raw(ipa, len)
}

/// [`Vm::set_halt_poll`] on the running VM. A guest reboot makes a new VM, which starts with the host's setting.
#[cfg(hv_kvm_x86)]
pub fn set_halt_poll(max: std::time::Duration) -> Result<(), Error> {
    current()?.set_halt_poll(max)
}

/// The running VM's memory slots in a line: the most in use at once, and how long KVM took to map
/// and unmap them. RAM's own are among them.
#[cfg(hv_kvm_x86)]
pub fn slots_line() -> Option<String> {
    let s = current().ok()?.slot_stats();
    let us = |t: emu_kvm::Times| format!("{} at p50 {:.1} us, p99 {:.1} us", t.count, f64::from(t.p50) / 1e3, f64::from(t.p99) / 1e3);
    Some(format!("KVM memory slots: peak {} of {}; mapped {}; unmapped {}", s.peak, s.limit, us(s.maps), us(s.unmaps)))
}

fn current() -> Result<Arc<Vm>, Error> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone().ok_or(Error::Invalid("no VM is running"))
}
