//! `native-libs-*`: `emu_libset::Libraries`, what a loader of Android's native libraries keeps track of, under three
//! threads and two class loaders. Every call into it is a step of its own, so what one thread does falls between any
//! two calls of another's load; initializers and `JNI_OnLoad`s load libraries themselves, up to three deep.
//!
//! The libraries: `a` needs `b` and `c`, which both need `d`; `c` needs `a` again; `g` is global, `s` symbolic, `h`
//! needs one that there isn't. `a` has a second path. Each library is two segments with a gap, in which another's lie,
//! and the place of one that failed is used again.
//!
//! Actions: `Load` (a thread at rest, in an initializer or in a `JNI_OnLoad` wants a path for a class loader), `Go`
//! (up to `n` calls of a thread go well) and `Fail` (its next file is missing, or can't be mapped or linked, or its
//! `JNI_OnLoad` answers badly).
//!
//! The reference knows no steps. It keeps the files a load has read, and works out from the start, for every call,
//! what they come to.
//!
//! Invariants:
//! - `answer`: a request is answered as ART does, and a wait names who is waited for. Nobody waits for a thread in its
//!   `JNI_OnLoad` but for that same library, so it may itself wait for one that loads another; `deadlock` when that is in vain.
//! - `next`: what a load does next: a file that is loaded is never read again, a library is linked in the order it is
//!   looked through, and initialized once and after what it needs. A failed load leaves nothing that a later one finds.
//! - `scope`: which libraries answer an import, in order; the same for a handle.
//! - `failed`: a failed load says what to unmap: all it mapped, and nothing else.
//! - `owner`: an address is of the linked library whose segment it is in, at any time.
//! - `listed`: `dl_iterate_phdr` shows the linked libraries, and counts them.
//! - `loader`: `FindClass` asks the class loader of the `JNI_OnLoad` that runs in this thread.
//! - `natives`: a native method is looked for in the libraries of its class's loader.
//! - `stuck`: some thread can go on.
//!
//! Each test plants a bug of its own ([`PLANS`]); `--bug-name` plants any of them in any. `one-current` and
//! `second-copy` are what the C proof of #5573 did at first, and `one-lock` what it did when those were fixed.

use std::collections::{BTreeMap, BTreeSet};

use emu_libset::{Answer, Asked, Bug, Facts, Failed, FileId, LibId, Libraries, LoaderId, OnLoad, Placed, Step, ThreadId, Why};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const PLANS: [(&str, Bug); 12] = [
    ("one-current", Bug::OneCurrent),
    ("one-lock", Bug::OneLock),
    ("second-copy", Bug::SecondCopy),
    ("no-wait", Bug::NoWait),
    ("wait-for-self", Bug::WaitForSelf),
    ("any-loader", Bug::AnyLoader),
    ("on-load-again", Bug::OnLoadAgain),
    ("half-stays", Bug::HalfStays),
    ("seen-early", Bug::SeenEarly),
    ("parents-first", Bug::ParentsFirst),
    ("depth-first", Bug::DepthFirst),
    ("marked-late", Bug::MarkedLate),
];

const THREADS: usize = 3;
const LOADERS: u32 = 2;
const DEEP: usize = 3;
const PATHS: [&str; 7] = ["/app/a.so", "/link/a.so", "/app/b.so", "/app/c.so", "/app/g.so", "/app/h.so", "/app/s.so"];

struct File {
    name: &'static str,
    needed: &'static [&'static str],
}

const FILES: [File; 7] = [
    File { name: "a.so", needed: &["b.so", "c.so"] },
    File { name: "b.so", needed: &["d.so", "libc.so"] },
    File { name: "c.so", needed: &["d.so", "a.so"] },
    File { name: "d.so", needed: &["libc.so"] },
    File { name: "g.so", needed: &[] },
    File { name: "h.so", needed: &["d.so", "gone.so"] },
    File { name: "s.so", needed: &["c.so", "s.so", "g.so"] },
];
const GLOBAL: usize = 4;
const SYMBOLIC: usize = 6;

