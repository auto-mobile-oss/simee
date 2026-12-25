//! What a vCPU asks the cache without its lock, and blocks that are retired one at a time, with one order for several: the part of the blocks' model that
//! knows which block is at every host offset.
//!
//! `x86-retire`, `x86-retired-marks`, `x86-tag-inside` and `x86-host-offset` are the machine of `x86-blocks` with other weights, each with a
//! bug of its own:
//!
//! - `store-without-order`: the vCPUs haven't been told to forget a retired block yet, and a store to its line doesn't tell them either. Its
//!   vCPU takes the old block from its jump cache (`stale`);
//! - `marks-before-order`: a page whose last block is retired loses its marks before the vCPUs are told. A store there doesn't come to the
//!   cache at all, and a vCPU that is in the block gets a write tag for its own page (`stale` or `tagged`);
//! - `alive-after-unmark`: a removed block stays alive in the index until the vCPU that removed it takes its next step. Another one,
//!   which is in the block, gets a write tag for the block's own page, asks, and goes on in it (`tagged`);
//! - `read-across-reuse`: a vCPU keeps a host offset while it is outside, and asks about it when it is back (`offset`).
//!
//! Without a planted bug, every answer is also compared with what is known, for every block after every step and inside every call of the
//! `Host`: the lock is held there, so a read that took it would hang. With one, only what the vCPUs do counts: they have to fall for it.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use emu_x86cache::{Block, BlockId, Cache, Evictions, Grace, Host as _, Inside, PageId};
use emu_x86gen::{FlagsAt, Key, Point};
use serde_json::Value;
use tear_host::{Choice, Failure, Hosts, Sent, Test, TestInfo, World};

use super::{Act, Answer, BlocksTest, CACHE, CPUS, Doing, EXIT, LINES, Machine, MachineHost, Outcome, Slot, fail, key};

const NO_ORDER: &str = "store-without-order";
const EARLY: &str = "marks-before-order";
const LATE_DEATH: &str = "alive-after-unmark";
const ACROSS: &str = "read-across-reuse";

/// A line's points, which no other line's block has: from the entry on, from the exit on, and from a place between that and the stub.
pub fn points(line: usize) -> Vec<Point> {
    let point = |i: usize, host| Point { host, guest: (i * 16 + line) as u16, flags: FlagsAt::Host };
    vec![point(0, 0), point(1, EXIT), point(2, EXIT + 24)]
}

/// A block whose code is in the cache's memory, found or not.
#[derive(Clone, Debug)]
struct Known {
    id: BlockId,
    key: Key,
    len: u32,
    page: Option<PageId>,
    points: Vec<Point>,
}

/// What the next block to be written is: its key, its page's number and its points.
type Next = (Key, Option<PageId>, Vec<Point>);

/// The place a vCPU knows from the block it was last in.
#[derive(Clone, Copy)]
pub struct Kept {
    host: u32,
    id: BlockId,
}

/// Which block is where, by the calls that the cache makes.
pub struct Truth {
    cache: Slot<Option<Arc<Cache>>>,
    /// Of somebody who only looks on. What is asked wants to see that its caller is inside.
    watcher: Slot<Option<Inside<'static>>>,
    next: Slot<Option<Next>>,
    /// By entry.
    blocks: Slot<BTreeMap<u32, Known>>,
    /// Those whose code is written, and which are nobody's yet.
    written: Slot<BTreeMap<u32, Known>>,
    region: Slot<u32>,
    breach: Slot<Option<(&'static str, String)>>,
    /// With a bug planted, nobody looks on.
    blind: Slot<bool>,
    /// Blocks were retired since the vCPUs were last told.
    pub(super) untold: Slot<bool>,
}

impl Default for Truth {
    fn default() -> Truth {
        let alone: &'static Grace = Box::leak(Box::new(Grace::new(1)));
        let watcher = Slot::default();
        watcher.set(alone.enter(0));
        let (cache, next, blocks, written, region, breach, blind, untold) = Default::default();
        Truth { cache, watcher, next, blocks, written, region, breach, blind, untold }
    }
}

impl Truth {
    pub fn start(&self, cache: &Arc<Cache>, planted: bool, region: u32) {
        self.region.set(region);
        self.cache.set(Some(cache.clone()));
        self.blind.set(planted);
    }

    pub fn publishing(&self, key: Key, page: Option<PageId>, points: Vec<Point>) {
        self.next.set(Some((key, page, points)));
    }

