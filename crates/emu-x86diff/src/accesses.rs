//! What memory an instruction reaches with the registers it stopped at, and which faults each access can raise. Worked
//! out apart from the interpreter, so that a rule in [`crate::leeway`] rests on neither engine's word.

use emu_x86cpu::vector::{AC, GP, PF, SS};
use emu_x86cpu::{Segment, rflags};
use emu_x86dec::{Insn, Mem, Mode, Op, Operand, Reg};

use crate::case::Case;
use crate::layout::{self, PAGE, Page, Rights};
use crate::outcome::{End, Outcome};

/// One read or write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub seg: Reg,
    pub offset: u64,
    pub size: u64,
    pub write: bool,
}

/// The offset of a memory operand, with `gpr` as the registers.
pub fn offset(m: &Mem, gpr: &[u64; 16]) -> u64 {
    m.offset(|r| {
        if !r.is_gpr() {
            return 0;
        }
        let whole = gpr[r.full_register().number()];
        match r.size() {
            1 => whole & 0xff,
            2 => whole & 0xffff,
            4 => whole & 0xffff_ffff,
            _ => whole,
        }
    })
}

/// The bytes a push, pop, call or return moves RSP by: the operand size. 64-bit mode has no 32-bit one, and its near
/// branches none but 64 (Intel); its far ones have 32 like any other mode's.
pub fn stack_slot(case: &Case, insn: &Insn) -> u64 {
    let bytes = case.code.get(insn.pc().wrapping_sub(case.at) as usize..).unwrap_or_default();
    let (prefixes, rex) = prefixes(case.mode, bytes);
    let other = prefixes.contains(&0x66);
    let far = crate::forms::is_far(insn);
    let near = matches!(insn.op(), Op::Call | Op::Ret) && !far;
    match case.mode {
        Mode::Bits64 if far && !other && rex.is_none_or(|b| b & 8 == 0) => 4,
        Mode::Bits64 if near || rex.is_some_and(|b| b & 8 != 0) || !other => 8,
        Mode::Bits32 if !other => 4,
        Mode::Bits16 if other => 4,
        _ => 2,
    }
}

/// The legacy prefixes that start `bytes`, and the REX prefix after them.
pub fn prefixes(mode: Mode, bytes: &[u8]) -> (&[u8], Option<u8>) {
    let is_prefix = |b: &&u8| matches!(**b, 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3);
    let (prefixes, rest) = bytes.split_at(bytes.iter().take_while(is_prefix).count());
    (prefixes, rest.first().copied().filter(|b| mode == Mode::Bits64 && b & 0xf0 == 0x40))
}

/// The bits of RSP the stack uses: SS.B outside 64-bit mode.
fn stack_mask(case: &Case, at: &Outcome) -> u64 {
    match case.mode {
        Mode::Bits64 => u64::MAX,
        _ if segment(case, at, at.selectors[2]).attrs & 1 << 14 != 0 => 0xffff_ffff,
        _ => 0xffff,
    }
}

/// The bytes `insn` pushes in all, for those that push more than one thing.
fn pushed(case: &Case, insn: &Insn) -> u64 {
    let slot = stack_slot(case, insn);
    match insn.op() {
        Op::Pusha | Op::Pushad => 8 * slot,
        Op::Enter => match insn.operand(1) {
            // RBP, the enclosing frames' pointers, and this frame's own.
            Some(Operand::Imm(level)) => slot * ((level & 31) + 1),
            _ => slot,
        },
        Op::Call if crate::forms::is_far(insn) => 2 * slot,
        Op::Call | Op::Push | Op::Pushf | Op::Pushfd | Op::Pushfq => slot,
        _ => 0,
    }
}

/// The first `count` slots of `size` bytes that a push writes with the stack pointer as it is in `now`.
pub fn pushes(case: &Case, now: &Outcome, count: u64, size: u64) -> Vec<Access> {
    let mask = stack_mask(case, now);
    let slot = |n: u64| Access { seg: Reg::SS, offset: now.gpr[4].wrapping_sub(n * size) & mask, size, write: true };
    (1..=count).map(slot).collect()
}