fn file(name: &str) -> Option<usize> {
    let last = name.rsplit('/').next();
    FILES.iter().position(|f| Some(f.name) == last)
}

fn facts(f: usize) -> Facts {
    Facts {
        file: FileId { dev: 1, ino: f as u64 + 1, offset: 0 },
        soname: Some(FILES[f].name.to_owned()),
        needed: FILES[f].needed.iter().map(|n| (*n).to_owned()).collect(),
        global: f == GLOBAL,
        symbolic: f == SYMBOLIC,
    }
}

/// Two libraries share 64 bytes, a quarter in turn.
fn place(slot: u64) -> Placed {
    let at = 0x1_0000 * (slot / 2 + 1) + 0x10 * (slot % 2);
    Placed { segments: vec![(at, at + 0x10), (at + 0x20, at + 0x30)] }
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn same<T: PartialEq + std::fmt::Debug>(name: &str, what: impl std::fmt::Display, got: T, want: T) -> Result<(), Failure> {
    if got == want { Ok(()) } else { Err(breach(name, format!("{what}: {got:?}, and it should be {want:?}"))) }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Load { t: usize, path: usize, loader: u32 },
    Go { t: usize, n: u8 },
    Fail { t: usize },
}

#[derive(Clone, Debug)]
enum At {
    /// It asks whether there is anything to do.
    Ask,
    /// It takes the linker.
    Begin,
    Step(Step),
    Opened(LibId),
    OnLoad,
}

#[derive(Clone, Debug)]
struct Frame {
    path: &'static str,
    loader: u32,
    at: At,
}

/// A library in the reference.
#[derive(Clone, Debug)]
struct Node {
    id: LibId,
    /// `None` for libc.
    loader: Option<u32>,
    file: Option<usize>,
    name: String,
    children: Vec<usize>,
    slot: Option<u64>,
    done: bool,
}

#[derive(Debug)]
struct Opening {
    t: usize,
    loader: u32,
    name: String,
    /// What each of its reads found, in order.
    read: Vec<usize>,
    slots: Vec<u64>,
    linked: usize,
    committed: bool,
    root: usize,
    /// The libraries that wait for the initializers that run now, and theirs.
    entered: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Went {
    Pending(usize),
    Bad,
    Good,
}

#[derive(Debug, Default)]
struct Reference {
    /// The linked libraries, in order.
    nodes: Vec<Node>,
    next: u32,
    adds: u64,
    openings: Vec<Opening>,
    entries: BTreeMap<&'static str, (u32, LibId, Went)>,
    /// `None` is the linker.
    waits: BTreeMap<usize, Option<&'static str>>,
}

/// All that an opening's files come to.
struct Read {
    nodes: Vec<Node>,
    root: usize,
}

fn tree(nodes: &[Node], root: usize) -> Vec<usize> {
    let (mut out, mut i) = (vec![root], 0);
    while i < out.len() {
        for &c in &nodes[out[i]].children {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        i += 1;
    }
    out
}

impl Reference {
    /// Goes through the needed libraries from the start. `Err` is the file it lacks.
    fn replay(&self, o: &Opening) -> Result<Read, Step> {
        let mut nodes = self.nodes.clone();
        let mut names: Vec<(String, Option<usize>)> = vec![(o.name.clone(), None)];
        let (mut read, mut root, mut i) = (o.read.iter(), 0, 0);
        while i < names.len() {
            let (name, parent) = names[i].clone();
            i += 1;
            let of =
                |whose: Option<u32>| nodes.iter().position(|n| n.loader == whose && n.file.map_or("libc.so", |f| FILES[f].name) == name);
            let there = of(Some(o.loader)).or_else(|| of(None));
            let at = match there {
                Some(at) => at,
                None => {
                    let Some(&f) = read.next() else {
                        return Err(Step::Read { name, needed_by: parent.map(|p| nodes[p].id) });
                    };
                    nodes.iter().position(|n| n.loader == Some(o.loader) && n.file == Some(f)).unwrap_or_else(|| {
                        let id = LibId(self.next + (nodes.len() - self.nodes.len()) as u32);
                        let slot = o.slots.get(nodes.len() - self.nodes.len()).copied();
                        nodes.push(Node { id, loader: Some(o.loader), file: Some(f), name, children: vec![], slot, done: false });
                        names.extend(FILES[f].needed.iter().map(|n| ((*n).to_owned(), Some(nodes.len() - 1))));
                        nodes.len() - 1
                    })
                }
            };
            match parent {
                Some(p) => nodes[p].children.push(at),
                None => root = at,
            }
        }
        Ok(Read { nodes, root })
    }

    /// The files an opening has read that weren't loaded, in order.
    fn brought(&self, o: &Opening) -> Vec<usize> {
        let mut new = Vec::new();
        for &f in &o.read {
            if !new.contains(&f) && !self.nodes.iter().any(|n| n.loader == Some(o.loader) && n.file == Some(f)) {
                new.push(f);
            }
        }
        new
    }

    /// The first library below `n` to initialize; `entered` gets it and all that wait for it.
    fn first(&self, n: usize, entered: &mut Vec<usize>) -> Option<usize> {
        if self.nodes[n].done || entered.contains(&n) {
            return None;
        }
        entered.push(n);
        self.nodes[n].children.iter().find_map(|&c| self.first(c, entered)).or(Some(n))
    }

    /// What the innermost opening does next, and the libraries that a link looks through.
    fn next(&mut self) -> (Step, Vec<LibId>) {
        let o = self.openings.last().expect("a load is under way");
        if !o.committed {
            let r = match self.replay(o) {
                Ok(r) => r,
                Err(read) => return (read, vec![]),
            };
            let old = self.nodes.len();
            if let Some(n) = r.nodes.get(old + o.slots.len()) {
                return (Step::Map(n.id), vec![]);
            }
            let tree = tree(&r.nodes, r.root);
            if let Some(&n) = tree.iter().filter(|&&n| n >= old).nth(o.linked) {
                let symbolic = (r.nodes[n].file == Some(SYMBOLIC)).then_some(n);
                let global = |n: &usize| r.nodes[*n].loader == Some(o.loader) && r.nodes[*n].file == Some(GLOBAL);
                let all = symbolic.into_iter().chain((0..r.nodes.len()).filter(global)).chain(tree.iter().copied().filter(|n| !global(n)));
                return (Step::Link(r.nodes[n].id), all.map(|n| r.nodes[n].id).collect());
            }
            let new = r.nodes.len() - old;
            self.nodes = r.nodes;
            self.next += new as u32;
            self.adds += new as u64;
            let o = self.openings.last_mut().expect("a load is under way");
            (o.committed, o.root) = (true, r.root);
        }
        let outer = self.openings.len() - 1;
        let mut entered: Vec<usize> = self.openings[..outer].iter().flat_map(|o| o.entered.clone()).collect();
        let (root, before) = (self.openings[outer].root, entered.len());
        match self.first(root, &mut entered) {
            Some(n) => {
                self.openings[outer].entered = entered.split_off(before);
                (Step::Init(self.nodes[n].id), vec![])
            }
            None => {
                self.openings.pop();
                (Step::Open(self.nodes[root].id), vec![])
            }
        }
    }

    /// Whom this thread waits for, if it does.
    fn blocker(&self, t: usize) -> Option<usize> {
        match *self.waits.get(&t)? {
            None => self.openings.first().map(|o| o.t),
            Some(path) => match self.entries.get(path)?.2 {
                Went::Pending(by) => Some(by),
                _ => None,
            },
        }
    }

    fn wait(&mut self, t: usize, by: usize, what: Option<&'static str>) -> Answer {
        let chain = std::iter::successors(Some(by), |&b| self.blocker(b)).take(THREADS + 1);
        if chain.collect::<BTreeSet<_>>().contains(&t) {
            return Answer::Deadlock(ThreadId(by as u64));
        }
        self.waits.insert(t, what);
        Answer::Wait(ThreadId(by as u64))
    }

    fn ask(&mut self, t: usize, path: &'static str, loader: u32) -> Answer {
        self.waits.remove(&t);
        match self.entries.get(path) {
            None => Answer::Open,
            Some(e) if e.0 != loader => Answer::OtherLoader(LoaderId(e.0)),
            Some(&(_, _, Went::Good)) => Answer::Loaded,
            Some(&(_, _, Went::Bad)) => Answer::FailedBefore,
            Some(&(_, _, Went::Pending(by))) if by == t => Answer::Loaded,
            Some(&(_, _, Went::Pending(by))) => self.wait(t, by, Some(path)),
        }
    }
}

pub struct Bench {
    libs: Libraries,
    is: Reference,
    threads: [Vec<Frame>; THREADS],
}

pub struct LibsHost;

impl Bench {
    fn stepped(&mut self, t: usize, got: Result<Step, Failed>) -> Result<(), Failure> {
        let (want, scope) = self.is.next();
        same("next", format!("thread {t}'s load"), got, Ok(want.clone()))?;
        if let Step::Link(id) = want {
            same("scope", format!("{id:?}"), self.libs.linker().scope(id).collect(), scope)?;
        }
        if let Some(f) = self.threads[t].last_mut() {
            f.at = if let Step::Open(l) = want { At::Opened(l) } else { At::Step(want) };
        }
        Ok(())
    }

    /// The step of thread `t` that is due failed, for this reason.
    fn failed(&mut self, t: usize, got: Result<Step, Failed>, why: Why) -> Result<(), Failure> {
        let o = self.is.openings.pop().expect("a load is under way");
        let brought = self.is.brought(&o).len();
        self.is.next += brought as u32;
        same("failed", format!("thread {t}'s load"), got, Err(Failed { why, unmap: o.slots.iter().map(|&s| place(s)).collect() }))?;
        self.threads[t].pop();
        Ok(())
    }

    fn go(&mut self, t: usize, good: bool) -> Result<(), Failure> {
        let who = ThreadId(t as u64);
        let Some(Frame { path, loader, at }) = self.threads[t].last().cloned() else { return Ok(()) };
        let to = |b: &mut Self, at: At| {
            if let Some(f) = b.threads[t].last_mut() {
                f.at = at;
            }
        };
        match at {
            At::Ask => {
                let want = self.is.ask(t, path, loader);
                same("answer", format!("thread {t} wants {path}"), self.libs.request(who, path, LoaderId(loader)), want.clone())?;
                match want {
                    Answer::Open => to(self, At::Begin),
                    Answer::Wait(_) => {}
                    _ => drop(self.threads[t].pop()),
                }
            }
            At::Begin => {
                self.is.waits.remove(&t);
                let got = self.libs.open(who, path, LoaderId(loader));
                if let Some(by) = self.is.openings.first().map(|o| o.t).filter(|&by| by != t) {
                    let want = self.is.wait(t, by, None);
                    same("answer", format!("thread {t} opens {path}"), got, Err(Failed { why: Why::Busy(want.clone()), unmap: vec![] }))?;
                    if matches!(want, Answer::Deadlock(_)) {
                        self.threads[t].pop();
                    }
                    return Ok(());
                }
                self.is.openings.push(Opening {
                    t,
                    loader,
                    name: path.to_owned(),
                    read: vec![],
                    slots: vec![],
                    linked: 0,
                    committed: false,
                    root: 0,
                    entered: vec![],
                });
                self.stepped(t, got)?;
            }
            At::Step(step) => {
                let name = |b: &Self, id: LibId| {
                    let o = b.is.openings.last()?;
                    b.is.replay(o).ok()?.nodes.into_iter().find(|n| n.id == id).map(|n| n.name)
                };
                match step {
                    Step::Read { name, needed_by } => {
                        let found = file(&name).filter(|_| good);
                        let got = self.libs.read(who, found.map(facts));
                        let Some(f) = found else {
                            // Whoever needs it was read by this load, and goes by the name it was looked for by.
                            let new = self.is.openings.last().map(|o| (o.name.clone(), self.is.brought(o)));
                            let needed_by = needed_by.zip(new).map(|(id, (root, new))| match (id.0 - self.is.next) as usize {
                                0 => root,
                                n => FILES[new[n]].name.to_owned(),
                            });
                            return self.failed(t, got, Why::NotFound { name, needed_by });
                        };
                        if let Some(o) = self.is.openings.last_mut() {
                            o.read.push(f);
                        }
                        self.stepped(t, got)?;
                    }
                    Step::Map(id) => {
                        let used: BTreeSet<u64> = self
                            .is
                            .nodes
                            .iter()
                            .filter_map(|n| n.slot)
                            .chain(self.is.openings.last().into_iter().flat_map(|o| o.slots.clone()))
                            .collect();
                        let slot = (0..).find(|s| !used.contains(s)).expect("there are many");
                        let why = name(self, id).map(Why::NotMapped);
                        let got = self.libs.mapped(who, good.then(|| place(slot)));
                        if let Some(why) = why.filter(|_| !good) {
                            return self.failed(t, got, why);
                        }
                        if let Some(o) = self.is.openings.last_mut() {
                            o.slots.push(slot);
                        }
                        self.stepped(t, got)?;
                    }
                    Step::Link(id) => {
                        let why = name(self, id).map(Why::NotLinked);
                        let got = self.libs.linked(who, good);
                        if let Some(why) = why.filter(|_| !good) {
                            return self.failed(t, got, why);
                        }
                        if let Some(o) = self.is.openings.last_mut() {
                            o.linked += 1;
                        }
                        self.stepped(t, got)?;
                    }
                    Step::Init(id) => {
                        let got = self.libs.initialized(who);
                        if let Some(n) = self.is.nodes.iter_mut().find(|n| n.id == id) {
                            n.done = true;
                        }
                        self.stepped(t, got)?;
                    }
                    Step::Open(_) => {}
                }
            }
            At::Opened(lib) => {
                let want = match self.is.ask(t, path, loader) {
                    Answer::Open => OnLoad::Run,
                    other => OnLoad::Not(other),
                };
                same("answer", format!("thread {t} has opened {path}"), self.libs.opened(who, path, LoaderId(loader), lib), want.clone())?;
                match want {
                    OnLoad::Run => {
                        self.is.entries.insert(path, (loader, lib, Went::Pending(t)));
                        to(self, At::OnLoad);
                    }
                    OnLoad::Not(Answer::Wait(_)) => to(self, At::Ask),
                    OnLoad::Not(_) => drop(self.threads[t].pop()),
                }
            }
            At::OnLoad => {
                let got = self.libs.finished(who, path, Some(if good { 0x0001_0006 } else { -1 }));
                same("answer", format!("{path}'s JNI_OnLoad"), got, if good { Ok(()) } else { Err(Why::BadVersion(path.to_owned())) })?;
                if let Some(e) = self.is.entries.get_mut(path) {
                    e.2 = if good { Went::Good } else { Went::Bad };
                }
                self.threads[t].pop();
            }
        }
        Ok(())
    }

    /// What anyone can ask at any time.
    fn check(&self) -> Result<(), Failure> {
        let l = self.libs.linker();
        let nodes = &self.is.nodes;
        let listed = nodes.iter().filter_map(|n| Some((n.id, n.name.clone(), place(n.slot?)))).collect::<Vec<_>>();
        for slot in 0..nodes.len() as u64 + 8 {
            let whose = nodes.iter().find(|n| n.slot == Some(slot)).map(|n| n.id);
            for (from, to) in place(slot).segments {
                for at in [from, to - 1] {
                    same("owner", format!("{at:#x}"), l.owner(at), whose)?;
                }
            }
        }
        same("listed", "the libraries", l.each().map(|(i, n, p)| (i, n.to_owned(), p.clone())).collect(), listed)?;
        same("listed", "how many there were", l.adds(), self.is.adds)?;
        for n in 0..nodes.len() {
            let want = tree(nodes, n).into_iter().map(|n| nodes[n].id).collect();
            same("scope", format!("the handle of {:?}", nodes[n].id), l.handle_scope(nodes[n].id), want)?;
        }
        for (t, frames) in self.threads.iter().enumerate() {
            let runs = frames.iter().rfind(|f| matches!(f.at, At::OnLoad)).map(|f| LoaderId(f.loader));
            let who = ThreadId(t as u64);
            same("loader", format!("thread {t}, in JNI_OnLoad"), self.libs.class_loader(who, Asked::WhileLoading), runs)?;
            for of in (0..LOADERS).map(LoaderId) {
                same("loader", format!("thread {t}, in a native method"), self.libs.class_loader(who, Asked::By(of)), Some(of))?;
            }
        }
        for of in 0..LOADERS {
            let want: Vec<_> = self.is.entries.values().filter(|e| e.0 == of).map(|e| e.1).collect();
            same("natives", format!("class loader {of}"), self.libs.for_natives(LoaderId(of)).collect(), want)?;
        }
        if (0..THREADS).all(|t| self.is.blocker(t).is_some()) {
            return Err(breach("stuck", format!("every thread waits: {:?}", self.is.waits)));
        }
        Ok(())
    }
}

impl Host for LibsHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let bug = PLANS.iter().find(|p| ctx.bug.as_deref() == Some(p.0)).map(|p| p.1);
        let mut libs = Libraries::with(bug);
        let id = libs.provide("libc.so");
        let libc = Node { id, loader: None, file: None, name: "libc.so".into(), children: vec![], slot: None, done: true };
        Ok(Bench { libs, is: Reference { nodes: vec![libc], next: 1, ..Reference::default() }, threads: Default::default() })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Load { t, path, loader } => {
                let frames = &mut b.threads[t];
                let free = matches!(frames.last().map(|f| &f.at), None | Some(At::OnLoad | At::Step(Step::Init(_))));
                if !free || frames.len() == DEEP {
                    return Ok(json!(null));
                }
                frames.push(Frame { path: PATHS[path], loader, at: At::Ask });
                b.go(t, true)?;
                b.check()?;
            }
            Act::Go { t, n } => {
                for _ in 0..n {
                    b.go(t, true)?;
                    b.check()?;
                }
            }
            Act::Fail { t } => {
                b.go(t, false)?;
                b.check()?;
            }
        }
        Ok(json!(null))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let threads: Vec<Vec<String>> =
            b.threads.iter().map(|f| f.iter().map(|f| format!("{} for {}: {:?}", f.path, f.loader, f.at)).collect()).collect();
        let libs: Vec<String> = b.is.nodes.iter().map(|n| format!("{} {} of {:?}", n.id.0, n.name, n.loader)).collect();
        Some(json!({ "threads": threads, "libraries": libs }))
    }
}

/// One of [`PLANS`].
pub struct LibsTest(usize);

pub fn tests() -> impl Iterator<Item = LibsTest> {
    (0..PLANS.len()).map(LibsTest)
}

impl Test for LibsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let name = PLANS[self.0].0;
        TestInfo {
            id: format!("native-libs-{name}"),
            description: Some("emu_libset::Libraries: loads of native libraries by three threads and two class loaders".into()),
            max_steps: Some(60),
            bug: Some(name.into()),
            hosts: vec!["native-libs".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("native-libs", LibsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for t in 0..THREADS {
            for path in 0..PATHS.len() {
                for loader in 0..LOADERS {
                    // Mostly the same one, so that they meet.
                    c.push(Choice::exact(Act::Load { t, path, loader }).weight(if loader == 0 { 3 } else { 1 }));
                }
            }
            for (n, weight) in [(1, 12), (3, 10), (8, 10), (20, 4)] {
                c.push(Choice::exact(Act::Go { t, n }).weight(weight));
            }
            c.push(Choice::exact(Act::Fail { t }).weight(4));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("native-libs", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
