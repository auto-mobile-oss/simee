//! LAB ONLY (docs/research/x86-stubs-lab/ways.rs): every miss of a first TLB and every indirect jump, as the stubs write them, and
//! what Rust did to the tables in between, in order. A thread of its own runs other tables over them.
//!
//! What is modeled of invalidation: the same calls that change the real tables are records in the same stream. A dropped page (of any
//! size), a flushed PCID (its space's number never comes again), a cleared table and a page that may no longer be written are done to
//! each model when they were done to the real one. A model that holds more than the real table keeps it until such a record names it.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use crate::second::flag;

pub(crate) type Rec = [u64; 2];

/// What a record is: bits 63:60 of its second word.
pub(crate) mod kind {
    /// The address; the access word and the space at 32.
    pub const MISS: u64 = 0;
    /// The guest address; the mode, where it came from at 32 (2 bits) and the low bits of that instruction's address at 34.
    pub const JUMP: u64 = 1;
    /// The page and its flags; the frame's number, the space at 32 and the slot at 43.
    pub const INSERT: u64 = 2;
    pub const CLEAR_ALL: u64 = 3;
    /// The address, with bit 0 for global ones too; the space at 32.
    pub const DROP_PAGE: u64 = 4;
    /// The frame's number.
    pub const READ_ONLY: u64 = 5;
    pub const ALL_READ_ONLY: u64 = 6;
    /// The view; the space at 32.
    pub const VIEW: u64 = 7;
    /// The view; which table: 0 the kernel's, 1 the user's, 2 both.
    pub const CLEAR_FIRST: u64 = 8;
    /// The page and its flags; the space at 32.
    pub const DROP_COPIES: u64 = 9;
    /// The guest address; the mode and the table at 32.
    pub const SET_JUMP: u64 = 10;
    /// The page; the table at 32.
    pub const DROP_JUMPS: u64 = 11;
    /// The table.
    pub const CLEAR_JUMPS: u64 = 12;
    /// The next miss is the last one again.
    pub const AGAIN: u64 = 13;
    /// The slot.
    pub const REMOVE: u64 = 14;
    /// The slot.
    pub const SLOT_READ_ONLY: u64 = 15;
}

const RECS: usize = 1 << 16;

type Buffer = Box<[Rec]>;

#[derive(Debug)]
pub(crate) struct Trace {
    to: SyncSender<(Buffer, usize)>,
    back: Receiver<Buffer>,
    pub buffer: Buffer,
    thread: JoinHandle<String>,
}

impl Trace {
    pub fn new() -> Trace {
        let (to, from) = sync_channel::<(Buffer, usize)>(6);
        let (give, back) = sync_channel(8);
        let new = || vec![[0; 2]; RECS].into_boxed_slice();
        for _ in 0..7 {
            give.send(new()).expect("room for all of them");
        }
        let thread = std::thread::Builder::new()
            .name("x86 models".into())
            .spawn(move || {
                let mut models = Models::new();
                for (buffer, n) in from {
                    for r in &buffer[..n] {
                        models.step(r);
                    }
                    let _ = give.send(buffer);
                }
                models.report()
            })
            .expect("a thread");
        Trace { to, back, buffer: new(), thread }
    }

    /// Hands over the first `n` records, and has room for as many again.
    pub fn hand(&mut self, n: usize) {
        let next = self.back.recv().expect("the models run");
        let full = std::mem::replace(&mut self.buffer, next);
        self.to.send((full, n)).expect("the models run");
    }

    pub fn end(mut self, n: usize) -> String {
        self.hand(n);
        drop(self.to);
        self.thread.join().unwrap_or_else(|_| "the models failed\n".into())
    }
}

#[derive(Default)]
struct Mix(u64);
impl Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("numbers only")
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v.into());
    }
    fn write_u64(&mut self, v: u64) {
        let m = u128::from(self.0 ^ v) * 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835;
        self.0 = (m >> 64) as u64 ^ m as u64;
    }
}
type Map<K, V> = HashMap<K, V, BuildHasherDefault<Mix>>;

