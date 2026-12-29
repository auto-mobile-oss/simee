//! `native-threads-*`: `emu_libset::Thread` and `Keys`, what a thread of Android code still does when it ends, with
//! three threads and a few keys. What happens between two `End`s of a thread is what the destructor called by the
//! first of them does, or another thread meanwhile.
//!
//! Actions: `Create` and `Delete` a key, `Set` a value, `Local` (a C++ `thread_local` with a destructor), `Push` and
//! `Pop` a cleanup handler, and `End` (the thread does the next thing on its way out; its first one is its last code).
//!
//! Invariants:
//! - `order`: `thread_local`s, cleanup handlers, then keys by number, for up to four rounds.
//! - `block`: the thread's block is made when Android code first runs, is the same one in every destructor, and is
//!   freed once, last.
//! - `value`: a key has the value it was set to, in this thread, until its destructor is called with it or it is deleted.
//!
//! Each test plants a bug of its own; `block-is-a-key` is what the C proof of #5573 did at first.

use emu_libset::{Block, Bug, Destructor, Key, Keys, Thread, ThreadEnd};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const PLANS: [(&str, Bug); 3] = [("block-is-a-key", Bug::BlockIsAKey), ("value-stays", Bug::ValueStays), ("one-round", Bug::OneRound)];
const THREADS: usize = 3;
const KEYS: u32 = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Create { destructor: bool },
    Delete { key: u32 },
    Set { t: usize, key: u32 },
    Local { t: usize },
    Push { t: usize },
    Pop { t: usize },
    End { t: usize },
}

/// A thread as the reference has it.
#[derive(Debug, Default)]
struct Is {
    block: bool,
    /// For each key's slot, the number of the key it was set for, and the value.
    values: [(u64, u64); KEYS as usize],
    locals: Vec<u64>,
    cleanups: Vec<u64>,
    /// The `thread_local`s had their turn.
    cleaning: bool,
    /// Once keys had their first turn: the rounds that are over, the last slot of this one, and its calls.
    keys: Option<(u32, usize, u32)>,
}

pub struct Bench {
    keys: Keys,
    threads: [Thread; THREADS],
    /// The number and the destructor of each key.
    slots: [Option<(u64, bool)>; KEYS as usize],
    is: [Is; THREADS],
    next: u64,
}

pub struct ThreadsHost;

fn same<T: PartialEq + std::fmt::Debug>(name: &str, what: impl std::fmt::Display, got: T, want: T) -> Result<(), Failure> {
    if got == want { Ok(()) } else { Err(Failure::assert(name, format!("{what}: {got:?}, and it should be {want:?}"))) }
}

const LOCAL: Destructor = Destructor(1);
const CLEANUP: Destructor = Destructor(2);
const KEY: Destructor = Destructor(3);

impl Bench {
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Android code runs in the thread.
    fn touch(&mut self, t: usize) -> Result<(), Failure> {
        let want = if std::mem::replace(&mut self.is[t].block, true) { Block::There } else { Block::Make };
        same("block", format!("thread {t}"), self.threads[t].touch(), want)
    }

    /// What thread `t` should do next on its way out.
    fn due(&mut self, t: usize) -> ThreadEnd {
        let (is, slots) = (&mut self.is[t], &self.slots);
        if is.keys.is_none() {
            if let Some(v) = is.locals.pop().filter(|_| !is.cleaning) {
                return ThreadEnd::Call(LOCAL, v);
            }
            is.cleaning = true;
            if let Some(v) = is.cleanups.pop() {
                return ThreadEnd::Call(CLEANUP, v);
            }
        }
        let (rounds, from, calls) = is.keys.unwrap_or_default();
        let live = |s: usize| matches!(slots[s], Some((n, true)) if n == is.values[s].0 && is.values[s].1 != 0);
        let here = (from..slots.len()).find(|&s| live(s)).map(|s| (s, rounds, calls + 1));
        let again = || (0..slots.len()).find(|&s| live(s)).filter(|_| calls > 0 && rounds < 3).map(|s| (s, rounds + 1, 1));
        if let Some((s, rounds, calls)) = here.or_else(again) {
            is.keys = Some((rounds, s + 1, calls));
            return ThreadEnd::Call(KEY, std::mem::take(&mut is.values[s].1));
        }
        let block = is.block;
        *is = Is::default();
        if block { ThreadEnd::FreeBlock } else { ThreadEnd::Gone }
    }

