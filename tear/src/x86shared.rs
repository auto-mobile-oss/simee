//! `x86-shared-*`: which form of user code a vCPU of simee's own x86-64 CPU translator gets (`emu_x86cache::Form`, #4837): a block for its
//! address, or a shared one for every address that a page of RAM is at.
//!
//! Two vCPUs in two processes have two pages of RAM at any of three addresses, two blocks in each, which jump to each other. A vCPU goes
//! there by an indirect jump or by the exit it is at, calls and returns, asks for a block of its own when it is in a shared one, stores to the
//! code, maps another page at an address, or makes room. `emu_x86cache::Cache` is the real one. What `emu-x86run` and `emu-x86soft` do
//! around it is here in a few lines: the jump cache, the word that says which page a shared block is at (it is set at the block's start,
//! which a link passes by), what an invalidation and an order to forget drop, and the way from one kind of block to the other.
//!
//! No threads, and each action is over before the next one begins: `x86-blocks` and `x86-serialize-*` have what comes in between, which is
//! the same for both kinds.
//!
//! Invariants: `place`: whoever arrives in a block is at the address that the block takes itself for; `stale`: it is of the page of RAM that
//! is mapped there, and of its newest bytes; `freed`: there is a block; `own`: who asked for a block of its own gets one, and a block for the
//! address goes before a shared one; `kinds`: no link leads from one kind to the other.
//!
//! `--plant-bug`, one for each test: `start-passed-by` lets the jump cache lead to where links do; `jumps-stay` keeps shared blocks'
//! jumps at an invalidation, as if their page weren't noted; `returns-stay` has a shared block go on behind its call when that returns,
//! without a look at whose page it is; `asked-in-vain` gives a shared block to who asked for its own.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use emu_x86cache::{BlockId, Cache, Form, Grace, Host as Code, Link, Linked, PageId, Patch, Refused, Watched};
use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, FlagsAt, Key, Point, SHARED_INNER, Unit, shared_key};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const PASSED: &str = "start-passed-by";
const STAY: &str = "jumps-stay";
const RETURNS: &str = "returns-stay";
const VAIN: &str = "asked-in-vain";
const CPUS: usize = 2;
/// Virtual pages, pages of RAM, and blocks in each.
const PAGES: usize = 3;
const FRAMES: usize = 2;
const LINES: usize = 2;
const CACHE: u32 = 1 << 16;
const REGION: u32 = CACHE / 16;
const LEN: u32 = 64;
const EXIT: u32 = 32;
const STUB: u32 = 60;

type Outcome = Result<(), Failure>;

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// Where a vCPU can go: a virtual page and a block's place in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct To {
    page: usize,
    line: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// An indirect jump, or a return whose call nobody kept.
    Jump {
        v: usize,
        to: To,
    },
    /// By the exit of the block it is in, to the other block of the page.
    Follow {
        v: usize,
    },
    /// It calls `to`, and [`Act::Return`] comes back behind that.
    Call {
        v: usize,
        to: To,
    },
    Return {
        v: usize,
    },
    /// The shared block it is in asks for one of its address.
    Ask {
        v: usize,
    },
    /// It stores to the code there.
    Store {
        v: usize,
        to: To,
    },
    /// Its process has another page of RAM there from now on, and it invalidates the address.
    Map {
        v: usize,
        page: usize,
        frame: usize,
    },
    /// The oldest region goes.
    Evict,
    /// Blocks as long as a region fill up to `n` of them.
    Fill {
        n: u32,
    },
}

/// What was published: its key, the number of the bytes it is of, and where its exit leads.
#[derive(Clone, Debug)]
struct Image {
    of: Option<(Key, u64)>,
    len: u32,
    goes: u32,
}

