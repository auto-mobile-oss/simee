use std::collections::BTreeMap;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};

use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, FlagsAt, Key, Moves, Point, Spot, Unit, What};

use super::*;
use crate::books::pack;
use crate::table::Packed;

const MODE: u32 = 0x4e;
const VA: u64 = 0x7f00_0000_0000;

/// Numbers with no pattern, the same on every run.
pub struct Mixer(pub u64);
impl Mixer {
    pub fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// The code's memory, in words, and what every vCPU was asked.
struct Machine {
    code: Vec<AtomicU32>,
    serialized: AtomicU32,
    request: Vec<AtomicU32>,
    /// Whether vCPU `c` has a write tag for page `f`: `tags[c][f]`.
    tags: Vec<Vec<AtomicBool>>,
}

const FORGET: u32 = 1;
const POKE: u32 = 2;

impl Machine {
    fn new(bytes: usize, cpus: usize) -> Machine {
        Machine {
            code: (0..bytes / 4).map(|_| AtomicU32::new(0)).collect(),
            serialized: AtomicU32::new(0),
            request: (0..cpus).map(|_| AtomicU32::new(0)).collect(),
            tags: (0..cpus).map(|_| (0..8).map(|_| AtomicBool::new(false)).collect()).collect(),
        }
    }

    fn word(&self, at: u32) -> u32 {
        self.code[at as usize / 4].load(Relaxed)
    }

    /// Where the displacement at `at` leads.
    fn goes(&self, at: u32) -> u32 {
        at.wrapping_add(4).wrapping_add(self.word(at))
    }
}

impl Host for Machine {
    fn write(&self, NewCode { at, code, .. }: NewCode<'_>) {
        for (i, w) in code.as_chunks().0.iter().enumerate() {
            self.code[at as usize / 4 + i].store(u32::from_le_bytes(*w), Relaxed);
        }
    }
    fn read(&self, at: u32, into: &mut [u8]) {
        for (i, b) in into.iter_mut().enumerate() {
            *b = (self.word((at + i as u32) & !3) >> (i % 4 * 8)) as u8;
        }
    }
    fn patch(&self, p: Patch) {
        let d = emu_x86math::patch(p.at.into(), p.to.into()).expect("aligned and in reach");
        self.code[p.at as usize / 4].store(d as u32, Relaxed);
    }
    fn serialize(&self) {
        self.serialized.fetch_add(1, SeqCst);
    }
    fn forget(&self, cpu: usize) {
        self.request[cpu].fetch_or(FORGET, Relaxed);
    }
    fn clear_write_tags(&self, cpu: usize, frame: u64) {
        self.tags[cpu][frame as usize / 4096].store(false, Relaxed);
    }
    fn poke(&self, cpu: usize) {
        self.request[cpu].fetch_or(POKE, Relaxed);
    }
}

fn key(page: u64, offset: u64) -> Key {
    Key { pc: VA + page * 4096 + offset, frame: page * 4096, mode: CodeMode(MODE) }
}

/// A block of `words` words. Word 0 is `tag`, word 1 `outer`'s entry, words 2 and on the displacements, whose stubs are the
/// block's last words.
fn unit(words: u32, tag: u32, source_len: u16, exits: &[(ExitKind, u64)]) -> Unit {
    let mut code = vec![0u32; words as usize];
    code[0] = tag;
    let exits = exits.iter().enumerate().map(|(i, &(kind, target))| {
        let (at, stub) = (8 + i as u32 * 4, (words - 1 - i as u32) * 4);
        code[at as usize / 4] = stub - at - 4;
        Exit { at, kind, target }
    });
    let exits = exits.collect();
    let point = |host, guest| Point { host, guest, flags: FlagsAt::Host };
    let points = vec![point(0, 0), point(8, 3)];
    Unit { code: code.into_iter().flat_map(u32::to_le_bytes).collect(), source_len, exits, points, outer: Some(4) }
}

/// Where [`movable`] puts the block's address.
const OWN: u32 = 24;

fn movable(key: &Key, unit: &Unit) -> (Unit, Moves) {
    let mut unit = unit.clone();
    unit.code[OWN as usize..OWN as usize + 8].copy_from_slice(&key.pc.to_le_bytes());
    (unit, Moves { spots: vec![Spot { at: OWN, what: What::Address }], pinned: false })
}

struct Rig {
    m: Machine,
    grace: Grace,
    cache: Cache,
}

impl Rig {
    fn new(bytes: u32) -> Rig {
        Rig { m: Machine::new(bytes as usize, 2), grace: Grace::new(2), cache: Cache::new(bytes, 8, 2).expect("room") }
    }

    fn source(&self, frame: u64, lines: u64) -> Source {
        self.cache.watch(frame, lines).clear(&self.cache, &self.grace, None, &self.m).wait(&self.cache, &self.m)
    }

    fn publish(&self, key: &Key, unit: &Unit) -> Result<BlockId, Refused> {
        self.publish_from(&self.source(key.frame, !0), key, unit)
    }

    fn publish_from(&self, source: &Source, key: &Key, unit: &Unit) -> Result<BlockId, Refused> {
        self.cache.publish(source, key, self.cache.page(key), unit, None, &self.m)
    }

    /// A block that can be copied: its last words before the stubs but one are its own address.
    fn publish_movable(&self, key: &Key, unit: &Unit) -> Result<BlockId, Refused> {
        let (unit, moves) = movable(key, unit);
        self.cache.publish(&self.source(key.frame, !0), key, self.cache.page(key), &unit, Some(&moves), &self.m)
    }

    fn copy(&self, key: &Key) -> Copied {
        self.cache.copy(&self.grace.enter(0).expect("nobody stops it"), key, &self.m)
    }

    /// What a block of [`Rig::publish_movable`] says of where it is.
    fn says(&self, b: Block) -> u64 {
        u64::from(self.m.word(b.entry + OWN)) | u64::from(self.m.word(b.entry + OWN + 4)) << 32
    }

    fn find(&self, key: &Key) -> Option<Block> {
        self.cache.find(&self.grace.enter(0).expect("nobody stops it"), key)
    }

    fn entry(&self, key: &Key) -> u32 {
        self.find(key).expect("published").entry
    }

    fn store(&self, at: u64, len: u64) -> usize {
        self.cache.store(at, len, &self.m, || ()).1.gone().len()
    }

    /// Whether the exit goes there now, after a wait for every CPU if it has to.
    fn link(&self, from: BlockId, exit: u16, to: BlockId) -> bool {
        let link = Link { from, exit, to };
        match self.cache.link(link, &self.m) {
            Linked::Done => true,
            Linked::Never => false,
            Linked::Later => self.cache.link_all(&[link], &self.m) == 1,
        }
    }

    fn evict(&self) -> Removed {
        self.evict_since(self.cache.evictions())
    }

