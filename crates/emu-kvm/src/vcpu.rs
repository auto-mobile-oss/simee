//! A vCPU and its exits.
use kvm_ioctls::{VcpuExit, VcpuFd};

use crate::{Error, Result, kvm_err};

/// Why [`Vcpu::run`] returned. The kernel has already decoded MMIO and handled WFI, the timer,
/// PSCI CPU_ON/OFF/SUSPEND and the GIC itself, so only device accesses and power events remain.
#[derive(Debug)]
pub enum Exit<'a> {
    /// A guest load from device address `addr`: fill `data` (1 to 8 bytes, little-endian)
    /// before the next run.
    MmioRead { addr: u64, data: &'a mut [u8] },
    /// A guest store of `data` to device address `addr`.
    MmioWrite { addr: u64, data: &'a [u8] },
    /// PSCI SYSTEM_OFF, SYSTEM_RESET or a guest crash report.
    SystemEvent(SystemEvent),
    /// A signal interrupted the run ([`crate::Kicks`]): look at why, then run again.
    Interrupted,
    /// An x86 port read: fill `data` before the next run. `size` (1, 2 or 4) is the width of one
    /// access; a string instruction (`rep insb`) asks for several at once, so `data` holds one or
    /// more accesses of `size` bytes, in order, each a read of its own to the device.
    #[cfg(target_arch = "x86_64")]
    IoIn { port: u16, size: usize, data: &'a mut [u8] },
    /// An x86 port write: one or more accesses of `size` bytes, in order, as [`Exit::IoIn`].
    #[cfg(target_arch = "x86_64")]
    IoOut { port: u16, size: usize, data: &'a [u8] },
    /// The guest halted (x86, without an in-kernel local APIC: with one, KVM waits out the halt).
    #[cfg(target_arch = "x86_64")]
    Hlt,
    /// The guest ended a level-triggered interrupt with this vector (x86, split irqchip): the
    /// userspace IOAPIC may deliver the line again.
    #[cfg(target_arch = "x86_64")]
    IoapicEoi { vector: u8 },
    /// A triple fault (x86): the vCPU can't go on. [`Vcpu::describe`] says where it was.
    #[cfg(target_arch = "x86_64")]
    TripleFault,
    /// Anything else, described: the machine stops with it as the fault.
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemEvent {
    Shutdown,
    Reset,
    Crash,
    Other(u32),
}

impl SystemEvent {
    fn from_kvm(kind: u32) -> SystemEvent {
        match kind {
            kvm_bindings::KVM_SYSTEM_EVENT_SHUTDOWN => SystemEvent::Shutdown,
            kvm_bindings::KVM_SYSTEM_EVENT_RESET => SystemEvent::Reset,
            kvm_bindings::KVM_SYSTEM_EVENT_CRASH => SystemEvent::Crash,
            other => SystemEvent::Other(other),
        }
    }
}

/// A virtual CPU. Any thread may run it, one at a time (`run` takes `&mut self`).
pub struct Vcpu {
    pub(crate) fd: VcpuFd,
}

/// PSCI 0.2 (`KVM_REG_ARM_PSCI_VERSION` encoding: major in bits 31:16, minor in bits 15:0).
#[cfg(target_arch = "aarch64")]
pub const KVM_PSCI_0_2: u64 = 0x2;

/// arm64 core registers (`struct kvm_regs` offsets, for `KVM_{GET,SET}_ONE_REG`).
#[cfg(target_arch = "aarch64")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreReg {
    /// X0..=X30.
    X(u8),
    Sp,
    Pc,
    Pstate,
}

#[cfg(target_arch = "aarch64")]
impl CoreReg {
    /// The `KVM_REG_ARM_CORE` id: the register's offset in `struct kvm_regs` in 32-bit words.
    pub fn id(self) -> u64 {
        let words = match self {
            CoreReg::X(n) => {
                assert!(n <= 30, "no such general purpose register");
                u64::from(n) * 2
            }
            CoreReg::Sp => 62,
            CoreReg::Pc => 64,
            CoreReg::Pstate => 66,
        };
        kvm_bindings::KVM_REG_ARM64 | kvm_bindings::KVM_REG_SIZE_U64 | u64::from(kvm_bindings::KVM_REG_ARM_CORE) | words
    }
}

impl Vcpu {
    pub(crate) fn new(fd: VcpuFd) -> Vcpu {
        Vcpu { fd }
    }

    /// Initializes the vCPU as the host's preferred CPU type, with PSCI 0.2 handled in the
    /// kernel. A `powered_off` vCPU waits for PSCI CPU_ON from another vCPU (the kernel starts
    /// it); the boot vCPU starts at the reset state, EL1h with DAIF masked.
    #[cfg(target_arch = "aarch64")]
    pub fn init(&self, vm: &crate::Vm, powered_off: bool) -> Result<()> {
        let mut kvi = kvm_bindings::kvm_vcpu_init::default();
        vm.fd().get_preferred_target(&mut kvi).map_err(kvm_err("KVM_ARM_PREFERRED_TARGET"))?;
        kvi.features[0] |= 1 << kvm_bindings::KVM_ARM_VCPU_PSCI_0_2;
        if powered_off {
            kvi.features[0] |= 1 << kvm_bindings::KVM_ARM_VCPU_POWER_OFF;
        }
        self.fd.vcpu_init(&kvi).map_err(kvm_err("KVM_ARM_VCPU_INIT"))
    }

    #[cfg(target_arch = "aarch64")]
    pub fn set_core_reg(&self, reg: CoreReg, value: u64) -> Result<()> {
        self.fd.set_one_reg(reg.id(), &value.to_le_bytes()).map(drop).map_err(kvm_err("KVM_SET_ONE_REG"))
    }

    #[cfg(target_arch = "aarch64")]
    pub fn core_reg(&self, reg: CoreReg) -> Result<u64> {
        let mut b = [0u8; 8];
        self.fd.get_one_reg(reg.id(), &mut b).map_err(kvm_err("KVM_GET_ONE_REG"))?;
        Ok(u64::from_le_bytes(b))
    }

    /// The PSCI version the kernel reports to the guest (`KVM_REG_ARM_PSCI_VERSION`); set it
    /// before the first run.
    #[cfg(target_arch = "aarch64")]
    pub fn set_psci_version(&self, version: u64) -> Result<()> {
        let id = kvm_bindings::KVM_REG_ARM64 | kvm_bindings::KVM_REG_SIZE_U64 | u64::from(kvm_bindings::KVM_REG_ARM_FW);
        self.fd.set_one_reg(id, &version.to_le_bytes()).map(drop).map_err(kvm_err("KVM_SET_ONE_REG(PSCI version)"))
    }

    /// `kvm_run.immediate_exit`: nonzero as the vCPU enters the guest, the run returns at once as
    /// [`Exit::Interrupted`]. In the vCPU's mapping, which lives as long as `self`.
    pub(crate) fn exit_flag(&mut self) -> std::ptr::NonNull<std::sync::atomic::AtomicU8> {
        std::ptr::NonNull::from(&mut self.fd.get_kvm_run().immediate_exit).cast()
    }

    /// Enters the guest until it does something the kernel leaves to the VMM, or a signal
    /// interrupts it.
    pub fn run(&mut self) -> Result<Exit<'_>> {
        // kvm-ioctls leaves out the width of a port access and the cause of an internal error.
        #[cfg(target_arch = "x86_64")]
        let shared: *const kvm_bindings::kvm_run = self.fd.get_kvm_run();
        match self.fd.run() {
            Ok(VcpuExit::MmioRead(addr, data)) => Ok(Exit::MmioRead { addr, data }),
            Ok(VcpuExit::MmioWrite(addr, data)) => Ok(Exit::MmioWrite { addr, data }),
            Ok(VcpuExit::SystemEvent(kind, _)) => Ok(Exit::SystemEvent(SystemEvent::from_kvm(kind))),
            Ok(VcpuExit::Intr) => Ok(Exit::Interrupted),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::IoIn(port, data)) => Ok(Exit::IoIn { port, size: port_width(shared), data }),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::IoOut(port, data)) => Ok(Exit::IoOut { port, size: port_width(shared), data }),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::Hlt) => Ok(Exit::Hlt),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::IoapicEoi(vector)) => Ok(Exit::IoapicEoi { vector }),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::Shutdown) => Ok(Exit::TripleFault),
            #[cfg(target_arch = "x86_64")]
            Ok(VcpuExit::InternalError) => {
                // SAFETY: `shared` is the vCPU's kvm_run mapping, which lives as long as `self.fd`;
                // the exit reason says the kernel filled in `internal`, and it is plain integers.
                let e = unsafe { (*shared).__bindgen_anon_1.internal };
                let data = &e.data[..e.data.len().min(e.ndata as usize)];
                Ok(Exit::Other(internal_error(e.suberror, data)))
            }
            Ok(VcpuExit::FailEntry(reason, cpu)) => Ok(Exit::Other(format!("entry failed (reason {reason:#x}, cpu {cpu})"))),
            #[cfg(not(target_arch = "x86_64"))]
            Ok(VcpuExit::InternalError) => Ok(Exit::Other("KVM internal error".into())),
            Ok(other) => Ok(Exit::Other(format!("unexpected exit {other:?}"))),
            Err(e) if e.errno() == libc::EINTR || e.errno() == libc::EAGAIN => Ok(Exit::Interrupted),
            Err(e) => Err(match e.errno() {
                // A data abort without a valid syndrome (a load/store pair to a device, say):
                // nothing the VMM can emulate.
                libc::ENOSYS => Error::Invalid("the guest accessed a device with an instruction KVM can't decode (no ISV)"),
                _ => kvm_err("KVM_RUN")(e),
            }),
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl Vcpu {
    /// Where the guest is, for a fault's message. After [`Exit::TripleFault`] on an AMD host these
    /// are reset values: the CPU leaves the guest's state undefined and KVM resets the vCPU.
    pub fn describe(&self) -> String {
        match (self.fd.get_regs(), self.fd.get_sregs()) {
            (Ok(r), Ok(s)) => format!(
                "rip {:#x} rsp {:#x} rflags {:#x} cs {:#x} cr0 {:#x} cr2 {:#x} cr3 {:#x} cr4 {:#x}",
                r.rip, r.rsp, r.rflags, s.cs.selector, s.cr0, s.cr2, s.cr3, s.cr4
            ),
            (Err(e), _) | (_, Err(e)) => format!("registers unreadable: {e}"),
        }
    }
}

