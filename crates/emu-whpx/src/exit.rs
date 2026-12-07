//! Why a run returned ([`Exit`], decoded from `WHV_RUN_VP_EXIT_CONTEXT`) and the calls that
//! finish an exit the VMM serves: the platform leaves `rip` on the instruction that exited, so
//! each completion writes the result registers and moves `rip` past it.
use windows_sys::Win32::System::Hypervisor::{
    WHV_REGISTER_VALUE, WHV_RUN_VP_EXIT_CONTEXT, WHvRunVpExitReasonCanceled, WHvRunVpExitReasonException, WHvRunVpExitReasonMemoryAccess,
    WHvRunVpExitReasonUnrecoverableException, WHvRunVpExitReasonX64ApicEoi, WHvRunVpExitReasonX64Cpuid, WHvRunVpExitReasonX64Halt,
    WHvRunVpExitReasonX64InterruptWindow, WHvRunVpExitReasonX64IoPortAccess, WHvRunVpExitReasonX64MsrAccess, WHvX64RegisterRax,
    WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx, WHvX64RegisterRip,
};

use crate::{Error, Result, Vcpu, cpuid_policy, msr_read_policy};

// `WHV_RUN_VP_EXIT_REASON` values, under names a `match` can use.
const EXIT_HALT: i32 = WHvRunVpExitReasonX64Halt;
pub(crate) const EXIT_IO_PORT: i32 = WHvRunVpExitReasonX64IoPortAccess;
pub(crate) const EXIT_MEMORY: i32 = WHvRunVpExitReasonMemoryAccess;
const EXIT_INTERRUPT_WINDOW: i32 = WHvRunVpExitReasonX64InterruptWindow;
const EXIT_CPUID: i32 = WHvRunVpExitReasonX64Cpuid;
const EXIT_MSR: i32 = WHvRunVpExitReasonX64MsrAccess;
const EXIT_EXCEPTION: i32 = WHvRunVpExitReasonException;
const EXIT_APIC_EOI: i32 = WHvRunVpExitReasonX64ApicEoi;
const EXIT_UNRECOVERABLE: i32 = WHvRunVpExitReasonUnrecoverableException;
const EXIT_CANCELED: i32 = WHvRunVpExitReasonCanceled;

/// Why [`Vcpu::run`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The guest executed `hlt` with interrupts the platform can't deliver yet.
    Halt,
    /// An `in` or `out` the VMM serves: the port, direction, width in bytes and `rax` (an `out`'s
    /// value is its low `size` bytes). Finish it with [`Vcpu::complete_io`], or, for a string
    /// instruction (`ins`/`outs`, `string`, with `rep` if prefixed), [`Vcpu::emulate_io`].
    IoPort { port: u16, write: bool, size: u8, rax: u64, string: bool, rep: bool },
    /// A load or store to unmapped guest memory (a device's registers): the guest address and
    /// the access (0 read, 1 write, 2 execute). The value and width come from decoding the
    /// instruction: finish it with [`Vcpu::emulate_mmio`].
    Memory { gpa: u64, access: u8 },
    /// The guest can take an interrupt now (asked for with [`Vcpu::request_interrupt_window`]).
    InterruptWindow,
    /// A `cpuid` of a leaf in the partition's exit list: the leaf (`eax`), subleaf (`ecx`), and
    /// what the platform would have answered (`eax`, `ebx`, `ecx`, `edx`). Finish it with
    /// [`Vcpu::complete_cpuid`] or [`Vcpu::apply_policy`].
    Cpuid { leaf: u32, subleaf: u32, default: [u32; 4] },
    /// `rdmsr` or `wrmsr` of an MSR the platform doesn't implement: for a write, `value` is
    /// `edx:eax`. Finish it with [`Vcpu::complete_msr`] or [`Vcpu::apply_policy`].
    Msr { msr: u32, write: bool, value: u64 },
    /// An exception in the partition's exception bitmap; the VMM re-injects or handles it.
    Exception { vector: u8, error_code: Option<u32>, parameter: u64 },
    /// The guest wrote EOI for a level-triggered interrupt at `vector` (an IOAPIC's remote IRR).
    ApicEoi { vector: u32 },
    /// The guest can't go on: a triple fault.
    Unrecoverable,
    /// [`Canceler::cancel`](crate::Canceler::cancel) (or the platform) interrupted the run.
    Canceled,
    /// An exit reason this crate doesn't decode.
    Other(i32),
}

