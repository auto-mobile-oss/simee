//! Control and debug registers, `hlt`, `cli` and `sti`, ports, TLB invalidation, `syscall` and `iret`. Written by piece 8.
//!
//! Not built: IRET with RFLAGS.NT set outside long mode, which switches tasks and panics.

use emu_x86cpu::{Activity, CpuState, Exception, Segment, cr0, cr4, efer, rflags, seg, vector};
use emu_x86dec::{Insn, Op, Operand, Reg};
use emu_x86walk::{CR4_LA57, tlb};

use crate::access::{
    RAX, RCX, RDX, RSP, Stack, address, by, canonical, check_port, finish, first, get, linear, load, low, mask, next_rip, pair,
    read_linear, size_of, store,
};
use crate::deliver::{Entry, enter_handler};
use crate::msr::{kernel, model};
use crate::segment::{enter, go_back, outer_target, plain_code, return_code, return_stack, rpl, target, unprotected};
use crate::{Env, Ran, Step};

const GP: Exception = Exception::protection(0);

/// DR6's bits (SDM 20.2.3): a `mov` to a debug register while [`DR7_GD`] is set, and a single step.
pub(crate) const DR6_BD: u64 = 1 << 13;
pub(crate) const DR6_BS: u64 = 1 << 14;
/// DR6 as a write leaves it: B0 to B3, BD, BS and BT are the guest's, bit 12 is 0 and the rest 1, which
/// says "no" for the features whose bits those are.
const DR6_WRITABLE: u64 = 0xe00f;
const DR6_ONES: u64 = 0xffff_0ff0;
/// DR7's general detect enable, and its bits as a write leaves them (SDM 20.2.4).
pub(crate) const DR7_GD: u64 = 1 << 13;
const DR7_WRITABLE: u64 = 0xffff_23ff;
const DR7_ONES: u64 = 0x400;

/// Type, S, DPL and P of code and data at CPL 0, with the L or D bit and G (SDM 3.4.5).
const CODE64: u16 = 0xa09b;
const CODE32: u16 = 0xc09b;
const DATA: u16 = 0xc093;

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    use Op::*;
    let ran = match insn.op() {
        Mov => return mov(s, env, insn),
        Smsw => smsw(s, env, insn),
        Lmsw => lmsw(s, env, insn),
        Clts => kernel(s).map(|()| s.cr0 &= !cr0::TS),
        Hlt => {
            if let Err(e) = kernel(s) {
                return Some(Err(e));
            }
            s.activity = Activity::Halted;
            s.rip = next_rip(s, insn);
            return Some(Ok(Step::Halt));
        }
        Cli => may_mask(s).map(|()| s.rflags &= !rflags::IF),
        Sti => may_mask(s).map(|()| {
            // Interrupts wait for one more instruction, if they were off (SDM 2B, STI).
            s.blocked.after_sti |= s.rflags & rflags::IF == 0;
            s.rflags |= rflags::IF;
        }),
        In => input(s, env, insn),
        Out => output(s, env, insn),
        // Caches are the host's.
        Invd | Wbinvd => kernel(s),
        Invlpg => invlpg(s, env, insn),
        Invpcid => invpcid(s, env, insn),
        // #UD, not #GP, outside CPL 0 (SDM 2, each). The decoder has the CPUID bit.
        Stac | Clac if s.cpl() != 0 => Err(Exception::undefined()),
        Stac => {
            s.rflags |= rflags::AC;
            Ok(())
        }
        Clac => {
            s.rflags &= !rflags::AC;
            Ok(())
        }
        // Outside system management mode, which this CPU never enters.
        Rsm => Err(Exception::undefined()),
        // From here on RIP goes elsewhere.
        Syscall => return next(syscall(s, insn)),
        Sysret => return next(sysret(s, false)),
        Sysretq => return next(sysret(s, true)),
        Sysenter => return next(sysenter(s)),
        Sysexit => return next(sysexit(s, false)),
        Sysexitq => return next(sysexit(s, true)),
        Iret => return next(iret(s, env, 2)),
        Iretd => return next(iret(s, env, 4)),
        Iretq => return next(iret(s, env, 8)),
        Int => {
            let Operand::Imm(n) = first(insn) else { unreachable!("INT takes an immediate") };
            // Virtual-8086 mode's INT n asks for IOPL 3 (SDM 22.2.7); INT3 and INTO don't.
            if s.is_virtual_8086() && s.rflags & rflags::IOPL != rflags::IOPL {
                return Some(Err(GP));
            }
            return next(software(s, env, insn, n as u8));
        }
        Int3 => return next(software(s, env, insn, vector::BP)),
        Into if s.rflags & rflags::OF != 0 => return next(software(s, env, insn, vector::OF)),
        Into => Ok(()),
        // #DB without DR6 or a check of the gate's DPL (SDM 2A, INT1).
        Int1 => {
            let entry = Entry { ext: 1, software: false, ..Entry::software(s, vector::DB, insn.len() as u8) };
            return next(enter_handler(s, env, &entry));
        }
        _ => return None,
    };
    finish(s, insn, ran)
}