    fn evict_since(&self, seen: Evictions) -> Removed {
        self.cache.evict(&self.grace.exclusive(None, &|_| ()), seen, &self.m)
    }
}

#[test]
fn a_block_is_found_by_its_whole_key_and_the_first_one_stays() {
    let r = Rig::new(1 << 16);
    let (k, u) = (key(1, 0x40), unit(16, 7, 5, &[]));
    assert_eq!(r.find(&k), None);
    let id = r.publish(&k, &u).expect("room");
    assert_eq!(r.find(&k).map(|b| b.id), Some(id));
    assert_eq!(r.m.word(r.entry(&k)), 7);
    assert_eq!(r.publish(&k, &unit(16, 8, 5, &[])), Ok(id), "the second translation loses");
    assert_eq!(r.m.word(r.entry(&k)), 7);
    for other in [Key { pc: k.pc + 1, ..k }, Key { frame: 0, ..k }, Key { mode: CodeMode(MODE | 1 << 7), ..k }, Key { frame: 7, ..k }] {
        assert_eq!(r.find(&other), None, "{other:x?}");
    }
}

#[test]
fn a_page_keeps_its_number_and_no_other_gets_it() {
    let r = Rig::new(1 << 16);
    let first = r.cache.page(&key(1, 0)).expect("numbers left");
    assert_ne!(first.0, 0, "0 is an empty entry in a vCPU's table");
    assert_eq!(r.cache.page(&key(1, 0xfff)), Some(first));
    let elsewhere = Key { pc: VA, ..key(1, 0) };
    let user = Key { mode: CodeMode(MODE ^ 0xc), ..key(1, 0) };
    let mut seen = vec![first, r.cache.page(&elsewhere).expect("a number"), r.cache.page(&user).expect("a number")];
    r.publish(&key(1, 0), &unit(16, 0, 5, &[])).expect("room");
    let _ = (r.evict(), r.evict());
    // Nothing is left of the page, so it has a new number.
    seen.push(r.cache.page(&key(1, 0)).expect("a number"));
    let count = seen.len();
    seen.sort_by_key(|p| p.0);
    seen.dedup();
    assert_eq!(seen.len(), count);
}

/// Without that the block compares a number that the page never has again.
#[test]
fn the_page_after_a_block_that_goes_on_there_keeps_its_number_as_long_as_the_block() {
    let r = Rig::new(1 << 16);
    let (k, next, u) = (key(1, 0xffe), key(2, 0), unit(16, 0, 2, &[]));
    let numbers = || (r.cache.page(&k).expect("a number"), r.cache.page(&next).expect("a number"));
    let publish = |(own, beyond)| r.cache.publish_across(&r.source(k.frame, 1 << 63), &k, Some(own), (&next, beyond), &u, &r.m);
    let held = numbers();
    // Between two that fill a region each, so that it is in the second.
    r.publish(&key(3, 0), &unit(1024, 0, 5, &[])).expect("room");
    publish(held).expect("room");
    r.publish(&key(4, 0), &unit(1024, 0, 5, &[])).expect("room");
    let _ = r.evict();
    assert!(r.find(&k).is_some() && r.find(&key(3, 0)).is_none());
    assert_eq!(numbers(), held);
    let _ = r.evict();
    assert_eq!(r.find(&k), None);
    let now = numbers();
    assert!(now.0 != held.0 && now.1 != held.1, "nothing holds them any more");
    assert_eq!(publish(held), Err(Refused::Changed), "the pages have others now");
    assert_eq!(publish((now.0, held.1)), Err(Refused::Changed), "the second has another now");

    // The bytes of its own page change, and it goes.
    publish(now).expect("room");
    let _ = r.cache.written(k.frame, 1 << 63, &r.m);
    let _ = r.evict();
    assert_ne!(numbers().1, now.1);
}

/// The guest names pages until the next one more takes the numbers of those without blocks, and that is the page after the block's.
#[test]
fn neither_page_of_a_block_over_two_takes_the_others_number() {
    let r = Rig::new(1 << 16);
    let (k, next, u) = (key(1, 0xffe), key(2, 0), unit(16, 0, 2, &[]));
    let beyond = r.cache.page(&next).expect("a number");
    let _ = r.evict();
    let own = r.cache.page(&k).expect("a number");
    for n in 1..1 << 16 {
        r.cache.page(&Key { pc: VA - n * 4096, ..next });
    }
    r.cache.publish_across(&r.source(k.frame, 1 << 63), &k, Some(own), (&next, beyond), &u, &r.m).expect("room");
    assert_eq!((r.cache.page(&k), r.cache.page(&next)), (Some(own), Some(beyond)));
}

#[test]
fn a_block_over_two_pages_is_not_copied() {
    let r = Rig::new(1 << 16);
    let (k, next, u) = (key(1, 0xffe), key(2, 0), unit(16, 0, 2, &[]));
    let numbers = (r.cache.page(&k).expect("a number"), r.cache.page(&next).expect("a number"));
    r.cache.publish_across(&r.source(k.frame, 1 << 63), &k, Some(numbers.0), (&next, numbers.1), &u, &r.m).expect("room");
    assert_eq!(r.copy(&Key { pc: k.pc + (1 << 30), ..k }), Copied::Nothing);
}

/// Its address is in more than the places that are listed.
#[test]
fn a_block_that_says_it_cannot_be_moved_is_not_copied() {
    let r = Rig::new(1 << 16);
    let k = key(1, 0x40);
    let (u, moves) = movable(&k, &unit(32, 0, 5, &[]));
    let moves = Moves { pinned: true, ..moves };
    r.cache.publish(&r.source(k.frame, !0), &k, r.cache.page(&k), &u, Some(&moves), &r.m).expect("room");
    assert_eq!(r.copy(&elsewhere(k, 7)), Copied::Nothing);
}

/// A CPU may have old bytes of where its code is now, as with any other block.
#[test]
fn nothing_is_linked_to_a_copy_before_every_cpu_serialized() {
    let r = Rig::new(1 << 16);
    let (k, to) = (key(1, 0x40), key(1, 0x80));
    r.publish_movable(&k, &unit(32, 0, 5, &[(ExitKind::SamePage, to.pc)])).expect("room");
    r.publish_movable(&to, &unit(32, 0, 5, &[])).expect("room");
    let Copied::Block(from) = r.copy(&elsewhere(k, 7)) else { panic!("it has a sibling") };
    let Copied::Block(to) = r.copy(&elsewhere(to, 7)) else { panic!("it has a sibling") };
    let link = Link { from: from.id, exit: 0, to: to.id };
    assert_eq!(r.cache.link(link, &r.m), Linked::Later);
    assert_eq!(r.cache.link_all(&[link], &r.m), 1);
}

#[test]
fn a_number_outlives_evictions_before_its_block_is_published() {
    let r = Rig::new(1 << 16);
    let (k, u) = (key(1, 0), unit(16, 0, 5, &[]));
    let n = r.cache.page(&k);
    let _ = (r.evict(), r.evict(), r.evict());
    r.cache.publish(&r.source(k.frame, 1), &k, n, &u, None, &r.m).expect("room");
    assert_eq!(r.cache.page(&k), n, "the block compares this one");
}

#[test]
fn a_page_has_one_number_at_a_time() {
    let r = Rig::new(1 << 16);
    let (k, u) = (key(1, 0), unit(16, 0, 5, &[]));
    let publish = |n| r.cache.publish(&r.source(k.frame, 1), &k, n, &u, None, &r.m);
    let old = r.cache.page(&k);
    let _ = r.evict();
    let new = r.cache.page(&k);
    assert_ne!(old, new);
    // vCPUs have the new one in their tables, and would never get past this block's check.
    assert_eq!(publish(old), Err(Refused::Changed));
    assert_eq!(publish(None), Err(Refused::Broken), "it compares a number, and there is none");
    assert!(publish(new).is_ok());
    assert_eq!(r.cache.page(&k), new);
}

#[test]
fn links_arrive_at_the_right_entry_or_are_refused() {
    use ExitKind::*;
    let r = Rig::new(1 << 16);
    let (here, near, far) = (key(1, 0), key(1, 0x100), key(2, 0));
    let exits = [(SamePage, near.pc), (OtherPage, far.pc), (Return, 0), (Indirect, 0), (SamePage, far.pc), (OtherPage, near.pc + 1)];
    let from = r.publish(&here, &unit(32, 0, 5, &exits)).expect("room");
    let near_id = r.publish(&near, &unit(16, 0, 5, &[])).expect("room");
    let far_id = r.publish(&far, &unit(16, 0, 5, &[])).expect("room");
    let at = |i: u32| r.entry(&here) + 8 + 4 * i;
    let stubs: Vec<u32> = (0..6).map(|i| r.m.goes(at(i))).collect();

    assert!(r.link(from, 0, near_id));
    assert!(r.link(from, 0, near_id), "it goes there already");
    assert!(r.link(from, 1, far_id));
    assert_eq!(r.m.goes(at(0)), r.entry(&near), "no check inside a page");
    assert_eq!(r.m.goes(at(1)), r.entry(&far) + 4, "through the check of the page's number");
    // A return, an indirect jump, another page's block for an exit inside the page, another address, no such exit.
    for (exit, to) in [(2, near_id), (3, near_id), (4, far_id), (5, near_id), (6, near_id)] {
        assert!(!r.link(from, exit, to), "{exit}");
    }
    for i in 2..6 {
        assert_eq!(r.m.goes(at(i)), stubs[i as usize]);
    }

    // The same address, but another mode or another physical page.
    let user = Key { mode: CodeMode(MODE ^ 0xc), ..far };
    let user_id = r.publish(&user, &unit(16, 0, 5, &[])).expect("room");
    let moved = Key { frame: 0x5000, ..near };
    let moved_id = r.publish(&moved, &unit(16, 0, 5, &[])).expect("room");
    let again = r.publish(&key(1, 0x40), &unit(32, 0, 5, &exits)).expect("room");
    assert!(!r.link(again, 1, user_id) && !r.link(again, 0, moved_id));

    // Without a check of the page's number, only its own page gets in.
    let bare = Unit { outer: None, ..unit(16, 0, 5, &[]) };
    let bare_id = r.publish(&key(3, 0), &bare).expect("room");
    let found = r.find(&key(3, 0)).expect("published");
    assert_eq!(r.cache.page_of(&r.grace.enter(0).expect("nobody stops it"), found), r.cache.page(&key(3, 0)), "the block doesn't have it");
    let there = r.publish(&key(1, 0x80), &unit(32, 0, 5, &[(OtherPage, key(3, 0).pc)])).expect("room");
    assert!(!r.link(there, 0, bare_id));
}

/// The block in which each access has its own check is at the address of one that has groups, in the same page, and it is told apart by its mode.
#[test]
fn the_block_without_groups_is_reached_by_its_own_kind_of_exit_only() {
    use ExitKind::*;
    let r = Rig::new(1 << 16);
    let (here, there) = (key(1, 0), key(1, 0x100));
    let without = |k: Key| Key { mode: CodeMode(MODE | CodeMode::ALONE), ..k };
    assert_eq!(r.cache.page(&without(there)), r.cache.page(&there), "a page has one number");
    let from = r.publish(&here, &unit(32, 0, 5, &[(Alone, there.pc), (SamePage, there.pc)])).expect("room");
    let usual = r.publish(&there, &unit(32, 0, 5, &[])).expect("room");
    let bare = Unit { outer: None, ..unit(32, 0, 5, &[(SamePage, there.pc), (OtherPage, key(2, 0).pc)]) };
    let alone = r.publish(&without(there), &bare).expect("room");
    assert_ne!(r.entry(&there), r.entry(&without(there)));
    assert!(!r.link(from, 0, usual) && !r.link(from, 1, alone));
    assert!(r.link(from, 0, alone) && r.link(from, 1, usual));
    assert_eq!(r.m.goes(r.entry(&here) + 8), r.entry(&without(there)));
    assert_eq!(r.m.goes(r.entry(&here) + 12), r.entry(&there));
    // Its own exits lead back to the usual blocks, in its page and in others.
    let far = r.publish(&key(2, 0), &unit(16, 0, 5, &[])).expect("room");
    assert!(r.link(alone, 0, usual) && r.link(alone, 1, far));
    // Of another physical page or another state it is another block.
    let moved = without(Key { frame: 0x5000, ..there });
    let user = Key { mode: CodeMode((MODE ^ 0xc) | CodeMode::ALONE), ..there };
    let from = r.publish(&key(1, 0x40), &unit(32, 0, 5, &[(Alone, there.pc)])).expect("room");
    for other in [moved, user] {
        let id = r.publish(&other, &bare).expect("room");
        assert!(!r.link(from, 0, id));
    }
    // A store to the code takes both.
    r.store(0x1100, 1);
    assert!(r.find(&there).is_none() && r.find(&without(there)).is_none());
}

#[test]
fn a_store_removes_the_blocks_from_its_lines_and_every_link_to_them() {
    let r = Rig::new(1 << 16);
    let (a, b) = (key(1, 0x30), key(1, 0x80));
    // `a` covers lines 0 and 1, `b` line 2.
    let a_id = r.publish(&a, &unit(16, 0, 0x20, &[(ExitKind::SamePage, b.pc), (ExitKind::SamePage, a.pc)])).expect("room");
    let b_id = r.publish(&b, &unit(16, 0, 0x40, &[(ExitKind::SamePage, a.pc)])).expect("room");
    let (a_at, b_at) = (r.entry(&a), r.entry(&b));
    assert!(r.link(a_id, 0, b_id) && r.link(a_id, 1, a_id) && r.link(b_id, 0, a_id));
    r.m.request.iter().for_each(|q| q.store(0, Relaxed));
    let serialized = r.m.serialized.load(Relaxed);

    assert_eq!(r.store(0x1000 + 0xc0, 64), 0, "line 3 was watched, and has no block");
    assert_eq!(r.cache.watched(0x1000) & 0xf, 0b111);
    assert_eq!(r.m.request[1].load(Relaxed), 0);

    assert_eq!(r.store(0x1000 + 0x7f, 1), 1, "the last byte of line 1");
    assert_eq!((r.find(&a), r.entry(&b)), (None, b_at));
    assert_eq!(r.m.goes(b_at + 8), b_at + 60, "back to its stub");
    assert_eq!(r.m.goes(a_at + 12), a_at + 56, "a removed block's link to itself too");
    assert_eq!(r.m.goes(a_at + 8), a_at + 60, "its link to `b`, which has one less to patch when it goes");
    assert_eq!(r.m.request[1].load(Relaxed), FORGET);
    assert_eq!(r.m.serialized.load(Relaxed), serialized, "each vCPU does when it forgets");
    assert!(!r.link(b_id, 0, a_id) && !r.link(a_id, 0, b_id), "no link from or to a removed block");

    assert_eq!(r.store(0x1000 + 0x80, 4), 1);
    assert_eq!(r.cache.watched(0x1000), 0, "nothing is left to watch");
}

/// A vCPU that removes the neighbor holds the cache's lock meanwhile, and sees no interrupt.
#[test]
fn a_block_that_was_made_often_leaves_its_neighbor_no_links_to_patch() {
    let r = Rig::new(1 << 16);
    let (a, b) = (key(1, 0x30), key(2, 0x80));
    let b_id = r.publish(&b, &unit(16, 0, 0x40, &[])).expect("room");
    for _ in 0..50 {
        let a_id = r.publish(&a, &unit(16, 0, 0x10, &[(ExitKind::OtherPage, b.pc)])).expect("room");
        assert!(r.link(a_id, 0, b_id));
        assert_eq!(r.store(0x1000 + 0x30, 1), 1);
    }
    let noted = Noted { r: &r, meanwhile: a, keys: Vec::new(), did: std::cell::RefCell::default() };
    assert_eq!(r.cache.store(0x2000 + 0x80, 1, &noted, || ()).1.gone().len(), 1);
    let did = noted.did.into_inner();
    assert!(did.iter().all(|d| !d.starts_with("patch")), "{did:?}");
}

#[test]
fn a_store_over_pages_and_past_the_end_of_ram() {
    let r = Rig::new(1 << 16);
    let past = Key { frame: 0x4000_0000, ..key(1, 0) };
    for k in [key(1, 0xff0), key(2, 0), key(3, 0), past] {
        r.publish(&k, &unit(16, 0, 16, &[])).expect("room");
    }
    assert_eq!(r.store(0x1fff, 0x1001), 2);
    assert!(r.find(&key(3, 0)).is_some());
    assert_eq!(r.store(0x4000_0040, 8), 0);
    assert_eq!(r.store(0x4000_0008, 8), 1);
    assert_eq!(r.cache.watched(0x4000_0000), !0, "never a write tag there");
    assert!(!r.cache.allow_writes(0x4000_0000, || ()));
}

#[test]
fn eviction_empties_the_oldest_region_only() {
    // Regions of a page. Each block fills one.
    let r = Rig::new(1 << 16);
    let k = |i: u64| Key { pc: VA + 0x1000 + i * 64, ..key(1, 0) };
    let u = |i: u64| unit(1024, i as u32, 64, &[(ExitKind::SamePage, k(0).pc), (ExitKind::SamePage, k((i + 1) % 16).pc)]);
    let ids: Vec<BlockId> = (0..16).map(|i| r.publish(&k(i), &u(i)).expect("room")).collect();
    for i in 0..16 {
        assert!(r.link(ids[i], 0, ids[0]) && r.link(ids[i], 1, ids[(i + 1) % 16]));
    }
    let source = r.source(0x1000, !0);
    let more = Key { pc: VA + 0x1000 + 17, ..k(0) };
    let Err(Refused::Full(seen)) = r.publish_from(&source, &more, &u(0)) else { panic!("every region is full") };

    assert!(r.evict_since(seen).gone().iter().eq(std::iter::once(&(0..4096))));
    // Another vCPU was refused at the same time, and gets its turn now.
    assert!(r.evict_since(seen).gone().is_empty(), "there is room already");
    assert_eq!(r.find(&k(0)), None);
    for i in 1..16 {
        let at = r.entry(&k(i));
        assert_eq!(r.m.goes(at + 8), at + 4092, "no link into the region");
        assert_eq!(r.m.goes(at + 12), if i == 15 { at + 4088 } else { r.entry(&k(i + 1)) });
    }
    assert!(!r.link(ids[0], 1, ids[1]), "an old number is nobody's");
    let id = r.publish_from(&source, &k(0), &u(0)).expect("the page was watched all the time");
    assert_eq!(r.entry(&k(0)), 0);
    // The evicted block's exit to block 1 isn't in that block's list any more: this must not touch new code.
    let _ = r.link(id, 0, id);
    let before = r.m.goes(12);
    assert_eq!(r.store(0x1040, 1), 1);
    assert_eq!(r.m.goes(12), before);
}

/// With the page's last block its marks go, and a vCPU may store there through a tag. That somebody watches the page again doesn't make bytes
/// good that were read before.
#[test]
fn bytes_watched_before_an_eviction_took_the_marks_are_refused_when_the_page_is_watched_again() {
    let r = Rig::new(1 << 16);
    for i in 0..16 {
        r.publish(&key(i, 0), &unit(1024, 0, 5, &[])).expect("room");
    }
    let old = r.source(0, 1);
    assert_eq!(r.evict().gone().len(), 1);
    assert!(r.cache.allow_writes(0, || ()), "no marks");
    let new = r.source(0, 1);
    let u = unit(16, 0, 5, &[]);
    assert_eq!(r.publish_from(&old, &key(0, 0), &u), Err(Refused::Changed));
    assert!(r.publish_from(&new, &key(0, 0), &u).is_ok());
}

/// The store looked for marks before there were any, and what it wrote can be seen before it looks again. Whoever sees that may jump there.
#[test]
fn no_block_is_published_from_a_page_while_a_slow_store_to_it_is_under_way() {
    let r = Rig::new(1 << 16);
    let u = unit(16, 0, 5, &[]);
    let (made, _) = r.cache.store(0x1ffc, 8, &r.m, || {
        // Both pages: a store over the end of one is to the other as well.
        let made = [key(1, 0xff8), key(2, 0)].map(|k| {
            let source = r.source(k.frame, !0);
            // Here the translator reads the old bytes, and then the store lands.
            (r.publish_from(&source, &k, &u), r.find(&k))
        });
        assert!(r.publish(&key(3, 0), &u).is_ok(), "another page's");
        made
    });
    assert_eq!(made, [(Err(Refused::Changed), None); 2]);
    assert!([key(1, 0xff8), key(2, 0)].iter().all(|k| r.publish(k, &u).is_ok()), "it is over");
}

/// Marks go with a store to the line, or with the page's last block. In between they are more than there is code, never less.
#[test]
fn an_evicted_block_leaves_no_mark_that_outlives_its_page_or_a_store() {
    let r = Rig::new(1 << 16);
    // Two in page 1, one in page 2, and the rest in page 3.
    let k = |i: u64| [key(1, 0), key(2, 0), key(1, 0x80)].get(i as usize).copied().unwrap_or(key(3, i * 64));
    let watch = |i: u64| r.source(k(i).frame, 1 << (k(i).pc % 4096 / 64));
    for i in 0..16 {
        r.publish_from(&watch(i), &k(i), &unit(1024, 0, 64, &[])).expect("room");
    }
    let (in_1, in_2) = (watch(0), watch(1));
    let _ = r.evict();
    assert_eq!((r.cache.watched(0x1000), r.cache.watched(0x2000)), (0b101, 1));
    assert_eq!(r.store(0x1000, 8), 0, "nothing was made from it any more");
    assert_eq!(r.cache.watched(0x1000), 0b100);
    assert_eq!(r.publish_from(&in_1, &k(0), &unit(16, 0, 64, &[])), Err(Refused::Changed), "that was a store");

    let _ = r.evict();
    assert_eq!(r.cache.watched(0x2000), 0);
    assert!(r.cache.allow_writes(0x2000, || ()) && !r.cache.allow_writes(0x1000, || ()));
    assert_eq!(r.publish_from(&in_2, &k(1), &unit(16, 0, 64, &[])), Err(Refused::Changed), "its marks are gone");

    let _ = r.evict();
    assert!(r.cache.allow_writes(0x1000, || ()));
}

/// A code memory that notes what is done to it.
struct Noted<'a> {
    r: &'a Rig,
    /// Published while the CPUs serialize.
    meanwhile: Key,
    /// What may be published with this.
    keys: Vec<Key>,
    did: std::cell::RefCell<Vec<String>>,
}