pub(crate) fn decode(ctx: &WHV_RUN_VP_EXIT_CONTEXT) -> Exit {
    match ctx.ExitReason {
        EXIT_HALT => Exit::Halt,
        EXIT_IO_PORT => {
            // SAFETY: the exit reason says the IoPortAccess member is the one filled.
            let io = unsafe { ctx.Anonymous.IoPortAccess };
            // SAFETY: AsUINT32 overlays the bitfield: bit 0 IsWrite, bits 1..4 AccessSize,
            // bit 4 StringOp, bit 5 RepPrefix.
            let info = unsafe { io.AccessInfo.AsUINT32 };
            Exit::IoPort {
                port: io.PortNumber,
                write: info & 1 != 0,
                size: ((info >> 1) & 0x7) as u8,
                rax: io.Rax,
                string: info & (1 << 4) != 0,
                rep: info & (1 << 5) != 0,
            }
        }
        EXIT_MEMORY => {
            // SAFETY: the exit reason says the MemoryAccess member is the one filled.
            let m = unsafe { ctx.Anonymous.MemoryAccess };
            // SAFETY: AsUINT32 overlays the bitfield: bits 0..2 AccessType.
            let info = unsafe { m.AccessInfo.AsUINT32 };
            Exit::Memory { gpa: m.Gpa, access: (info & 0x3) as u8 }
        }
        EXIT_INTERRUPT_WINDOW => Exit::InterruptWindow,
        EXIT_CPUID => {
            // SAFETY: the exit reason says the CpuidAccess member is the one filled.
            let c = unsafe { ctx.Anonymous.CpuidAccess };
            Exit::Cpuid {
                leaf: c.Rax as u32,
                subleaf: c.Rcx as u32,
                default: [c.DefaultResultRax as u32, c.DefaultResultRbx as u32, c.DefaultResultRcx as u32, c.DefaultResultRdx as u32],
            }
        }
        EXIT_MSR => {
            // SAFETY: the exit reason says the MsrAccess member is the one filled.
            let m = unsafe { ctx.Anonymous.MsrAccess };
            // SAFETY: AsUINT32 overlays the bitfield: bit 0 IsWrite.
            let info = unsafe { m.AccessInfo.AsUINT32 };
            Exit::Msr { msr: m.MsrNumber, write: info & 1 != 0, value: (m.Rdx << 32) | (m.Rax & 0xffff_ffff) }
        }
        EXIT_EXCEPTION => {
            // SAFETY: the exit reason says the VpException member is the one filled.
            let e = unsafe { ctx.Anonymous.VpException };
            // SAFETY: AsUINT32 overlays the bitfield: bit 0 ErrorCodeValid.
            let info = unsafe { e.ExceptionInfo.AsUINT32 };
            Exit::Exception { vector: e.ExceptionType, error_code: (info & 1 != 0).then_some(e.ErrorCode), parameter: e.ExceptionParameter }
        }
        EXIT_APIC_EOI => {
            // SAFETY: the exit reason says the ApicEoi member is the one filled.
            Exit::ApicEoi { vector: unsafe { ctx.Anonymous.ApicEoi }.InterruptVector }
        }
        EXIT_UNRECOVERABLE => Exit::Unrecoverable,
        EXIT_CANCELED => Exit::Canceled,
        other => Exit::Other(other),
    }
}

/// `rax` after an `in` of `size` bytes reads `value`: a 4-byte read zero-extends, as a 32-bit
/// register write does; 1 and 2 bytes leave the rest of `rax`.
pub(crate) fn merge_in(rax: u64, size: u8, value: u32) -> u64 {
    match size {
        1 => (rax & !0xff) | u64::from(value & 0xff),
        2 => (rax & !0xffff) | u64::from(value & 0xffff),
        _ => u64::from(value),
    }
}