/// Whether the byte at linear address `at` is among those `insn` pushes with the stack pointer as it is in `now`.
pub fn is_pushed(case: &Case, insn: &Insn, now: &Outcome, at: u64) -> bool {
    let mask = stack_mask(case, now);
    let byte = |n: u64| Access { seg: Reg::SS, offset: now.gpr[4].wrapping_sub(n) & mask, size: 1, write: true };
    // Through a gate the operand size is the gate's.
    let gate = if case.mode == Mode::Bits64 { 16 } else { 8 };
    let far = insn.op() == Op::Call && crate::forms::is_far(insn);
    (1..=pushed(case, insn).max(if far { gate } else { 0 })).any(|n| layout::home(linear(case, now, &byte(n))) == layout::home(at))
}

/// The number the access reads as `now` left memory; `None` where a byte isn't mapped.
pub fn value(case: &Case, now: &Outcome, a: &Access) -> Option<u64> {
    let from = linear(case, now, a);
    (0..a.size).rev().try_fold(0, |all, n| Some(all << 8 | u64::from(now.byte(case, from.wrapping_add(n))?)))
}

/// Whether the bounds `insn`, a BOUND, reads have the index outside them by the one alone that `end` doesn't come from:
/// a CPU that reads that one first never reads the other.
pub fn is_out_of_one_bound(case: &Case, insn: &Insn, now: &Outcome, end: &End) -> bool {
    let Some(Operand::Reg(r)) = insn.operand(0) else { return false };
    let [lower, upper] = accesses(case, insn, now)[..] else { return false };
    let signed = |n: u64| if r.size() == 2 { i64::from(n as i16) } else { i64::from(n as i32) };
    let index = signed(now.gpr[r.number()]);
    let bound = |a: &Access| if a.faults(case, now).is_empty() { value(case, now, a).map(signed) } else { None };
    bound(&lower).is_some_and(|n| index < n) && upper.faults(case, now).contains(end)
        || bound(&upper).is_some_and(|n| index > n) && lower.faults(case, now).contains(end)
}

/// The base a segment adds.
pub fn base(case: &Case, now: &Outcome, seg: Reg) -> u64 {
    match seg {
        Reg::FS => now.fs_base,
        Reg::GS => now.gs_base,
        _ if case.mode == Mode::Bits64 => 0,
        _ => segment(case, now, selector(now, seg)).base,
    }
}

fn selector(now: &Outcome, seg: Reg) -> u16 {
    // `Outcome::selectors`' order.
    let n = [Reg::ES, Reg::CS, Reg::SS, Reg::DS, Reg::FS, Reg::GS].iter().position(|&r| r == seg);
    n.map_or(0, |n| now.selectors[n])
}

/// The segment that `selector` names. The LDT is at 0 until a case loads one, so its descriptors are what the case's pages hold.
pub fn segment(case: &Case, now: &Outcome, selector: u16) -> Segment {
    let loaded = now.system.as_ref().is_some_and(|s| s.ldt.base != 0 || !s.ldt.present());
    if selector & 4 == 0 || loaded {
        return layout::segment(selector);
    }
    let d = (0..8).rev().try_fold(0, |all, n| Some(all << 8 | u64::from(now.byte(case, u64::from(selector & !7) + n)?)));
    layout::described(selector, d.unwrap_or(0))
}

/// The access's linear address.
pub fn linear(case: &Case, now: &Outcome, a: &Access) -> u64 {
    let at = base(case, now, a.seg).wrapping_add(a.offset);
    if case.mode == Mode::Bits64 { at } else { at & 0xffff_ffff }
}