impl Noted<'_> {
    fn note(&self, what: String) {
        self.did.borrow_mut().push(what);
    }
}

impl Host for Noted<'_> {
    /// Whoever finds a block takes its code to be stored, and its number to be noted.
    fn write(&self, NewCode { id, at, .. }: NewCode<'_>) {
        assert!(self.keys.iter().all(|k| self.r.find(k).is_none_or(|b| b.id != id)), "block {} is found before it is stored", id.0);
        self.note(format!("write {} at {at:#x}", id.0));
    }
    fn read(&self, _: u32, _: &mut [u8]) {}
    fn patch(&self, p: Patch) {
        self.note(format!("patch {:#x} to {:#x}", p.at, p.to));
    }
    /// Would hang if the cache's lock were held.
    fn serialize(&self) {
        self.r.publish(&self.meanwhile, &unit(16, 0, 64, &[])).expect("room");
        self.note("serialize".into());
    }
    fn forget(&self, cpu: usize) {
        self.note(format!("forget {cpu}"));
    }
    fn clear_write_tags(&self, _: usize, _: u64) {}
    fn poke(&self, _: usize) {}
}

/// Who finds a block serializes by itself, because of its number. Who comes through a link doesn't, so every CPU has to have done it since
/// the code was stored.
#[test]
fn a_link_waits_until_every_cpu_has_serialized_since_its_target_was_stored() {
    let r = Rig::new(1 << 16);
    let k = |i: u64| key(1, i * 64);
    let host = Noted { r: &r, meanwhile: k(3), keys: (0..3).map(k).collect(), did: Vec::new().into() };
    let did = || std::mem::take(&mut *host.did.borrow_mut());
    let exits = [(ExitKind::SamePage, k(1).pc), (ExitKind::SamePage, k(2).pc), (ExitKind::SamePage, k(3).pc)];
    let publish = |i: u64| {
        let source = r.source(0x1000, !0);
        r.cache.publish(&source, &k(i), r.cache.page(&k(i)), &unit(16, 0, 64, &exits), None, &host).expect("room")
    };
    let ids: Vec<BlockId> = (0..3).map(publish).collect();
    assert_eq!(did(), ["write 0 at 0x0", "write 1 at 0x40", "write 2 at 0x80"], "with its number, and nobody is stopped for it");

    let link = |exit: u16, to: BlockId| Link { from: ids[0], exit, to };
    assert_eq!(r.cache.link(link(0, ids[1]), &host), Linked::Later);
    assert_eq!(did(), [""; 0]);
    // The last can't go there, and doesn't keep the others from it.
    assert_eq!(r.cache.link_all(&[link(0, ids[1]), link(1, ids[2]), link(1, ids[1])], &host), 2);
    assert_eq!(did(), ["serialize", "patch 0x8 to 0x40", "patch 0xc to 0x80"]);

    // One that was stored while they did is too new.
    let late = r.find(&k(3)).expect("published").id;
    assert_eq!(r.cache.link(link(2, late), &host), Linked::Later);
    assert_eq!(r.cache.link(Link { from: ids[1], exit: 1, to: ids[2] }, &host), Linked::Done, "this one isn't");
    did();

    // One that is gone by the time they have.
    assert_eq!(r.store(0x1000 + 3 * 64, 1), 1);
    assert_eq!(r.cache.link_all(&[link(2, late)], &host), 0);
    assert_eq!(did(), ["serialize"]);
}

/// The look without the lock decides nothing but to wait. Whatever it finds, the one under the lock has to refuse the link too.
#[test]
fn a_link_to_a_new_block_is_refused_under_the_lock_too() {
    let r = Rig::new(1 << 16);
    let (a, b) = (key(1, 0), key(1, 64));
    let from = r.publish(&a, &unit(16, 0, 64, &[(ExitKind::SamePage, b.pc)])).expect("room");
    let to = r.publish(&b, &unit(16, 0, 64, &[])).expect("room");
    let link = Link { from, exit: 0, to };
    r.cache.hurry_links();
    assert_eq!(r.cache.link(link, &r.m), Linked::Later);
    assert_eq!(r.cache.link_all(&[link], &r.m), 1, "once every CPU has serialized");
}