fn u64_value(x: u64) -> WHV_REGISTER_VALUE {
    let mut v = WHV_REGISTER_VALUE::default();
    v.Reg64 = x;
    v
}

impl Vcpu {
    /// The address of the instruction after the one that last exited.
    pub fn next_rip(&self) -> u64 {
        let vp = &self.last.VpContext;
        // WHV_VP_EXIT_CONTEXT's bitfield: InstructionLength in bits 0..4, Cr8 in 4..8.
        vp.Rip + u64::from(vp._bitfield & 0xf)
    }

    /// Moves `rip` past the instruction that last exited (a write the VMM has served, an MSR
    /// write it ignores).
    pub fn skip_instruction(&mut self) -> Result<()> {
        let rip = self.next_rip();
        self.set_raw(&[WHvX64RegisterRip], &[u64_value(rip)])
    }

    /// Finishes an [`Exit::IoPort`] that isn't a string instruction: an `in` reads `value` into
    /// `rax`, an `out` ignores it; `rip` moves past the instruction.
    pub fn complete_io(&mut self, value: u32) -> Result<()> {
        let Exit::IoPort { write, size, rax, string, .. } = decode(&self.last) else {
            return Err(Error::Invalid("complete_io after an exit that isn't port I/O"));
        };
        if string {
            return Err(Error::Invalid("a string port instruction: finish it with emulate_io"));
        }
        let rip = self.next_rip();
        if write {
            self.set_raw(&[WHvX64RegisterRip], &[u64_value(rip)])
        } else {
            self.set_raw(&[WHvX64RegisterRax, WHvX64RegisterRip], &[u64_value(merge_in(rax, size, value)), u64_value(rip)])
        }
    }

    /// Finishes an [`Exit::Cpuid`] with `eax`, `ebx`, `ecx`, `edx`.
    pub fn complete_cpuid(&mut self, result: [u32; 4]) -> Result<()> {
        if !matches!(decode(&self.last), Exit::Cpuid { .. }) {
            return Err(Error::Invalid("complete_cpuid after an exit that isn't cpuid"));
        }
        let rip = self.next_rip();
        let [a, b, c, d] = result.map(u64::from);
        self.set_raw(
            &[WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx, WHvX64RegisterRip],
            &[u64_value(a), u64_value(b), u64_value(c), u64_value(d), u64_value(rip)],
        )
    }

    /// Finishes an [`Exit::Msr`]: an `rdmsr` reads `value` into `edx:eax`, a `wrmsr` ignores it.
    pub fn complete_msr(&mut self, value: u64) -> Result<()> {
        let Exit::Msr { write, .. } = decode(&self.last) else {
            return Err(Error::Invalid("complete_msr after an exit that isn't an MSR access"));
        };
        let rip = self.next_rip();
        if write {
            self.set_raw(&[WHvX64RegisterRip], &[u64_value(rip)])
        } else {
            self.set_raw(
                &[WHvX64RegisterRax, WHvX64RegisterRdx, WHvX64RegisterRip],
                &[u64_value(value & 0xffff_ffff), u64_value(value >> 32), u64_value(rip)],
            )
        }
    }

    /// Finishes a CPUID or MSR exit with this crate's policy ([`cpuid_policy`],
    /// [`msr_read_policy`]; MSR writes are dropped) and answers `true`; any other exit is left
    /// alone and answers `false`.
    pub fn apply_policy(&mut self, exit: &Exit) -> Result<bool> {
        match *exit {
            Exit::Cpuid { leaf, subleaf, default } => {
                self.complete_cpuid(cpuid_policy(leaf, subleaf, default, self.partition.apic()))?;
                Ok(true)
            }
            Exit::Msr { msr, write, .. } => {
                self.complete_msr(if write { 0 } else { msr_read_policy(msr) })?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_in_merges_into_rax_by_width() {
        let rax = 0xffff_ffff_ffff_ffff;
        assert_eq!(merge_in(rax, 1, 0x41), 0xffff_ffff_ffff_ff41);
        assert_eq!(merge_in(rax, 2, 0x1234_5678), 0xffff_ffff_ffff_5678);
        assert_eq!(merge_in(rax, 4, 0x1234_5678), 0x1234_5678);
    }
}
