//! Segment loads, far transfers, descriptor tables, `swapgs` and the FS and GS bases. Written by piece 8.
//!
//! The CPU itself reads descriptors, whatever the CPL. One that passes its checks gets its accessed bit
//! at once, so an instruction that fails later may leave the bit set in memory, and nothing else.
//!
//! Not built: task switches, which long mode doesn't have. [`switch_task`] makes the checks before one.

use emu_x86cpu::{CpuState, Exception, Segment, Table, cr0, cr4, rflags, seg};
use emu_x86dec::{Form, Insn, Op, Operand};

use crate::access::{
    RSP, Stack, address, canonical, finish, first, get, load, mask, next_rip, pair, read, read_system, segment, set, store, update_system,
    write,
};
use crate::msr::kernel;
use crate::{Env, Ran, Refusal, moved};

/// Bits of a descriptor: a segment's accessed bit, and a TSS's busy one (SDM 3.4.5.1, 9.2.2).
const ACCESSED: u64 = 1 << 40;
const BUSY: u64 = 1 << 41;

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    use Op::*;
    let ran = match insn.op() {
        Mov => {
            let Operand::Reg(to) = first(insn) else { return None };
            move_to(s, env, segment(to)?, insn)
        }
        Pop => {
            let Operand::Reg(to) = first(insn) else { return None };
            pop_to(s, env, segment(to)?, insn)
        }
        Lds => far_load(s, env, seg::DS, insn),
        Les => far_load(s, env, seg::ES, insn),
        Lfs => far_load(s, env, seg::FS, insn),
        Lgs => far_load(s, env, seg::GS, insn),
        Lss => far_load(s, env, seg::SS, insn),
        // `flow` has taken the near ones. These move RIP themselves.
        Jmp | Call => return moved(transfer(s, env, insn)),
        Retf => return moved(return_far(s, env, insn)),
        Lgdt | Lidt => load_table(s, env, insn),
        Sgdt => store_table(s, env, insn, s.gdt),
        Sidt => store_table(s, env, insn, s.idt),
        Lldt => load_ldt(s, env, insn),
        Ltr => load_task(s, env, insn),
        Sldt => protected(s).and_then(|()| store(s, env, &first(insn), s.ldt.selector.into())),
        Str => protected(s).and_then(|()| store(s, env, &first(insn), s.tr.selector.into())),
        Lar | Lsl => describe(s, env, insn),
        Verr | Verw => verify(s, env, insn),
        Arpl => adjust(s, env, insn),
        Swapgs => swap_gs(s),
        Rdfsbase | Rdgsbase | Wrfsbase | Wrgsbase => base(s, insn),
        _ => return None,
    };
    finish(s, insn, ran)
}

/// Whether a selector is only a base: real and virtual-8086 mode have no descriptors.
pub(crate) fn unprotected(s: &CpuState) -> bool {
    s.cr0 & cr0::PE == 0 || s.is_virtual_8086()
}

/// #UD where there are no descriptors.
fn protected(s: &CpuState) -> Result<(), Exception> {
    if unprotected(s) { Err(Exception::undefined()) } else { Ok(()) }
}

/// What an error code says of a selector: its index and its table (SDM figure 7-7).
const fn code(selector: u16) -> u32 {
    (selector & !3) as u32
}

pub(crate) const fn rpl(selector: u16) -> u8 {
    (selector & 3) as u8
}

const fn null(selector: u16) -> bool {
    selector & !3 == 0
}

/// Type bits 3 and 2: a code segment that runs at its caller's CPL.
fn conforming(segment: &Segment) -> bool {
    segment.kind() & 0b1100 == 0b1100
}

fn is_code(segment: &Segment) -> bool {
    segment.code_or_data() && segment.kind() & 0b1000 != 0
}

/// Eight bytes of a descriptor table. A gate's DPL, type and P are where a segment's are.
#[derive(Clone, Copy, Debug)]
struct Descriptor {
    at: u64,
    raw: u64,
}

impl Descriptor {
    /// What the hidden part of a segment register takes from it (SDM figure 3-8).
    const fn segment(&self, selector: u16) -> Segment {
        let raw = self.raw;
        let limit = (raw & 0xffff | raw >> 32 & 0xf_0000) as u32;
        // G: the limit counts 4 KiB.
        let limit = if raw & 1 << 55 != 0 { limit << 12 | 0xfff } else { limit };
        Segment { selector, attrs: (raw >> 40) as u16 & 0xf0ff, limit, base: raw >> 16 & 0xff_ffff | raw >> 32 & 0xff00_0000 }
    }
}