const PAGE: u64 = !0xfff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Policy {
    /// The first free way, or each in turn, as the real table does.
    Turn,
    /// Ways are in the order of their last use.
    Lru,
    /// A hit changes places with way 0, and a new one goes there.
    Swap,
}

/// Entries by key, a set after the other. 0 is no key.
struct Ways<V> {
    name: String,
    sets: usize,
    ways: usize,
    policy: Policy,
    at: Vec<(u64, V)>,
    turn: usize,
    hits: [u64; 16],
    misses: u64,
    same: u64,
    last: usize,
}

impl<V: Copy + Default> Ways<V> {
    fn new(sets: usize, ways: usize, policy: Policy) -> Self {
        let name = format!("{sets:>5} sets of {ways} {policy:?}");
        Ways { name, sets, ways, policy, at: vec![(0, V::default()); sets * ways], turn: 0, hits: [0; 16], misses: 0, same: 0, last: 0 }
    }

    fn slots(&mut self, set: usize) -> &mut [(u64, V)] {
        let first = set % self.sets * self.ways;
        &mut self.at[first..first + self.ways]
    }

    fn find(&mut self, set: usize, good: impl Fn(u64, &V) -> bool) -> bool {
        let way = self.slots(set).iter().position(|(k, v)| *k != 0 && good(*k, v));
        let Some(way) = way else {
            self.misses += 1;
            return false;
        };
        self.hits[way] += 1;
        self.same += u64::from(way == self.last);
        self.last = way;
        let policy = self.policy;
        let slots = self.slots(set);
        match policy {
            Policy::Turn => {}
            Policy::Lru => slots[..=way].rotate_right(1),
            Policy::Swap => slots.swap(0, way),
        }
        true
    }

    fn put(&mut self, set: usize, key: u64, value: V) {
        let (ways, policy) = (self.ways, self.policy);
        let next = if policy == Policy::Swap && ways > 1 { 1 + self.turn % (ways - 1) } else { (self.turn + 1) % ways };
        let slots = self.slots(set);
        let there = slots.iter().position(|(k, _)| *k == key);
        let free = there.or_else(|| slots.iter().position(|(k, _)| *k == 0));
        match policy {
            Policy::Turn => {
                slots[free.unwrap_or(next)] = (key, value);
                if free.is_none() {
                    self.turn = next;
                }
            }
            Policy::Lru => {
                let way = free.unwrap_or(ways - 1);
                slots[way] = (key, value);
                slots[..=way].rotate_right(1);
            }
            Policy::Swap => {
                let way = free.unwrap_or(if ways > 1 { next } else { 0 });
                slots[way] = slots[0];
                slots[0] = (key, value);
                self.turn += usize::from(free.is_none());
            }
        }
    }

    fn drop(&mut self, set: usize, goes: impl Fn(u64) -> bool) {
        for s in self.slots(set) {
            if s.0 != 0 && goes(s.0) {
                *s = (0, V::default());
            }
        }
    }

    fn clear(&mut self) {
        self.at.fill((0, V::default()));
    }

    fn line(&self) -> String {
        let hits: u64 = self.hits.iter().sum();
        let all = (hits + self.misses).max(1) as f64;
        let by: Vec<String> = self.hits[..self.ways].iter().map(|h| format!("{:.1}", 100.0 * *h as f64 / all)).collect();
        format!(
            "{:<24} misses {:>10} ({:>6.3}%), hits by way % {}, same way as the last {:.1}%",
            self.name,
            self.misses,
            100.0 * self.misses as f64 / all,
            by.join(" "),
            100.0 * self.same as f64 / hits.max(1) as f64
        )
    }
}

#[derive(Clone, Copy, Default)]
struct Page {
    flags: u64,
    frame: u32,
}

