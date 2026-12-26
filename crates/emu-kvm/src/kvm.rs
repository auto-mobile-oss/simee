//! `/dev/kvm` itself: opening it, what this host's KVM has, creating a VM, and the crate's errors.
use crate::{AccessProblem, KVM_PATH, Vm, diagnose};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `/dev/kvm` can't be opened; the problem says why and how to fix it.
    #[error("{0}")]
    Access(AccessProblem),
    #[error("{call} failed: {err}")]
    Kvm { call: &'static str, err: std::io::Error },
    /// The host's KVM lacks something the machine needs.
    #[error("this host's KVM doesn't support {0}")]
    Unsupported(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn kvm_err(call: &'static str) -> impl FnOnce(vmm_sys_util::errno::Error) -> Error {
    move |e| Error::Kvm { call, err: std::io::Error::from_raw_os_error(e.errno()) }
}

/// The opened `/dev/kvm`.
pub struct Kvm {
    pub(crate) kvm: kvm_ioctls::Kvm,
}

/// Opens `/dev/kvm` and checks what every machine needs: the stable API, user memory, ioeventfd,
/// irqfd and an in-kernel interrupt controller. An unusable device is an [`Error::Access`] that
/// says how to fix it (load the module, join the `kvm` group); no root needed once that's done.
pub fn open() -> Result<Kvm> {
    let kvm = kvm_ioctls::Kvm::new().map_err(|e| Error::Access(diagnose(std::path::Path::new(KVM_PATH), e.errno())))?;
    use kvm_ioctls::Cap;
    for (cap, what) in [
        (Cap::UserMemory, "user memory regions (KVM_CAP_USER_MEMORY)"),
        (Cap::Ioeventfd, "ioeventfd (KVM_CAP_IOEVENTFD)"),
        (Cap::Irqfd, "irqfd (KVM_CAP_IRQFD)"),
        (Cap::ImmediateExit, "immediate exits (KVM_CAP_IMMEDIATE_EXIT)"),
    ] {
        if !kvm.check_extension(cap) {
            return Err(Error::Unsupported(what));
        }
    }
    #[cfg(target_arch = "aarch64")]
    if !kvm.check_extension(Cap::ArmPsci02) {
        return Err(Error::Unsupported("in-kernel PSCI 0.2 (KVM_CAP_ARM_PSCI_0_2)"));
    }
    Ok(Kvm { kvm })
}

/// Trial only: the last VM made, for [`trial_booted`].
static TRIAL_VM: std::sync::Mutex<Option<std::os::fd::OwnedFd>> = std::sync::Mutex::new(None);

/// Trial only: Android has booted, so the host polls for a halted vCPU for
/// `EMU_HALT_POLL_BOOTED_NS` from now on.
pub fn trial_booted() {
    let Some(ns) = std::env::var("EMU_HALT_POLL_BOOTED_NS").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
    let vm = TRIAL_VM.lock().unwrap_or_else(|e| e.into_inner());
    let Some(fd) = vm.as_ref() else { return };
    let cap = kvm_bindings::kvm_enable_cap { cap: kvm_bindings::KVM_CAP_HALT_POLL, args: [ns, 0, 0, 0], ..Default::default() };
    // `_IOW(KVMIO, 0xa3, struct kvm_enable_cap)`
    const KVM_ENABLE_CAP: u32 = 0x4068_aea3;
    // SAFETY: `fd` is a VM's descriptor we own, and the kernel only reads `cap`, which outlives the call.
    let r = unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(fd), KVM_ENABLE_CAP as _, &cap) };
    let err = (r != 0).then(std::io::Error::last_os_error);
    eprintln!("emu: halt polling {ns} ns after boot: {r} {err:?}");
}

impl Kvm {
    /// Most vCPUs one VM may have on this host.
    pub fn max_vcpus(&self) -> usize {
        self.kvm.get_max_vcpus()
    }

    /// Most guest physical address bits a VM can have (arm64; 0 when KVM picks the default 40).
    #[cfg(target_arch = "aarch64")]
    pub fn ipa_limit(&self) -> u32 {
        u32::try_from(self.kvm.get_host_ipa_limit()).unwrap_or(0)
    }

    /// Creates a VM. On arm64 its guest physical address space has `ipa_bits` bits, clamped to
    /// what the host supports.
    pub fn create_vm(&self, ipa_bits: u32) -> Result<Vm> {
        let vm = self.create_plain_vm(ipa_bits)?;
        // Trial only: how long the host polls for a halted vCPU, for this VM.
        if let Some(ns) = std::env::var("EMU_HALT_POLL_NS").ok().and_then(|v| v.parse::<u64>().ok()) {
            let r = vm.halt_poll(ns);
            eprintln!("emu: halt polling {ns} ns: {r:?}");
        }
        if std::env::var_os("EMU_HALT_POLL_BOOTED_NS").is_some() {
            *TRIAL_VM.lock().unwrap_or_else(|e| e.into_inner()) = vm.duplicate();
        }
        Ok(vm)
    }

    fn create_plain_vm(&self, ipa_bits: u32) -> Result<Vm> {
        #[cfg(target_arch = "aarch64")]
        let fd = {
            let limit = self.ipa_limit();
            if limit == 0 {
                self.kvm.create_vm().map_err(kvm_err("KVM_CREATE_VM"))?
            } else {
                self.kvm.create_vm_with_ipa_size(ipa_bits.min(limit)).map_err(kvm_err("KVM_CREATE_VM"))?
            }
        };
        #[cfg(not(target_arch = "aarch64"))]
        let fd = {
            let _ = ipa_bits;
            self.kvm.create_vm().map_err(kvm_err("KVM_CREATE_VM"))?
        };
        Ok(Vm::new(fd, self.kvm.get_nr_memslots()))
    }
}