/// The descriptor of `size` bytes that `selector` names, of which this has the first eight. `None` when its
/// table ends before it, or there is no LDT.
fn find<E: Env>(s: &CpuState, env: &mut E, selector: u16, size: u32) -> Result<Option<Descriptor>, Exception> {
    let (base, limit) = if selector & 4 == 0 {
        (s.gdt.base, u32::from(s.gdt.limit))
    } else if s.ldt.present() {
        (s.ldt.base, s.ldt.limit)
    } else {
        return Ok(None);
    };
    let offset = u32::from(selector & !7);
    if offset + size - 1 > limit {
        return Ok(None);
    }
    let at = base.wrapping_add(offset.into()) & if s.in_long_mode() { u64::MAX } else { mask(4) };
    Ok(Some(Descriptor { at, raw: u64::from_le_bytes(read_system(s, env, at)?) }))
}

/// The second half of a 16-byte descriptor of long mode: the base's or offset's upper 32 bits. `None` when
/// there is something where the next descriptor's type would be (SDM 6.8.3.1 and 9.2.3).
fn upper<E: Env>(s: &CpuState, env: &mut E, d: Descriptor) -> Result<Option<u64>, Exception> {
    let high = u64::from_le_bytes(read_system(s, env, d.at.wrapping_add(8))?);
    Ok((high >> 40 & 0x1f == 0).then_some(high << 32))
}

/// Sets `bit` in the descriptor in memory, in one atomic step. `false`: it isn't what was read any more.
fn mark<E: Env>(s: &CpuState, env: &mut E, d: Descriptor, bit: u64) -> Result<bool, Exception> {
    if d.raw & bit != 0 {
        return Ok(true);
    }
    let mut same = false;
    update_system(s, env, d.at, &mut |now| {
        same = now == u128::from(d.raw);
        same.then_some(now | u128::from(bit))
    })?;
    Ok(same)
}

/// Reads a code or data segment that `check` has nothing against and marks it accessed. `missing` is for a
/// selector past the table's end.
fn fetch<E: Env>(
    s: &CpuState,
    env: &mut E,
    selector: u16,
    missing: Exception,
    check: impl Fn(&Segment) -> Result<(), Exception>,
) -> Result<Segment, Exception> {
    loop {
        let d = find(s, env, selector, 8)?.ok_or(missing)?;
        let segment = d.segment(selector);
        check(&segment)?;
        if mark(s, env, d, ACCESSED)? {
            return Ok(Segment { attrs: segment.attrs | 1, ..segment });
        }
    }
}

/// The null SS that 64-bit code may have below CPL 3. The CPL stays in its DPL.
pub(crate) fn null_stack(selector: u16) -> Segment {
    Segment { selector, attrs: (selector & 3) << 5, limit: 0, base: 0 }
}

/// A stack segment for privilege `level`: `wrong`, but for one that isn't present, which is #SS.
/// `ext` is the error code's bit 0.
fn stack<E: Env>(s: &CpuState, env: &mut E, selector: u16, level: u8, wrong: Exception, ext: u32) -> Result<Segment, Exception> {
    fetch(s, env, selector, wrong, |d| {
        // Data, and writable.
        if rpl(selector) != level || !d.code_or_data() || d.kind() & 0b1010 != 0b0010 || d.dpl() != level {
            return Err(wrong);
        }
        if d.present() { Ok(()) } else { Err(Exception::stack(code(selector) | ext)) }
    })
}

/// What segment register `n`, not CS, holds after a load of `selector` (SDM 2B, MOV, "Loading a segment
/// register").
fn loaded<E: Env>(s: &CpuState, env: &mut E, n: usize, selector: u16) -> Result<Segment, Exception> {
    if unprotected(s) {
        // The limit and the attributes stay, whatever protected mode left there (SDM 11.9.2).
        return Ok(Segment { selector, base: u64::from(selector) << 4, ..s.seg[n] });
    }
    let (cpl, rpl) = (s.cpl(), rpl(selector));
    let bad = Exception::protection(code(selector));
    if n == seg::SS {
        if !null(selector) {
            return stack(s, env, selector, cpl, bad, 0);
        }
        return if s.is_64bit() && cpl < 3 && rpl == cpl { Ok(null_stack(selector)) } else { Err(bad) };
    }
    if null(selector) {
        // Intel's CPUs clear the base too.
        return Ok(Segment { selector, ..Segment::default() });
    }
    fetch(s, env, selector, bad, |d| {
        let readable = d.kind() & 0b1010 != 0b1000;
        if !d.code_or_data() || !readable || !conforming(d) && (rpl > d.dpl() || cpl > d.dpl()) {
            return Err(bad);
        }
        if d.present() { Ok(()) } else { Err(Exception::not_present(code(selector))) }
    })
}