/// Only a link that can be made is worth the lock.
#[test]
fn a_link_that_has_to_wait_takes_no_lock() {
    /// Asks for a link to a new block while its caller has the lock. It would hang if that took it.
    struct Asks<'a>(&'a Rig, Link, std::cell::Cell<Option<Linked>>);
    impl Host for Asks<'_> {
        fn write(&self, _: NewCode<'_>) {
            self.2.set(Some(self.0.cache.link(self.1, &self.0.m)));
        }
        fn read(&self, _: u32, _: &mut [u8]) {}
        fn patch(&self, _: Patch) {}
        fn serialize(&self) {}
        fn forget(&self, _: usize) {}
        fn clear_write_tags(&self, _: usize, _: u64) {}
        fn poke(&self, _: usize) {}
    }
    let r = Rig::new(1 << 16);
    let (a, b) = (key(1, 0), key(1, 64));
    let from = r.publish(&a, &unit(16, 0, 64, &[(ExitKind::SamePage, b.pc)])).expect("room");
    let to = r.publish(&b, &unit(16, 0, 64, &[])).expect("room");
    let link = Link { from, exit: 0, to };
    let asks = Asks(&r, link, None.into());
    let third = key(1, 128);
    r.cache.publish(&r.source(0x1000, !0), &third, r.cache.page(&third), &unit(16, 0, 64, &[]), None, &asks).expect("room");
    assert_eq!(asks.2.get(), Some(Linked::Later));

    // Another link's barrier was good for this one, and it is made at once.
    assert_eq!(r.cache.link_all(&[], &r.m), 0);
    assert_eq!(r.cache.link(link, &r.m), Linked::Done);
}

/// A vCPU serializes after it took the order to forget. If the order came first, its CPU could fetch the old link after that.
#[test]
fn links_are_taken_away_before_a_vcpu_is_told_to_forget() {
    let r = Rig::new(1 << 16);
    let (a, b) = (key(1, 0), key(1, 64));
    let from = r.publish(&a, &unit(16, 0, 64, &[(ExitKind::SamePage, b.pc)])).expect("room");
    let to = r.publish(&b, &unit(16, 0, 64, &[])).expect("room");
    assert!(r.link(from, 0, to));
    let host = Noted { r: &r, meanwhile: a, keys: Vec::new(), did: Vec::new().into() };
    assert_eq!(r.cache.written(0x1000, 0b10, &host).gone().len(), 1);
    assert_eq!(host.did.into_inner(), ["patch 0x8 to 0x3c", "forget 0", "forget 1"]);
}

/// Why a vCPU looks its block up again after a store from inside it, and doesn't ask what the store removed.
#[test]
fn a_store_to_a_retired_block_removes_nothing_and_the_block_is_not_found() {
    let r = Rig::new(1 << 16);
    let k = |i: u64| key(1 + i % 7, i / 7 * 64);
    for i in 0..16 {
        r.publish(&k(i), &unit(1024, 0, 64, &[])).expect("room");
    }
    assert!(r.find(&k(0)).is_some());
    assert_eq!(r.cache.retire(1, &r.m), 1);
    assert_eq!(r.store(k(0).frame, 1), 0, "a vCPU may still be in it");
    assert_eq!(r.find(&k(0)), None);
}

/// A retired block is found no more, and nobody is told to forget it before there are many: a vCPU's jump cache may have it.
#[test]
fn a_store_to_a_retired_block_tells_the_vcpus_before_the_marks_go() {
    let r = Rig::new(1 << 16);
    let k = |i: u64| key(1 + i % 7, i / 7 * 64);
    let fill = |i: u64| r.publish(&k(i), &unit(1024, 0, 64, &[])).expect("room");
    (0..16).for_each(|i| _ = fill(i));
    let told = || r.m.request.iter().map(|q| q.swap(0, Relaxed)).collect::<Vec<_>>();
    // A region has one block, so with it the vCPUs are told, and the marks stay until the next call.
    assert_eq!((r.cache.retire(1, &r.m), told()), (1, vec![FORGET; 2]));
    assert_ne!(r.cache.watched(k(0).frame), 0);
    assert_eq!((r.cache.retire(1, &r.m), told()), (0, vec![0; 2]));
    assert!(r.evict().gone().len() == 1 && told() == [FORGET; 2]);
    fill(16);

    // Regions of two blocks from now on: pages 1 and 2, 3 and 4, and so on.
    let r = Rig::new(1 << 16);
    let k = |i: u64| key(1 + i % 7, i / 7 * 64);
    (0..32).for_each(|i| _ = r.publish(&k(i), &unit(512, 0, 64, &[])).expect("room"));
    let told = || r.m.request.iter().map(|q| q.swap(0, Relaxed)).collect::<Vec<_>>();
    let page = k(0).frame;
    // The page's other blocks go by themselves, so that this one is its last.
    assert_eq!(r.store(page + 64, 4032), 4);
    told();
    let removals = r.cache.removals();
    assert_eq!(r.cache.retire(1, &r.m), 1);
    assert_eq!((r.find(&k(0)), told(), r.cache.removals()), (None, vec![0; 2], removals), "nobody was told");
    assert_ne!(r.cache.watched(page) & 1, 0);
    assert!(!r.cache.allow_writes(page, || ()));
    // Another page's store has nothing to tell.
    assert_eq!(r.store(k(1).frame + 0x800, 1), 0);
    assert_eq!((told(), r.cache.removals()), (vec![0; 2], removals));
    assert_eq!(r.store(page, 1), 0, "there is nothing left to remove");
    assert_eq!((told(), r.cache.removals()), (vec![FORGET; 2], removals + 1));
    assert!(r.cache.watched(page) == 0 && r.cache.allow_writes(page, || ()));
    assert_eq!((r.cache.retire(1, &r.m), told()), (1, vec![FORGET; 2]), "the region's last");
}

/// Whoever retired the block told nobody, so another vCPU may run it again and again until the store comes.
#[test]
fn a_store_to_a_retired_block_waits_for_who_is_in_it() {
    let r = Rig::new(1 << 16);
    let k = |i: u64| key(1 + i % 7, i / 7 * 64);
    (0..32).for_each(|i| _ = r.publish(&k(i), &unit(512, 0, 64, &[])).expect("room"));
    assert_eq!(r.cache.retire(1, &r.m), 1);
    let inside = r.grace.enter(1).expect("nobody stops it");
    let ((), removed) = r.cache.store(k(0).frame, 1, &r.m, || ());
    assert!(removed.gone().is_empty() && removed.has_told());
    assert_eq!(removed.start(&r.grace, Some(0)).left().collect::<Vec<_>>(), [1]);
    drop(inside);
    let ((), removed) = r.cache.store(k(0).frame, 1, &r.m, || ());
    assert!(!removed.has_told(), "once is enough");
}

/// The first store takes the block and the page's marks, and has yet to wait. So the second finds nothing, but the block may still run.
#[test]
fn a_store_waits_for_who_is_in_a_block_that_another_store_took_away() {
    let r = Rig::new(1 << 16);
    r.publish(&key(1, 0), &unit(512, 0, 64, &[])).expect("room");
    let inside = std::cell::RefCell::new(r.grace.enter(1));
    let poked = std::cell::RefCell::new(Vec::new());
    let poke = |cpu| {
        poked.borrow_mut().push(cpu);
        // It leaves, or this would wait for good.
        inside.take();
    };
    let page = key(1, 0).frame;
    assert!(r.cache.store(page, 4, &r.m, || ()).1.has_told());
    assert!(!r.cache.store(page, 4, &r.m, || ()).1.has_told() && r.cache.watched(page) == 0);
    r.cache.settle(&r.grace, None, &poke);
    assert_eq!(poked.take(), [1], "the block still runs");
    // The first one needn't wait any more, nor any other.
    *inside.borrow_mut() = r.grace.enter(1);
    r.cache.settle(&r.grace, Some(0), &poke);
    assert!(poked.take().is_empty());
}

/// With so many blocks as an Android guest's regions have.
#[test]
fn the_vcpus_are_told_once_for_many_retired_blocks() {
    let r = Rig::new(1 << 22);
    (0..16 * 1024).for_each(|i| _ = r.publish(&key(1 + i / 64, i % 64 * 64), &unit(64, 0, 64, &[])).expect("room"));
    let orders: Vec<bool> = (0..20)
        .map(|_| {
            assert_eq!(r.cache.retire(32, &r.m), 32);
            r.m.request[1].swap(0, Relaxed) == FORGET
        })
        .collect();
    assert_eq!(orders.iter().enumerate().filter(|o| *o.1).map(|o| o.0).collect::<Vec<_>>(), [15], "512 blocks");
}

/// A report says what a block was of, with no points in it and after a store to its bytes too.
#[test]
fn what_a_block_is_of_is_known_without_points_and_after_it_is_forgotten() {
    let r = Rig::new(1 << 16);
    let k = key(1, 0);
    r.publish(&k, &Unit { points: Vec::new(), ..unit(64, 0, 64, &[]) }).expect("room");
    let host = r.entry(&k) + 1;
    let inside = r.grace.enter(0).expect("nobody stops it");
    assert_eq!((r.cache.key_at(&inside, host), r.cache.point(&inside, host)), (Some(k), None));
    assert!(r.cache.still_has(&inside, host));
    let _ = r.cache.written(k.frame, !0, &r.m);
    assert_eq!(r.cache.key_at(&inside, host), Some(k));
    assert!(!r.cache.still_has(&inside, host));
    assert_eq!(r.cache.key_at(&inside, 0x8000), None);
}

/// A vCPU may come to a block by a link, and not see yet what was stored before that. This one doesn't at its first look.
#[test]
fn a_block_that_a_vcpu_does_not_see_yet_is_looked_up_under_the_lock() {
    let r = Rig::new(1 << 16);
    let id = r.publish(&key(1, 0), &unit(64, 0, 64, &[])).expect("room");
    let host = r.entry(&key(1, 0)) + 1;
    let inside = r.grace.enter(0).expect("nobody stops it");
    let late = || r.cache.fall_behind();
    late();
    assert_eq!(r.cache.block_at(&inside, host), Some(id));
    late();
    assert!(r.cache.still_has(&inside, host));
    late();
    assert_eq!(r.cache.block_at(&inside, 0x8000), None);
}

/// Two blocks of a page go in two retirements, and the vCPUs hear of the first in between.
#[test]
fn a_page_keeps_its_marks_when_the_vcpus_were_told_of_only_one_of_its_blocks() {
    let r = Rig::new(1 << 16);
    // Eight in a region. The first and the third are page 1's only ones.
    let k = |i: u64| if i == 0 || i == 2 { key(1, i * 32) } else { key(2 + i % 4, i * 24) };
    (0..128).for_each(|i| _ = r.publish(&k(i), &unit(128, 0, 24, &[])).expect("room"));
    assert_eq!(r.cache.retire(2, &r.m), 2);
    // A store to another page with a retired block would do that as well.
    r.cache.tell_now(&r.m);
    r.m.request.iter().for_each(|q| q.store(0, Relaxed));
    // This one looks at the other page.
    assert_eq!(r.cache.retire(1, &r.m), 1);
    assert_eq!(r.find(&k(0)), None);
    // And this one at page 1, which was told of and has no block left.
    assert_eq!(r.cache.retire(1, &r.m), 1);
    assert_eq!(r.m.request[1].load(Relaxed), 0);
    assert!(!r.cache.allow_writes(0x1000, || ()), "nobody was told of the second");
    r.cache.tell_now(&r.m);
    r.cache.retire(8, &r.m);
    assert!(r.cache.allow_writes(0x1000, || ()), "it came again");
}