/// Whether an entry allows the access: as the miss stub asks.
fn allows(flags: u64, access: u64) -> bool {
    flags & (access >> 16) & (flag::KERNEL | flag::USER) != 0 && (access & 1 << 16 == 0 || flags & flag::WRITABLE != 0)
}

fn set_of(va: u64, space: u64, sets: usize) -> usize {
    let set = (va >> 12) as usize;
    if va >> 63 == 0 { set ^ (space as usize * 613 % sets) } else { set }
}

const VIEWS: usize = 8;

/// Windows of the stream with the tables as they were, for the bench to run the stubs over.
struct Window {
    path: String,
    next: u64,
    number: u32,
    open: Option<Open>,
}

struct Open {
    slots: Vec<[u64; 4]>,
    jumps: [Vec<(u64, u32)>; 2],
    view: usize,
    space: u64,
    misses: Vec<Rec>,
    taken: Vec<Rec>,
    left: usize,
}

struct Models {
    /// All that was inserted and not dropped, by page and space; a global one under space 0.
    all: Map<u64, Page>,
    by_frame: Map<u32, Vec<u64>>,
    /// The pieces of large pages, by their 2 MiB, and of huge ones by their 1 GiB.
    large: Map<u64, Vec<u64>>,
    huge: Map<u64, Vec<u64>>,
    /// The real second table, slot by slot.
    real: Vec<[u64; 4]>,
    real_hits: [u64; 4],
    real_misses: u64,
    second: Vec<Ways<Page>>,
    /// By table: the kernel's, each view's own, and each view's of both.
    first: Vec<(String, usize, Vec<Ways<bool>>, u64)>,
    jumps: Vec<Ways<u32>>,
    view: usize,
    spaces: [u64; VIEWS],
    again: bool,
    counts: Vec<(&'static str, u64)>,
    kept_in_first: u64,
    /// By the instruction: its last two targets, and how often it was the last, or either.
    sites: Map<u64, [u64; 2]>,
    site_last: [u64; 4],
    site_either: [u64; 4],
    site_all: [u64; 4],
    site_new: [u64; 4],
    window: Option<Window>,
    seen: u64,
}

const COUNTS: [&str; 16] = [
    "misses",
    "jumps",
    "inserts",
    "clears of all",
    "pages dropped",
    "frames made read-only",
    "all made read-only",
    "views selected",
    "first tables cleared",
    "copies dropped",
    "jumps set",
    "pages of jumps dropped",
    "jump tables cleared",
    "misses filled",
    "slots emptied",
    "slots made read-only",
];

const MORE: [&str; 11] = [
    "misses of the kept entry",
    "misses for a write",
    "misses by user code",
    "misses by kernel code that may touch user pages",
    "real hits, upper half, global",
    "real hits, upper half, not global",
    "real hits, lower half, global",
    "real hits, lower half, not global",
    "real misses that something inserted before would allow",
    "misses with the guest's flags in the host's",
    "accesses across a page's end, which nothing below counts",
];

impl Models {
    fn new() -> Models {
        use Policy::{Lru, Swap, Turn};
        let second = [
            (1024, 4, Turn),
            (1024, 4, Lru),
            (1024, 4, Swap),
            (512, 8, Turn),
            (512, 8, Lru),
            (2048, 2, Turn),
            (2048, 2, Lru),
            (4096, 1, Turn),
            (512, 4, Turn),
            (2048, 4, Turn),
            (1024, 8, Turn),
            (1024, 8, Lru),
        ];
        let tables = 1 + 2 * VIEWS;
        let first = [(512, 1), (1024, 1), (2048, 1), (512, 2), (1024, 2)];
        let jumps = [(4096, 1, Turn), (2048, 2, Lru), (1024, 4, Lru), (2048, 2, Turn), (2048, 1, Turn), (1024, 2, Lru), (512, 4, Lru), (8192, 1, Turn), (4096, 2, Lru)];
        let window = std::env::var("EMU_X86_TRACE_DUMP").ok().map(|path| Window { path, next: 1 << 18, number: 0, open: None });
        Models {
            all: Map::default(),
            by_frame: Map::default(),
            large: Map::default(),
            huge: Map::default(),
            real: vec![[0; 4]; crate::second::SLOTS],
            real_hits: [0; 4],
            real_misses: 0,
            second: second.map(|(s, w, p)| Ways::new(s, w, p)).into(),
            first: first
                .map(|(s, w)| (format!("{s:>5} sets of {w} Lru"), 0, (0..tables).map(|_| Ways::new(s, w, Lru)).collect(), 0))
                .into(),
            // The kernel's and each view's: one table with the table's number in the set.
            jumps: jumps
                .map(|(s, w, p)| {
                    let mut t = Ways::new(s * (1 + VIEWS), w, p);
                    t.name = format!("{s:>5} sets of {w} {p:?}");
                    t
                })
                .into(),
            view: 0,
            spaces: [0; VIEWS],
            again: false,
            counts: COUNTS.into_iter().chain(MORE).map(|name| (name, 0)).collect(),
            kept_in_first: 0,
            sites: Map::default(),
            site_last: [0; 4],
            site_either: [0; 4],
            site_all: [0; 4],
            site_new: [0; 4],
            window,
            seen: 0,
        }
    }