fn move_to<E: Env>(s: &mut CpuState, env: &mut E, n: usize, insn: &Insn) -> Result<(), Exception> {
    if n == seg::CS {
        return Err(Exception::undefined());
    }
    let selector = load(s, env, &pair(insn).1)? as u16;
    s.seg[n] = loaded(s, env, n, selector)?;
    // Holds what comes between instructions until RSP is loaded too (SDM 7.8.3). LSS needs no such help.
    s.blocked.after_mov_ss |= n == seg::SS;
    Ok(())
}

fn pop_to<E: Env>(s: &mut CpuState, env: &mut E, n: usize, insn: &Insn) -> Result<(), Exception> {
    let size = match insn.form() {
        Form::Popw_ES | Form::Popw_SS | Form::Popw_DS | Form::Popw_FS | Form::Popw_GS => 2,
        Form::Popq_FS | Form::Popq_GS => 8,
        _ => 4,
    };
    let mut stack = Stack::of(s);
    // Two bytes are read, however far the pointer moves.
    let selector = read(s, env, seg::SS, stack.sp, 2)? as u16;
    stack.skip(size);
    let segment = loaded(s, env, n, selector)?;
    // By the old SS's size.
    stack.commit(s);
    s.seg[n] = segment;
    s.blocked.after_mov_ss |= n == seg::SS;
    Ok(())
}

/// The selector and offset of a far pointer, and the offset's size.
fn pointer<E: Env>(s: &CpuState, env: &mut E, operand: &Operand, form: Form) -> Result<(u16, u64, usize), Exception> {
    match operand {
        Operand::Far { selector, offset } => {
            let size = if matches!(form, Form::Jmp_ptr1616 | Form::Call_ptr1616) { 2 } else { 4 };
            Ok((*selector, u64::from(*offset) & mask(size), size))
        }
        Operand::Mem(m) => {
            let size = usize::from(m.size) - 2;
            let (n, at) = address(s, m);
            let offset = read(s, env, n, at, size)?;
            let selector = read(s, env, n, at.wrapping_add(size as u64) & mask(m.addr_size.into()), 2)?;
            Ok((selector as u16, offset, size))
        }
        other => unreachable!("{other:?} is no far pointer"),
    }
}

fn far_load<E: Env>(s: &mut CpuState, env: &mut E, n: usize, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = pair(insn);
    let (selector, offset, _) = pointer(s, env, &from, insn.form())?;
    s.seg[n] = loaded(s, env, n, selector)?;
    store(s, env, &to, offset)
}

/// Where code is that begins at `offset` in `cs`, or #GP(`ext`) if none can. Of an offset into 32-bit code only
/// the low half counts.
pub(crate) fn target(s: &CpuState, cs: &Segment, offset: u64, ext: u32) -> Result<u64, Exception> {
    let long = s.in_long_mode() && cs.long();
    let offset = if long { offset } else { offset & 0xffff_ffff };
    let good = if long { canonical(s, offset) } else { offset <= cs.limit.into() };
    if good { Ok(offset) } else { Err(Exception::protection(ext)) }
}

/// The same for a return to an outer level, which on Intel's CPUs refuses an offset that isn't canonical even
/// where the code is 32-bit.
pub(crate) fn outer_target(s: &CpuState, cs: &Segment, offset: u64) -> Result<u64, Exception> {
    if canonical(s, offset) { target(s, cs, offset, 0) } else { Err(Exception::protection(0)) }
}

/// What every load of CS asks besides privilege: `bad` for a segment that isn't code, or in long mode one
/// with both L and D.
fn check_code(s: &CpuState, d: &Segment, privileged: bool, bad: Exception, ext: u32) -> Result<(), Exception> {
    if !is_code(d) || !privileged || s.in_long_mode() && d.long() && d.big() {
        return Err(bad);
    }
    if d.present() { Ok(()) } else { Err(Exception::not_present(code(d.selector) | ext)) }
}

