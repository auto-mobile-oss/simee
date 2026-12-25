//! For the lab only: every block counts its own runs, and [`report`] works out what the runs' checks had in common.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::alu::Kind;
use crate::emit::{Address, Rm};
use crate::flow::Flow;
use crate::group::{Group, Used, Which, groups, used};
use crate::regs::{SCRATCH, SCRATCH2};
use crate::{Counts, Decoded, Gen};

/// A range that the block has checked, from what a register holds at the block's end.
#[derive(Clone, Copy, Debug)]
struct Left {
    reg: u8,
    stack: bool,
    lo: i64,
    hi: i64,
    write: bool,
}

#[derive(Debug)]
pub(crate) struct Record {
    /// Runs, and conditional branches not taken.
    ran: &'static [AtomicU64; 2],
    pc: u64,
    mode: u32,
    all: Vec<Used>,
    left: Vec<Left>,
    /// Where it goes: taken, or always, and else.
    to: [Option<u64>; 2],
    kept: Counts,
    insns: u32,
    length: u32,
}

/// A record of every block, which is too many for Android: its emulator has 15 s to end.
static WANTED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("EMU_X86_LAB").is_some());
static ALL: Mutex<Vec<Record>> = Mutex::new(Vec::new());

impl Gen<'_> {
    fn lab_count(&mut self, word: &'static AtomicU64) {
        let at = Rm::at(SCRATCH2, 0);
        self.asm.constant(SCRATCH2, std::ptr::from_ref(word) as u64);
        self.asm.load(SCRATCH, at, 8);
        self.asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: None, disp: 1 }, 8);
        self.asm.store(at, SCRATCH);
    }

    pub fn lab_block(&mut self, block: &[Decoded]) {
        if !self.host.count || !*WANTED {
            return;
        }
        let ran: &'static [AtomicU64; 2] = Box::leak(Box::default());
        self.lab_count(&ran[0]);
        let (all, end) = used(block);
        let mut left = Vec::new();
        for g in groups(&all, 4096, true, false) {
            let Some(root) = g.root.filter(|r| r.index.is_none() && r.segment.is_none()) else { continue };
            for (reg, v) in end.now.iter().enumerate() {
                if root.base == Some(v.root) {
                    let (lo, hi) = (g.lo.wrapping_sub(v.plus), g.hi.wrapping_sub(v.plus));
                    left.push(Left { reg: reg as u8, stack: g.which == Which::Stack, lo, hi, write: g.write });
                }
            }
        }
        let last = block.last().expect("a block has an instruction");
        let next = last.insn.next_pc();
        let to = match last.shape.kind {
            Kind::Flow(Flow::Jump(t) | Flow::Call(t)) => [Some(t), None],
            Kind::Flow(Flow::Branch(_, t)) => [Some(t), Some(next)],
            Kind::Flow(_) => [None, None],
            _ => [Some(next), None],
        };
        let (pc, mode) = (self.key.pc, self.key.mode.0);
        self.lab = Some(Record { ran, pc, mode, all, left, to, kept: Counts::default(), insns: block.len() as u32, length: 0 });
    }

    pub fn lab_not_taken(&mut self) {
        if let Some(r) = &self.lab {
            let word = &r.ran[1];
            self.lab_count(word);
        }
    }

    pub fn lab_done(&mut self, before: &Counts) {
        if let Some(mut r) = self.lab.take() {
            let (a, b) = (&*self.counts, before);
            r.kept = Counts {
                saved: a.saved - b.saved,
                recoverable: a.recoverable - b.recoverable,
                recomputed: a.recomputed - b.recomputed,
                restored: a.restored - b.restored,
                flagless: a.flagless - b.flagless,
                ..Counts::default()
            };
            r.length = self.asm.here();
            ALL.lock().unwrap_or_else(PoisonError::into_inner).push(r);
        }
    }
}

#[derive(Default)]
struct Sums(BTreeMap<String, u64>);

impl Sums {
    fn add(&mut self, name: impl Into<String>, by: u64) {
        *self.0.entry(name.into()).or_default() += by;
    }
}