/// Ends an instruction that set RIP itself.
fn next(ran: Result<(), Exception>) -> Ran {
    Some(ran.map(|()| Step::Next))
}

fn software<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn, vector: u8) -> Result<(), Exception> {
    let entry = Entry::software(s, vector, insn.len() as u8);
    enter_handler(s, env, &entry)
}

/// The control or debug register's number in `mov`.
fn numbered(operand: &Operand) -> Option<(Reg, u64)> {
    match operand {
        Operand::Reg(r) if r.is_cr() || r.is_dr() => Some((*r, r.number() as u64)),
        _ => None,
    }
}

/// MOV to and from control and debug registers. Their flags are undefined, and stay.
fn mov<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let (to, from) = pair(insn);
    let ran = if let Some((r, n)) = numbered(&to) {
        load(s, env, &from).and_then(|value| if r.is_cr() { write_control(s, env, n, value) } else { write_debug(s, n, value) })
    } else {
        let (r, n) = numbered(&from)?;
        let value = if r.is_cr() { read_control(s, env, n) } else { debug_register(s, n).map(|n| s.dr[n]) };
        value.and_then(|value| store(s, env, &to, value))
    };
    finish(s, insn, ran)
}

fn read_control<E: Env>(s: &CpuState, env: &mut E, n: u64) -> Result<u64, Exception> {
    if !matches!(n, 0 | 2 | 3 | 4 | 8) {
        return Err(Exception::undefined());
    }
    kernel(s)?;
    Ok(match n {
        0 => s.cr0,
        2 => s.cr2,
        3 => s.cr3,
        4 => s.cr4,
        _ => env.cr8().into(),
    })
}

fn write_control<E: Env>(s: &mut CpuState, env: &mut E, n: u64, value: u64) -> Result<(), Exception> {
    if !matches!(n, 0 | 2 | 3 | 4 | 8) {
        return Err(Exception::undefined());
    }
    kernel(s)?;
    match n {
        0 => set_cr0(s, env, value)?,
        2 => s.cr2 = value,
        3 => {
            let model = model(env);
            s.set_cr3(&model, value)?;
            env.flush(s, tlb::mov_cr3(value, s.cr4));
        }
        4 => {
            let (old, model) = (s.cr4, model(env));
            s.set_cr4(&model, value)?;
            env.flush(s, tlb::mov_cr4(old, value));
        }
        _ if value > 15 => return Err(GP),
        _ => env.set_cr8(value as u8),
    }
    Ok(())
}

fn set_cr0<E: Env>(s: &mut CpuState, env: &mut E, value: u64) -> Result<(), Exception> {
    let old = s.cr0;
    s.set_cr0(value)?;
    env.flush(s, tlb::mov_cr0(old, s.cr0));
    Ok(())
}