/// CS through a call, interrupt or trap gate, with the new CPL as its RPL. A `jump` can't change the CPL.
/// A gate of long mode only leads to 64-bit code (SDM 6.8.3.1, 7.14.1).
pub(crate) fn gate_code<E: Env>(s: &CpuState, env: &mut E, selector: u16, jump: bool, ext: u32) -> Result<Segment, Exception> {
    if null(selector) {
        return Err(Exception::protection(ext));
    }
    let bad = Exception::protection(code(selector) | ext);
    let cpl = s.cpl();
    let cs = fetch(s, env, selector, bad, |d| {
        let mut privileged = if jump && !conforming(d) { d.dpl() == cpl } else { d.dpl() <= cpl };
        // Virtual-8086 mode is only left for CPL 0 (SDM 22.3.1).
        privileged &= !s.is_virtual_8086() || d.dpl() == 0 && !conforming(d);
        privileged &= !s.in_long_mode() || d.long();
        check_code(s, d, privileged, bad, ext)
    })?;
    let level = if conforming(&cs) { cpl } else { cs.dpl() };
    Ok(Segment { selector: selector & !3 | u16::from(level), ..cs })
}

/// CS for a RETF or IRET to `selector`, whose RPL is the CPL to return to.
pub(crate) fn return_code<E: Env>(s: &CpuState, env: &mut E, selector: u16) -> Result<Segment, Exception> {
    let bad = Exception::protection(code(selector));
    let level = rpl(selector);
    if null(selector) {
        return Err(bad);
    }
    fetch(s, env, selector, bad, |d| {
        let privileged = if conforming(d) { d.dpl() <= level } else { d.dpl() == level };
        check_code(s, d, privileged && level >= s.cpl(), bad, 0)
    })
}

/// SS for a return to `cs`. It may be null for 64-bit code below CPL 3 (SDM 7.14.4).
pub(crate) fn return_stack<E: Env>(s: &CpuState, env: &mut E, selector: u16, cs: &Segment) -> Result<Segment, Exception> {
    let level = rpl(cs.selector);
    let bad = Exception::protection(code(selector));
    if !null(selector) {
        return stack(s, env, selector, level, bad, 0);
    }
    let allowed = s.in_long_mode() && cs.long() && level < 3 && rpl(selector) == level;
    if allowed { Ok(null_stack(selector)) } else { Err(bad) }
}

/// Goes to `rip` in `cs` with the stack a return found, which may be an outer level's: segments that level
/// may not use go (SDM 6.8.6). `room` is what a RETF frees on that stack.
pub(crate) fn go_back(s: &mut CpuState, cs: Segment, rip: u64, ss: Segment, sp: u64, room: u64) {
    let outer = rpl(cs.selector) > s.cpl();
    enter(s, cs, rip);
    s.seg[seg::SS] = ss;
    // A 16-bit stack keeps the upper bits of the pointer the inner level had.
    let mut stack = Stack::of(s);
    stack.sp = sp & mask(stack.width);
    stack.skip(room);
    stack.commit(s);
    if !outer {
        return;
    }
    for n in [seg::ES, seg::DS, seg::FS, seg::GS] {
        let segment = &mut s.seg[n];
        // A null one stays as it is, and so does the base an FS or GS has without a selector.
        if segment.present() && !(is_code(segment) && conforming(segment)) && segment.dpl() < rpl(cs.selector) {
            *segment = Segment { base: segment.base, ..Segment::default() };
        }
    }
}

pub(crate) fn enter(s: &mut CpuState, cs: Segment, rip: u64) {
    s.seg[seg::CS] = cs;
    s.rip = rip;
}

/// CS where a selector is only a base.
pub(crate) fn plain_code(s: &CpuState, selector: u16) -> Segment {
    Segment { selector, base: u64::from(selector) << 4, ..s.seg[seg::CS] }
}

/// A field of the TSS, or #TS if it ends before.
fn task<const N: usize, E: Env>(s: &CpuState, env: &mut E, at: u32, ext: u32) -> Result<[u8; N], Exception> {
    if at + N as u32 - 1 > s.tr.limit {
        return Err(Exception::invalid_tss(code(s.tr.selector) | ext));
    }
    read_system(s, env, s.tr.base.wrapping_add(at.into()))
}

