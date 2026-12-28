//! The group of `rdmsr`, `wrmsr`, `rdtsc`, `rdtscp`, `rdpmc`, `cpuid`, `rdrand`, `rdseed`. Written by piece 8.

use emu_x86cpu::{CpuModel, CpuState, Exception, cr4, efer, msr, rflags, seg};
use emu_x86dec::{Insn, Op, Operand};

use crate::access::{RAX, RBX, RCX, RDX, canonical, finish, low, set};
use crate::{Env, Flush, Ran, Random};

const GP: Exception = Exception::protection(0);

/// The time stamp counter.
const IA32_TSC: u32 = 0x10;
/// The microcode's revision, which a kernel reads early and without expecting a fault: 0, none loaded.
const IA32_BIOS_SIGN_ID: u32 = 0x8b;
/// `IA32_SPEC_CTRL`'s bit 1. A CPU that has IBRS and not STIBP ignores it, with no #GP (Intel, "Single Thread Indirect
/// Branch Predictors"), and CPUID says this is one.
const STIBP: u64 = 1 << 1;
/// The local APIC's base, its deadline timer, and x2APIC's registers: the machine's.
const IA32_APIC_BASE: u32 = 0x1b;
const IA32_TSC_DEADLINE: u32 = 0x6e0;
const X2APIC: std::ops::RangeInclusive<u32> = 0x800..=0x8ff;

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let ran = match insn.op() {
        Op::Rdmsr => kernel(s).and_then(|()| read(s, env, s.gpr[RCX] as u32)).map(|value| set_pair(s, value)),
        Op::Wrmsr => {
            let value = low(s, RDX, 4) << 32 | low(s, RAX, 4);
            kernel(s).and_then(|()| write(s, env, s.gpr[RCX] as u32, value))
        }
        Op::Rdtsc => counter(s, env).map(|now| set_pair(s, now)),
        Op::Rdtscp => counter(s, env).map(|now| {
            set_pair(s, now);
            s.gpr[RCX] = s.msr.tsc_aux & 0xffff_ffff;
        }),
        // CPUID leaf 0AH offers no counters, so none can be read.
        Op::Rdpmc => Err(GP),
        Op::Cpuid => {
            let [a, b, c, d] = env.cpuid(s.gpr[RAX] as u32, s.gpr[RCX] as u32);
            for (n, value) in [(RAX, a), (RBX, b), (RCX, c), (RDX, d)] {
                s.gpr[n] = value.into();
            }
            Ok(())
        }
        Op::Rdrand => random(s, env, insn, Random::Rdrand),
        Op::Rdseed => random(s, env, insn, Random::Rdseed),
        _ => return None,
    };
    finish(s, insn, ran)
}

/// #GP(0) outside CPL 0. Real mode's CPL is 0, virtual-8086 mode's 3.
pub(crate) fn kernel(s: &CpuState) -> Result<(), Exception> {
    if s.cpl() == 0 { Ok(()) } else { Err(GP) }
}

/// The CPU model behind [`Env::cpuid`], for what a control register may hold.
pub(crate) fn model<E: Env>(env: &mut E) -> CpuModel {
    CpuModel::android(env.cpuid(0x8000_0008, 0)[0] as u8, None)
}

/// EDX:EAX, which clears the upper halves.
fn set_pair(s: &mut CpuState, value: u64) {
    s.gpr[RAX] = value & 0xffff_ffff;
    s.gpr[RDX] = value >> 32;
}

/// The time stamp counter, or #GP(0) when CR4.TSD keeps it from this CPL.
fn counter<E: Env>(s: &CpuState, env: &mut E) -> Result<u64, Exception> {
    if s.cr4 & cr4::TSD != 0 {
        kernel(s)?
    }
    Ok(env.tsc().wrapping_add(s.msr.tsc_offset))
}

/// CF says whether there was a number. Where there was none the destination is 0, written like any other value of its size: 32 bits
/// clear the upper half. The other arithmetic flags are 0 (SDM 2B, RDRAND and RDSEED).
fn random<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn, from: Random) -> Result<(), Exception> {
    let number = env.random(from);
    if let Some(Operand::Reg(to)) = insn.operand(0) {
        set(s, to, number.unwrap_or(0));
    }
    s.rflags = s.rflags & !rflags::ARITHMETIC | if number.is_some() { rflags::CF } else { 0 };
    Ok(())
}

