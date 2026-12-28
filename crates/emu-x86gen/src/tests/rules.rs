//! What must hold for every block's host code, whatever the guest's was: decoded again and walked from
//! the first byte to the last.

use std::collections::{BTreeMap, BTreeSet};

use iced_x86::{
    CpuidFeature, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register,
    RflagsBits,
};

use crate::flags::trace::Trace;
use crate::*;

/// What iced says an x87 instruction needs.
const X87: [CpuidFeature; 5] =
    [CpuidFeature::FPU, CpuidFeature::FPU287, CpuidFeature::FPU287XL_ONLY, CpuidFeature::FPU387, CpuidFeature::FPU387SL_ONLY];

/// The access a check has allowed at r10.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Allowed {
    write: bool,
    /// Bytes from the least address in the page the check lets through.
    size: u64,
    /// r10 is the host page alone, and the offset in it is the operand's displacement.
    page: bool,
}

/// Where a guest register is on the host.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Base {
    Host(Register),
    /// In the area, at this offset.
    Area(usize),
}

/// What a register or a slot has of a group's check: the host's address less the guest register's value and `off`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Difference {
    base: Option<Base>,
    off: i64,
    /// The first byte that was checked, from the register on.
    low: i64,
    allowed: Allowed,
}

/// Follows the differences that a group's first access leaves for the others, through the code in line.
#[derive(Default)]
struct Groups {
    r10: Option<Difference>,
    r11: Option<Difference>,
    slots: BTreeMap<usize, Difference>,
    /// Guest register r11 was loaded from.
    loaded: Option<Base>,
    /// The address in r10 as `lea` made it, from rsp.
    from_stack: Option<i64>,
    /// How many accesses had no check of their own.
    covered: u32,
}