/// Which of [`CpuState::dr`] debug register `n` is, or what keeps the code from it: 4 and 5 are other
/// names of 6 and 7 until CR4.DE (SDM 20.2.2), and DR7.GD guards them all.
///
/// The one fault that isn't free of effects: DR6.BD says why there was a #DB.
fn debug_register(s: &mut CpuState, n: u64) -> Result<usize, Exception> {
    let n = match n {
        4 | 5 if s.cr4 & cr4::DE != 0 => return Err(Exception::undefined()),
        4 | 5 => n + 2,
        0..=7 => n,
        _ => return Err(Exception::undefined()),
    };
    kernel(s)?;
    if s.dr[7] & DR7_GD != 0 {
        s.dr[6] |= DR6_BD;
        return Err(Exception::debug());
    }
    Ok(n as usize)
}

fn write_debug(s: &mut CpuState, n: u64, value: u64) -> Result<(), Exception> {
    let n = debug_register(s, n)?;
    s.dr[n] = match n {
        6 | 7 if value >> 32 != 0 => return Err(GP),
        6 => value & DR6_WRITABLE | DR6_ONES,
        7 => value & DR7_WRITABLE | DR7_ONES,
        _ => value,
    };
    Ok(())
}

/// SMSW: no privilege needed, and all of CR0 that fits the register.
fn smsw<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    store(s, env, &first(insn), s.cr0)
}

/// LMSW: PE, MP, EM and TS, of which PE can only be set.
fn lmsw<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    const BITS: u64 = cr0::PE | cr0::MP | cr0::EM | cr0::TS;
    kernel(s)?;
    let value = load(s, env, &first(insn))? & BITS;
    set_cr0(s, env, s.cr0 & !BITS | value | s.cr0 & cr0::PE)
}

/// Whether the code may change IF: CPL up to IOPL, which in virtual-8086 mode has to be 3.
fn may_mask(s: &CpuState) -> Result<(), Exception> {
    let iopl = (s.rflags & rflags::IOPL) >> 12;
    if u64::from(s.cpl()) <= iopl { Ok(()) } else { Err(GP) }
}

/// A port operand: an immediate, or DX.
fn port(s: &CpuState, operand: &Operand) -> u16 {
    match operand {
        Operand::Imm(n) => *n as u16,
        _ => low(s, RDX, 2) as u16,
    }
}

fn input<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = pair(insn);
    let (size, port) = (size_of(&to), port(s, &from));
    check_port(s, env, port, size)?;
    let mut bytes = [0; 8];
    env.port_read(port, &mut bytes[..size]);
    store(s, env, &to, u64::from_le_bytes(bytes))
}

fn output<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = pair(insn);
    let (size, port) = (size_of(&from), port(s, &to));
    check_port(s, env, port, size)?;
    env.port_write(port, &s.gpr[RAX].to_le_bytes()[..size]);
    Ok(())
}

/// No fault for the address, whatever it is: it is only named.
fn invlpg<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    kernel(s)?;
    if let Operand::Mem(mem) = first(insn) {
        let (n, offset) = address(s, &mem);
        let based = !s.is_64bit() || n >= seg::FS;
        let at = if based { s.seg[n].base } else { 0 }.wrapping_add(offset);
        let at = if s.is_64bit() { at } else { at & 0xffff_ffff };
        env.flush(s, tlb::invlpg(at, tlb::current_pcid(s.cr3, s.cr4)));
    }
    Ok(())
}

fn invpcid<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    kernel(s)?;
    let (Operand::Reg(kind), Operand::Mem(mem)) = pair(insn) else { unreachable!("INVPCID takes a register and memory") };
    let (n, offset) = address(s, &mem);
    let kind = get(s, kind);
    if kind > 3 {
        return Err(GP);
    }
    let at = linear(s, n, offset, 16, false)?;
    let mut descriptor = [0; 16];
    read_linear(s, env, at, by(s), &mut descriptor)?;
    let descriptor = u128::from_le_bytes(descriptor);
    let (low, va) = (descriptor as u64, (descriptor >> 64) as u64);
    let what = tlb::invpcid(kind, low, va, s.cr4, s.cr4 & CR4_LA57 != 0).ok_or(GP)?;
    env.flush(s, what);
    Ok(())
}