#[derive(Default)]
struct Memory {
    images: Mutex<BTreeMap<u32, Image>>,
    publishing: Mutex<Option<(Key, u64)>>,
    forget: [Mutex<bool>; CPUS],
    breach: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Code for Memory {
    fn write(&self, _: BlockId, at: u32, code: &[u8]) {
        lock(&self.images).insert(at, Image { of: *lock(&self.publishing), len: code.len() as u32, goes: at + STUB });
    }

    fn patch(&self, p: Patch) {
        match lock(&self.images).range_mut(..=p.at).next_back() {
            Some((entry, image)) if p.at == entry + EXIT => image.goes = p.to,
            _ => *lock(&self.breach) = Some(format!("a patch at {:#x}, where no block's exit is", p.at)),
        }
    }

    fn serialize(&self) {}

    fn forget(&self, cpu: usize) {
        *lock(&self.forget[cpu]) = true;
    }

    fn clear_write_tags(&self, _: usize, _: u64) {}

    fn poke(&self, _: usize) {}
}

/// The block a vCPU is in, by its entry, and where the vCPU is.
#[derive(Clone, Copy, Debug)]
struct Place {
    entry: u32,
    shared: bool,
    at: To,
}

#[derive(Default)]
struct Vcpu {
    /// Which page of RAM each address has.
    map: [usize; PAGES],
    /// `Area::set_page`: the pages whose jumps an invalidation finds.
    known: [bool; PAGES],
    jumps: [[Option<Form>; LINES]; PAGES],
    /// `area::PAGE_BASE`.
    word: usize,
    at: Option<Place>,
    calls: Vec<Place>,
}

pub struct Machine {
    cache: Cache,
    grace: Grace,
    memory: Memory,
    cpus: [Vcpu; CPUS],
    /// How often each line was stored to.
    ram: [[u64; LINES]; FRAMES],
    filled: u64,
    bug: Option<String>,
}

fn key(to: To, frame: usize) -> Key {
    let offset = to.line as u64 * 64;
    Key { pc: 0x7f00_0000_0000 + to.page as u64 * 4096 + offset, frame: (1 + frame as u64) * 4096, mode: CodeMode(0x4e) }
}

fn other(to: To) -> To {
    To { line: (to.line + 1) % LINES, ..to }
}

impl Machine {
    fn planted(&self, bug: &str) -> bool {
        self.bug.as_deref() == Some(bug)
    }

    /// Where the vCPU's code for `to` is.
    fn key(&self, v: usize, to: To) -> Key {
        key(to, self.cpus[v].map[to.page])
    }

    /// What was removed under the vCPUs: each has polled by the time that the store or the eviction is over, and none goes on in its block.
    fn obey(&mut self) {
        for (c, forget) in self.cpus.iter_mut().zip(&self.memory.forget) {
            if std::mem::take(&mut *lock(forget)) {
                c.jumps = Default::default();
                c.calls.clear();
                c.at = None;
            }
        }
    }

    /// `Vcpu::make`: a block for `key`, or a shared one unless `alone`, as the cache says in the hold that marks the line.
    fn make(&mut self, key: &Key, alone: bool, to: To, frame: usize) -> Outcome {
        for _ in 0..2 {
            let (watched, page, key) = self.cache.watch_form(key, alone, 1 << to.line);
            let (unit, value) = self.unit(&key, to, frame);
            if self.publish_from(watched, page, &key, &unit, Some((key, value)))? {
                return Ok(());
            }
        }
        Err(fail("model", "no room after an eviction"))
    }

    fn unit(&self, key: &Key, to: To, frame: usize) -> (Unit, u64) {
        let value = self.ram[frame][to.line];
        let mut code = vec![0; LEN as usize];
        code[EXIT as usize] = (STUB - EXIT - 4) as u8;
        let exits = vec![Exit { at: EXIT, kind: ExitKind::SamePage, target: key.pc ^ 64 }];
        let points = vec![Point { host: 0, guest: 0, flags: FlagsAt::Host }];
        (Unit { code, source_len: 64, exits, points, outer: Some(4) }, value)
    }

    /// False: it was full, and is no longer.
    fn publish_from(
        &mut self,
        watched: Watched,
        page: Option<PageId>,
        key: &Key,
        unit: &Unit,
        of: Option<(Key, u64)>,
    ) -> Result<bool, Failure> {
        let source = watched.clear(&self.cache, &self.grace, None, &self.memory).wait(&self.cache, &self.memory);
        *lock(&self.memory.publishing) = of;
        match self.cache.publish(&source, key, page, unit, &self.memory) {
            Ok(_) => Ok(true),
            Err(Refused::Full(_)) => {
                self.evict();
                Ok(false)
            }
            Err(e) => Err(fail("model", format!("{key:x?}: {e:?}"))),
        }
    }

    fn evict(&mut self) {
        let stopped = self.grace.exclusive(None, &|_| {});
        let removed = self.cache.evict(&stopped, self.cache.evictions(), &self.memory);
        drop(stopped);
        for gone in removed.gone() {
            lock(&self.memory.images).retain(|e, i| e + i.len <= gone.start || *e >= gone.end);
        }
        self.obey();
    }

    fn found(&self, v: usize, key: &Key, own: bool) -> Option<Form> {
        self.cache.find_form(&self.grace.enter(v)?, key, own)
    }