/// One of a 64-bit TSS's stack pointers (SDM figure 9-11): RSP0 to RSP2 as 0 to 2, IST1 to IST7 as 4 to 10.
pub(crate) fn task_stack<E: Env>(s: &CpuState, env: &mut E, n: u32, ext: u32) -> Result<u64, Exception> {
    task(s, env, 4 + 8 * n, ext).map(u64::from_le_bytes)
}

/// Gives `s` the stack its TSS has for privilege `level` (SDM 6.8.5, 9.2.1).
pub(crate) fn switch_stack<E: Env>(s: &mut CpuState, env: &mut E, level: u8, ext: u32) -> Result<(), Exception> {
    let n = u32::from(level);
    if s.in_long_mode() {
        s.gpr[RSP] = task_stack(s, env, n, ext)?;
        s.seg[seg::SS] = null_stack(level.into());
        return Ok(());
    }
    let (sp, selector) = if matches!(s.tr.kind(), 1 | 3) {
        let [a, b, c, d] = task(s, env, 2 + 4 * n, ext)?;
        (u16::from_le_bytes([a, b]).into(), u16::from_le_bytes([c, d]))
    } else {
        let [a, b, c, d, e, f] = task(s, env, 4 + 8 * n, ext)?;
        (u32::from_le_bytes([a, b, c, d]), u16::from_le_bytes([e, f]))
    };
    let wrong = Exception::invalid_tss(code(selector) | ext);
    if null(selector) {
        return Err(wrong);
    }
    s.seg[seg::SS] = stack(s, env, selector, level, wrong, ext)?;
    s.gpr[RSP] = sp.into();
    Ok(())
}

/// A task switch to the TSS that `selector` names: what a CPU has against it before anything has changed (SDM table
/// 9-1), and if that is nothing, [`Refusal::Unsupported`]. `back` is for IRET, whose task is one that waits.
pub(crate) fn switch_task<E: Env>(s: &CpuState, env: &mut E, selector: u16, back: bool, ext: u32) -> Refusal {
    let check = |env: &mut E| {
        let named = code(selector) | ext;
        let (bad, busy) = if back { (Exception::invalid_tss(named), 2) } else { (Exception::protection(named), 0) };
        // Only the GDT has them.
        let found = if selector & 4 == 0 { find(s, env, selector, 8)? } else { None };
        let tss = found.ok_or(bad)?.segment(selector);
        // The least limits of a 16-bit TSS and a 32-bit one (SDM table 7-6).
        let least = match tss.kind() ^ busy {
            1 => 0x2c,
            9 => 0x67,
            _ => return Err(bad),
        };
        if tss.code_or_data() {
            Err(bad)
        } else if !tss.present() {
            Err(Exception::not_present(named))
        } else if tss.limit < least {
            Err(Exception::invalid_tss(named))
        } else {
            Ok(())
        }
    };
    check(env).map_or_else(Refusal::Fault, |()| Refusal::Unsupported)
}

/// IRET with NT set, outside long mode: a return to the task whose TSS the current one links to (SDM 9.4).
pub(crate) fn return_task<E: Env>(s: &CpuState, env: &mut E) -> Refusal {
    match task(s, env, 0, 0) {
        Ok(link) => switch_task(s, env, u16::from_le_bytes(link), true, 0),
        Err(e) => Refusal::Fault(e),
    }
}

/// Pushes on the stack `s` has. On a stack it was just switched to, #SS names the new selector.
pub(crate) fn push_frame<E: Env>(
    s: &mut CpuState,
    env: &mut E,
    size: usize,
    values: &[u64],
    switched: bool,
    ext: u32,
) -> Result<(), Exception> {
    let mut stack = Stack::of(s);
    stack.push_all(s, env, size, values).map_err(|e| {
        let named = if switched { code(s.seg[seg::SS].selector) } else { 0 };
        if e == Exception::stack(0) { Exception::stack(named | ext) } else { e }
    })?;
    stack.commit(s);
    Ok(())
}

/// Goes to `rip` in `cs` at the same CPL, with the way `back` on the stack for a call. The stack is the new
/// code's: a call from 64-bit code to 32-bit code pushes at ESP.
fn go<E: Env>(s: &mut CpuState, env: &mut E, cs: Segment, rip: u64, size: usize, back: Option<[u64; 2]>) -> Result<(), Exception> {
    let from = (s.seg[seg::CS], s.rip);
    enter(s, cs, rip);
    let Some(back) = back else { return Ok(()) };
    push_frame(s, env, size, &back, false, 0).inspect_err(|_| enter(s, from.0, from.1))
}