    fn known(&self, va: u64, space: u64) -> Option<(u64, Page)> {
        [va & PAGE | space, va & PAGE].into_iter().find_map(|key| self.all.get(&key).map(|p| (key, *p)))
    }

    fn step(&mut self, &[a, b]: &Rec) {
        let kind = b >> 60;
        let b = b & (1 << 60) - 1;
        self.counts[kind as usize].1 += 1;
        let space = b >> 32 & 0x7ff;
        match kind {
            kind::MISS => self.miss(a, b & 0xffff_ffff, space),
            kind::JUMP => self.jump(a, b),
            kind::INSERT => {
                let (page, flags, slot) = (a & PAGE, a & 0xfff, b >> 43 & 0xfff);
                let key = if flags & flag::GLOBAL != 0 { page } else { page | space };
                // One of the other kind for the same address goes, as in `Area::insert`.
                for old in [page, page | space] {
                    if old != key {
                        self.forget(old, space);
                    }
                }
                let value = Page { flags, frame: b as u32 };
                if self.all.insert(key, value).is_none_or(|old| old.frame != value.frame) {
                    let mut lists = vec![self.by_frame.entry(value.frame).or_default()];
                    if flags & flag::LARGE != 0 {
                        lists.push(self.large.entry(page >> 21).or_default());
                    }
                    if flags & flag::HUGE != 0 {
                        lists.push(self.huge.entry(page >> 30).or_default());
                    }
                    for list in lists.into_iter().filter(|l| !l.contains(&key)) {
                        list.push(key);
                    }
                }
                for t in &mut self.second {
                    t.put(set_of(page, space, t.sets), key, value);
                }
                let mask = if flags & flag::GLOBAL != 0 { PAGE | 0x800 } else { u64::MAX };
                let read = page | space;
                let write = if flags & flag::WRITABLE != 0 { read } else { 0x800 };
                self.real[slot as usize] = [read, write, 1 << 40 | flags, mask];
            }
            kind::REMOVE => self.real[a as usize] = [0, 0x800, 0, u64::MAX],
            kind::SLOT_READ_ONLY => self.real[a as usize][1] = 0x800,
            kind::CLEAR_ALL => {
                self.all.clear();
                self.by_frame.clear();
                self.large.clear();
                self.huge.clear();
                self.real.fill([0, 0x800, 0, u64::MAX]);
                self.second.iter_mut().for_each(Ways::clear);
                self.spaces = [0; VIEWS];
            }
            kind::DROP_PAGE => self.drop_page(a & PAGE, space, a & 1 != 0),
            kind::READ_ONLY => {
                for key in self.by_frame.get(&(a as u32)).into_iter().flatten() {
                    if let Some(p) = self.all.get_mut(key).filter(|p| u64::from(p.frame) == a) {
                        p.flags &= !flag::WRITABLE;
                    }
                    for t in &mut self.second {
                        let set = set_of(key & PAGE, key & 0xfff, t.sets);
                        for s in t.slots(set) {
                            if s.0 == *key {
                                s.1.flags &= !flag::WRITABLE;
                            }
                        }
                    }
                }
            }
            kind::ALL_READ_ONLY => {
                self.real.iter_mut().for_each(|s| s[1] = 0x800);
                self.all.values_mut().for_each(|p| p.flags &= !flag::WRITABLE);
                self.second.iter_mut().for_each(|t| t.at.iter_mut().for_each(|s| s.1.flags &= !flag::WRITABLE));
            }
            kind::VIEW => {
                self.view = a as usize;
                self.spaces[self.view] = space;
            }
            kind::CLEAR_FIRST => {
                let table = [0, 1 + a as usize, 1 + VIEWS + a as usize][b as usize];
                self.first.iter_mut().for_each(|f| f.2[table].clear());
            }
            kind::DROP_COPIES => {
                let page = a & PAGE;
                let spaces = self.spaces;
                for (_, _, tables, _) in &mut self.first {
                    let mut goes = |t: usize| {
                        let set = (page >> 12) as usize;
                        tables[t].drop(set, |k| k == page | 1);
                    };
                    (0..VIEWS).for_each(|v| goes(1 + VIEWS + v));
                    if a & flag::KERNEL != 0 {
                        goes(0);
                    } else {
                        (0..VIEWS).filter(|v| a & flag::GLOBAL != 0 || spaces[*v] == space).for_each(|v| goes(1 + v));
                    }
                }
            }
            kind::SET_JUMP => {
                let (mode, table) = (b as u32, (b >> 32) as usize);
                for t in &mut self.jumps {
                    let set = jump_set(a, table, t.sets);
                    t.put(set, a, mode);
                }
            }
            kind::DROP_JUMPS => {
                let table = (b >> 32) as usize;
                for t in &mut self.jumps {
                    for line in 0..256 {
                        let set = jump_set(a + 16 * line, table, t.sets);
                        t.drop(set, |k| (k ^ a) & PAGE == 0);
                    }
                }
            }
            kind::CLEAR_JUMPS => {
                for t in &mut self.jumps {
                    let one = t.at.len() / (1 + VIEWS);
                    t.at[a as usize * one..][..one].fill((0, 0));
                }
            }
            _ => self.again = true,
        }
    }