    /// `Vcpu::find`: the block for `to`, made now if there is none.
    fn find(&mut self, v: usize, to: To, own: bool) -> Result<Form, Failure> {
        let (key, frame) = (self.key(v, to), self.cpus[v].map[to.page]);
        let alone = own && !self.planted(VAIN);
        if self.found(v, &key, alone).is_none() {
            self.make(&key, alone, to, frame)?;
        }
        let form = self.found(v, &key, alone).ok_or_else(|| fail("model", format!("no block for {key:x?}, which was just made")))?;
        // By the table alone, without the rules.
        let its_own = self.grace.enter(v).and_then(|i| self.cache.find(&i, &key));
        if form.shared && (own || its_own.is_some()) {
            return Err(fail(
                "own",
                format!("vCPU {v} gets a shared block at {to:?}; asked for its own: {own}, there is one: {its_own:?}"),
            ));
        }
        Ok(form)
    }

    /// `Vcpu::translated`: out of translated code and back in, by the exit of `from` if that has no link.
    fn look_up(&mut self, v: usize, to: To, own: bool, from: Option<Place>) -> Outcome {
        let form = self.find(v, to, own)?;
        // Making it may have taken away the one it came from.
        let from = from.filter(|_| self.cpus[v].at.is_some());
        let within = from.is_some_and(|f| f.shared) && form.shared;
        if !within {
            let c = &mut self.cpus[v];
            c.known[to.page] |= !(form.shared && self.bug.as_deref() == Some(STAY));
            c.jumps[to.page][to.line] = Some(form);
        }
        if let Some(from) = from {
            self.link(v, from, form)?;
        }
        self.start(v, to, form)
    }

    fn link(&self, v: usize, from: Place, to: Form) -> Outcome {
        let key = self.key(v, from.at);
        let from_key = if from.shared { shared_key(&key).expect("user code") } else { key };
        let Some(id) = self.grace.enter(v).and_then(|i| self.cache.find(&i, &from_key)).map(|b| b.id) else { return Ok(()) };
        let link = Link { from: id, exit: 0, to: to.block.id };
        let made = match self.cache.link(link, &self.memory) {
            Linked::Done => true,
            Linked::Never => false,
            Linked::Later => self.cache.link_all(&[link], &self.memory) == 1,
        };
        if made != (from.shared == to.shared) {
            return Err(fail("kinds", format!("a link from {from:?} to {to:?}: made is {made}")));
        }
        Ok(())
    }

    /// Goes to a block's start, with the address.
    fn start(&mut self, v: usize, to: To, form: Form) -> Outcome {
        if form.shared && !self.planted(PASSED) {
            self.cpus[v].word = to.page;
        }
        self.arrive(v, Place { entry: form.block.entry, shared: form.shared, at: to })
    }

    fn arrive(&mut self, v: usize, place: Place) -> Outcome {
        let Place { entry, at, .. } = place;
        let Some(Image { of: Some((key, value)), .. }) = lock(&self.memory.images).get(&entry).cloned() else {
            return Err(fail("freed", format!("vCPU {v} goes to {entry:#x} for {at:?}, where there is no block")));
        };
        let right = self.key(v, at);
        let frame = self.cpus[v].map[at.page];
        if key.frame != right.frame || value != self.ram[frame][at.line] {
            let now = self.ram[frame][at.line];
            return Err(fail(
                "stale",
                format!("vCPU {v} at {at:?}: page {frame} is there, store {now}, and the block is of {key:x?}, store {value}"),
            ));
        }
        let takes_itself_for = if place.shared {
            (right.pc & !4095) - at.page as u64 * 4096 + self.cpus[v].word as u64 * 4096 + key.pc % 4096
        } else {
            key.pc
        };
        if takes_itself_for != right.pc {
            return Err(fail("place", format!("vCPU {v} is at {:#x}, and its block takes itself for {takes_itself_for:#x}", right.pc)));
        }
        self.cpus[v].at = Some(place);
        Ok(())
    }

    fn jump(&mut self, v: usize, to: To) -> Outcome {
        match self.cpus[v].jumps[to.page][to.line] {
            Some(form) => self.start(v, to, form),
            None => self.look_up(v, to, false, None),
        }
    }

    fn follow(&mut self, v: usize) -> Outcome {
        let Some(from) = self.cpus[v].at else { return Ok(()) };
        let to = other(from.at);
        let Some(goes) = lock(&self.memory.images).get(&from.entry).map(|i| i.goes) else {
            return Err(fail("freed", format!("vCPU {v} is at {:#x}, where there is no block", from.entry)));
        };
        if goes != from.entry + STUB {
            let entry = goes - if from.shared { SHARED_INNER } else { 0 };
            return self.arrive(v, Place { entry, shared: from.shared, at: to });
        }
        // The stub: a block of the other kind is never linked.
        match self.cpus[v].jumps[to.page][to.line].filter(|form| form.shared != from.shared) {
            Some(form) => self.start(v, to, form),
            None => self.look_up(v, to, false, Some(from)),
        }
    }