/// 1 to 4 as they are, then by powers of two.
fn bin(n: usize) -> &'static str {
    match n {
        0 => "00",
        1 => "01",
        2 => "02",
        3 => "03",
        4 => "04",
        5..=8 => "05 to 08",
        9..=16 => "09 to 16",
        _ => "17 on",
    }
}

fn name(which: Which) -> &'static str {
    match which {
        Which::Table => "table",
        Which::Stack => "stack",
        Which::Fixed => "fixed",
        Which::Bit => "bit",
    }
}

/// How many checks could be made at one time, each when its address is known and before its first access: the fewest such times.
fn batches(all: &[Used], of: &[&Group]) -> Vec<usize> {
    let mut spans: Vec<(u16, u16)> = of
        .iter()
        .map(|g| {
            let first = &all[usize::from(g.members[0])];
            (first.from.min(first.at), first.at)
        })
        .collect();
    spans.sort_by_key(|s| s.1);
    let mut sizes = Vec::new();
    while let Some(&(_, at)) = spans.first() {
        let before = spans.len();
        spans.retain(|(from, _)| *from > at);
        sizes.push(before - spans.len());
    }
    sizes
}

fn count(s: &mut Sums, r: &Record, n: u64) {
    s.add("0 blocks begun", n);
    s.add("0 instructions", n * u64::from(r.insns));
    let k = &r.kept;
    for (what, by) in [
        ("saved", k.saved),
        ("recoverable", k.recoverable),
        ("recomputed", k.recomputed),
        ("restored", k.restored),
        ("flagless polls", k.flagless),
    ] {
        s.add(format!("0 flags {what}"), n * by);
    }
    for u in &r.all {
        let w = name(u.which);
        s.add(format!("1 {w}: {}", if u.write { "writes" } else { "reads" }), n);
        if u.locked {
            s.add(format!("1 {w}: locked"), n);
        }
        if u.which == Which::Table {
            let Some(root) = u.root else {
                s.add("1 table: 32-bit address", n);
                continue;
            };
            let kind = match (root.base, root.index, root.segment) {
                (_, _, Some(_)) => "off fs or gs",
                (Some(4), None, _) => "at a known distance from rsp",
                (_, Some(_), _) => "with an index",
                _ => "off one register",
            };
            s.add(format!("1 table: {kind}"), n);
            s.add(format!("1 table: address known {}", if u.from == 0 { "at the block's start" } else { "later" }), n);
        }
    }
    for limit in [64, 512, 4096] {
        for early in [false, true] {
            let all = groups(&r.all, limit, early, false);
            let title = format!("2 within {limit:4}, {}", if early { "write tag early" } else { "as they come  " });
            for g in &all {
                let w = name(g.which);
                s.add(format!("{title}: {w} checks left"), n);
                let first = &r.all[usize::from(g.members[0])];
                let span = (g.hi - g.lo) as u64 - u64::from(first.size);
                s.add(format!("{title}: {w} extra bytes / 4096 (expected straddles)"), n * span);
                if early && g.write && !first.write {
                    s.add(format!("{title}: {w} begins with a read, writes later"), n);
                }
                if early && limit == 512 && matches!(g.which, Which::Table | Which::Stack) {
                    s.add(format!("3 {w} group of {}: groups", bin(g.members.len())), n);
                    s.add(format!("3 {w} group of {}: accesses", bin(g.members.len())), n * g.members.len() as u64);
                    // Does r10 still have the last one's address?
                    for m in g.members.windows(2) {
                        let still = m[1] == m[0] + 1 && r.all[usize::from(m[1])].clean;
                        s.add(format!("3 {w}: later members {}", if still { "with r10 as it was" } else { "after another use of r10" }), n);
                    }
                }
            }
            if early && limit == 512 {
                let table: Vec<&Group> = all.iter().filter(|g| g.which == Which::Table).collect();
                let stack = all.iter().filter(|g| g.which == Which::Stack).count();
                s.add(format!("4 blocks with {} table groups", bin(table.len())), n);
                s.add(format!("4 blocks with {} stack groups", bin(stack)), n);
                let start = table.iter().filter(|g| r.all[usize::from(g.members[0])].from == 0).count();
                s.add(format!("4 blocks with {} table groups known at the start", bin(start)), n);
                for b in batches(&r.all, &table) {
                    s.add(format!("4 batches of {} table groups: batches", bin(b)), n);
                    s.add(format!("4 batches of {} table groups: groups", bin(b)), n * b as u64);
                }
            }
        }
    }
    for g in groups(&r.all, 512, true, true) {
        s.add(format!("2 within  512, write tag early, rsp's with others of its frame: {} checks left", name(g.which)), n);
    }
    let table = r.all.iter().filter(|u| u.which == Which::Table).count();
    let stack = r.all.iter().filter(|u| u.which == Which::Stack).count();
    s.add(format!("4 blocks with {} table checks now", bin(table)), n);
    s.add(format!("4 blocks with {} stack checks now", bin(stack)), n);
    for (i, u) in r.all.iter().enumerate() {
        let w = name(u.which);
        let before = r.all[..i].iter().filter(|b| b.root.is_some() && b.root == u.root);
        let covers = |b: &Used| b.off <= u.off && b.off + i64::from(b.size) >= u.off + i64::from(u.size);
        if u.root.is_some() && before.clone().any(|b| b.which == u.which && covers(b)) {
            s.add(format!("5 {w}: bytes an earlier access of the block had"), n);
        }
        // An access off rbp or another register in the frame.
        if u.which == Which::Table && before.clone().any(|b| b.which == Which::Stack && (b.off - u.off).unsigned_abs() < 512) {
            s.add("5 table: within 512 of an earlier stack check of the block", n);
        }
    }
}