/// The marks go last. A vCPU that is in a block and gets a write tag for its page, because another's store or a retirement took them, sees
/// that the block isn't the cache's any more.
#[test]
fn a_tag_for_the_page_of_a_removed_block_comes_with_the_news_that_it_is_gone() {
    const ROUNDS: usize = if cfg!(debug_assertions) { 20_000 } else { 200_000 };
    let r = Rig::new(1 << 20);
    let u = unit(16, 0, 64, &[]);
    let (turn, at) = (AtomicUsize::new(0), AtomicU32::new(0));
    let wait = |n: usize| {
        let since = std::time::Instant::now();
        while turn.load(Acquire) != n {
            // The other has failed.
            assert!(since.elapsed().as_secs() < 60, "turn {n} doesn't come");
            std::thread::yield_now();
        }
    };
    let given = std::thread::scope(|s| {
        let vcpu = s.spawn(|| {
            let mut given = 0;
            for i in 0..ROUNDS {
                wait(3 * i + 1);
                let (host, before) = (at.load(Relaxed), r.cache.removals());
                let inside = r.grace.enter(1).expect("nobody stops it");
                assert!(r.cache.still_has(&inside, host));
                turn.store(3 * i + 2, Release);
                // It tries until it gets one.
                while !r.cache.allow_writes(0x1000, || ()) {
                    std::hint::spin_loop();
                }
                given += 1;
                assert_ne!(r.cache.removals(), before, "round {i}: it has no reason to ask");
                assert!(!r.cache.still_has(&inside, host), "round {i}: a store to its own bytes would go unseen");
                drop(inside);
                turn.store(3 * i + 3, Release);
            }
            given
        });
        for i in 0..ROUNDS {
            let k = key(1, i as u64 % 8 * 64);
            loop {
                match r.publish(&k, &u) {
                    Ok(_) => break,
                    Err(Refused::Full(_)) => drop(r.evict()),
                    Err(e) => panic!("{e:?}"),
                }
            }
            at.store(r.entry(&k) + 9, Relaxed);
            turn.store(3 * i + 1, Release);
            wait(3 * i + 2);
            assert_eq!(r.store(k.frame + k.pc % 4096, 1), 1);
            wait(3 * i + 3);
        }
        vcpu.join().expect("no panic")
    });
    assert_eq!(given, ROUNDS);
}

/// A link isn't stored with release, so who comes by it may not see the block's record yet, and asks again.
#[test]
fn a_block_that_was_reached_by_a_link_has_its_number_and_its_points() {
    const BLOCKS: u64 = if cfg!(debug_assertions) { 30_000 } else { 300_000 };
    let r = Rig::new(1 << 20);
    let k = |i: u64| key(1 + i / 64 % 2, i % 64 * 64);
    let u = |i: u64| {
        let (from, to) = (k(i), k(i + 1));
        unit(16, i as u32, 64, &[(if from.frame == to.frame { ExitKind::SamePage } else { ExitKind::OtherPage }, to.pc)])
    };
    let first = r.publish(&k(0), &u(0)).expect("room");
    // How far the vCPU is.
    let reached = AtomicU64::new(0);
    let start = r.entry(&k(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            let (mut at, mut inside) = (start, r.grace.enter(1).expect("nobody stops it"));
            for i in 1..BLOCKS {
                let to = loop {
                    let to = r.m.goes(at + 8);
                    if to != at + 60 {
                        break to;
                    }
                    if inside.point() == Polled::Leave {
                        drop(inside);
                        inside = loop {
                            r.grace.park(1);
                            if let Some(inside) = r.grace.enter(1) {
                                break inside;
                            }
                        };
                    }
                    std::hint::spin_loop();
                };
                // Of another page's block the outer entry, one word in.
                let (key, point) = r.cache.point(&inside, to + 8).unwrap_or_else(|| panic!("block {i} has no record"));
                assert_eq!((key, point.guest), (k(i), 3));
                assert!(r.cache.block_at(&inside, to).is_some() && r.cache.still_has(&inside, to));
                at = to / 16 * 16;
                assert_eq!(r.m.word(at), i as u32);
                reached.store(i, Release);
            }
        });
        let mut from = first;
        for i in 1..BLOCKS {
            // The vCPU stays in the last one but one at most, so the key's old block can go, and its region too.
            while reached.load(Acquire) + 1 < i {
                std::hint::spin_loop();
            }
            let _ = r.store(k(i).frame + k(i).pc % 4096, 1);
            let to = loop {
                match r.publish(&k(i), &u(i)) {
                    Ok(id) => break id,
                    Err(Refused::Full(_)) => drop(r.evict()),
                    Err(e) => panic!("{e:?}"),
                }
            };
            assert!(r.link(from, 0, to), "{i}");
            from = to;
        }
    });
}

#[test]
#[should_panic(expected = "watching lines 0x0 of 0x1000")]
fn watching_nothing_is_a_mistake() {
    let _ = Rig::new(1 << 16).cache.watch(0x1000, 0);
}

#[test]
#[should_panic(expected = "watching lines 0x1 of 0x1040")]
fn watching_what_is_not_a_page_is_a_mistake() {
    let _ = Rig::new(1 << 16).cache.watch(0x1040, 1);
}

#[test]
fn bytes_written_after_they_were_watched_refuse_the_block() {
    let r = Rig::new(1 << 16);
    let u = unit(16, 0, 5, &[]);
    let source = r.source(0x1000, 1);
    assert_eq!(r.store(0x1000 + 0x40, 1), 0);
    assert!(r.publish_from(&source, &key(1, 0), &u).is_ok(), "nobody watched that line");
    let source = r.source(0x2000, 1);
    let _ = r.store(0x2000, 1);
    assert_eq!(r.publish_from(&source, &key(2, 0), &u), Err(Refused::Changed));
    // The marks are back, but they are another translator's.
    let source_2 = r.source(0x2000, 1);
    assert_eq!(r.publish_from(&source, &key(2, 0), &u), Err(Refused::Changed));
    assert!(r.publish_from(&source_2, &key(2, 0), &u).is_ok());
}

#[test]
fn a_unit_the_cache_cannot_hold_is_refused() {
    let r = Rig::new(1 << 16);
    let good = unit(16, 0, 5, &[(ExitKind::SamePage, 0)]);
    let exit = |at| Unit { exits: vec![Exit { at, ..good.exits[0] }], ..good.clone() };
    let mut wild = good.clone();
    wild.code[8..12].copy_from_slice(&1000u32.to_le_bytes());
    let bad = [
        exit(10),
        exit(64),
        wild,
        Unit { source_len: 0, ..good.clone() },
        Unit { outer: Some(64), ..good.clone() },
        Unit { code: Vec::new(), exits: Vec::new(), outer: None, ..good.clone() },
        Unit { code: vec![0; 4097], ..good.clone() },
        Unit { points: vec![good.points[1], good.points[0]], ..good.clone() },
    ];
    for (i, u) in bad.iter().enumerate() {
        assert_eq!(r.publish(&key(1, 0), u), Err(Refused::Broken), "{i}");
    }
    assert_eq!(r.publish(&key(1, 0xffe), &good), Err(Refused::Broken), "it goes on in another page");
    let source = r.source(0x1000, 1);
    assert_eq!(r.publish_from(&source, &key(1, 0x40), &good), Err(Refused::Broken), "not watched");
    assert_eq!(r.publish_from(&source, &key(2, 0), &good), Err(Refused::Broken), "another page's source");
    assert!(r.publish(&key(1, 0), &good).is_ok());
    assert!(Cache::new(0xffff, 8, 1).is_none());
}

#[test]
fn a_host_offset_leads_back_to_the_guest_instruction() {
    let r = Rig::new(1 << 16);
    for i in 0..3 {
        r.publish(&key(1, i * 64), &unit(15, 0, 5, &[])).expect("room");
    }
    let at = r.entry(&key(1, 64));
    let id = r.find(&key(1, 64)).map(|b| b.id);
    let _ = r.store(0x1040, 1);
    let inside = r.grace.enter(1).expect("nobody stops it");
    let guest = |host| r.cache.point(&inside, host).map(|(k, p)| (k, p.guest));
    // Whoever was in the block when it was removed may still ask.
    assert_eq!([at, at + 7, at + 8, at + 59].map(guest), [(0), (0), (3), (3)].map(|g| Some((key(1, 64), g))));
    assert_eq!([at + 60, at + 1000, 0xffff, !0].map(guest), [None; 4], "between blocks, and past them");
    assert_eq!([at, at + 59, at + 60, at - 1].map(|host| r.cache.block_at(&inside, host)), [id, id, None, None]);
    // It was found and is gone; its neighbor isn't.
    let other = r.entry(&key(1, 0));
    let before = r.cache.removals();
    let _ = r.cache.written(0x7000, !0, &r.m);
    assert_eq!(r.cache.removals(), before, "nothing was made from there");
    assert_eq!([at, at + 59, other, other + 60].map(|host| r.cache.still_has(&inside, host)), [false, false, true, false]);
}

#[test]
fn a_host_offset_names_the_block_after_its_region_was_filled_again() {
    let r = Rig::new(1 << 16);
    let k = |i: u64| Key { pc: VA + 0x1000 + i * 64, ..key(1, 0) };
    let publish = |i: u64| r.publish(&k(i), &unit(1024, i as u32, 64, &[]));
    for i in 0..16 {
        publish(i).expect("room");
    }
    let _ = r.evict();
    let id = publish(16).expect("room");
    let inside = r.grace.enter(1).expect("nobody stops it");
    assert_eq!(r.cache.block_at(&inside, 4095), Some(id), "the new block, not the 16th before it");
    assert_eq!(r.cache.block_at(&inside, 4096), r.cache.find(&inside, &k(1)).map(|b| b.id));
}

#[test]
fn a_tag_is_taken_away_before_the_bytes_are_read() {
    let r = Rig::new(1 << 16);
    let tag = &r.m.tags[1][1];
    assert!(r.cache.allow_writes(0x1000, || tag.store(true, Relaxed)));
    let inside = r.grace.enter(1).expect("nobody stops it");
    let first = r.cache.watch(0x1000, 1).clear(&r.cache, &r.grace, Some(0), &r.m);
    assert!(!tag.load(Relaxed));
    assert!(!r.cache.allow_writes(0x1000, || panic!("the page holds code")));
    let Err(first) = first.done(&r.cache) else { panic!("vCPU 1 may have a store on its way") };
    // The page is marked already, but the store is still on its way.
    let second = r.cache.watch(0x1000, 2).clear(&r.cache, &r.grace, None, &r.m);
    let Err(second) = second.done(&r.cache) else { panic!("the first translator hasn't waited yet") };
    assert_eq!(second.left().collect::<Vec<_>>(), [1]);
    assert_eq!(inside.point(), Polled::GoOn);
    assert!(first.done(&r.cache).is_ok() && second.done(&r.cache).is_ok());
    // Nobody has had a tag since, so nobody has to wait.
    assert!(r.cache.watch(0x1000, 4).clear(&r.cache, &r.grace, None, &r.m).done(&r.cache).is_ok());
    drop(inside);
}

