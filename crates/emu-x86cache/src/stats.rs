//! TEMPORARY, never to land: why blocks are translated again, how often each runs, and what looking one up costs.
#![allow(missing_docs, clippy::all, clippy::pedantic)]
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

macro_rules! names {
    ($which:ident, $n:ident: $($name:ident = $text:literal,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum $which { $($name,)* }
        pub const $n: &[&str] = &[$($text,)*];
    };
}

names! { T, TIMERS:
    Find = "find: the table, no lock",
    Point = "point: the guest instruction of a host offset",
    BlockAt = "block_at: whose exit",
    StillHas = "still_has",
    Number = "page number for the jump cache",
    Enter = "set_page and set_jump",
    Link = "link",
    Refused = "is the next one the interpreter's?",
    Place = "the page RIP is in",
    Make = "make: a translation, everything",
    Watch = "  watch and settle",
    Generate = "  read and generate",
    Publish = "  publish",
    Retire = "  retire",
    Evict = "  evict, everybody stopped",
    ClearOut = "    clear_out: lists and patches",
    Used = "    clear_out: used_lines and unmark",
    Forget = "    clear_out: make_forget",
    Written = "written: a store to a marked line",
    Interpret = "the interpreter's instruction",
    Fill = "fill: a walk, or the bus's TLB, and insert",
    Run = "Area::run, with translated code",
    Idle = "hlt",
}
const TN: usize = TIMERS.len();
static TIMED: [[AtomicU64; 3]; TN] = [const { [const { AtomicU64::new(0) }; 3] }; TN];

fn add(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Relaxed);
}

pub struct Timing(T, Option<Instant>);
impl Drop for Timing {
    fn drop(&mut self) {
        if let Some(at) = self.1 {
            let t = &TIMED[self.0 as usize];
            add(&t[1], 1);
            add(&t[2], at.elapsed().as_nanos() as u64);
        }
    }
}
/// Counts, and times one in `every`.
pub fn time(t: T, every: u64) -> Timing {
    let n = TIMED[t as usize][0].fetch_add(1, Relaxed);
    Timing(t, n.is_multiple_of(every).then(Instant::now))
}
/// What timing nothing says it takes.
static OVERHEAD: LazyLock<f64> = LazyLock::new(|| {
    (0..100_000)
        .map(|_| {
            let at = Instant::now();
            at.elapsed().as_nanos() as f64
        })
        .sum::<f64>()
        / 1e5
});

names! { From, FROM:
    Start = "something else",
    Asked = "the interpreter ran what a block ended before",
    Missed = "the interpreter ran a block's access",
    Alone = "the interpreter ran one that no block begins with",
    Exit = "an exit that isn't linked",
    Indirect = "an indirect jump or a return, not in the jump cache",
    Request = "a request",
    Raised = "an exception",
}
names! { Got, GOT:
    Found = "found",
    Known = "the interpreter's, known",
    Made = "translated",
    Never = "the interpreter's, now known",
    NotNow = "not now",
    Nothing = "no page",
}
static CAME: AtomicUsize = AtomicUsize::new(0);
static LOOKED: [[AtomicU64; 6]; 8] = [const { [const { AtomicU64::new(0) }; 6] }; 8];
pub fn came(f: From) {
    CAME.store(f as usize, Relaxed);
}
pub fn got(g: Got) {
    add(&LOOKED[CAME.load(Relaxed)][g as usize], 1);
}

names! { L, LINKS:
    New = "linked, the first time",
    Again = "linked again, after its target went",
    Same = "linked already",
    Elsewhere = "linked already, to another block",
    FromDead = "no: the block it is in is gone",
    ToDead = "no: the target is gone",
    OtherFrame = "no: the page is another now",
    OtherMode = "no: another mode",
    NoOuter = "no: the target has no outer entry",
    Broken = "no: something else",
}
static LINKED: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
pub fn linked(l: L) {
    add(&LINKED[l as usize], 1);
}