    pub fn written(&self, entry: u32, len: u32) {
        let (key, page, points) = self.next.take().expect("the model said what it publishes");
        self.written.borrow().insert(entry, Known { id: BlockId(!0), key, len, page, points });
    }

    pub fn published(&self, id: BlockId, entry: u32) {
        let known = self.written.borrow().remove(&entry).expect("its code was written");
        self.blocks.borrow().insert(entry, Known { id, ..known });
    }

    /// How many regions the cache has emptied since the last call.
    pub fn take_evictions(&self) -> u32 {
        self.cache.borrow().as_ref().map_or(0, |c| c.take_evictions())
    }

    pub fn evicted(&self, gone: &Range<u32>) {
        self.blocks.borrow().retain(|entry, _| !gone.contains(entry));
    }

    fn at(&self, entry: u32) -> Option<Known> {
        self.blocks.borrow().get(&entry).cloned()
    }

    /// Whether lookups find the block at `entry`.
    pub fn lives(&self, entry: u32) -> bool {
        self.at(entry).is_some_and(|b| self.living(&b.key) == Some(entry))
    }

    /// The region that the next blocks to be retired are in.
    fn oldest(&self) -> Option<u32> {
        let blocks = self.blocks.borrow();
        let (entry, _) = blocks.iter().reduce(|a, b| if a.1.id.is_after(b.1.id) { b } else { a })?;
        Some(entry / self.region.get())
    }

    /// The entry of the block of `key` that can be found.
    fn living(&self, key: &Key) -> Option<u32> {
        let (cache, watcher) = (self.cache.borrow(), self.watcher.borrow());
        Some(cache.as_ref()?.find(watcher.as_ref()?, key)?.entry)
    }

    fn is_full(&self) -> bool {
        let blocks = self.blocks.borrow();
        let regions: std::collections::BTreeSet<u32> = blocks.keys().map(|e| e / self.region.get()).collect();
        regions.len() == 16
    }

    /// Asks for every block what vCPUs ask, from inside a call that the cache makes with its lock held. `told`: whatever was removed until
    /// now, the vCPUs are being told to forget, so it has to be known as gone.
    pub fn look(&self, told: bool) {
        if !self.blind.get()
            && let Err(e) = self.compare(told)
        {
            self.breach.borrow().get_or_insert(e);
        }
    }

    fn compare(&self, told: bool) -> Result<(), (&'static str, String)> {
        let (cache, watcher) = (self.cache.borrow(), self.watcher.borrow());
        let (Some(cache), Some(inside)) = (&*cache, &*watcher) else { return Ok(()) };
        for (&entry, b) in &*self.blocks.borrow() {
            let block = Block { id: b.id, entry };
            // One that only fills a region has no points.
            let places = [entry + b.len - 1, entry, entry + EXIT, entry + EXIT + 25];
            for &host in &places[..if b.points.is_empty() { 1 } else { 4 }] {
                let id = cache.block_at(inside, host);
                if id != Some(b.id) {
                    return Err(("offset", format!("{host:#x} is in {:?}, and the cache says {id:?}", b.id)));
                }
                let due = b.points.iter().rfind(|p| p.host <= host - entry).map(|&p| (b.key, p));
                let point = cache.point(inside, host);
                if point != due {
                    return Err(("offset", format!("{host:#x} is at {due:?}, and the cache says {point:?}")));
                }
            }
            let (found, alive) = (cache.find(inside, &b.key) == Some(block), cache.still_has(inside, entry + EXIT));
            if found && !alive || told && alive && !found {
                return Err(("alive", format!("the block at {entry:#x}: found is {found}, and still there is {alive}")));
            }
            // For one that compares no number it would take the lock.
            if b.page.is_some() && cache.page_of(inside, block) != b.page {
                return Err(("page", format!("{:?} compares {:?}, and the cache says something else", b.id, b.page)));
            }
        }
        Ok(())
    }

    /// The same between two steps, and what takes the lock: where no block is, and the numbers that pages have now.
    fn compare_all(&self) -> Result<(), (&'static str, String)> {
        self.compare(true)?;
        let (cache, watcher) = (self.cache.borrow(), self.watcher.borrow());
        let (Some(cache), Some(inside)) = (&*cache, &*watcher) else { return Ok(()) };
        let blocks = self.blocks.borrow();
        for (&entry, b) in &*blocks {
            let end = entry + b.len;
            if !blocks.contains_key(&end)
                && (cache.block_at(inside, end), cache.point(inside, end), cache.still_has(inside, end)) != (None, None, false)
            {
                return Err(("offset", format!("no block is at {end:#x}, and the cache has one")));
            }
            if b.page.is_some() && cache.find(inside, &b.key).is_some_and(|f| f.id == b.id) && cache.page(&b.key) != b.page {
                return Err(("page", format!("{:?} is found, and its page has another number than {:?}", b.id, b.page)));
            }
        }
        Ok(())
    }
}

impl Machine {
    /// One hold of the lock.
    pub(super) fn retire_one(&mut self, v: usize, tell: usize) {
        self.clear_one(v, |m| m.cache.retire_some(1, tell, m.grace, &*m.memory));
    }