/// The same for a single store beside code, for which there is no tag to take away.
#[test]
fn a_store_that_was_let_through_lands_before_its_line_is_read() {
    let r = Rig::new(1 << 16);
    let translate = |lines| r.cache.watch(0x1000, lines).clear(&r.cache, &r.grace, Some(0), &r.m).done(&r.cache);
    let inside = r.grace.enter(1).expect("nobody stops it");
    let allowed = |at, len| r.cache.allow_store(&inside, at, len);
    // Line 0 is marked, and nobody has a tag.
    assert!(translate(1).is_ok());
    assert!(!allowed(0x1000, 8) && !allowed(0x1040, 0) && !allowed(0x1ffc, 8), "to code, to nothing, and to two pages");
    assert!(allowed(0x107c, 8), "lines 1 and 2");
    assert!(translate(8).is_ok() && translate(1).is_ok(), "other lines");
    let Err(first) = translate(2) else { panic!("vCPU 1 may have a store on its way") };
    let Err(second) = translate(4) else { panic!("to both lines") };
    assert_eq!(second.left().collect::<Vec<_>>(), [1]);
    r.cache.store_is_over(&inside);
    assert_eq!(inside.point(), Polled::GoOn);
    assert!(first.done(&r.cache).is_ok() && second.done(&r.cache).is_ok());
    assert!(translate(2).is_ok(), "that store is over");
    // Lines 4 and 5: only the second is marked.
    assert!(translate(32).is_ok());
    assert!(!allowed(0x113c, 8) && allowed(0x1138, 8));
    drop(inside);
}

/// A vCPU stalls between its look at the marks and its tag, while a translation of the page comes and goes.
#[test]
fn a_tag_set_late_is_not_forgotten() {
    let r = Rig::new(1 << 16);
    let tag = &r.m.tags[1][1];
    let allowed = r.cache.allow_writes(0x1000, || {
        r.publish(&key(1, 0), &unit(16, 0, 5, &[])).expect("room");
        assert_eq!(r.store(0x1000, 1), 1);
        tag.store(true, Relaxed);
    });
    tag.fetch_and(allowed, Relaxed);
    let _source = r.source(0x1000, 1);
    assert!(!tag.load(Relaxed), "a store through it would go unseen");
}

/// The page's marks go while a translation waits, a vCPU gets a tag again, and a second translation waits for that. The
/// end of the first one's wait says nothing about the new tag.
#[test]
fn a_wait_from_before_a_new_tag_does_not_settle_the_page() {
    let r = Rig::new(1 << 16);
    let tag = &r.m.tags[1][1];
    let translate = |lines| r.cache.watch(0x1000, lines).clear(&r.cache, &r.grace, None, &r.m).done(&r.cache);
    assert!(r.cache.allow_writes(0x1000, || ()));
    let inside = r.grace.enter(1).expect("nobody stops it");
    let Err(first) = translate(1) else { panic!("vCPU 1 may have a store on its way") };
    let _ = r.cache.store(0x1000, 1, &r.m, || ());
    assert_eq!(inside.point(), Polled::GoOn);
    assert!(r.cache.allow_writes(0x1000, || tag.store(true, Relaxed)), "nothing there is code");
    let Err(second) = translate(2) else { panic!("vCPU 1 may have a store on its way, with its new tag") };
    assert!(!tag.load(Relaxed));
    assert!(first.done(&r.cache).is_ok());
    assert!(translate(4).is_err(), "the store may still be on its way");
    assert_eq!(inside.point(), Polled::GoOn);
    assert!(second.done(&r.cache).is_ok() && translate(8).is_ok());
}

fn elsewhere(k: Key, pages: u64) -> Key {
    Key { pc: k.pc + pages * 4096, ..k }
}

/// All that was published with it, moved, with its links its own.
#[test]
fn a_copy_is_the_block_as_it_was_published_at_the_other_address() {
    let r = Rig::new(1 << 16);
    let (here, near, far) = (key(1, 0x40), key(1, 0x80), key(2, 0x40));
    let exits = [(ExitKind::SamePage, near.pc), (ExitKind::OtherPage, far.pc), (ExitKind::Indirect, 0)];
    let from = r.publish_movable(&here, &unit(32, 9, 70, &exits)).expect("room");
    let near_id = r.publish_movable(&near, &unit(32, 0, 5, &[])).expect("room");
    let far_id = r.publish_movable(&far, &unit(32, 0, 5, &[])).expect("room");
    assert!(r.link(from, 0, near_id) && r.link(from, 1, far_id));

    let there = elsewhere(here, 0x123);
    assert_eq!(r.copy(&here), Copied::Block(r.find(&here).expect("published")), "it is there");
    let Copied::Block(copy) = r.copy(&there) else { panic!("it has a sibling") };
    assert_eq!(r.find(&there), Some(copy));
    assert_ne!(copy.id, from);
    let (old, new) = (r.entry(&here), copy.entry);
    assert_eq!((r.says(r.find(&here).expect("there")), r.says(copy)), (here.pc, there.pc));
    for at in (0..32 * 4).step_by(4).filter(|at| !(8..20).contains(at) && *at != OWN && *at != OWN + 4) {
        assert_eq!(r.m.word(old + at), r.m.word(new + at), "{at}");
    }
    for i in 0..3 {
        assert_eq!(r.m.goes(new + 8 + i * 4), new + (31 - i) * 4, "not where the first one's was linked to");
    }
    let blocks = [r.find(&here).expect("there"), copy];
    let inside = r.grace.enter(0).expect("nobody stops it");
    let point = |at| r.cache.point(&inside, at).map(|(k, p)| (k, p.guest));
    assert_eq!(point(new + 8), Some((there, 3)));
    assert_eq!(point(old + 8), Some((here, 3)));
    // The vCPU puts this one in its table, and the copy's code compares its own page's.
    let numbers = [&here, &there].map(|k| r.cache.page(k));
    assert_eq!(blocks.map(|b| r.cache.page_of(&inside, b)), numbers);
    assert_ne!(numbers[0], numbers[1]);
    drop(inside);

    // Its exits go to its own address's blocks alone, and arrive where a check of the number is.
    assert!(!r.link(copy.id, 0, near_id) && !r.link(copy.id, 1, far_id));
    let Copied::Block(near) = r.copy(&elsewhere(near, 0x123)) else { panic!("it has a sibling") };
    let Copied::Block(far) = r.copy(&elsewhere(far, 0x123)) else { panic!("it has a sibling") };
    assert!(r.link(copy.id, 0, near.id) && r.link(copy.id, 1, far.id));
    assert_eq!((r.m.goes(new + 8), r.m.goes(new + 12)), (near.entry, far.entry + 4));
    assert_eq!((r.m.goes(old + 8), r.m.goes(old + 12)), (r.entry(&key(1, 0x80)), r.entry(&key(2, 0x40)) + 4));

    // Copies are from the same bytes: one store takes all.
    assert_eq!(r.store(0x1040 + 69, 1), 4);
    assert_eq!(r.copy(&elsewhere(here, 5)), Copied::Nothing, "a dead block's bytes may be old");
}

/// Only through exits that lead to a block, at the copy's address, and only when a copy was made.
#[test]
fn a_copy_tells_where_the_originals_links_lead() {
    let r = Rig::new(1 << 16);
    let (here, near, far, other) = (key(1, 0x40), key(1, 0x80), key(2, 0x40), key(1, 0xc0));
    let exits = [(ExitKind::SamePage, other.pc), (ExitKind::OtherPage, far.pc), (ExitKind::Indirect, 0), (ExitKind::SamePage, near.pc)];
    let from = r.publish_movable(&here, &unit(32, 9, 40, &exits)).expect("room");
    let [near_id, far_id, _] = [near, far, other].map(|k| r.publish_movable(&k, &unit(32, 0, 5, &[])).expect("room"));
    assert!(r.link(from, 3, near_id) && r.link(from, 1, far_id));
    let ways = |by: u64| {
        let mut ways = Vec::new();
        let inside = r.grace.enter(0).expect("nobody stops it");
        assert!(matches!(r.cache.copy_ways(&inside, &elsewhere(here, by), &r.m, &mut ways), Copied::Block(_)));
        ways
    };
    let way = |exit, k, by| Way { exit, key: elsewhere(k, by) };
    assert_eq!(ways(0x123), [way(1, far, 0x123), way(3, near, 0x123)]);
    assert_eq!(ways(0x123), [], "it is there already");
    // The newest is the one that is copied, and that is the copy, whose exits have no links yet.
    assert_eq!(ways(0x77), []);
}

#[test]
fn the_way_out_of_a_copy_leads_to_the_block_without_groups_at_its_own_address() {
    let r = Rig::new(1 << 16);
    let (here, next) = (key(1, 0x40), key(1, 0x80));
    let without = |k: Key| Key { mode: CodeMode(MODE | CodeMode::ALONE), ..k };
    let from = r.publish_movable(&here, &unit(32, 0, 5, &[(ExitKind::Alone, next.pc)])).expect("room");
    let bare = Unit { outer: None, ..unit(32, 0, 5, &[]) };
    let old = r.publish(&without(next), &bare).expect("room");
    let Copied::Block(copy) = r.copy(&elsewhere(here, 0x123)) else { panic!("it has a sibling") };
    let new = r.publish(&without(elsewhere(next, 0x123)), &bare).expect("room");
    assert!(!r.link(copy.id, 0, old) && !r.link(from, 0, new));
    assert!(r.link(copy.id, 0, new) && r.link(from, 0, old));
}

#[test]
fn only_a_living_movable_block_of_the_same_place_and_mode_is_copied() {
    let r = Rig::new(1 << 16);
    let k = key(1, 0x40);
    let there = elsewhere(k, 7);
    assert_eq!(r.copy(&there), Copied::Nothing);
    r.publish(&k, &unit(32, 0, 5, &[])).expect("room");
    assert_eq!(r.copy(&there), Copied::Nothing, "nobody said what to change in it");
    assert_eq!(r.store(0x1040, 1), 1);
    r.publish_movable(&k, &unit(32, 0, 5, &[])).expect("room");
    for other in [Key { pc: there.pc + 1, ..there }, Key { frame: 0x3000, ..there }, Key { mode: CodeMode(MODE ^ 0xc), ..there }] {
        assert_eq!(r.copy(&other), Copied::Nothing, "{other:x?}");
    }
    assert_eq!(r.copy(&Key { pc: 0x40_0040, ..k }), Copied::Unfit, "constants are shorter down there");
    // Without a number for its page it has no entry for links, and the generator would give it one here.
    let bare = Unit { outer: None, ..unit(32, 0, 5, &[]) };
    let (bare, moves) = movable(&key(2, 0), &bare);
    r.cache.publish(&r.source(0x2000, 1), &key(2, 0), None, &bare, Some(&moves), &r.m).expect("room");
    assert_eq!(r.copy(&elsewhere(key(2, 0), 1)), Copied::Unfit);
    assert!(matches!(r.copy(&there), Copied::Block(_)));
}