/// The width in bytes of one access of the port exit in `shared` (never 0, so `chunks` takes it).
#[cfg(target_arch = "x86_64")]
fn port_width(shared: *const kvm_bindings::kvm_run) -> usize {
    // SAFETY: called only for a KVM_EXIT_IO exit, with the running vCPU's own kvm_run mapping: the
    // kernel filled in `io`. The access data the exit borrows is in a later page of the mapping.
    let size = unsafe { (*shared).__bindgen_anon_1.io.size };
    usize::from(size).max(1)
}

/// What a `KVM_EXIT_INTERNAL_ERROR` says went wrong.
#[cfg(target_arch = "x86_64")]
fn internal_error(suberror: u32, data: &[u64]) -> String {
    let why = match suberror {
        kvm_bindings::KVM_INTERNAL_ERROR_EMULATION => "it couldn't emulate an instruction",
        kvm_bindings::KVM_INTERNAL_ERROR_SIMUL_EX => "exceptions while delivering an exception",
        kvm_bindings::KVM_INTERNAL_ERROR_DELIVERY_EV => "an exit while delivering an event",
        kvm_bindings::KVM_INTERNAL_ERROR_UNEXPECTED_EXIT_REASON => "an unexpected hardware exit",
        _ => "unknown cause",
    };
    format!("KVM internal error {suberror}: {why} (data {data:x?})")
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn an_internal_error_names_its_cause_and_keeps_the_data() {
        assert_eq!(internal_error(1, &[0x10, 0xff]), "KVM internal error 1: it couldn't emulate an instruction (data [10, ff])");
        assert_eq!(internal_error(99, &[]), "KVM internal error 99: unknown cause (data [])");
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn core_register_ids_follow_struct_kvm_regs() {
        // Values from the arm64 uapi: KVM_REG_ARM64 | KVM_REG_SIZE_U64 | KVM_REG_ARM_CORE | off/4.
        assert_eq!(CoreReg::X(0).id(), 0x6030_0000_0010_0000);
        assert_eq!(CoreReg::X(30).id(), 0x6030_0000_0010_003c);
        assert_eq!(CoreReg::Pc.id(), 0x6030_0000_0010_0040);
        assert_eq!(CoreReg::Pstate.id(), 0x6030_0000_0010_0042);
    }
}