/// What SYSCALL and its kin load without reading a descriptor: from 0 to 4 GiB, with `selector`'s RPL as
/// the CPL.
fn flat(selector: u16, attrs: u16) -> Segment {
    Segment { selector, attrs: attrs | (selector & 3) << 5, limit: u32::MAX, base: 0 }
}

/// CS from the selector `code` with these attributes, and SS from `stack`.
fn set_flat(s: &mut CpuState, code: u16, attrs: u16, stack: u16) {
    s.seg[seg::CS] = flat(code, attrs);
    s.seg[seg::SS] = flat(stack, DATA);
}

/// Whether SYSCALL and SYSRET exist here: on Intel's CPUs only in 64-bit mode (SDM 2B, SYSCALL).
fn fast_calls(s: &CpuState) -> Result<(), Exception> {
    if s.is_64bit() && s.msr.efer & efer::SCE != 0 { Ok(()) } else { Err(Exception::undefined()) }
}

fn syscall(s: &mut CpuState, insn: &Insn) -> Result<(), Exception> {
    fast_calls(s)?;
    s.gpr[RCX] = next_rip(s, insn);
    s.gpr[11] = s.rflags & !rflags::RF;
    s.rflags = rflags::fixed(s.rflags & !s.msr.sfmask);
    s.rip = s.msr.lstar;
    let code = (s.msr.star >> 32) as u16 & !3;
    set_flat(s, code, CODE64, code.wrapping_add(8));
    Ok(())
}

fn sysret(s: &mut CpuState, long: bool) -> Result<(), Exception> {
    fast_calls(s)?;
    kernel(s)?;
    // Still at CPL 0, on the user's stack: what a kernel has to look out for (SDM 2B, SYSRET).
    if long && !canonical(s, s.gpr[RCX]) {
        return Err(GP);
    }
    let user = (s.msr.star >> 48) as u16 | 3;
    s.rip = s.gpr[RCX] & if long { u64::MAX } else { mask(4) };
    s.rflags = rflags::fixed(s.gpr[11] & !(rflags::RF | rflags::VM));
    let (code, attrs) = if long { (user.wrapping_add(16), CODE64) } else { (user, CODE32) };
    set_flat(s, code, attrs, user.wrapping_add(8));
    Ok(())
}

/// The selector in `IA32_SYSENTER_CS`, or #GP(0) when there is none, or in real mode.
fn sysenter_selector(s: &CpuState) -> Result<u16, Exception> {
    let selector = s.msr.sysenter_cs as u16 & !3;
    if s.cr0 & cr0::PE == 0 || selector == 0 { Err(GP) } else { Ok(selector) }
}

fn sysenter(s: &mut CpuState) -> Result<(), Exception> {
    let code = sysenter_selector(s)?;
    let (attrs, width) = if s.in_long_mode() { (CODE64, u64::MAX) } else { (CODE32, mask(4)) };
    s.rflags &= !(rflags::VM | rflags::IF);
    s.gpr[RSP] = s.msr.sysenter_esp & width;
    s.rip = s.msr.sysenter_eip & width;
    set_flat(s, code, attrs, code.wrapping_add(8));
    Ok(())
}

fn sysexit(s: &mut CpuState, long: bool) -> Result<(), Exception> {
    let code = sysenter_selector(s)?;
    kernel(s)?;
    let (sp, rip) = (s.gpr[RCX], s.gpr[RDX]);
    if long && !(canonical(s, sp) && canonical(s, rip)) {
        return Err(GP);
    }
    let (apart, attrs, width) = if long { (32, CODE64, u64::MAX) } else { (16, CODE32, mask(4)) };
    (s.gpr[RSP], s.rip) = (sp & width, rip & width);
    let code = code.wrapping_add(apart) | 3;
    set_flat(s, code, attrs, code.wrapping_add(8));
    Ok(())
}