/// Nobody watches a retired block's bytes any more. It is still there, and its hint too.
#[test]
fn a_retired_block_is_not_copied() {
    let r = Rig::new(1 << 16);
    // Two in each region.
    let k = |i: u64| key(i % 8, i / 8 * 64);
    for i in 0..32 {
        r.publish_movable(&k(i), &unit(512, 0, 64, &[])).expect("room");
    }
    assert_eq!(r.copy(&elsewhere(k(2), 9)), Copied::Nothing, "no room: who translates it evicts");
    let _ = r.evict();
    assert!(matches!(r.copy(&elsewhere(k(2), 9)), Copied::Block(_)));
    assert_eq!(r.cache.retire(2, &r.m), 2);
    assert_eq!((r.find(&k(2)), r.find(&k(3))), (None, None));
    assert_eq!(r.copy(&elsewhere(k(3), 9)), Copied::Nothing);
    // Copies are made from copies.
    let Copied::Block(b) = r.copy(&elsewhere(k(2), 2)) else { panic!("its first copy lives, and there is room") };
    assert_eq!(r.says(b), elsewhere(k(2), 2).pc);
}

/// What happens to a block after its code was read, and before the lock is held.
#[test]
fn a_block_is_copied_as_it_is_when_the_lock_is_held() {
    let r = Rig::new(1 << 16);
    let (k, to) = (key(1, 0x40), key(1, 0x80));
    let there = pack(&elsewhere(k, 9)).expect("a key");
    let from = r.publish_movable(&k, &unit(32, 0, 5, &[(ExitKind::SamePage, to.pc)])).expect("room");
    let to = r.publish_movable(&to, &unit(32, 0, 5, &[])).expect("room");
    let inside = r.grace.enter(0).expect("nobody stops it");
    let read = || r.cache.find_sibling(&inside, there, &r.m).expect("it lives");
    let copy = |s| r.cache.copy_sibling(&inside, s, there, &r.m, true, &mut Vec::new());
    let (before, late) = (read(), read());
    assert!(r.link(from, 0, to));
    let Copied::Block(b) = copy(before) else { panic!("a link takes nothing away") };
    assert_eq!(r.m.goes(b.entry + 8), b.entry + 31 * 4);
    assert_eq!(copy(late), Copied::Block(b), "somebody else has made it");
    let late = read();
    assert_eq!(r.store(0x1044, 1), 2);
    assert_eq!(copy(late), Copied::Nothing, "its bytes are old");
}

/// A hint from before its region was emptied names the block that is in its place now, if that has the same guest code. That block is
/// seen only once its code is there.
#[test]
fn an_old_hint_does_not_find_a_block_before_its_code() {
    struct Peeking<'a>(&'a Rig, &'a Inside<'a>, Packed, AtomicU32);
    impl Host for Peeking<'_> {
        fn write(&self, new: NewCode<'_>) {
            assert!(self.0.cache.find_sibling(self.1, self.2, &self.0.m).is_none(), "nothing is stored yet");
            self.3.fetch_add(1, Relaxed);
            self.0.m.write(new);
        }
        fn read(&self, at: u32, into: &mut [u8]) {
            self.0.m.read(at, into);
        }
        fn patch(&self, p: Patch) {
            self.0.m.patch(p);
        }
        fn serialize(&self) {
            self.0.m.serialize();
        }
        fn forget(&self, cpu: usize) {
            self.0.m.forget(cpu);
        }
        fn clear_write_tags(&self, cpu: usize, frame: u64) {
            self.0.m.clear_write_tags(cpu, frame);
        }
        fn poke(&self, cpu: usize) {
            self.0.m.poke(cpu);
        }
    }
    let r = Rig::new(1 << 16);
    let k = key(1, 0);
    // One in each region, and the first of them is `k`'s.
    r.publish_movable(&k, &unit(1024, 0, 5, &[])).expect("room");
    for i in 1..16 {
        r.publish_movable(&key(2, i * 64), &unit(1024, 0, 5, &[])).expect("room");
    }
    let _ = r.evict();
    let (u, moves) = movable(&k, &unit(1024, 0, 5, &[]));
    let (source, page) = (r.source(k.frame, !0), r.cache.page(&k));
    let inside = r.grace.enter(0).expect("nobody stops it");
    let there = pack(&elsewhere(k, 9)).expect("a key");
    let host = Peeking(&r, &inside, there, AtomicU32::new(0));
    r.cache.publish(&source, &k, page, &u, Some(&moves), &host).expect("room");
    assert_eq!(host.3.load(Relaxed), 1);
    assert!(r.cache.find_sibling(&inside, there, &r.m).is_some());
}

/// Runs `a(i)` and `b(i)` at the same moment on two threads, for each round `i`. What they return beside the answer is
/// dropped when both are through. In how many rounds both answers were "no": each writes, then looks for
/// what the other wrote, and without a fence between the two neither may see it.
pub fn both_missed<A, B>(a: impl Fn(usize) -> (bool, A) + Sync, b: impl Fn(usize) -> (bool, B) + Sync) -> usize {
    fn run<T>(at: &[AtomicUsize; 2], me: usize, f: impl Fn(usize) -> (bool, T)) -> Vec<bool> {
        let meet = |n: usize| {
            at[me].store(n, Release);
            let mut spins = 0;
            while at[1 - me].load(Acquire) < n {
                spins += 1;
                if spins % 10_000 == 0 { std::thread::yield_now() } else { std::hint::spin_loop() }
            }
        };
        let round = |i: usize| {
            meet(2 * i + 1);
            // Neither is always first.
            (0..i / [1, 16][me] % 16).for_each(|n| _ = std::hint::black_box(n));
            let (saw, _held) = f(i);
            meet(2 * i + 2);
            saw
        };
        (0..ROUNDS).map(round).collect()
    }
    let at = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&at, 0, &a));
        (run(&at, 1, b), a.join().expect("no panic"))
    });
    a.iter().zip(&b).filter(|(a, b)| !**a && !**b).count()
}

pub const ROUNDS: usize = 300_000;

/// What the cache should be, kept the slow way.
#[derive(Clone)]
struct Known {
    key: Key,
    id: BlockId,
    entry: u32,
    len: u32,
    lines: u64,
    exits: Vec<(ExitKind, u64)>,
    to: Vec<Option<BlockId>>,
    alive: bool,
}

#[test]
fn it_agrees_with_a_slow_model_over_random_steps() {
    for seed in 0..6 {
        let (r, mut x) = (Rig::new(1 << 16), Mixer(seed));
        let mut known: Vec<Known> = Vec::new();
        // The regions, oldest first; how many blocks of the oldest were retired; evictions.
        let mut order: Vec<u32> = Vec::new();
        let (mut retired, mut evictions, mut all_retired, mut copies, mut links) = (0, 0, 0, 0, 0);
        for step in 0..4000 {
            // The same code at three addresses, whose blocks lead to each other's.
            let far = x.below(3) * 16;
            let pick = |x: &mut Mixer| elsewhere(key(1 + x.below(3), x.below(10) * 90), far);
            match x.below(100) {
                0..15 => {
                    let k = pick(&mut x);
                    // The newest is known, and none in its stead when it goes first.
                    let same = |b: &&Known| b.key.frame == k.frame && b.key.pc % 4096 == k.pc % 4096;
                    let newest = known.iter().rfind(same).filter(|b| b.alive).cloned();
                    let copied = r.copy(&k);
                    let there = known.iter().find(|b| b.alive && b.key == k);
                    match (copied, there, newest) {
                        (Copied::Block(b), Some(t), _) => assert_eq!((b.id, b.entry), (t.id, t.entry)),
                        (Copied::Block(b), None, Some(from)) => {
                            let by = k.pc.wrapping_sub(from.key.pc);
                            let exits = from.exits.iter().map(|&(kind, to)| (kind, to.wrapping_add(by))).collect();
                            known.push(Known { key: k, id: b.id, entry: b.entry, exits, to: vec![None; from.to.len()], ..from });
                            assert_eq!(r.m.word(b.entry), r.m.word(from.entry));
                            if order.last() != Some(&(b.entry / 4096)) {
                                order.push(b.entry / 4096);
                            }
                            copies += 1;
                        }
                        (Copied::Nothing, None, None) => {}
                        (Copied::Nothing, None, Some(_)) => assert_eq!(order.len(), 16, "there is room"),
                        (what, ..) => panic!("{what:?} for {k:x?}"),
                    }
                }
                15..45 => {
                    let k = pick(&mut x);
                    let exits: Vec<_> = (0..x.below(4))
                        .map(|_| {
                            let t = pick(&mut x);
                            (if t.frame == k.frame { ExitKind::SamePage } else { ExitKind::OtherPage }, t.pc)
                        })
                        .collect();
                    let words = 64 + x.below(150) as u32;
                    let len = 1 + x.below(100) as u16;
                    match r.publish_movable(&k, &unit(words, step, len, &exits)) {
                        Ok(id) => match known.iter().find(|b| b.alive && b.key == k) {
                            Some(b) => assert_eq!(b.id, id),
                            None => {
                                let entry = r.entry(&k);
                                let to = vec![None; exits.len()];
                                let lines = emu_x86math::line_mask(k.pc, len.into());
                                known.push(Known { key: k, id, entry, len: words * 4, lines, exits, to, alive: true });
                                if order.last() != Some(&(entry / 4096)) {
                                    order.push(entry / 4096);
                                }
                            }
                        },
                        Err(e) => {
                            assert_eq!((e, order.len()), (Refused::Full(r.cache.evictions()), 16));
                            let region = order.remove(0);
                            evictions += 1;
                            all_retired += std::mem::take(&mut retired);
                            assert!(r.evict().gone().iter().eq(std::iter::once(&(region * 4096..(region + 1) * 4096))));
                            let gone: Vec<BlockId> = known.iter().filter(|b| b.entry / 4096 == region).map(|b| b.id).collect();
                            known.retain(|b| b.entry / 4096 != region);
                            unlink(&mut known, &gone);
                        }
                    }
                }
                45..50 => {
                    let (most, before) = (x.below(6) as usize, retired);
                    let mut gone = Vec::new();
                    // In the order they were published, and dead ones count.
                    let newest = known.last().map_or(0, |b| b.entry + b.len);
                    if order.len() == 16 && newest - order[15] * 4096 >= 2048 {
                        let of_oldest = |b: &&mut Known| b.entry / 4096 == order[0];
                        for b in known.iter_mut().filter(of_oldest).skip(retired).take(most) {
                            if b.alive {
                                gone.push(b.id);
                            }
                            (b.alive, retired) = (false, retired + 1);
                            b.to.fill(None);
                        }
                    }
                    assert_eq!(r.cache.retire(most, &r.m), retired - before);
                    unlink(&mut known, &gone);
                }
                50..90 if !known.is_empty() => {
                    let f = x.below(known.len() as u64) as usize;
                    let i = x.below(4) as usize;
                    let Some(&(_, target)) = known[f].exits.get(i) else { continue };
                    let Some(t) = known.iter().rev().find(|b| b.key.pc == target).cloned() else { continue };
                    let due = known[f].alive && t.alive;
                    assert_eq!(r.link(known[f].id, i as u16, t.id), due);
                    if due {
                        links += 1;
                        known[f].to[i] = Some(t.id);
                    }
                }
                _ => {
                    let (frame, at, len) = (0x1000 * (1 + x.below(3)), x.below(1000), 1 + x.below(80));
                    let lines = emu_x86math::line_mask(at, len);
                    let mut gone = Vec::new();
                    for b in known.iter_mut().filter(|b| b.alive && b.key.frame == frame && b.lines & lines != 0) {
                        b.alive = false;
                        gone.push(b.id);
                    }
                    assert_eq!(r.store(frame + at, len), gone.len());
                    unlink(&mut known, &gone);
                }
            }
            if step % 5 == 0 {
                check(&r, &known);
            }
        }
        assert!(
            evictions > 10 && all_retired > 20 && links > 20 && copies > 100,
            "seed {seed}: {evictions} evictions, {all_retired} retired, {links} links, {copies} copies"
        );
    }
}