names! { J, JUMPS:
    New = "never there: nothing in its place",
    Other = "another address in its place, and it was never there",
    OtherSeen = "another address in its place, which pushed it out",
    Mode = "there for another mode",
    Store = "was there: a store to code emptied all",
    Retire = "was there: retire emptied all",
    Evict = "was there: an eviction emptied all",
    View = "was there: the view went to another process",
    FlushNotGlobal = "was there: CR3 written, no PCID kept",
    FlushPcid = "was there: a PCID flushed",
    FlushAll = "was there: everything flushed",
    Page = "was there: invlpg",
    Local = "was there: the kernel's entries that aren't global",
    Number = "was there: its page got another number",
}
static JUMPED: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
/// By cause, how often the jump caches were emptied.
static EMPTIED: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
pub static JUMP_HITS: AtomicU64 = AtomicU64::new(0);
pub fn jumped(j: usize) {
    add(&JUMPED[j], 1);
}
pub fn emptied(j: usize) {
    add(&EMPTIED[j], 1);
}
/// Who had the jump caches forgotten last: a [`J`].
pub static FORGOT: AtomicUsize = AtomicUsize::new(J::Store as usize);
pub static FORGETS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
pub fn forgets(j: J) {
    FORGOT.store(j as usize, Relaxed);
    add(&FORGETS[j as usize], 1);
}

names! { Class, CLASSES:
    New = "new code",
    SameEvicted = "same place, address, mode, bytes: evicted",
    SameRetired = "same place, address, mode, bytes: retired",
    SameStore = "same place, address, mode, bytes: a store to its line",
    OtherVaAlive = "same place, mode, bytes at another address, that one still there",
    OtherVaGone = "same place, mode, bytes at another address, that one gone",
    OtherMode = "same place and bytes in another mode",
    Changed = "same place, other bytes now",
    CopySame = "another copy in RAM, same address and mode",
    CopyOther = "another copy in RAM, another address or mode",
}
const CN: usize = CLASSES.len();
names! { Waste, WASTES:
    Never = "the interpreter's: no block",
    Changed = "refused: its page was written, or lost a mark",
    Full = "made again: the cache was full",
    Raced = "there already",
    NoBytes = "no bytes to read",
}
static WASTED: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];
pub fn wasted(w: Waste, ns: u64) {
    add(&WASTED[w as usize][0], 1);
    add(&WASTED[w as usize][1], ns);
}
pub static MODES: AtomicU32 = AtomicU32::new(0);

/// How often each block ran, by its number: generated code counts here.
const MOST: usize = 1 << 24;
static RUNS: LazyLock<Box<[AtomicU32]>> = LazyLock::new(|| (0..MOST).map(|_| AtomicU32::new(0)).collect());
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// The number and the counter's address for the next block.
pub fn attempt() -> u64 {
    let n = NEXT.load(Relaxed).min(MOST - 1);
    &raw const RUNS[n] as u64
}