fn machine(number: u32) -> bool {
    matches!(number, IA32_APIC_BASE | IA32_TSC_DEADLINE) || X2APIC.contains(&number)
}

fn read<E: Env>(s: &CpuState, env: &mut E, number: u32) -> Result<u64, Exception> {
    let m = &s.msr;
    Ok(match number {
        IA32_TSC => env.tsc().wrapping_add(m.tsc_offset),
        IA32_BIOS_SIGN_ID => 0,
        msr::IA32_SPEC_CTRL => m.spec_ctrl,
        msr::IA32_ARCH_CAPABILITIES => msr::ARCH_CAPABILITIES,
        msr::IA32_SYSENTER_CS => m.sysenter_cs,
        msr::IA32_SYSENTER_ESP => m.sysenter_esp,
        msr::IA32_SYSENTER_EIP => m.sysenter_eip,
        msr::IA32_MISC_ENABLE => msr::MISC_ENABLE,
        msr::IA32_PAT => m.pat,
        msr::IA32_EFER => m.efer,
        msr::IA32_STAR => m.star,
        msr::IA32_LSTAR => m.lstar,
        msr::IA32_CSTAR => m.cstar,
        msr::IA32_FMASK => m.sfmask,
        msr::IA32_FS_BASE => s.seg[seg::FS].base,
        msr::IA32_GS_BASE => s.seg[seg::GS].base,
        msr::IA32_KERNEL_GS_BASE => m.kernel_gs_base,
        msr::IA32_TSC_AUX => m.tsc_aux,
        _ if machine(number) => return env.msr_read(number),
        // IA32_PRED_CMD is among them: it can only be written.
        _ => return Err(GP),
    })
}

fn write<E: Env>(s: &mut CpuState, env: &mut E, number: u32, value: u64) -> Result<(), Exception> {
    let only = |allowed: u64| if value & !allowed == 0 { Ok(value) } else { Err(GP) };
    let address = if canonical(s, value) { Ok(value) } else { Err(GP) };
    match number {
        IA32_TSC => {
            s.msr.tsc_offset = value.wrapping_sub(env.tsc());
            env.set_tsc_offset(s.msr.tsc_offset);
        }
        // Fast strings can't be turned off, and writing the revision only clears it.
        IA32_BIOS_SIGN_ID | msr::IA32_MISC_ENABLE => {}
        msr::IA32_SPEC_CTRL => s.msr.spec_ctrl = only(msr::SPEC_CTRL_IBRS | STIBP)? & !STIBP,
        msr::IA32_PRED_CMD => {
            only(1)?;
        }
        msr::IA32_SYSENTER_CS => s.msr.sysenter_cs = value & 0xffff_ffff,
        msr::IA32_SYSENTER_ESP => s.msr.sysenter_esp = address?,
        msr::IA32_SYSENTER_EIP => s.msr.sysenter_eip = address?,
        // Eight memory types; 2, 3 and those above 7 aren't any (SDM 14.12.2).
        msr::IA32_PAT if value.to_le_bytes().iter().any(|kind| !matches!(kind, 0 | 1 | 4..=7)) => return Err(GP),
        msr::IA32_PAT => s.msr.pat = value,
        msr::IA32_EFER => {
            let old = s.msr.efer;
            let model = model(env);
            s.set_efer(&model, value)?;
            // A cached page's XD bit means something else now.
            if (old ^ s.msr.efer) & efer::NXE != 0 {
                env.flush(s, Flush::All);
            }
        }
        // The low half is AMD's, for 32-bit code. Here it is reserved (SDM figure 6-14).
        msr::IA32_STAR => s.msr.star = only(!0xffff_ffff)?,
        msr::IA32_LSTAR => s.msr.lstar = address?,
        msr::IA32_CSTAR => s.msr.cstar = address?,
        msr::IA32_FMASK => s.msr.sfmask = only(0xffff_ffff)?,
        msr::IA32_FS_BASE => s.seg[seg::FS].base = address?,
        msr::IA32_GS_BASE => s.seg[seg::GS].base = address?,
        msr::IA32_KERNEL_GS_BASE => s.msr.kernel_gs_base = address?,
        msr::IA32_TSC_AUX => s.msr.tsc_aux = only(0xffff_ffff)?,
        _ if machine(number) => return env.msr_write(number, value),
        _ => return Err(GP),
    }
    Ok(())
}