fn writes(a: OpAccess) -> bool {
    matches!(a, OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
}

fn area_word(i: &Instruction) -> Option<usize> {
    (0..i.op_count())
        .any(|n| i.op_kind(n) == OpKind::Memory)
        .then_some(())
        .filter(|()| i.memory_segment() == Register::GS)
        .map(|()| i.memory_displacement32() as usize)
}

impl Groups {
    /// Before the instruction's own effects are known to be allowed: what an access through a difference may reach.
    fn reaches(&mut self, i: &Instruction, size: u64, write: bool) -> bool {
        let Some(d) = self.r10 else { return false };
        let index = (i.memory_index() != Register::None).then(|| Base::Host(i.memory_index().full_register()));
        // The register is added by the access, or was before.
        if index != d.base || i.memory_index_scale() != 1 && index.is_some() {
            return false;
        }
        let at = d.off + i.memory_displacement64() as i64;
        self.covered += 1;
        at >= d.low && at + size as i64 <= d.low + d.allowed.size as i64 && (!write || d.allowed.write)
    }

    /// The instruction was made. `allowed`: what the check that ended with it has let through at r10.
    fn step(&mut self, i: &Instruction, written: &[Register], allowed: Option<Allowed>) {
        let word = area_word(i);
        let stack = area::STACK_ENTRY.map(|e| e + 24);
        let (to, by) = (i.op0_register(), i.memory_displacement64() as i64);
        let (r10, r11) = (self.r10, self.r11);
        let plain = i.memory_segment() != Register::GS && i.mnemonic() == Mnemonic::Lea;
        let from_r10 = plain && i.memory_base() == Register::R10;
        // rsp's own moves.
        let constant = to == Register::R13 && i.op_count() == 2 && i.op1_kind() != OpKind::Register && i.op1_kind() != OpKind::Memory;
        let moved = match i.mnemonic() {
            Mnemonic::Lea if plain && (to, i.memory_base()) == (Register::R13, Register::R13) => {
                (i.memory_index() == Register::None).then_some(by)
            }
            Mnemonic::Add if constant => Some(i.immediate(1) as i64),
            Mnemonic::Sub if constant => Some(-(i.immediate(1) as i64)),
            _ => None,
        };
        if let Some(by) = moved {
            for d in self.slots.values_mut().filter(|d| d.base == Some(Base::Host(Register::R13))) {
                d.low -= by;
            }
        }
        for r in written.iter().filter(|_| moved.is_none()) {
            self.slots.retain(|_, d| d.base != Some(Base::Host(*r)));
        }
        if i.op0_kind() == OpKind::Memory
            && let Some(at) = word
        {
            self.slots.retain(|_, d| d.base != Some(Base::Area(at & !7)));
        }
        if written.contains(&Register::R10) {
            let stacks = plain && i.memory_base() == Register::R13 && i.memory_index() == Register::None;
            let was = self.from_stack.take();
            self.r10 = match i.mnemonic() {
                Mnemonic::Mov if to == Register::R10 && word.is_some() => word.and_then(|w| self.slots.get(&w)).copied(),
                Mnemonic::Mov if i.op1_register() == Register::R13 => {
                    self.from_stack = Some(0);
                    None
                }
                Mnemonic::Lea if from_r10 && i.memory_index() == Register::R11 && self.loaded.is_some() => {
                    r10.filter(|d| d.base == self.loaded).map(|d| Difference { base: None, off: d.off + by, ..d })
                }
                Mnemonic::Lea if stacks => {
                    self.from_stack = Some(by);
                    None
                }
                Mnemonic::Xor => {
                    self.from_stack = was;
                    None
                }
                // The last step of a check with the kept entry leaves the entry's difference to the others.
                Mnemonic::Add if word.is_some_and(|w| area::STACK_ENTRY.contains(&(w & !31))) => {
                    self.slots.retain(|w, _| !stack.contains(w));
                    if let (Some(low), Some(allowed)) = (was, allowed) {
                        let base = Some(Base::Host(Register::R13));
                        self.slots.insert(word.expect("an entry") + 8, Difference { base, off: 0, low, allowed });
                    }
                    None
                }
                _ => None,
            };
        }
        if written.contains(&Register::R11) {
            self.loaded = None;
            // From the first byte, of which `off` isn't known until the register is taken off.
            let first = |low: i64| allowed.map(|allowed| Difference { base: None, off: 0, low, allowed });
            self.r11 = match i.mnemonic() {
                Mnemonic::Mov if i.op1_register() == Register::R10 => first(0),
                Mnemonic::Lea if from_r10 && i.memory_index() == Register::None => first(-by),
                Mnemonic::Sub => {
                    let base = word.map_or(Base::Host(i.op1_register()), Base::Area);
                    r11.filter(|d| d.base.is_none()).map(|d| Difference { base: Some(base), ..d })
                }
                Mnemonic::Mov if word.is_some() => {
                    self.loaded = word.map(Base::Area);
                    None
                }
                _ => None,
            };
        }
        if let Some(at) = word.filter(|w| (area::GROUP..area::GROUP + 8 * area::GROUPS).contains(w))
            && i.op0_kind() == OpKind::Memory
        {
            assert_eq!((i.mnemonic(), i.op1_register()), (Mnemonic::Mov, Register::R11), "a group's slot");
            self.slots.insert(at, self.r11.filter(|d| d.base.is_some()).expect("a slot gets a difference"));
        }
    }
}

/// Panics with the block when a rule is broken. Returns how many accesses had no check of their own.
pub fn check(unit: &Unit, key: &Key) -> u32 {
    let all: Vec<Instruction> = Decoder::with_ip(64, &unit.code, 0, DecoderOptions::NONE).into_iter().collect();
    let listing = || all.iter().map(|i| format!("{:#06x} {i:?}\n", i.ip())).collect::<String>();
    let starts: BTreeMap<u64, usize> = all.iter().enumerate().map(|(n, i)| (i.ip(), n)).collect();
    macro_rules! rule {
        ($ok:expr, $($why:tt)*) => { assert!($ok, "{}\n{:?}\n{:02x?}\n{}", format!($($why)*), key, unit.code, listing()) };
    }
    rule!(all.iter().all(|i| !i.is_invalid()), "an instruction that isn't one");

    // Exits: a displacement that can be patched, and a landing that asks for the exit's link.
    for (n, exit) in unit.exits.iter().enumerate() {
        rule!(exit.at % 4 == 0, "exit {n} can't be patched");
        let jump = all.iter().find(|i| i.next_ip() == u64::from(exit.at) + 4);
        rule!(jump.is_some_and(|i| i.is_jmp_near() || i.is_jcc_near() || i.is_call_near()), "exit {n} isn't a jump's displacement");
        let landing = jump.and_then(|i| starts.get(&i.near_branch64())).copied().unwrap_or(usize::MAX);
        rule!(landing + 2 < all.len(), "exit {n} has no landing");
        let (target, number, call) = (&all[landing], &all[landing + 1], &all[landing + 2]);
        rule!(target.op0_register().full_register() == Register::R11 && target.immediate(1) == exit.target, "exit {n}'s target");
        rule!(
            number.op0_register() == Register::R10D
                && number.immediate(1) == n as u64 | if exit.kind == ExitKind::Alone { ALONE_EXIT.into() } else { 0 },
            "exit {n}'s number"
        );
        rule!(call.mnemonic() == Mnemonic::Call && area_word(call) == Some(area::stub::EXIT), "exit {n}'s call");
        let same = exit.target & !4095 == key.pc & !4095;
        rule!(same || exit.kind == ExitKind::OtherPage, "exit {n} leaves the page");
        let alone = key.mode.has(CodeMode::ALONE);
        rule!(exit.kind != ExitKind::Alone || !alone, "exit {n} goes from a block without groups to itself");
    }

    // No loop without a poll: every way on without one goes up in the page. Not the one behind a returned call: the
    // callee's `ret` polled.
    let polls = all.iter().any(|i| area_word(i) == Some(area::REQUEST));
    for (n, exit) in unit.exits.iter().enumerate() {
        let before = all.iter().take_while(|i| i.next_ip() < u64::from(exit.at) + 4).filter(|i| i.mnemonic() != Mnemonic::Nop).last();
        let returned = before.and_then(area_word) == Some(area::SPILL);
        let up = exit.target > key.pc && exit.target & !4095 == key.pc & !4095;
        rule!(polls || returned || up || exit.kind == ExitKind::Alone, "exit {n} needs a poll");
    }

    // Points, in order.
    rule!(unit.points.is_sorted_by_key(|p| p.host), "points out of order");
    let point = |at: u64| unit.points.iter().rev().find(|p| u64::from(p.host) <= at);

    let mut info = InstructionInfoFactory::new();
    let mut allowed: Option<Allowed> = None;
    let mut limit = 0;
    // What the address in r10 was found to be a multiple of.
    let mut aligned = 1;
    let mut groups = Groups::default();
    // The accesses that came with a way out of line, by where it comes back.
    let mut back: BTreeMap<u64, Allowed> = BTreeMap::new();
    let mut own: BTreeSet<usize> = [10, 11, 13].map(|r| area::STATE + emu_x86cpu::offset::GPR + 8 * r).into();
    // `popfq`
    own.insert(area::STATE + emu_x86cpu::offset::RFLAGS);
    // The table by what the code may use: `stac` and `clac` go from one to the other.
    let mut tables = vec![match key.mode {
        mode if mode.cpl() == 3 => area::USER_TLB,
        mode if mode.has(CodeMode::USER_PAGES) => area::BOTH_TLB,
        _ => area::KERNEL_TLB,
    }];
    if key.mode.cpl() == 0 {
        let changes = |i: &Instruction| {
            let rflags = area_word(i) == Some(area::STATE + emu_x86cpu::offset::RFLAGS);
            let ac = emu_x86cpu::rflags::AC;
            rflags
                && matches!((i.mnemonic(), i.op1_kind()), (Mnemonic::Or | Mnemonic::And, OpKind::Immediate32))
                && [ac, !ac & 0xffff_ffff].contains(&i.immediate(1))
        };
        if all.iter().any(changes) {
            tables = vec![area::KERNEL_TLB, area::BOTH_TLB];
        }
        // `swapgs`
        use emu_x86cpu::{Msrs, offset, seg};
        own.insert(area::STATE + offset::SEG + seg::GS * offset::SEGMENT_SIZE + offset::SEGMENT_BASE);
        own.insert(area::STATE + offset::MSR + std::mem::offset_of!(Msrs, kernel_gs_base));
        // `sti`
        own.insert((area::STATE + offset::BLOCKED) & !7);
    }
    let (mut ends, mut x87) = (false, false);
    for i in &all {
        ends = matches!(i.flow_control(), FlowControl::UnconditionalBranch | FlowControl::IndirectBranch | FlowControl::Return);
        if i.is_call_near() || i.is_jmp_short_or_near() || i.is_jcc_short_or_near() || i.is_jcx_short() {
            let to = i.near_branch64();
            rule!(starts.contains_key(&to), "a jump into the middle of something at {:#x}", i.ip());
        }
        match i.flow_control() {
            FlowControl::IndirectCall => {
                let stub = area_word(i).filter(|_| i.memory_base() == Register::None && i.memory_index() == Register::None);
                rule!(
                    stub.is_some_and(|s| [
                        area::stub::MISS,
                        area::stub::POLL,
                        area::stub::INTERPRET,
                        area::stub::EXIT,
                        area::stub::X87,
                        area::stub::STRING,
                        area::stub::COMPARE
                    ]
                    .contains(&s)),
                    "a call of something else at {:#x}",
                    i.ip()
                );
                if stub == Some(area::stub::EXIT) || stub == Some(area::stub::INTERPRET) {
                    ends = true;
                }
                x87 |= stub == Some(area::stub::X87);
                if ![Some(area::stub::EXIT), Some(area::stub::X87)].contains(&stub) {
                    let p = point(i.next_ip() - 1);
                    rule!(p.is_some_and(|p| p.guest <= unit.source_len), "no point for the call at {:#x}", i.ip());
                }
                allowed = None;
                continue;
            }
            FlowControl::IndirectBranch => {
                let to = [area::stub::INDIRECT, area::stub::LEAVE, area::stub::SYSCALL, area::stub::SYSRET];
                rule!(area_word(i).is_some_and(|w| to.contains(&w)), "a jump to something else at {:#x}", i.ip());
                continue;
            }
            FlowControl::Return => {
                rule!(i.mnemonic() == Mnemonic::Ret && i.op_count() == 0, "a return at {:#x}", i.ip());
                continue;
            }
            // What the check found is gone once a callee ran.
            FlowControl::Call => {
                allowed = None;
                continue;
            }
            FlowControl::Exception | FlowControl::Interrupt => rule!(false, "a trap at {:#x}", i.ip()),
            _ => {}
        }
        rule!(!i.is_privileged() && !matches!(i.mnemonic(), Mnemonic::Wrgsbase | Mnemonic::Wrfsbase), "privileged at {:#x}", i.ip());
        if let Some(a) = back.get(&i.ip()) {
            allowed = Some(*a);
        }

        let used = info.info(i);
        // iced names no register for some of x87's.
        let on_x87 = i.cpuid_features().iter().any(|f| X87.contains(f))
            || used.used_registers().iter().any(|r| r.register().is_mm() || r.register().is_st());
        rule!(!on_x87 || x87, "x87 registers that may not be the guest's at {:#x}", i.ip());
        for m in used.used_memory().iter().filter(|m| m.access() != OpAccess::None && m.access() != OpAccess::NoMemAccess) {
            let at = m.displacement() as usize;
            if m.segment() == Register::GS {
                if m.base() == Register::None && m.index() == Register::None {
                    rule!(at + m.memory_size().size() <= area::LEN, "outside the area at {:#x}", i.ip());
                    let ours = own.contains(&(at & !7)) || (area::SAVED_FLAGS..area::STACK_ENTRY[0]).contains(&at);
                    rule!(!writes(m.access()) || ours, "a store in the area at {:#x}", i.ip());
                } else {
                    rule!(m.base() == Register::R11 && m.index() == Register::None && !writes(m.access()), "a table at {:#x}", i.ip());
                    rule!(tables.contains(&(at & !31)), "another table at {:#x}", i.ip());
                }
                continue;
            }
            rule!(m.base() == Register::R10, "guest memory by another way at {:#x}", i.ip());
            let size = m.memory_size().size() as u64;
            if groups.r10.is_some() {
                rule!(groups.reaches(i, size, writes(m.access())), "an access its group's check didn't allow at {:#x}", i.ip());
                rule!(!i.has_lock_prefix(), "a lock that wasn't looked at at {:#x}", i.ip());
                rule!(unit.points.iter().any(|p| u64::from(p.host) == i.ip()), "no point for the covered access at {:#x}", i.ip());
                continue;
            }
            rule!(m.index() == Register::None, "guest memory by another way at {:#x}", i.ip());
            let ok = match allowed {
                None => false,
                Some(a) if a.page => (!writes(m.access()) || a.write) && at as u64 + size <= 4096,
                Some(a) => (!writes(m.access()) || a.write) && at as u64 + size <= a.size,
            };
            let locked = i.has_lock_prefix() || i.mnemonic() == Mnemonic::Xchg;
            let whole = if allowed.is_some_and(|a| a.page) { at as u64 % 64 + size <= 64 } else { size == 16 || aligned >= size };
            rule!(!locked || whole, "a lock that may cross a line at {:#x}", i.ip());
            rule!(ok, "an access of {size} the check didn't allow at {:#x}: {allowed:?}", i.ip());
        }
        for r in used.used_registers().iter().filter(|r| writes(r.access())) {
            let full = r.register().full_register();
            rule!(full != Register::RSP, "the host's stack at {:#x}", i.ip());
            if full == Register::R10 {
                allowed = None;
            }
        }

        // The steps of a check.
        let r10 = i.op_count() == 2 && i.op0_register() == Register::R10;
        let word = area_word(i);
        if i.mnemonic() == Mnemonic::Test && i.op0_register() == Register::R10L {
            aligned = i.immediate(1) + 1;
        } else if matches!(i.mnemonic(), Mnemonic::Lea | Mnemonic::Mov) && i.op0_register() == Register::R10 {
            aligned = 1;
        }
        let entry = word.map(|w| w & 31);
        let kept = word.is_some_and(|w| area::STACK_ENTRY.contains(&(w & !31)));
        match i.mnemonic() {
            Mnemonic::Xor if r10 && word.is_some() => limit = 0x1_0000 | if kept || entry == Some(8) { 1 << 32 } else { 0 },
            Mnemonic::Cmp if r10 && word.is_none() && i.op1_kind() != OpKind::Register => limit |= i.immediate(1),
            Mnemonic::Cmp if word.is_some_and(|w| !(area::SHARED..area::KERNEL_TLB).contains(&w)) => {
                limit = if entry == Some(8) { 1 << 32 } else { 0 }
            }
            Mnemonic::Add if r10 && entry == Some(16) => {
                let a = Allowed { write: limit >> 32 != 0, size: 4096 - (limit & 0xffff), page: false };
                rule!(limit & 0x1_0000 != 0 && a.size >= 1, "a check without its compare at {:#x}", i.ip());
                allowed = Some(a);
                back.insert(i.next_ip(), a);
            }
            Mnemonic::Mov if r10 && entry == Some(16) => {
                let a = Allowed { write: limit >> 32 != 0, size: 0, page: true };
                allowed = Some(a);
                back.insert(i.next_ip(), a);
            }
            _ => {}
        }
        let changed: Vec<Register> =
            used.used_registers().iter().filter(|r| writes(r.access())).map(|r| r.register().full_register()).collect();
        groups.step(i, &changed, allowed);
        if allowed.is_some() && i.memory_base() == Register::R10 {
            // An access through the kept entry has a point at itself.
            let through = all.iter().take_while(|b| b.ip() < i.ip()).filter(|b| b.op0_register() == Register::R10).last();
            let kept = through.and_then(area_word).is_some_and(|w| area::STACK_ENTRY.contains(&(w & !31)));
            rule!(!kept || point(i.ip()).is_some_and(|p| u64::from(p.host) <= i.ip()), "no point for the stack access at {:#x}", i.ip());
        }
    }
    rule!(ends, "it runs off its end");
    groups.covered
}

/// Follows the host's flags through the block: wherever the generator relies on them for the guest's, no way there has
/// an instruction of its own that changed them after something last put the guest's there.
pub fn check_flags(unit: &Unit, trace: &Trace) {
    let all: Vec<Instruction> = Decoder::with_ip(64, &unit.code, 0, DecoderOptions::NONE).into_iter().collect();
    let six = RflagsBits::OF | RflagsBits::SF | RflagsBits::ZF | RflagsBits::AF | RflagsBits::PF | RflagsBits::CF;
    // Whether they are the guest's: on the way from the instruction before, `None` where that goes elsewhere, and by jumps from
    // before. An exit's jumps lead to its landing here.
    let mut before = Some(true);
    let mut jumps: BTreeMap<u64, bool> = BTreeMap::new();
    let mut found: BTreeMap<u64, bool> = BTreeMap::new();
    for i in &all {
        let at = i.ip();
        if trace.given.contains(&at) {
            before = Some(true);
        }
        let Some(guests) = [before, jumps.get(&at).copied()].into_iter().flatten().reduce(|a, b| a && b) else { continue };
        found.insert(at, guests);
        let listing = || all.iter().map(|i| format!("{:#06x} {i:?}\n", i.ip())).collect::<String>();
        assert!(guests || !trace.needed.contains(&at), "the flags aren't the guest's at {at:#x}\n{trace:x?}\n{}", listing());
        let after = guests && i.rflags_modified() & six == 0;
        if i.is_call_near() || i.is_jmp_short_or_near() || i.is_jcc_short_or_near() || i.is_jcx_short() {
            let to = i.near_branch64();
            if to > at {
                jumps.entry(to).and_modify(|g| *g &= guests).or_insert(guests);
            } else {
                let there = found.get(&to).copied().unwrap_or(false) || trace.given.contains(&to);
                assert!(guests || !there, "a jump from {at:#x} back to {to:#x} loses the flags\n{trace:x?}\n{}", listing());
            }
        }
        before = match i.flow_control() {
            FlowControl::Next | FlowControl::ConditionalBranch => Some(after),
            FlowControl::IndirectCall => match area_word(i) {
                Some(area::stub::MISS) => Some(false),
                Some(area::stub::POLL | area::stub::X87) => Some(guests),
                _ => None,
            },
            _ => None,
        };
    }
}