/// Whether the memory operand is only read, where it is the first operand.
fn only_reads(insn: &Insn) -> bool {
    use Op::*;
    let op = insn.op();
    if crate::forms::group(insn) == crate::forms::Group::X87 {
        return !matches!(op, Fst | Fstp | Fist | Fistp | Fisttp | Fbstp | Fnstcw | Fnstsw | Fnstenv | Fnsave);
    }
    matches!(op, Fxrstor | Fxrstor64 | Ldmxcsr)
        || matches!(op, Cmp | Test | Bt | Push | Call | Jmp | Mul | Imul | Div | Idiv | Bound | Xlatb)
        // ARPL writes only what it could read.
        || matches!(op, Verr | Verw | Arpl | Lldt | Ltr | Lmsw | Lgdt | Lidt)
        || matches!(op, Cmpsb | Cmpsw | Cmpsd | Cmpsq | Lodsb | Lodsw | Lodsd | Lodsq | Outsb | Outsw | Outsd)
}

/// The accesses of `insn`, in the order the manual's operation has them, with the registers as `now` has them: a fault
/// leaves them as before the instruction, or before the iteration that faulted.
pub fn accesses(case: &Case, insn: &Insn, now: &Outcome) -> Vec<Access> {
    let mut out = Vec::new();
    let mask = stack_mask(case, now);
    let slot = stack_slot(case, insn);
    let sp = now.gpr[4];
    let stack = |offset: u64, write| Access { seg: Reg::SS, offset: offset & mask, size: slot, write };
    // POP computes the address of a destination on the stack after it has moved RSP (SDM 2B, POP).
    let pops = insn.op() == Op::Pop;
    if pops {
        out.push(stack(sp, false));
    }
    let mut gpr = now.gpr;
    if pops {
        gpr[4] = gpr[4].wrapping_add(slot);
    }
    if (insn.rep() || insn.repne()) && insn.mem().is_some_and(|m| gpr[1] & width(m.addr_size) == 0) {
        return out;
    }
    for (n, operand) in insn.operands().enumerate() {
        let Operand::Mem(m) = operand else { continue };
        if m.size == 0 {
            continue;
        }
        let mut at = offset(&m, &gpr);
        // A bit test's register operand moves it by whole operands, up or down.
        if let (Op::Bt | Op::Bts | Op::Btr | Op::Btc, Some(Operand::Reg(r))) = (insn.op(), insn.operand(1)) {
            let unused = 64 - 8 * r.size() as u32;
            let bit = (gpr[r.full_register().number()] << unused) as i64 >> unused;
            at = at.wrapping_add((bit.div_euclid(8 * r.size() as i64) * r.size() as i64) as u64) & width(m.addr_size);
        }
        // 64-bit mode ignores the prefixes of the other four segments (SDM 1, 3.4.2.1), but the stack's still raise #SS.
        let on_stack = matches!(m.base, Some(Reg::RSP | Reg::RBP | Reg::ESP | Reg::EBP));
        let seg = match m.seg {
            Reg::FS | Reg::GS => m.seg,
            _ if case.mode != Mode::Bits64 => m.seg,
            _ if on_stack => Reg::SS,
            _ => Reg::DS,
        };
        let access = Access { seg, offset: at, size: m.size.into(), write: n == 0 && !only_reads(insn) };
        if insn.op() == Op::Bound {
            // The lower and the upper bound.
            let size = access.size / 2;
            let upper = at.wrapping_add(size) & width(m.addr_size);
            out.extend([Access { size, ..access }, Access { size, offset: upper, ..access }]);
        } else {
            out.push(access);
        }
    }
    let pushes = pushed(case, insn);
    if insn.op() == Op::Enter {
        // The pointers it copies are below the enclosing frame's.
        out.extend((1..pushes / slot - 1).map(|n| stack(now.gpr[5].wrapping_sub(n * slot), false)));
    }
    out.extend((1..=pushes / slot).map(|n| stack(sp.wrapping_sub(n * slot), true)));
    if let (Op::Enter, Some(Operand::Imm(size))) = (insn.op(), insn.operand(0)) {
        // "if a write using the final value of the stack pointer [...] would cause a page fault" (SDM 2A, ENTER, #PF).
        out.push(stack(sp.wrapping_sub(pushes).wrapping_sub(size & 0xffff), true));
    }
    match insn.op() {
        Op::Popa | Op::Popad => out.extend((0..8).map(|n| stack(sp.wrapping_add(n * slot), false))),
        Op::Ret | Op::Popf | Op::Popfd | Op::Popfq => out.push(stack(sp, false)),
        Op::Leave => out.push(stack(now.gpr[5], false)),
        // PUSH of a segment register writes only 2 of the 4 bytes on every recent CPU (SDM 2B, PUSH).
        Op::Push if slot == 4 && matches!(insn.operand(0), Some(Operand::Reg(r)) if r.is_segment_register()) => {
            out.iter_mut().for_each(|a| a.size = 2);
        }
        _ => {}
    }
    out
}