    fn check(&self) -> Result<(), Failure> {
        for (t, is) in self.is.iter().enumerate() {
            for (s, slot) in self.slots.iter().enumerate() {
                let want = slot.filter(|k| k.0 == is.values[s].0).map_or(0, |_| is.values[s].1);
                same("value", format!("key {s} in thread {t}"), self.threads[t].get(&self.keys, Key(s as u32)), want)?;
            }
        }
        Ok(())
    }
}

impl Host for ThreadsHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let bug = PLANS.iter().find(|p| ctx.bug.as_deref() == Some(p.0)).map(|p| p.1);
        Ok(Bench {
            keys: Keys::default(),
            threads: std::array::from_fn(|_| Thread::with(bug)),
            slots: Default::default(),
            is: Default::default(),
            next: 0,
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Create { destructor } => {
                if let Some(at) = b.slots.iter().position(Option::is_none) {
                    let n = b.number();
                    b.slots[at] = Some((n, destructor));
                    same("value", "a new key", b.keys.create(destructor.then_some(KEY)), Some(Key(at as u32)))?;
                }
            }
            Act::Delete { key } => {
                let was = b.slots[key as usize].take().is_some();
                same("value", format!("key {key} is deleted"), b.keys.delete(Key(key)), was)?;
            }
            Act::Set { t, key } => {
                b.touch(t)?;
                let v = b.number();
                let slot = b.slots[key as usize];
                if let Some((n, _)) = slot {
                    b.is[t].values[key as usize] = (n, v);
                }
                same("value", format!("key {key} is set"), b.threads[t].set(&b.keys, Key(key), v), slot.is_some())?;
            }
            Act::Local { t } => {
                b.touch(t)?;
                let v = b.number();
                b.is[t].locals.push(v);
                b.threads[t].at_exit(LOCAL, v);
            }
            Act::Push { t } => {
                b.touch(t)?;
                let v = b.number();
                b.is[t].cleanups.push(v);
                b.threads[t].cleanup_push(CLEANUP, v);
            }
            Act::Pop { t } => {
                let want = b.is[t].cleanups.pop().map(|v| (CLEANUP, v));
                same("order", format!("thread {t} pops"), b.threads[t].cleanup_pop(), want)?;
            }
            Act::End { t } => {
                let want = b.due(t);
                let got = b.threads[t].end(&b.keys);
                let name = if (got == ThreadEnd::FreeBlock) == (want == ThreadEnd::FreeBlock) { "order" } else { "block" };
                same(name, format!("thread {t} ends"), got, want)?;
                if matches!(want, ThreadEnd::Call(..)) {
                    b.touch(t)?;
                }
            }
        }
        b.check()?;
        Ok(json!(null))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let threads: Vec<String> = b.is.iter().map(|t| format!("{t:?}")).collect();
        Some(json!({ "threads": threads, "keys": format!("{:?}", b.slots) }))
    }
}

/// One of [`PLANS`].
pub struct ThreadsTest(usize);

pub fn tests() -> impl Iterator<Item = ThreadsTest> {
    (0..PLANS.len()).map(ThreadsTest)
}

impl Test for ThreadsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let name = PLANS[self.0].0;
        TestInfo {
            id: format!("native-threads-{name}"),
            description: Some("emu_libset::Thread: what threads of Android code do when they end".into()),
            max_steps: Some(60),
            bug: Some(name.into()),
            hosts: vec!["native-threads".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("native-threads", ThreadsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c =
            vec![Choice::exact(Act::Create { destructor: true }).weight(8), Choice::exact(Act::Create { destructor: false }).weight(2)];
        for key in 0..KEYS {
            c.push(Choice::exact(Act::Delete { key }));
        }
        for t in 0..THREADS {
            for key in 0..KEYS {
                c.push(Choice::exact(Act::Set { t, key }).weight(3));
            }
            c.push(Choice::exact(Act::Local { t }).weight(2));
            c.push(Choice::exact(Act::Push { t }).weight(2));
            c.push(Choice::exact(Act::Pop { t }));
            c.push(Choice::exact(Act::End { t }).weight(12));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("native-threads", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
