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

/// Panics with the block when a rule is broken.
pub fn check(unit: &Unit, key: &Key) {
    let all: Vec<Instruction> = Decoder::with_ip(64, &unit.code, 0, DecoderOptions::NONE).into_iter().collect();
    let listing = || all.iter().map(|i| format!("{:#06x} {i:?}\n", i.ip())).collect::<String>();
    let starts: BTreeMap<u64, usize> = all.iter().enumerate().map(|(n, i)| (i.ip(), n)).collect();
    macro_rules! rule {
        ($ok:expr, $($why:tt)*) => { assert!($ok, "{}\n{:?}\n{:02x?}\n{}", format!($($why)*), key, unit.code, listing()) };
    }
    rule!(all.iter().all(|i| !i.is_invalid()), "an instruction that isn't one");

    // The outer entry goes on to the block's start by falling through, whatever it leaves for on the way.
    let start = u64::from(unit.start);
    rule!(start % 16 == 0 && starts.contains_key(&start), "it starts at {start:#x}");
    rule!(unit.outer.is_some() || start == 0, "something before a block that has no outer entry");
    rule!(unit.points.iter().all(|p| p.host >= unit.start), "a point before the block's start");
    // Up to the outer entry nothing is ever run.
    let mut padding = 0;
    if let Some(outer) = unit.outer {
        padding = starts.get(&outer.into()).copied().unwrap_or(usize::MAX);
        rule!(padding < 16 && all[..padding].iter().all(|i| i.mnemonic() == Mnemonic::Int3), "padding that isn't");
        let mut at = padding;
        while all[at].ip() < start {
            let i = &all[at];
            rule!(i.is_jcx_short() || i.flow_control() == FlowControl::Next, "the outer entry doesn't fall through at {:#x}", i.ip());
            at = if i.is_jcx_short() { starts.get(&i.near_branch64()).copied().unwrap_or(0) } else { at + 1 };
            rule!(at > padding, "the outer entry goes back at {:#x}", i.ip());
        }
        rule!(all[at].ip() == start, "the outer entry goes past the start");
    }

    // Exits: a displacement that can be patched, and a landing that asks for the exit's link.
    for (n, exit) in unit.exits.iter().enumerate() {
        rule!(exit.at % 4 == 0, "exit {n} can't be patched");
        let jump = all.iter().find(|i| i.next_ip() == u64::from(exit.at) + 4);
        rule!(jump.is_some_and(|i| i.is_jmp_near() || i.is_jcc_near() || i.is_call_near()), "exit {n} isn't a jump's displacement");
        let landing = jump.and_then(|i| starts.get(&i.near_branch64())).copied().unwrap_or(usize::MAX);
        rule!(landing + 2 < all.len(), "exit {n} has no landing");
        let (target, number, call) = (&all[landing], &all[landing + 1], &all[landing + 2]);
        rule!(target.op0_register().full_register() == Register::R11 && target.immediate(1) == exit.target, "exit {n}'s target");
        rule!(number.op0_register() == Register::R10D && number.immediate(1) == n as u64, "exit {n}'s number");
        rule!(call.mnemonic() == Mnemonic::Call && area_word(call) == Some(area::stub::EXIT), "exit {n}'s call");
        let same = exit.target & !4095 == key.pc & !4095;
        rule!(same || exit.kind == ExitKind::OtherPage, "exit {n} leaves the page");
    }

    // No loop without a poll: every way on without one goes up in the page. Not the one behind a returned call: the
    // callee's `ret` polled.
    let polls = all.iter().any(|i| area_word(i) == Some(area::REQUEST));
    for (n, exit) in unit.exits.iter().enumerate() {
        let before = all.iter().take_while(|i| i.next_ip() < u64::from(exit.at) + 4).filter(|i| i.mnemonic() != Mnemonic::Nop).last();
        let returned = before.and_then(area_word) == Some(area::SPILL);
        let up = exit.target > key.pc && exit.target & !4095 == key.pc & !4095;
        rule!(polls || returned || up, "exit {n} needs a poll");
    }

    // Points, in order.
    rule!(unit.points.is_sorted_by_key(|p| p.host), "points out of order");
    let point = |at: u64| unit.points.iter().rev().find(|p| u64::from(p.host) <= at);

    let mut info = InstructionInfoFactory::new();
    let mut allowed: Option<Allowed> = None;
    let mut limit = 0;
    // What the address in r10 was found to be a multiple of.
    let mut aligned = 1;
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
    for i in &all[padding..] {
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
                        area::stub::IRET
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
            rule!(m.base() == Register::R10 && m.index() == Register::None, "guest memory by another way at {:#x}", i.ip());
            let size = m.memory_size().size() as u64;
            let ok = match allowed {
                None => false,
                Some(a) if a.page => (!writes(m.access()) || a.write) && at as u64 + size <= 4096,
                Some(a) => (!writes(m.access()) || a.write) && at == 0 && size <= a.size,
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
            Mnemonic::Cmp if word.is_some_and(|w| w >= area::KERNEL_TLB) => limit = if entry == Some(8) { 1 << 32 } else { 0 },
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
        if allowed.is_some() && i.memory_base() == Register::R10 {
            // An access through the kept entry has a point at itself.
            let through = all.iter().take_while(|b| b.ip() < i.ip()).filter(|b| b.op0_register() == Register::R10).last();
            let kept = through.and_then(area_word).is_some_and(|w| area::STACK_ENTRY.contains(&(w & !31)));
            rule!(!kept || point(i.ip()).is_some_and(|p| u64::from(p.host) <= i.ip()), "no point for the stack access at {:#x}", i.ip());
        }
    }
    rule!(ends, "it runs off its end");
}

/// Follows the host's flags through the block: wherever the generator relies on them for the guest's, no way there has
/// an instruction of its own that changed them after something last put the guest's there.
pub fn check_flags(unit: &Unit, trace: &Trace) {
    let all: Vec<Instruction> = Decoder::with_ip(64, &unit.code, 0, DecoderOptions::NONE).into_iter().collect();
    let six = RflagsBits::OF | RflagsBits::SF | RflagsBits::ZF | RflagsBits::AF | RflagsBits::PF | RflagsBits::CF;
    // Whether they are the guest's: on the way from the instruction before, `None` where that goes elsewhere, and by jumps from
    // before. An exit's jumps lead to its landing here. At both entries they are.
    let mut before = Some(true);
    let mut jumps: BTreeMap<u64, bool> = BTreeMap::new();
    let mut found: BTreeMap<u64, bool> = BTreeMap::new();
    for i in &all {
        let at = i.ip();
        if trace.given.contains(&at) || unit.outer.is_some_and(|outer| at == u64::from(outer)) {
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