fn width(addr_size: u8) -> u64 {
    match addr_size {
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

impl Access {
    /// Whether it goes past 4 GiB in a segment that has all of them.
    pub fn wraps(&self, case: &Case, now: &Outcome) -> bool {
        case.mode != Mode::Bits64 && self.offset + self.size > 1 << 32 && segment(case, now, selector(now, self.seg)).limit == u32::MAX
    }

    /// Whether it begins in a segment that grows down from 4 GiB, and goes past that.
    pub fn leaves_the_top(&self, case: &Case, now: &Outcome) -> bool {
        // Data, not code; it grows down; and B, for a top of 4 GiB.
        let grows_down = segment(case, now, selector(now, self.seg)).attrs & (1 << 3 | 1 << 2 | 1 << 14) == 1 << 2 | 1 << 14;
        case.mode != Mode::Bits64 && grows_down && self.offset < 1 << 32 && self.offset + self.size > 1 << 32
    }

    /// Whether the segment lets it through (SDM 3A 6.3 to 6.5): the limit, and what the type allows.
    fn is_allowed(&self, case: &Case, now: &Outcome) -> bool {
        if case.mode == Mode::Bits64 {
            let at = linear(case, now, self);
            return [at, at.wrapping_add(self.size - 1)].iter().all(|&a| emu_x86walk::is_canonical(a, false));
        }
        let s = segment(case, now, selector(now, self.seg));
        let bit = |n: u32| s.attrs & 1 << n != 0;
        let (code, down_or_conforming, writable_or_readable) = (bit(3), bit(2), bit(1));
        let last = self.offset + self.size - 1;
        let inside = if !code && down_or_conforming {
            self.offset > u64::from(s.limit) && last <= if bit(14) { 0xffff_ffff } else { 0xffff }
        } else {
            last <= u64::from(s.limit)
        };
        s.present() && inside && if self.write { !code && writable_or_readable } else { !code || writable_or_readable }
    }

    /// Every fault it can raise, whichever a CPU looks for first.
    pub fn faults(&self, case: &Case, now: &Outcome) -> Vec<End> {
        let fault = |vector, address| move |code| End::Vector { vector, code: Some(code), address };
        let mut out = Vec::new();
        let at = linear(case, now, self);
        let user = now.selectors[1] & 3 == 3;
        if user && now.rflags & rflags::AC != 0 && !at.is_multiple_of(self.size.next_power_of_two()) {
            out.push(fault(AC, None)(0));
        }
        let allowed = self.is_allowed(case, now);
        let wraps = self.wraps(case, now);
        if !allowed || wraps {
            out.push(fault(if self.seg == Reg::SS { SS } else { GP }, None)(0));
        }
        // "When the effective limit is FFFFFFFFH (4 GBytes), these accesses may or may not cause the indicated exceptions"
        // (SDM 3A 6.3): then the page decides.
        if !allowed && !wraps {
            return out;
        }
        let mut from = at;
        let mut left = self.size;
        while left > 0 {
            let page = Page::at(from).map(|(_, p)| p);
            let there = page.is_some_and(|p| !user || p.rights != Rights::Supervisor);
            if !there || self.write && !page.is_some_and(|p| p.writable()) {
                let code = u32::from(page.is_some()) | u32::from(self.write) << 1 | u32::from(user) << 2;
                out.push(fault(PF, Some(from))(code));
            }
            let part = left.min(PAGE - from % PAGE);
            from = from.wrapping_add(part) & if case.mode == Mode::Bits64 { u64::MAX } else { 0xffff_ffff };
            left -= part;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The case's first instruction, before it ran.
    fn of(text: &str) -> (Case, Insn, Outcome) {
        let case: Case = text.parse().expect("a case");
        let insn = case.instructions()[0];
        let s = case.state(0);
        let only = Outcome::only(End::Halt);
        let selectors = s.seg.map(|s| s.selector);
        let now = Outcome { gpr: s.gpr, rflags: s.rflags, selectors, fs_base: case.fs_base, gs_base: case.gs_base, ..only };
        (case, insn, now)
    }

    fn all(text: &str) -> Vec<(u64, u64, bool)> {
        let (case, insn, now) = of(text);
        accesses(&case, &insn, &now).iter().map(|a| (linear(&case, &now, a), a.size, a.write)).collect()
    }

    #[test]
    fn an_instructions_accesses_are_the_manuals() {
        // cmpsd fs:[rsi], es:[rdi]; the same repeated 0 times
        assert_eq!(all("64 user code=64a7 rsi=10 rdi=5000 fsbase=4000"), [(0x4010, 4, false), (0x5000, 4, false)]);
        assert_eq!(all("64 user code=f3a7 rsi=4000 rdi=5000 rcx=0"), []);
        // movsw, add [rax], cl, cmp [rax], cl, xlat, btc [rax], ecx a word below
        assert_eq!(all("64 user code=66a5 rsi=4000 rdi=5000"), [(0x5000, 2, true), (0x4000, 2, false)]);
        assert_eq!(all("64 user code=0008 rax=4000"), [(0x4000, 1, true)]);
        assert_eq!(all("64 user code=3808 rax=4000"), [(0x4000, 1, false)]);
        assert_eq!(all("64 user code=d7 rbx=4000 rax=1234"), [(0x4034, 1, false)]);
        assert_eq!(all("64 user code=0fbb08 rax=4004 rcx=ffffffff"), [(0x4000, 4, true)]);
        // fld dword [rax], fadd dword [rax], fst dword [rax], fxrstor [rax], movaps [rax], xmm0, addps xmm0, [rax]
        assert_eq!(all("64 user code=d900 rax=4000"), [(0x4000, 4, false)]);
        assert_eq!(all("64 user code=d800 rax=4000"), [(0x4000, 4, false)]);
        assert_eq!(all("64 user code=d910 rax=4000"), [(0x4000, 4, true)]);
        assert_eq!(all("64 user code=0fae08 rax=4000"), [(0x4000, 512, false)]);
        assert_eq!(all("64 user code=0f2900 rax=4000"), [(0x4000, 16, true)]);
        assert_eq!(all("64 user code=0f5800 rax=4000"), [(0x4000, 16, false)]);
        // bound eax, [ebx]
        assert_eq!(all("32 user code=6203 rbx=4000"), [(0x4000, 4, false), (0x4004, 4, false)]);
        // push [rax], pop [rsp], call [rax], ret, each through the stack at 4800
        assert_eq!(all("64 user code=ff30 rax=4000"), [(0x4000, 8, false), (0x47f8, 8, true)]);
        assert_eq!(all("64 user code=8f0424"), [(0x4800, 8, false), (0x4808, 8, true)]);
        assert_eq!(all("64 user code=ff10 rax=4000"), [(0x4000, 8, false), (0x47f8, 8, true)]);
        assert_eq!(all("64 user code=c3"), [(0x4800, 8, false)]);
        assert_eq!(all("16 user code=50"), [(0x47fe, 2, true)]);
        assert_eq!(all("16 user code=6650 rsp=2"), [(0xfffe, 4, true)]);
        assert_eq!(all("32 user code=1e"), [(0x47fc, 2, true)]);
        assert_eq!(all("32 user code=60").len(), 8);
        // enter 16, 2: a copied pointer, then RBP, that pointer and the frame's own, and what is at the new RSP
        let writes = [0x47f8, 0x47f0, 0x47e8, 0x47d8].map(|at| (at, 8, true));
        assert_eq!(all("64 user code=c8100002 rbp=5000"), [&[(0x4ff8, 8, false)], &writes[..]].concat());
    }

    #[test]
    fn an_access_faults_as_its_segment_and_pages_say() {
        let faults = |text: &str| {
            let (case, insn, now) = of(text);
            accesses(&case, &insn, &now).iter().flat_map(|a| a.faults(&case, &now)).collect::<Vec<_>>()
        };
        let end = |vector, code, address| End::Vector { vector, code: Some(code), address };
        let page = |code, at| end(PF, code, Some(at));
        // mov ecx, [rax] and mov [rax], ecx
        assert_eq!(faults("64 user code=8b08 rax=4000"), []);
        assert_eq!(faults("64 user code=8908 rax=5ffe"), [page(7, 0x6000)]);
        assert_eq!(faults("64 user code=8b08 rax=6ffe"), [page(4, 0x7000)]);
        assert_eq!(faults("64 user code=8b08 rax=8000"), [page(5, 0x8000)]);
        assert_eq!(faults("64 kernel code=8908 rax=7000"), [page(2, 0x7000)]);
        assert_eq!(faults("64 user code=8b08 rax=7ffffffffffe"), [end(GP, 0, None)]);
        // The same address with SS and DS before it, from RAX and from RBP: only the register says which fault it is.
        assert_eq!(faults("64 user code=368b08 rax=7ffffffffffe"), [end(GP, 0, None)]);
        assert_eq!(faults("64 user code=3e8b4d00 rbp=7ffffffffffe"), [end(SS, 0, None)]);
        assert_eq!(faults("64 user code=368b4d00 rbp=7ffffffffffe"), [end(SS, 0, None)]);
        // The last page, by an address below 4 GiB.
        assert_eq!(faults("64 user code=8908 rax=1ffffc"), []);
        assert_eq!(faults("64 user code=8b08 rax=7001 flags=40202"), [end(AC, 0, None), page(4, 0x7001)]);
        // Past the end of a small segment, and of one with all 4 GiB: that one may go either way.
        assert_eq!(faults("32 user code=8b08 rax=1ffe ds=6b"), [end(GP, 0, None)]);
        assert_eq!(faults("32 user code=8908 rax=4000 ds=7b"), [end(GP, 0, None)]);
        assert_eq!(faults("32 user code=8b08 rax=4000 ds=0"), [end(GP, 0, None)]);
        assert_eq!(faults("32 user code=8b08 rax=4ffe ds=73"), [end(GP, 0, None)]);
        assert_eq!(faults("32 user code=8b08 rax=fffffffe"), [end(GP, 0, None), page(4, 0xffff_fffe), page(4, 0)]);
        assert_eq!(faults("32 user code=50 rsp=2"), [end(SS, 0, None), page(6, 0xffff_fffe), page(6, 0)]);
    }

    #[test]
    fn only_what_an_instruction_pushes_is_its_own() {
        let mine = |text: &str, at: u64| {
            let (case, insn, now) = of(text);
            is_pushed(&case, &insn, &now, at)
        };
        // call [rax]; enter 0, 1; pusha
        assert!(mine("64 user code=ff10", 0x47ff) && mine("64 user code=ff10", 0x47f8));
        assert!(!mine("64 user code=ff10", 0x47f7) && !mine("64 user code=ff10", 0x4800));
        assert!(mine("64 user code=c8000001", 0x47f0) && !mine("64 user code=c8000001", 0x47ef));
        assert!(mine("32 user code=60", 0x47e0) && !mine("32 user code=60", 0x47df));
        // On a 16-bit stack that wraps.
        assert!(mine("16 user code=60 rsp=2", 0xfff2) && !mine("16 user code=60 rsp=2", 0xfff1));
        assert!(!mine("64 user code=8908", 0x47ff));
        // In the last page, by an address below 4 GiB.
        assert!(mine("64 user code=ff10 rsp=200000", 0x7fff_ffff_fff8) && !mine("64 user code=ff10 rsp=200000", 0x7fff_ffff_fff7));
    }
}