/// No link leads to a block that is gone, or from one.
fn unlink(known: &mut [Known], gone: &[BlockId]) {
    for b in known {
        let own = gone.contains(&b.id);
        for to in &mut b.to {
            *to = to.filter(|t| !own && !gone.contains(t));
        }
    }
}

fn check(r: &Rig, known: &[Known]) {
    let entries: BTreeMap<u32, &Known> = known.iter().map(|b| (b.id.0, b)).collect();
    for b in known {
        let found = r.find(&b.key);
        assert_eq!(found == Some(Block { of: r.cache.id(), id: b.id, entry: b.entry }), b.alive, "{b:x?}", b = b.key);
        for (i, to) in b.to.iter().enumerate() {
            let goes = r.m.goes(b.entry + 8 + 4 * i as u32);
            let due = match to {
                None => b.entry + b.len - 4 - 4 * i as u32,
                Some(t) if b.exits[i].0 == ExitKind::SamePage => entries[&t.0].entry,
                Some(t) => entries[&t.0].entry + 4,
            };
            assert_eq!(goes, due);
        }
        if b.alive {
            assert_eq!(r.says(Block { of: r.cache.id(), id: b.id, entry: b.entry }), b.key.pc);
            assert_eq!(b.lines & !r.cache.watched(b.key.frame), 0, "every line of a block is watched");
        }
    }
}

/// Real threads as vCPUs over the whole of it: fast and slow stores, translations, copies, links, jump caches and evictions. A
/// guest line's value counts its stores, and a block carries the value it was translated from.
#[test]
fn no_vcpu_enters_an_old_block() {
    const CPUS: usize = 4;
    const LINES: usize = 12;
    /// Each line at two addresses.
    const PLACES: usize = 2 * LINES;
    let turns = if cfg!(debug_assertions) { 60_000 } else { 600_000 };
    let m = Machine::new(1 << 16, CPUS);
    let grace = Grace::new(CPUS);
    let cache = Cache::new(1 << 16, 8, CPUS).expect("room");
    let ram: Vec<AtomicU64> = (0..LINES).map(|_| AtomicU64::new(1)).collect();
    // The value of the last store to each line whose removal has been waited for.
    let settled: Vec<AtomicU64> = (0..LINES).map(|_| AtomicU64::new(0)).collect();
    // Two pages, 6 lines each. A block jumps to the next line, in its page or the other.
    let key = |p: usize| elsewhere(key(1 + (p % LINES) as u64 / 6, p as u64 % 6 * 64), (p / LINES * 16) as u64);
    let next = |p: usize| p / LINES * LINES + (p + 1) % LINES;
    let [evictions, fast, linked_up, copies] = [const { AtomicU32::new(0) }; 4];

    let fill = |cpu: usize, page: usize| {
        let tag = &m.tags[cpu][page];
        let allowed = cache.allow_writes(page as u64 * 4096, || tag.store(true, Relaxed));
        if !allowed {
            tag.store(false, Relaxed);
        }
        allowed
    };
    let vcpu = |cpu: usize| {
        let mut x = Mixer(cpu as u64 + 1);
        let mut jumps = [None::<u32>; PLACES];
        // The value of this vCPU's own last store to each line.
        let mut own = [0u64; LINES];
        'turn: for _ in 0..turns {
            let mut p = x.below(PLACES as u64) as usize;
            let mut l = p % LINES;
            let page = 1 + l / 6;
            let frame = page as u64 * 4096;
            match x.below(20) {
                // A TLB fill for a write.
                0..2 => {
                    fill(cpu, page);
                    continue;
                }
                // An instruction that stores to code, or something that fills the page.
                n @ 2..4 => {
                    let (at, len, all) =
                        if n == 2 { (frame + l as u64 % 6 * 64, 8, l..l + 1) } else { (frame, 4096, l / 6 * 6..l / 6 * 6 + 6) };
                    let ((), removed) = cache.store(at, len, &m, || all.clone().for_each(|l| own[l] = ram[l].fetch_add(1, Relaxed) + 1));
                    removed.start(&grace, Some(cpu)).wait(&|c| m.poke(c));
                    all.for_each(|l| _ = settled[l].fetch_max(own[l], Release));
                    if n == 2 || !fill(cpu, page) {
                        continue;
                    }
                    // Nothing on the page is code, so now it stores there as translated code does.
                }
                _ => {}
            }
            let Some(inside) = grace.enter(cpu) else {
                grace.park(cpu);
                continue;
            };
            let asked = || m.request[cpu].load(Relaxed) != 0;
            // Takes its request bits, does what they ask and says so. Whether it may stay. When it still has its jumps, it sometimes
            // waits a little for another request before it says so, and then for that one's store to be over: a vCPU that didn't look
            // at the word again would jump to the old block of `l`.
            let answer = |jumps: &mut [Option<u32>; PLACES], x: &mut Mixer, l: usize| {
                let wait = |done: &dyn Fn() -> bool| (0..5000).any(|_| done() || std::hint::black_box(false));
                let bits = m.request[cpu].swap(0, Relaxed);
                if bits & FORGET != 0 {
                    *jumps = [None; PLACES];
                }
                let before = settled[l].load(Relaxed);
                let again = bits & FORGET == 0 && x.below(4) == 0 && wait(&asked);
                let polled = inside.point();
                if again {
                    wait(&|| settled[l].load(Relaxed) != before);
                }
                polled == Polled::GoOn
            };
            while asked() {
                if !answer(&mut jumps, &mut x, l) {
                    continue 'turn;
                }
            }
            // The block it is in.
            let mut now: Option<Block> = None;
            for _ in 0..8 {
                // Translated code stores through a tag it has checked, and nobody hears of it.
                if x.below(3) == 0 && m.tags[cpu][1 + l / 6].load(Relaxed) {
                    own[l] = ram[l].fetch_add(1, Relaxed) + 1;
                    fast.fetch_add(1, Relaxed);
                }
                // The stores it knows of, before each look at its request word. So those count whose wait its own `point` has ended.
                // Later ones don't: a store that finds its block removed already by another, which still waits, doesn't wait itself.
                let mut floor = settled[l].load(Acquire).max(own[l]);
                while asked() {
                    if !answer(&mut jumps, &mut x, l) {
                        continue 'turn;
                    }
                    now = None;
                    floor = settled[l].load(Acquire).max(own[l]);
                }
                // Through the link, if the exit has one. Another page's outer entry is one word in.
                let linked = now.map(|b| m.goes(b.entry + 8)).filter(|&to| Some(to) != now.map(|b| b.entry + 60));
                let entry = linked.map(|to| to / 16 * 16).or(jumps[p]);
                let found = cache.find(&inside, &key(p));
                let Some(entry) = entry.or(found.map(|b| b.entry)) else { break };
                jumps[p] = Some(entry);
                assert_eq!(m.word(entry) as usize, l, "the block's code was overwritten");
                let value = u64::from(m.word(entry + 12));
                assert!(value >= floor, "line {l}: a block from value {value} after a store of {floor}");
                if let (Some(from), Some(to), None) = (now, found, linked) {
                    let link = Link { from: from.id, exit: 0, to: to.id };
                    let done = match cache.link(link, &m) {
                        Linked::Later => cache.link_all(&[link], &m) == 1,
                        now => now == Linked::Done,
                    };
                    linked_up.fetch_add(done.into(), Relaxed);
                }
                now = found.filter(|b| b.entry == entry);
                p = next(p);
                l = p % LINES;
            }
            if cache.find(&inside, &key(p)).is_some() {
                continue;
            }
            if x.below(4) > 0 && matches!(cache.copy(&inside, &key(p), &m), Copied::Block(_)) {
                copies.fetch_add(1, Relaxed);
                continue;
            }
            drop(inside);
            let source = cache.watch(key(p).frame, 1 << (l % 6)).clear(&cache, &grace, Some(cpu), &m).wait(&cache, &m);
            let value = ram[l].load(Relaxed);
            let kind = if next(p).is_multiple_of(6) { ExitKind::OtherPage } else { ExitKind::SamePage };
            let mut u = unit(if x.below(4) == 0 { 1024 } else { 16 }, l as u32, 64, &[(kind, key(next(p)).pc)]);
            u.code[8..12].copy_from_slice(&48u32.to_le_bytes());
            u.code[12..16].copy_from_slice(&(value as u32).to_le_bytes());
            let (u, moves) = movable(&key(p), &u);
            cache.retire(2, &m);
            if let Err(Refused::Full(seen)) = cache.publish(&source, &key(p), cache.page(&key(p)), &u, Some(&moves), &m) {
                let stopped = grace.exclusive(Some(cpu), &|c| m.poke(c));
                let _ = cache.evict(&stopped, seen, &m);
                evictions.fetch_add(1, Relaxed);
            }
        }
    };
    std::thread::scope(|s| {
        for cpu in 0..CPUS {
            let vcpu = &vcpu;
            s.spawn(move || vcpu(cpu));
        }
    });
    let inside = grace.enter(0).expect("nobody is left to stop it");
    for (p, stored) in ram.iter().chain(&ram).enumerate() {
        if let Some(b) = cache.find(&inside, &key(p)) {
            assert_eq!(u64::from(m.word(b.entry + OWN)) | u64::from(m.word(b.entry + OWN + 4)) << 32, key(p).pc);
            assert_eq!(u64::from(m.word(b.entry + 12)), stored.load(Relaxed), "place {p}: a store went unseen");
        }
    }
    let counts = [&evictions, &fast, &linked_up, &copies].map(|c| c.load(Relaxed));
    assert!(counts.iter().all(|&c| c > 100), "evictions, fast stores, links and copies: {counts:?}");
}