/// Far JMP and CALL (SDM 2A, each).
fn transfer<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Refusal> {
    let (selector, offset, size) = pointer(s, env, &first(insn), insn.form())?;
    let call = insn.op() == Op::Call;
    let back = [u64::from(s.seg[seg::CS].selector), next_rip(s, insn)];
    let bad = Exception::protection(code(selector));
    let cpl = s.cpl();
    let cs = if unprotected(s) {
        plain_code(s, selector)
    } else if null(selector) {
        return Err(bad.into());
    } else {
        let d = find(s, env, selector, 8)?.ok_or(bad)?;
        if !d.segment(selector).code_or_data() {
            return through(s, env, d, selector, call, back);
        }
        let cs = fetch(s, env, selector, bad, |d| {
            let privileged = if conforming(d) { d.dpl() <= cpl } else { rpl(selector) <= cpl && d.dpl() == cpl };
            check_code(s, d, privileged, bad, 0)
        })?;
        Segment { selector: selector & !3 | u16::from(cpl), ..cs }
    };
    let rip = target(s, &cs, offset, 0)?;
    Ok(go(s, env, cs, rip, size, call.then_some(back))?)
}

/// A far JMP or CALL to a system descriptor: a call gate (SDM 6.8.4), or a task switch.
#[inline(never)]
fn through<E: Env>(s: &mut CpuState, env: &mut E, d: Descriptor, selector: u16, call: bool, back: [u64; 2]) -> Result<(), Refusal> {
    let bad = Exception::protection(code(selector));
    let (gate, long, cpl) = (d.segment(selector), s.in_long_mode(), s.cpl());
    let size = match gate.kind() {
        0xc if long => 8,
        4 if !long => 2,
        0xc if !long => 4,
        // An available TSS and a task gate.
        1 | 5 | 9 if !long => 0,
        _ => return Err(bad.into()),
    };
    if gate.dpl() < cpl || gate.dpl() < rpl(selector) {
        return Err(bad.into());
    }
    if !gate.present() {
        return Err(Exception::not_present(code(selector)).into());
    }
    if size == 0 {
        let tss = if gate.kind() == 5 { (d.raw >> 16) as u16 } else { selector };
        return Err(switch_task(s, env, tss, false, 0));
    }
    let mut offset = d.raw & 0xffff | d.raw >> 32 & 0xffff_0000;
    if long {
        find(s, env, selector, 16)?.ok_or(bad)?;
        offset |= upper(s, env, d)?.ok_or(bad)?;
    }
    let cs = gate_code(s, env, (d.raw >> 16) as u16, !call, 0)?;
    let rip = target(s, &cs, offset & mask(size), 0)?;
    let level = rpl(cs.selector);
    if level == cpl {
        return Ok(go(s, env, cs, rip, size, call.then_some(back))?);
    }
    // The old stack's pointer, up to 31 parameters copied from it, and the way back.
    let mut old = Stack::of(s);
    let mut frame = [0; 35];
    (frame[0], frame[1]) = (s.seg[seg::SS].selector.into(), s.gpr[RSP]);
    let parameters = if long { 0 } else { (d.raw >> 32 & 0x1f) as usize };
    for value in frame[2..2 + parameters].iter_mut().rev() {
        *value = old.pop(s, env, size)?;
    }
    frame[2 + parameters..4 + parameters].copy_from_slice(&back);
    let mut inner = s.clone();
    switch_stack(&mut inner, env, level, 0)?;
    enter(&mut inner, cs, rip);
    push_frame(&mut inner, env, size, &frame[..4 + parameters], true, 0)?;
    *s = inner;
    Ok(())
}

/// RETF (SDM 2B, RET).
fn return_far<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let size = match insn.form() {
        Form::Retfw | Form::Retfw_imm16 => 2,
        Form::Retfd | Form::Retfd_imm16 => 4,
        _ => 8,
    };
    let room = if let Some(Operand::Imm(bytes)) = insn.operand(0) { bytes } else { 0 };
    let mut stack = Stack::of(s);
    // Intel's and AMD's CPUs read the selector first, and only its two bytes.
    let selector = stack.peek(s, env, size, 2)? as u16;
    let offset = stack.peek(s, env, 0, size)?;
    let cs = if unprotected(s) { plain_code(s, selector) } else { return_code(s, env, selector)? };
    if !unprotected(s) && rpl(selector) > s.cpl() {
        stack.skip(2 * size as u64 + room);
        let ss = stack.peek(s, env, size, 2)? as u16;
        let sp = stack.pop(s, env, size)?;
        let ss = return_stack(s, env, ss, &cs)?;
        let rip = outer_target(s, &cs, offset)?;
        go_back(s, cs, rip, ss, sp, room);
        return Ok(());
    }
    let rip = target(s, &cs, offset, 0)?;
    return_same(s, cs, rip, (2 * size as u64).wrapping_add(room));
    Ok(())
}