    /// The same for an eviction. Whether the region is cleared out.
    pub(super) fn evict_step(&mut self, v: usize, seen: Evictions) -> bool {
        self.clear_one(v, |m| m.cache.evict_step(seen, m.grace, &*m.memory))
    }

    fn clear_one<T>(&mut self, v: usize, clear: impl FnOnce(&Machine) -> T) -> T {
        // Before: who is told of it is told in the call.
        self.memory.truth.untold.set(true);
        self.before_clearing();
        let did = clear(self);
        self.after_clearing();
        if self.planted(NO_ORDER) {
            self.cache.forgo_orders();
        }
        if self.planted(EARLY) {
            self.cache.unmark_early();
        }
        self.removed_by(Some(v));
        did
    }

    /// With `alive-after-unmark`, the blocks that `v` removed are dead in the index only with its next step. Nobody's are at once.
    pub(super) fn removed_by(&mut self, v: Option<usize>) {
        self.burier = v;
        if v.is_none() {
            self.bury();
        }
    }

    pub(super) fn bury(&mut self) {
        if self.planted(LATE_DEATH) {
            self.cache.bury_late(false);
            self.cache.bury_late(true);
            self.burier = None;
        }
    }

    /// Before each step of `v`.
    pub(super) fn begins(&mut self, v: usize) {
        if self.burier == Some(v) {
            self.bury();
        }
    }

    /// It got into the block at `entry`.
    pub(super) fn keep_place(&mut self, v: usize, entry: u32) {
        self.cpus[v].kept = self.memory.truth.at(entry).map(|b| Kept { host: entry + EXIT, id: b.id });
    }

    /// It has gone inside, or polled there. What it knew from before is about code that may have been replaced.
    pub(super) fn drop_place(&mut self, v: usize) {
        if !self.planted(ACROSS) {
            self.cpus[v].kept = None;
        }
    }

    /// Whose exit it is that `v` leaves through.
    pub(super) fn left_through(&self, v: usize, inside: &Inside<'_>, entry: u32) -> Result<Option<BlockId>, Failure> {
        let id = self.cache.block_at(inside, entry + EXIT);
        match self.memory.truth.at(entry) {
            Some(b) if id == Some(b.id) => Ok(id),
            b => Err(fail("offset", format!("vCPU {v} leaves {b:?} at {entry:#x}, and the cache says {id:?}"))),
        }
    }

    /// The number of the page of a block that `v` just found.
    pub(super) fn ask_page(&self, v: usize, inside: &Inside<'_>, block: Block) -> Outcome {
        let page = self.cache.page_of(inside, block);
        match self.memory.truth.at(block.entry) {
            Some(b) if page.is_some() && page == b.page => Ok(()),
            b => Err(fail("page", format!("vCPU {v} finds {b:?}, and the cache says that its page is {page:?}"))),
        }
    }