    fn act(&mut self, action: Act) -> Outcome {
        match action {
            Act::Jump { v, to } => self.jump(v, to),
            Act::Follow { v } => self.follow(v),
            Act::Call { v, to } => {
                let Some(at) = self.cpus[v].at else { return Ok(()) };
                self.cpus[v].calls.push(at);
                self.jump(v, to)
            }
            Act::Return { v } => match self.cpus[v].calls.pop() {
                Some(place) if place.shared && self.planted(RETURNS) => self.arrive(v, place),
                Some(place) => self.jump(v, place.at),
                None => Ok(()),
            },
            Act::Ask { v } => match self.cpus[v].at {
                Some(Place { shared: true, at, .. }) => self.look_up(v, at, true, None),
                _ => Ok(()),
            },
            Act::Store { v, to } => {
                let frame = self.cpus[v].map[to.page];
                let ram = &mut self.ram[frame][to.line];
                let (_, removed) = self.cache.store((1 + frame as u64) * 4096 + to.line as u64 * 64, 8, &self.memory, || *ram += 1);
                let _ = removed.start(&self.grace, None);
                self.obey();
                Ok(())
            }
            Act::Map { v, page, frame } => {
                let c = &mut self.cpus[v];
                c.map[page] = frame;
                if std::mem::take(&mut c.known[page]) {
                    c.jumps[page] = Default::default();
                }
                // That was the kernel, and it goes back by a jump. So do the calls that were under way.
                c.at = None;
                c.calls.retain(|p| p.at.page != page);
                Ok(())
            }
            Act::Evict => {
                self.evict();
                Ok(())
            }
            Act::Fill { n } => {
                for _ in 0..n {
                    let k = Key {
                        pc: 0x7e00_0000_0000 + self.filled * 64,
                        frame: 0x4000 + self.filled / 64 * 4096,
                        ..key(To { page: 0, line: 0 }, 0)
                    };
                    let unit = Unit { code: vec![0; REGION as usize], source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
                    let mut there = false;
                    for _ in 0..2 {
                        there = there || self.publish_from(self.cache.watch(k.frame, !0), None, &k, &unit, None)?;
                    }
                    if !there {
                        return Err(fail("model", "no room after an eviction"));
                    }
                    self.filled += 1;
                }
                Ok(())
            }
        }
    }
}

pub struct SharedHost;

impl Host for SharedHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        Ok(Machine {
            cache: Cache::new(CACHE, 1024, CPUS).expect("64 KiB"),
            grace: Grace::new(CPUS),
            memory: Memory::default(),
            cpus: Default::default(),
            ram: [[1; LINES]; FRAMES],
            filled: 0,
            bug: ctx.bug.clone(),
        })
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        m.act(action)?;
        match lock(&m.memory.breach).take() {
            Some(msg) => Err(fail("freed", msg)),
            None => Ok(Value::Null),
        }
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        let cpu = |c: &Vcpu| json!({ "at": format!("{:?}", c.at), "word": c.word, "map": c.map, "known": c.known, "calls": c.calls.len() });
        let blocks: Vec<_> =
            lock(&m.memory.images).iter().filter_map(|(e, i)| i.of.map(|(k, n)| format!("{e:#x}: {k:x?} store {n}"))).collect();
        Some(json!({ "cpus": m.cpus.iter().map(cpu).collect::<Vec<_>>(), "blocks": blocks, "ram": m.ram }))
    }
}

/// One for each planted bug.
pub struct SharedTest(&'static str);

pub fn tests() -> impl Iterator<Item = SharedTest> {
    [PASSED, STAY, RETURNS, VAIN].into_iter().map(SharedTest)
}

impl Test for SharedTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: format!("x86-shared-{}", self.0),
            description: Some("emu_x86cache::Form: blocks for one address and shared ones, under stores, mappings and evictions".into()),
            max_steps: Some(60),
            bug: Some(self.0.into()),
            hosts: vec!["shared".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("shared", SharedHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Evict).weight(1), Choice::exact(Act::Fill { n: 5 }).weight(1)];
        for v in 0..CPUS {
            c.push(Choice::exact(Act::Follow { v }).weight(12));
            c.push(Choice::exact(Act::Return { v }).weight(6));
            c.push(Choice::exact(Act::Ask { v }).weight(4));
            for page in 0..PAGES {
                for frame in 0..FRAMES {
                    c.push(Choice::exact(Act::Map { v, page, frame }).weight(1));
                }
                for line in 0..LINES {
                    let to = To { page, line };
                    c.push(Choice::exact(Act::Jump { v, to }).weight(4));
                    c.push(Choice::exact(Act::Call { v, to }).weight(2));
                    c.push(Choice::exact(Act::Store { v, to }).weight(1));
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("shared", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