/// The end of a far return to the same level. What it frees wraps at the old stack's width, the pointer at the new
/// code's, which may be 64-bit code that a 16-bit stack returns to.
pub(crate) fn return_same(s: &mut CpuState, cs: Segment, rip: u64, freed: u64) {
    let freed = freed & mask(Stack::of(s).width);
    enter(s, cs, rip);
    let mut stack = Stack::of(s);
    stack.skip(freed);
    stack.commit(s);
}

/// Where a pseudo-descriptor's base is, and its size there: the limit's two bytes come first.
fn table(s: &CpuState, insn: &Insn) -> (usize, u64, u64, usize) {
    let Operand::Mem(mem) = first(insn) else { unreachable!("{:?} takes memory", insn.form()) };
    let (n, at) = address(s, &mem);
    let size = if matches!(insn.form(), Form::Lgdt_m1664 | Form::Lidt_m1664 | Form::Sgdt_m1664 | Form::Sidt_m1664) { 8 } else { 4 };
    (n, at, at.wrapping_add(2) & mask(mem.addr_size.into()), size)
}

fn load_table<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    kernel(s)?;
    let (n, at, after, size) = table(s, insn);
    let limit = read(s, env, n, at, 2)? as u16;
    let mut base = read(s, env, n, after, size)?;
    // 16-bit operands load the 24 bits the 286 had.
    if matches!(insn.form(), Form::Lgdt_m1632_16 | Form::Lidt_m1632_16) {
        base &= 0xff_ffff;
    }
    if size == 8 && !canonical(s, base) {
        return Err(Exception::protection(0));
    }
    let table = if insn.op() == Op::Lgdt { &mut s.gdt } else { &mut s.idt };
    *table = Table { base, limit };
    Ok(())
}

/// Every operand size but 64 bits stores 32 bits of the base, 16-bit ones too. When the base's place faults
/// the limit has been written, as on Intel's and AMD's CPUs.
fn store_table<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn, value: Table) -> Result<(), Exception> {
    let (n, at, after, size) = table(s, insn);
    write(s, env, n, at, 2, value.limit.into())?;
    write(s, env, n, after, size, value.base)
}

/// LLDT's and LTR's operand and descriptor, its base whole: a system segment of one of `kinds`. Only 64-bit
/// mode reads 16 bytes (SDM 2A, LLDT). Compatibility mode leaves the base's upper half 0.
fn system_segment<E: Env>(
    s: &CpuState,
    env: &mut E,
    selector: u16,
    kinds: impl Fn(u8) -> bool,
) -> Result<(Descriptor, Segment), Exception> {
    let bad = Exception::protection(code(selector));
    let long = s.is_64bit();
    // Both are only ever in the GDT.
    let found = if selector & 4 == 0 { find(s, env, selector, if long { 16 } else { 8 })? } else { None };
    let d = found.ok_or(bad)?;
    let mut segment = d.segment(selector);
    if segment.code_or_data() || !kinds(segment.kind()) {
        return Err(bad);
    }
    if !segment.present() {
        return Err(Exception::not_present(code(selector)));
    }
    if long {
        segment.base |= upper(s, env, d)?.ok_or(bad)?;
        if !canonical(s, segment.base) {
            return Err(bad);
        }
    }
    Ok((d, segment))
}

fn load_ldt<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    protected(s)?;
    kernel(s)?;
    let selector = load(s, env, &first(insn))? as u16;
    s.ldt = if null(selector) {
        // No LDT: any use of one is #GP.
        Segment { selector, ..Segment::default() }
    } else {
        system_segment(s, env, selector, |kind| kind == 2)?.1
    };
    Ok(())
}

