//! Host memory the VMM doesn't own, mapped into the running KVM guest: the GPU renderer's
//! host-visible blobs. Each is a memory slot of its own ([`Vm::map_raw`]). Both KVM backends
//! ([`super::kvm`] on arm64, [`super::kvm_x86`]) share it.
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
    current()?.map_raw(host, ipa)
}

pub fn unmap_raw(ipa: u64, len: usize) -> Result<(), Error> {
    current()?.unmap_raw(ipa, len)
}

fn current() -> Result<Arc<Vm>, Error> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone().ok_or(Error::Invalid("no VM is running"))
}