#[derive(Clone, Copy)]
pub struct Block {
    pc: u64,
    place: u64,
    hash: u64,
    ns: u32,
    instructions: u16,
    source: u16,
    host: u32,
    class: u8,
    gone: u8,
    parts: [u8; PARTS.len()],
}
/// What of a block depends on its address, and how it ends.
pub const PARTS: [&str; 10] = [
    "accesses relative to RIP",
    "lea relative to RIP",
    "calls",
    "of those, indirect",
    "returns",
    "indirect jumps",
    "jumps and calls to another page",
    "conditional branches with a way to another page",
    "goes on in another page",
    "exits",
];
#[derive(Default)]
struct All {
    blocks: Vec<Block>,
    /// The cache's number of a block to ours.
    numbers: HashMap<u32, u32>,
    by_key: HashMap<(u64, u64), u32>,
    by_code: HashMap<(u64, u32, u64), Vec<u32>>,
    by_bytes: HashMap<(u64, u64), u32>,
    places: HashSet<u64>,
    copies: HashSet<(u64, u32, u64)>,
    hashes: HashSet<(u64, u64)>,
    modes: HashMap<u32, u64>,
    next: Option<(u64, u16, [u8; PARTS.len()])>,
    going: u8,
}
static ALL: LazyLock<Mutex<All>> = LazyLock::new(Mutex::default);
fn all() -> MutexGuard<'static, All> {
    ALL.lock().unwrap_or_else(PoisonError::into_inner)
}
/// What the next block is made of.
pub fn source(bytes: &[u8], instructions: u64, parts: [u8; PARTS.len()]) {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    all().next = Some((hash, instructions as u16, parts));
}
pub fn going(class: Class) {
    all().going = class as u8;
}
pub fn added(pc: u64, place: u64, id: u32, source: u16, host: u32) {
    let mut g = all();
    let a = &mut *g;
    let (hash, instructions, parts) = a.next.take().unwrap_or_default();
    let n = a.blocks.len() as u32;
    let at = place >> 24 << 12 | pc & 0xfff;
    let mode = place as u32 & 0xff_ffff;
    let class = if let Some(&was) = a.by_key.get(&(pc, place)) {
        let was = a.blocks[was as usize];
        if was.hash == hash { was.gone } else { Class::Changed as u8 }
    } else if let Some(others) = a.by_code.get(&(at, mode, hash)) {
        let there = others.iter().any(|&o| a.blocks[o as usize].gone == 0);
        if there { Class::OtherVaAlive as u8 } else { Class::OtherVaGone as u8 }
    } else if let Some(&was) = a.by_bytes.get(&(at, hash)) {
        *a.modes.entry(a.blocks[was as usize].place as u32 & 0xff_ffff ^ mode).or_default() += 1;
        Class::OtherMode as u8
    } else if a.places.contains(&at) {
        Class::Changed as u8
    } else if a.copies.contains(&(pc, mode, hash)) {
        Class::CopySame as u8
    } else if a.hashes.contains(&(pc & 0xfff, hash)) {
        Class::CopyOther as u8
    } else {
        Class::New as u8
    };
    a.blocks.push(Block { pc, place, hash, ns: 0, instructions, source, host, class, gone: 0, parts });
    a.numbers.insert(id, n);
    a.by_key.insert((pc, place), n);
    a.by_code.entry((at, mode, hash)).or_default().push(n);
    a.by_bytes.insert((at, hash), n);
    a.places.insert(at);
    a.copies.insert((pc, mode, hash));
    a.hashes.insert((pc & 0xfff, hash));
    NEXT.store(a.blocks.len(), Relaxed);
}
/// What the last block that was added took, from the lookup that didn't find it on.
pub fn cost(ns: u64) {
    if let Some(b) = all().blocks.last_mut() {
        b.ns = ns as u32;
    }
}
pub fn removed(id: u32) {
    let mut g = all();
    let a = &mut *g;
    if let Some(n) = a.numbers.remove(&id) {
        a.blocks[n as usize].gone = a.going;
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// Every table so far. `by_place` takes a while.
pub fn print(when: &str, start: Instant, by_place: bool) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    while BUSY.swap(true, Relaxed) {
        if !by_place {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let p = |s: String| eprintln!("cache2 {when}: {s}");
    let idle = TIMED[T::Idle as usize][2].load(Relaxed);
    let wall = start.elapsed();
    let busy = wall.saturating_sub(Duration::from_nanos(idle));
    p(format!("wall {:.1} s, vCPU busy {:.1} s; timing nothing says {:.1} ns", wall.as_secs_f64(), busy.as_secs_f64(), *OVERHEAD));
    p("| what | times | timed | ns each | s | % of busy |".into());
    for (name, t) in TIMERS.iter().zip(&TIMED) {
        let [n, timed, ns] = t.each_ref().map(|c| c.load(Relaxed));
        if timed > 0 {
            let each = (ns as f64 / timed as f64 - *OVERHEAD).max(0.0);
            let s = each * n as f64 / 1e9;
            p(format!("| {name} | {n} | {timed} | {each:.1} | {s:.2} | {:.2} |", 100.0 * s / busy.as_secs_f64()));
        }
    }
    p(format!("| lookups after | {} |", GOT.join(" | ")));
    for (name, row) in FROM.iter().zip(&LOOKED) {
        p(format!("| {name} | {} |", row.each_ref().map(|c| c.load(Relaxed).to_string()).join(" | ")));
    }
    for (name, n) in LINKS.iter().zip(&LINKED) {
        p(format!("link: {name} {}", n.load(Relaxed)));
    }
    p(format!("jump cache hits {}", JUMP_HITS.load(Relaxed)));
    for (i, name) in JUMPS.iter().enumerate() {
        let [a, b, c] = [&JUMPED[i], &EMPTIED[i], &FORGETS[i]].map(|c| c.load(Relaxed));
        p(format!("jump cache miss: {name} {a} (emptied {b} times, asked for {c})"));
    }
    for (name, w) in WASTES.iter().zip(&WASTED) {
        p(format!("wasted: {name} {} in {:.0} ms", w[0].load(Relaxed), ms(w[1].load(Relaxed))));
    }

    let a = all();
    let runs = |n: usize| u64::from(RUNS[n.min(MOST - 1)].load(Relaxed));
    let count = a.blocks.len();
    let total_ns: u64 = a.blocks.iter().map(|b| u64::from(b.ns)).sum();
    p(format!(
        "{count} blocks in {:.0} ms; {} places, {} with their mode and bytes, {} contents; guest bytes {} instructions {} host bytes {}",
        ms(total_ns),
        a.places.len(),
        a.by_code.len(),
        a.hashes.len(),
        a.blocks.iter().map(|b| u64::from(b.source)).sum::<u64>(),
        a.blocks.iter().map(|b| u64::from(b.instructions)).sum::<u64>(),
        a.blocks.iter().map(|b| u64::from(b.host)).sum::<u64>(),
    ));
    let mut classes = [[0u64; 6]; CN];
    let mut buckets = [[0u64; 6]; 34];
    // Blocks and time saved, and what is interpreted instead, by how many runs come first.
    const AHEAD: [u64; 7] = [1, 2, 4, 8, 16, 32, 64];
    let mut first = [[0u64; 4]; AHEAD.len()];
    for (n, b) in a.blocks.iter().enumerate() {
        let r = runs(n);
        let user = u64::from(b.place >> 2 & 3 == 3);
        let c = &mut classes[usize::from(b.class)];
        for (to, v) in c.iter_mut().zip([1, b.ns.into(), r, u64::from(r <= 1), b.instructions.into(), user]) {
            *to += v;
        }
        let c = &mut buckets[if r == 0 { 0 } else { 1 + (r - 1).checked_ilog2().map_or(0, |l| l as usize + 1) }];
        for (to, v) in c.iter_mut().zip([1, b.ns.into(), r, b.instructions.into(), r * u64::from(b.instructions), user]) {
            *to += v;
        }
        for (f, &ahead) in first.iter_mut().zip(&AHEAD) {
            let saved = r <= ahead;
            for (to, v) in f.iter_mut().zip([
                u64::from(saved),
                if saved { b.ns.into() } else { 0 },
                r.min(ahead),
                r.min(ahead) * u64::from(b.instructions),
            ]) {
                *to += v;
            }
        }
    }
    p("| why it was translated | blocks | % | ms | runs | ran at most once | instructions | user |".into());
    for (name, [n, ns, r, once, i, user]) in CLASSES.iter().zip(classes) {
        p(format!("| {name} | {n} | {:.1} | {:.0} | {r} | {once} | {i} | {user} |", 100.0 * n as f64 / count.max(1) as f64, ms(ns)));
    }
    let mut modes: Vec<_> = a.modes.iter().map(|(m, n)| (*n, *m)).collect();
    modes.sort_unstable();
    for (n, m) in modes.iter().rev().take(6) {
        p(format!("another mode, by {m:#x}: {n}"));
    }
    p("| runs, at most | blocks | % | ms | runs | instructions | instructions run | user |".into());
    for (i, [n, ns, r, ins, ran, user]) in buckets.into_iter().enumerate().filter(|(_, b)| b[0] > 0) {
        let most = if i == 0 { 0 } else { 1u64 << (i - 1) };
        p(format!("| {most} | {n} | {:.1} | {:.0} | {r} | {ins} | {ran} | {user} |", 100.0 * n as f64 / count.max(1) as f64, ms(ns)));
    }
    let table = |what: &str, rows: &[[u64; 4]]| {
        p(format!("| interpreted first, {what} | blocks not made | ms saved | runs interpreted | instructions interpreted |"));
        for (&ahead, [n, ns, r, i]) in AHEAD.iter().zip(rows) {
            p(format!("| {ahead} | {n} | {:.0} | {r} | {i} |", ms(*ns)));
        }
    };
    table("each block anew", &first);
    // User blocks, all and those that were there at another address; and the kernel's.
    for (what, wanted) in [("user", 0), ("user, at another address", 1), ("kernel", 2)] {
        let mut sums = [[0u64; 2]; PARTS.len()];
        let mut whole = [0u64; 5];
        for (n, b) in a.blocks.iter().enumerate() {
            let user = b.place >> 2 & 3 == 3;
            let other = b.class == Class::OtherVaAlive as u8 || b.class == Class::OtherVaGone as u8;
            if user != (wanted < 2) || wanted == 1 && !other {
                continue;
            }
            let r = runs(n);
            for (to, v) in whole.iter_mut().zip([1, r, b.instructions.into(), r * u64::from(b.instructions), b.host.into()]) {
                *to += v;
            }
            for (to, &part) in sums.iter_mut().zip(&b.parts) {
                to[0] += u64::from(part);
                to[1] += r * u64::from(part);
            }
        }
        let [blocks, runs, i, ran, host] = whole;
        p(format!("parts: {what}: {blocks} blocks, {runs} runs, {i} instructions, {ran} run, {host} host bytes"));
        for (name, [n, ran]) in PARTS.iter().zip(sums) {
            p(format!("parts: | {what} | {name} | {n} | {ran} |"));
        }
    }
    if by_place {
        // The count stays with the place, its mode and bytes, whatever the address, and after the block went.
        let mut first = [[0u64; 4]; AHEAD.len()];
        let mut once = [0u64; 2];
        for blocks in a.by_code.values() {
            let r: u64 = blocks.iter().map(|&n| runs(n as usize)).sum();
            let ns: u64 = blocks.iter().map(|&n| u64::from(a.blocks[n as usize].ns)).sum();
            let i = u64::from(a.blocks[blocks[0] as usize].instructions);
            once[0] += 1;
            once[1] += u64::from(a.blocks[blocks[0] as usize].ns);
            for (f, &ahead) in first.iter_mut().zip(&AHEAD) {
                let saved = r <= ahead;
                for (to, v) in f.iter_mut().zip([
                    if saved { blocks.len() as u64 } else { 0 },
                    if saved { ns } else { 0 },
                    r.min(ahead),
                    r.min(ahead) * i,
                ]) {
                    *to += v;
                }
            }
        }
        table("counted by place", &first);
        p(format!("one block for each place, mode and bytes: {} in {:.0} ms", once[0], ms(once[1])));
        let mut most: Vec<_> = a.by_code.iter().map(|(k, b)| (b.len(), k)).collect();
        most.sort_unstable_by_key(|m| std::cmp::Reverse(m.0));
        for (n, (at, mode, _)) in most.iter().take(12) {
            p(format!("most often translated: {n} times, {at:#x} mode {mode:#x}"));
        }
    }
    drop(a);
    BUSY.store(false, Relaxed);
}