    /// Drops one key everywhere but in the real table, whose slots have records of their own.
    fn forget(&mut self, key: u64, space: u64) {
        if self.all.remove(&key).is_none() {
            return;
        }
        for t in &mut self.second {
            if key & 0xfff == 0 && key >> 63 == 0 {
                // A global page in the lower half may be in any space's set.
                t.at.iter_mut().filter(|s| s.0 == key).for_each(|s| *s = Default::default());
            } else {
                t.drop(set_of(key & PAGE, space, t.sets), |k| k == key);
            }
        }
    }

    fn drop_page(&mut self, page: u64, space: u64, global: bool) {
        if space != 0 {
            self.forget(page | space, space);
        }
        if global {
            self.forget(page, space);
        }
        let mut pieces: Vec<u64> = Vec::new();
        for (map, at) in [(&mut self.large, page >> 21), (&mut self.huge, page >> 30)] {
            if let Some(keys) = map.get_mut(&at) {
                keys.retain(|key| {
                    let goes = key & 0xfff == space || key & 0xfff == 0 && global;
                    if goes {
                        pieces.push(*key);
                    }
                    !goes
                });
            }
        }
        for key in pieces {
            self.forget(key, space);
        }
    }

    fn miss(&mut self, va: u64, access: u64, space: u64) {
        let page = va & PAGE;
        let (write, kept) = (access & 1 << 16 != 0, access & 1 << 19 != 0);
        let table = match access >> 17 & 3 {
            1 => 0,
            2 => 1 + self.view,
            _ => 1 + VIEWS + self.view,
        };
        let known = self.known(va, space).filter(|(_, p)| allows(p.flags, access));
        let set = (va >> 12) as usize;
        if std::mem::take(&mut self.again) {
            if let Some((_, p)) = known {
                self.first.iter_mut().for_each(|f| f.2[table].put(set, page | 1, p.flags & flag::WRITABLE != 0));
            }
            return;
        }
        // One that crosses a page's end fails whatever is in the tables: the interpreter's.
        if (va & 0xfff) + (access & 0xffff) > 0x1000 {
            self.counts[COUNTS.len() + 10].1 += 1;
            return;
        }
        let mut more = |i: usize, on: bool| self.counts[COUNTS.len() + i].1 += u64::from(on);
        more(0, kept);
        more(9, access & 1 << 21 != 0);
        more(1, write);
        more(2, table > 0 && table <= VIEWS);
        more(3, table > VIEWS);

        for (i, f) in self.first.iter_mut().enumerate() {
            let hit = f.2[table].find(set, |k, writable| k == page | 1 && (!write || *writable));
            if kept {
                // The kept entry is all that such an access looks at.
                self.kept_in_first += u64::from(i == 0 && hit);
            } else if hit {
                f.3 += 1;
            }
            if let (Some((_, p)), false) = (known, hit) {
                f.2[table].put(set, page | 1, p.flags & flag::WRITABLE != 0);
            }
        }

        let first = set_of(va, space, crate::second::SETS) % crate::second::SETS * 4;
        let want = page | space;
        let at = usize::from(write);
        let way = (0..4).find(|w| (self.real[first + w][at] ^ want) & self.real[first + w][3] == 0);
        let way = way.filter(|w| self.real[first + w][2] & (access >> 16) & 6 != 0);
        match way {
            Some(w) => {
                self.real_hits[w] += 1;
                let global = self.real[first + w][2] & flag::GLOBAL != 0;
                self.counts[COUNTS.len() + 4 + if va >> 63 == 0 { 2 } else { 0 } + usize::from(!global)].1 += 1;
            }
            None => {
                self.real_misses += 1;
                self.counts[COUNTS.len() + 8].1 += u64::from(known.is_some());
            }
        }
        let (local, everybodys) = (page | space, page);
        for t in &mut self.second {
            let set = set_of(va, space, t.sets);
            let hit = t.find(set, |k, p| (k == local || k == everybodys) && allows(p.flags, access));
            if let (Some((key, p)), false) = (known, hit) {
                t.put(set, key, p);
            }
        }
        self.record(&[va, access | space << 32], true);
    }