/// What the target's checks could take over from the block before.
fn link(s: &mut Sums, from: &Record, to: &Record, n: u64) {
    for g in groups(&to.all, 512, true, false) {
        let Some(root) = g.root.filter(|r| r.index.is_none() && r.segment.is_none() && r.epoch == 0) else { continue };
        let Some(reg) = root.base.filter(|b| *b < 16) else { continue };
        let w = name(g.which);
        let same = from.left.iter().filter(|l| u16::from(l.reg) == reg && l.stack == (g.which == Which::Stack));
        let members = g.members.len() as u64;
        s.add(format!("6 link: {w} groups off a register of the start"), n);
        if same.clone().any(|l| l.lo <= g.lo && l.hi >= g.hi && (l.write || !g.write)) {
            s.add(format!("6 link: {w} groups inside what the block before had checked"), n);
            s.add(format!("6 link: {w} accesses inside what the block before had checked"), n * members);
        }
        if same.clone().any(|l| l.hi.max(g.hi) - l.lo.min(g.lo) <= 512) {
            s.add(format!("6 link: {w} groups within 512 of what the block before had checked"), n);
        }
    }
}

/// Over every block translated so far.
pub fn report() -> String {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    let mut s = Sums::default();
    let last: HashMap<(u64, u32), &Record> = all.iter().map(|r| ((r.pc, r.mode), r)).collect();
    for r in all.iter() {
        let n = r.ran[0].load(Ordering::Relaxed);
        s.add("0 blocks translated", 1);
        s.add("0 bytes of them, with the counting", r.length.into());
        // The emulator has 15 s to end. A block that ran a few times has no weight, and there are a great many.
        if n < 500 {
            s.add("0 blocks begun of those that ran under 500 times, which aren't looked at", n);
            continue;
        }
        count(&mut s, r, n);
        let not = r.ran[1].load(Ordering::Relaxed).min(n);
        for (to, n) in [(r.to[0], n - not), (r.to[1], not)] {
            if let Some(to) = to.and_then(|to| last.get(&(to, r.mode))) {
                s.add("6 link: goes over links", n);
                link(&mut s, r, to, n);
            }
        }
    }
    let mut text = String::from("lab\n");
    for (name, n) in s.0 {
        let _ = writeln!(text, "{n:>16} {name}");
    }
    text
}