fn load_task<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    protected(s)?;
    kernel(s)?;
    let selector = load(s, env, &first(insn))? as u16;
    if null(selector) {
        return Err(Exception::protection(0));
    }
    let long = s.in_long_mode();
    loop {
        // An available TSS; long mode has no 16-bit ones.
        let (d, tss) = system_segment(s, env, selector, |kind| kind == 9 || kind == 1 && !long)?;
        if mark(s, env, d, BUSY)? {
            s.tr = Segment { attrs: tss.attrs | 2, ..tss };
            return Ok(());
        }
    }
}

/// The segment VERR and its kin ask about, unless it is one this CPL and RPL may not see.
fn visible<E: Env>(s: &CpuState, env: &mut E, selector: u16) -> Result<Option<(Descriptor, Segment)>, Exception> {
    if null(selector) {
        return Ok(None);
    }
    let Some(d) = find(s, env, selector, 8)? else { return Ok(None) };
    let segment = d.segment(selector);
    let open = is_code(&segment) && conforming(&segment);
    let may = open || s.cpl() <= segment.dpl() && rpl(selector) <= segment.dpl();
    Ok(may.then_some((d, segment)))
}

fn set_zero(s: &mut CpuState, on: bool) {
    s.rflags = s.rflags & !rflags::ZF | if on { rflags::ZF } else { 0 };
}

/// LAR and LSL (SDM 2A, each, with their tables of the system types they take). Compatibility mode takes a
/// TSS's and an LDT's descriptor for 8 bytes long, but a call gate's for 16.
fn describe<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    protected(s)?;
    let (to, from) = pair(insn);
    let selector = load(s, env, &from)? as u16;
    let rights = insn.op() == Op::Lar;
    let long = s.in_long_mode();
    let mut found = visible(s, env, selector)?.filter(|(_, segment)| {
        segment.code_or_data()
            || match segment.kind() {
                2 | 9 | 0xb => true,
                1 | 3 => !long,
                0xc => rights,
                4 | 5 => rights && !long,
                _ => false,
            }
    });
    if let Some((d, segment)) = &found
        && !segment.code_or_data()
        && (s.is_64bit() || long && segment.kind() == 0xc)
        && (find(s, env, selector, 16)?.is_none() || upper(s, env, *d)?.is_none())
    {
        found = None;
    }
    if let Some((d, segment)) = &found {
        store(s, env, &to, if rights { d.raw >> 32 & 0x00ff_ff00 } else { segment.limit.into() })?;
    }
    set_zero(s, found.is_some());
    Ok(())
}

fn verify<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    protected(s)?;
    let selector = load(s, env, &first(insn))? as u16;
    let reads = insn.op() == Op::Verr;
    let good = visible(s, env, selector)?.is_some_and(|(_, segment)| {
        let kind = segment.kind();
        // Code is never writable; bit 1 says readable for it, writable for data.
        segment.code_or_data() && if reads { kind & 0b1010 != 0b1000 } else { kind & 0b1010 == 0b0010 }
    });
    set_zero(s, good);
    Ok(())
}

/// ARPL: raises the first selector's RPL to the second's, and writes nothing if it needn't.
fn adjust<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    protected(s)?;
    let (to, from) = pair(insn);
    let asked = load(s, env, &from)? & 3;
    let old = load(s, env, &to)?;
    let raised = old & 3 < asked;
    if raised {
        store(s, env, &to, old & !3 | asked)?;
    }
    set_zero(s, raised);
    Ok(())
}

fn swap_gs(s: &mut CpuState) -> Result<(), Exception> {
    if !s.is_64bit() {
        return Err(Exception::undefined());
    }
    kernel(s)?;
    std::mem::swap(&mut s.seg[seg::GS].base, &mut s.msr.kernel_gs_base);
    Ok(())
}

/// RDFSBASE, WRFSBASE and GS's.
fn base(s: &mut CpuState, insn: &Insn) -> Result<(), Exception> {
    let Operand::Reg(r) = first(insn) else { unreachable!("{:?} takes a register", insn.form()) };
    if !s.is_64bit() || s.cr4 & cr4::FSGSBASE == 0 {
        return Err(Exception::undefined());
    }
    let n = if matches!(insn.op(), Op::Rdfsbase | Op::Wrfsbase) { seg::FS } else { seg::GS };
    if matches!(insn.op(), Op::Rdfsbase | Op::Rdgsbase) {
        set(s, r, s.seg[n].base);
        return Ok(());
    }
    let value = get(s, r);
    if !canonical(s, value) {
        return Err(Exception::protection(0));
    }
    s.seg[n].base = value;
    Ok(())
}