/// What an IRET with operands of `size` bytes loads of RFLAGS (SDM 2A, IRET). RF only comes with 4 and 8.
fn iret_flags(s: &CpuState, size: usize, image: u64) -> u64 {
    use rflags::{AC, ARITHMETIC, DF, ID, IF, IOPL, NT, RF, TF, VIF, VIP, VM};
    let (cpl, iopl) = (u64::from(s.cpl()), (s.rflags & IOPL) >> 12);
    let mut loaded = ARITHMETIC | TF | DF | NT;
    if size > 2 {
        loaded |= RF | AC | ID;
    }
    if cpl <= iopl {
        loaded |= IF;
    }
    if cpl == 0 {
        loaded |= IOPL;
    }
    // Real mode's 32-bit form leaves them alone.
    if cpl == 0 && size > 2 && !unprotected(s) {
        loaded |= VIF | VIP;
    }
    rflags::fixed(s.rflags & !(loaded | RF) | image & loaded & !VM)
}

/// IRET, in every mode and to every privilege.
///
/// It lets NMIs in again even when it faults (SDM 7.7.2).
fn iret<E: Env>(s: &mut CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
    s.blocked.nmi = false;
    if s.is_virtual_8086() && s.rflags & rflags::IOPL != rflags::IOPL {
        return Err(GP);
    }
    if !unprotected(s) && s.rflags & rflags::NT != 0 {
        if s.in_long_mode() {
            return Err(GP);
        }
        unimplemented!("a return to the task that called this one: simee's x86 CPU has no task switches");
    }
    let mut stack = Stack::of(s);
    // The flags are read first, by which page a fault names on Intel's CPUs, and only two bytes of a selector.
    let image = stack.peek(s, env, 2 * size, size)?;
    let selector = stack.peek(s, env, size, 2)? as u16;
    let rip = stack.pop(s, env, size)?;
    stack.skip(2 * size as u64);
    let flags = iret_flags(s, size, image);
    if unprotected(s) {
        let cs = plain_code(s, selector);
        let rip = target(s, &cs, rip, 0)?;
        stack.commit(s);
        enter(s, cs, rip);
        s.rflags = flags;
        return Ok(());
    }
    if image & rflags::VM != 0 && size == 4 && s.cpl() == 0 && !s.in_long_mode() {
        return to_virtual_8086(s, env, stack, (selector, rip, image));
    }
    let cs = return_code(s, env, selector)?;
    // 64-bit mode always has the stack in the frame (SDM 7.14.3).
    if s.is_64bit() || rpl(selector) > s.cpl() {
        let ss = stack.peek(s, env, size, 2)? as u16;
        let sp = stack.pop(s, env, size)?;
        let ss = return_stack(s, env, ss, &cs)?;
        let outer = rpl(selector) > s.cpl();
        let rip = if outer { outer_target(s, &cs, rip)? } else { target(s, &cs, rip, 0)? };
        go_back(s, cs, rip, ss, sp, 0);
    } else {
        let rip = target(s, &cs, rip, 0)?;
        stack.commit(s);
        enter(s, cs, rip);
    }
    s.rflags = flags;
    Ok(())
}

/// The frame of a virtual-8086 task goes on with ESP, SS, ES, DS, FS and GS (SDM 22.2.5, figure 22-3).
fn to_virtual_8086<E: Env>(
    s: &mut CpuState,
    env: &mut E,
    mut stack: Stack,
    (selector, rip, image): (u16, u64, u64),
) -> Result<(), Exception> {
    let mut frame = [0; 6];
    for value in &mut frame {
        *value = stack.pop(s, env, 4)?;
    }
    let segment = |selector: u16| Segment { selector, attrs: 0xf3, limit: 0xffff, base: u64::from(selector) << 4 };
    let cs = segment(selector);
    let rip = target(s, &cs, rip, 0)?;
    s.gpr[RSP] = frame[0];
    for (n, value) in [seg::SS, seg::ES, seg::DS, seg::FS, seg::GS].into_iter().zip(&frame[1..]) {
        s.seg[n] = segment(*value as u16);
    }
    enter(s, cs, rip);
    s.rflags = rflags::fixed(image);
    Ok(())
}