    fn jump(&mut self, to: u64, b: u64) {
        let mode = b as u32;
        let table = if mode >> 2 & 3 == 3 { 1 + self.view } else { 0 };
        // The first of them is the real one. What it has nothing sets again in the others.
        let mut there = false;
        for (i, t) in self.jumps.iter_mut().enumerate() {
            let set = jump_set(to, table, t.sets);
            let hit = t.find(set, |k, m| k == to && *m == mode);
            if i == 0 {
                there = hit;
            } else if there && !hit {
                t.put(set, to, mode);
            }
        }
        let origin = (b >> 32 & 3) as usize;
        let site = self.sites.entry(b >> 32).or_insert_with(|| {
            self.site_new[origin] += 1;
            [0; 2]
        });
        self.site_all[origin] += 1;
        self.site_last[origin] += u64::from(site[0] == to);
        self.site_either[origin] += u64::from(site.contains(&to));
        if site[0] != to {
            *site = [to, site[0]];
        }
        self.record(&[to, mode.into()], false);
    }

    /// Takes a record into the open window, if the tables as they were at its start have it.
    fn record(&mut self, r: &Rec, miss: bool) {
        self.seen += u64::from(miss);
        let Some(w) = &mut self.window else { return };
        if w.open.is_none() && self.seen >= w.next {
            w.next *= 2;
            w.open = Some(Open {
                slots: self.real.clone(),
                jumps: [0, 1 + self.view].map(|t| self.jumps[0].at[t * 4096..][..4096].to_vec()),
                view: self.view,
                space: self.spaces[self.view],
                misses: Vec::new(),
                taken: Vec::new(),
                left: 60_000,
            });
        }
        let Some(open) = &mut w.open else { return };
        if self.view == open.view && self.spaces[self.view] == open.space {
            if miss {
                let (va, access, space) = (r[0], r[1] & 0xffff_ffff, r[1] >> 32);
                let first = set_of(va, space, 1024) % 1024 * 4;
                let at = (access >> 16 & 1) as usize;
                let has = (first..first + 4)
                    .find(|i| (open.slots[*i][at] ^ (va & PAGE | space)) & open.slots[*i][3] == 0)
                    .is_some_and(|i| open.slots[i][2] & (access >> 16) & 6 != 0);
                if has {
                    open.misses.push(*r);
                }
            } else {
                let user = r[1] >> 2 & 3 == 3;
                let (tag, mode) = open.jumps[usize::from(user)][jump_index(r[0]) % 4096];
                if tag == r[0] && u64::from(mode) == r[1] {
                    open.taken.push(*r);
                }
            }
        }
        open.left -= usize::from(miss);
        if open.left == 0 {
            let open = w.open.take().expect("it is open");
            let mut bytes: Vec<u8> = Vec::new();
            let mut put = |v: u64| bytes.extend(v.to_le_bytes());
            put(self.seen);
            put(open.space);
            put(open.misses.len() as u64);
            put(open.taken.len() as u64);
            open.slots.iter().flatten().for_each(|v| put(*v));
            open.jumps.iter().flatten().for_each(|(pc, mode)| (put(*pc), put(u64::from(*mode))).0);
            open.misses.iter().chain(&open.taken).flatten().for_each(|v| put(*v));
            let _ = std::fs::write(format!("{}-{}.bin", w.path, w.number), bytes);
            w.number += 1;
        }
    }