    /// What a vCPU does in translated code that asks about its block. `None` when it went out.
    pub(super) fn ask(&mut self, v: usize, inside: Inside<'static>, action: &Act) -> Result<Option<Inside<'static>>, Failure> {
        let at = self.memory.at[v].get();
        match (action, at) {
            (Act::Ask { .. }, _) => {
                let Some(Kept { host, id }) = self.cpus[v].kept else { return Ok(Some(inside)) };
                let said = self.cache.block_at(&inside, host);
                if said != Some(id) {
                    return Err(fail("offset", format!("vCPU {v} was in {id:?} at {host:#x}, and the cache says {said:?}")));
                }
                let point = self.cache.point(&inside, host);
                let due = self.memory.truth.at(host - EXIT).map(|b| (b.key, b.points[1]));
                if point.is_none() || point != due {
                    return Err(fail("offset", format!("vCPU {v} was at {due:?} at {host:#x}, and the cache says {point:?}")));
                }
            }
            // A miss for a write, which the runtime fills without leaving the block.
            (&Act::Write { page, .. }, Some(at)) => {
                let tag = &self.memory.tags[v][page];
                if !self.cache.allow_writes((page as u64 + 1) * 4096, || tag.set(true)) {
                    tag.set(false);
                    return Ok(Some(inside));
                }
                let frame = key(page * 2).frame;
                self.goes_on(v, &inside, at, &format!("gets a write tag for {frame:#x}"), |b| b.frame == frame)?;
            }
            // The walk sets a bit in the page's table, which is guest RAM like any other.
            (&Act::Walk { line, .. }, Some(at)) => {
                let (cache, memory) = (self.cache.clone(), self.memory.clone());
                let place = key(line).frame + key(line).pc % 4096;
                self.excuse(line);
                let ((), removed) = cache.store(place, 8, &*memory, || self.ram[line] += 1);
                let value = self.ram[line];
                self.cpus[v].own[line] = value;
                self.removed_by(Some(v));
                if removed.has_told() {
                    // It has to wait for the others, and does so outside.
                    self.memory.at[v].set(None);
                    self.goes_out(v);
                    drop(inside);
                    let waiting = removed.start(self.grace, Some(v));
                    waiting.left().for_each(|c| memory.poke(c));
                    self.cpus[v].doing = Doing::Removing(waiting, line, value);
                    return Ok(None);
                }
                self.settle(line, value)?;
                self.goes_on(v, &inside, at, &format!("stores in a walk to line {line}"), |b| *b == key(line))?;
            }
            _ => {}
        }
        Ok(Some(inside))
    }

    /// As `Found::fill` in emu-x86soft: it asks only when something was removed since its last look. `own` is whether what it did can
    /// change the bytes of a block, or let the block do that and nobody hear of it.
    fn goes_on(&mut self, v: usize, inside: &Inside<'_>, at: u32, what: &str, own: impl Fn(&Key) -> bool) -> Outcome {
        let now = self.cache.removals();
        if now != self.cpus[v].removals {
            if !self.cache.still_has(inside, at + EXIT) {
                self.memory.at[v].set(None);
                return Ok(());
            }
            self.cpus[v].removals = now;
        }
        let Some(b) = self.memory.truth.at(at) else {
            return Err(fail("freed", format!("vCPU {v} is at {at:#x}, where there is no block of code")));
        };
        if own(&b.key) && self.cache.find(inside, &b.key).is_none_or(|f| f.id != b.id) {
            let msg = format!("vCPU {v} {what} and goes on in {:?}, which was made from there and is removed", b.id);
            return Err(fail("tagged", msg));
        }
        Ok(())
    }

    /// Between two steps, everything that can be known from outside.
    pub(super) fn look_on(&self) -> Outcome {
        if self.bug.is_some() {
            return Ok(());
        }
        let truth = &self.memory.truth;
        if let Some((name, msg)) = truth.breach.take() {
            return Err(fail(name, format!("inside a call: {msg}")));
        }
        truth.compare_all().map_err(|(name, msg)| fail(name, msg))?;
        self.untold()
    }

    /// No line loses its mark while a vCPU gets to a removed block of it, and hasn't been told to forget it. As it does it serializes, and
    /// that is what keeps its CPU from bytes it fetched ahead. One that did, and went on in the block it was in, may stay there until it polls.
    fn untold(&self) -> Outcome {
        let lives = |entry: u32| {
            self.memory.truth.at(entry).filter(|b| {
                let watcher = self.memory.truth.watcher.borrow();
                watcher.as_ref().and_then(|i| self.cache.find(i, &b.key)).is_some_and(|f| f.id == b.id)
            })
        };
        for v in 0..CPUS {
            let jumps = (0..LINES).filter_map(|l| Some((self.cpus[v].jumps[l]?, l)));
            let at = self.memory.at[v].get().into_iter().filter_map(|at| {
                let b = self.memory.truth.at(at)?;
                Some((at, (0..LINES).find(|&l| key(l) == b.key)?))
            });
            for (entry, line) in jumps.chain(at) {
                let marked = self.cache.watched(key(line).frame) >> (line % 2) & 1 == 1;
                let lives = lives(entry).is_some_and(|b| b.key == key(line));
                let told = self.memory.forget[v].get() || self.cpus[v].old == Some(entry);
                if !lives && !marked && !told {
                    let msg =
                        format!("vCPU {v} gets to the removed block of line {line} at {entry:#x}, isn't told, and nobody watches the line");
                    return Err(fail("untold", msg));
                }
            }
        }
        Ok(())
    }
}

/// What a test of the machine is after.
#[derive(Clone, Copy, PartialEq)]
pub enum Focus {
    Retire,
    Marks,
    TagInside,
    HostOffset,
}

impl Focus {
    pub fn retires(self) -> bool {
        matches!(self, Focus::Retire | Focus::Marks)
    }
}

/// The steps that are here, beside the others. `lines` as in [`BlocksTest`].
pub fn choices(m: &Machine, lines: usize, focus: Option<Focus>) -> Vec<Choice<Act>> {
    let mut c = Vec::new();
    let mut add = |weight: u32, a: Act| c.push(Choice::exact(a).weight(weight));
    let much = |f: Focus, few: u32, many: u32| if focus == Some(f) { many } else { few };
    let full = m.memory.truth.is_full();
    let truth = &m.memory.truth;
    let inside = || m.cpus.iter().filter(|c| matches!(c.doing, Doing::Inside(_)));
    // Whether somebody inside has a line's block in its jump cache.
    let known = |line: usize| inside().any(|c| c.jumps[line].is_some());
    // The next one to be retired is one of those.
    let aimed = truth.oldest().is_some_and(|region| {
        (0..lines).any(|l| known(l) && truth.living(&key(l)).is_some_and(|entry| entry / truth.region.get() == region))
    });
    // Before the vCPUs are told, stores to what is gone and jumps to it are what matters.
    let retiring = focus.is_some_and(Focus::retires) && truth.untold.get();
    let exposed = |line: usize| retiring && known(line) && truth.living(&key(line)).is_none();
    // Whose block a store just removed.
    let removing = |page: usize| m.cpus.iter().any(|c| matches!(c.doing, Doing::Removing(_, line, _) if line / 2 == page));
    // A page gives a tag once it has no block, and the last one to go should be one that a vCPU is in.
    let last = |line: usize| {
        let other = truth.living(&key(line ^ 1)).is_some();
        let entry = truth.living(&key(line));
        let used = entry.is_some() && (0..CPUS).any(|v| m.memory.at[v].get() == entry);
        focus == Some(Focus::TagInside) && entry.is_some() && used != other
    };
    for (v, cpu) in m.cpus.iter().enumerate() {
        for line in 0..lines {
            match &cpu.doing {
                Doing::Outside if exposed(line) => add(20, Act::Store { v, line }),
                Doing::Outside if last(line) => add(8, Act::Store { v, line }),
                Doing::Inside(_) if exposed(line) && cpu.jumps[line].is_some() => add(12, Act::Find { v, line }),
                _ => {}
            }
        }
        match &cpu.doing {
            Doing::Outside if full => {
                for tell in [1, 3, 6] {
                    add(if focus.is_some_and(Focus::retires) && aimed { 10 } else { 1 }, Act::Slice { v, tell });
                }
                if focus == Some(Focus::HostOffset) {
                    add(6, Act::Evict { v });
                }
            }
            Doing::Inside(_) if cpu.landing.is_none() && cpu.answer == Answer::Done => {
                if cpu.kept.is_some() {
                    add(much(Focus::HostOffset, 1, 10), Act::Ask { v });
                }
                if let Some(at) = m.memory.at[v].get() {
                    for page in 0..lines / 2 {
                        add(much(Focus::TagInside, 1, if removing(page) { 30 } else { 8 }), Act::Write { v, page });
                    }
                    let own = m.memory.truth.at(at);
                    for line in (0..lines).filter(|&l| focus.is_some() || own.as_ref().is_some_and(|b| b.key == key(l))) {
                        add(1, Act::Walk { v, line });
                    }
                }
            }
            _ => {}
        }
    }
    c
}

pub struct ReadsTest(pub Focus);

impl ReadsTest {
    fn base(&self) -> BlocksTest {
        // One page loses its last block sooner than two.
        BlocksTest { first: self.0 == Focus::TagInside, once: false }
    }
}

impl Test for ReadsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let (id, what, bug) = match self.0 {
            Focus::Retire => ("x86-retire", "blocks retired a few at a time against stores to them", NO_ORDER),
            Focus::Marks => ("x86-retired-marks", "the marks of pages whose blocks were retired", EARLY),
            Focus::TagInside => ("x86-tag-inside", "a write tag for the page of the block that a vCPU is in", LATE_DEATH),
            Focus::HostOffset => ("x86-host-offset", "host offsets against evictions", ACROSS),
        };
        TestInfo {
            id: id.into(),
            description: Some(format!("emu_x86cache::Cache: {what}")),
            max_steps: Some(60),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost { warm: true, full: self.0 != Focus::TagInside, bytes: CACHE })
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        self.base().offers(w.app::<Machine>("machine"), Some(self.0))
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("machine", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