    fn report(&self) -> String {
        let mut text = String::from("trace: the models of the stubs lab\n");
        for (name, n) in &self.counts {
            let _ = writeln!(text, "trace: {n:>12} {name}");
        }
        let hits: u64 = self.real_hits.iter().sum();
        let _ = writeln!(text, "trace: the real second table: {hits} hits, by way {:?}, {} misses", self.real_hits, self.real_misses);
        let _ = writeln!(text, "trace: second TLB");
        for t in &self.second {
            let _ = writeln!(text, "trace:   {}", t.line());
        }
        let _ = writeln!(text, "trace: first TLB: misses of the 512 that a larger one saves, without the kept entry's");
        for (name, _, _, saved) in &self.first {
            let _ = writeln!(text, "trace:   {name} saves {saved}");
        }
        let _ = writeln!(text, "trace: {} misses of the kept entry are in the first TLB", self.kept_in_first);
        let _ = writeln!(text, "trace: jump cache, by views");
        for t in &self.jumps {
            let _ = writeln!(text, "trace:   {}", t.line());
        }
        for (i, name) in ["syscall, sysret and the bottom of the stack", "returns", "indirect jumps and calls", "another page or mode"].iter().enumerate() {
            let _ = writeln!(
                text,
                "trace: from {name}: {} jumps of {} places, to the place's last target {}, to one of its last two {}",
                self.site_all[i], self.site_new[i], self.site_last[i], self.site_either[i]
            );
        }
        text
    }
}

/// `area::jump_offset`, by set, in one table for the kernel and each view.
fn jump_set(va: u64, table: usize, sets: usize) -> usize {
    let one = sets / (1 + VIEWS);
    table * one + jump_index(va) % one
}

fn jump_index(va: u64) -> usize {
    ((va ^ va >> 12) >> 4) as usize
}
