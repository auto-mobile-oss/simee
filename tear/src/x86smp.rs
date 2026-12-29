//! `x86-smp`: what the vCPUs of simee's own x86-64 CPU translator tell each other (`emu_x86soft`'s `Mail`, `Irq` and `Orders`, and
//! `emu_x86run::Doorbell`; #4840).
//!
//! Three vCPUs run the loop of `emu_x86soft`'s `Vcpu` a step at a time: take the request word, collect the mail, take an
//! interrupt, halt, and go to sleep in the four steps of `Doorbell`, with the kernel's comparison as a fifth. Three senders leave an interrupt,
//! an NMI, an INIT, a startup IPI, a due timer or a stop, each also in its four steps: the letter, the bit, a look at whether the
//! vCPU sleeps, and the wake.
//!
//! No threads: the actions decide who takes the next step, so a replay is exact. Not covered: the memory orderings, and a sleep in a
//! real kernel. `a_bell_ends_a_wait_and_a_time_does` and `a_level_is_never_taken_as_an_edge` in the crate, and its guests with
//! several vCPUs, run those on real threads.
//!
//! `--plant-bug`: `sleep-unasked` sleeps without the kernel's comparison of the word with what the vCPU saw in it, so a request
//! that comes between its look and its sleep wakes nobody.
//!
//! Invariants: `lost`: when everyone has done what they can, no request bit is left and no interrupt, NMI or end of a level-triggered
//! interrupt is missing; `once`: a vCPU takes nothing more often than it was sent; `started`: a vCPU runs where the first startup IPI
//! after its last INIT said, or waits for one; `stopped`: every vCPU that was told to stop has.

use std::collections::{BTreeMap, BTreeSet};

use emu_x86soft::tear::{Letter, MAIL, SILENT, STOP, Steps, TIMER, Took};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const UNASKED: &str = "sleep-unasked";
const CPUS: usize = 3;
const SENDERS: usize = 3;
/// Two in one word of the mail, and one in another.
const VECTORS: [u8; 3] = [0x41, 0x52, 0x93];

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    /// One of [`VECTORS`]. A level-triggered one may come on the vector of an edge.
    Interrupt(usize),
    Level(usize),
    Nmi,
    Init,
    Start(u8),
    Timer,
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// Sender `s` begins to send `what` to vCPU `v`, if it isn't at something.
    Send { s: usize, v: usize, what: What },
    /// It takes its next step.
    Go { s: usize },
    /// vCPU `v` takes its next step.
    Step { v: usize },
    /// The program of vCPU `v`, if it runs, turns its interrupts on.
    Open { v: usize },
    /// It halts.
    Halt { v: usize },
    /// The kernel ends the sleep of vCPU `v` for no reason, or because its time is over.
    Wake { v: usize, time: bool },
    /// The runtime sets a bit of its own, which wakes nobody.
    Silent { v: usize },
    /// Nothing more is sent, and everyone takes steps until nobody has any.
    Quiet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sender {
    Idle,
    /// The letter is left, or there is none. The bit comes next.
    Left(usize, u32),
    Set(usize),
    /// It found the vCPU asleep.
    Wakes(usize),
}

/// What a vCPU does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// It looks at the request word.
    Top,
    Collect,
    /// It takes an interrupt, or goes on to its program, or to sleep.
    Serve,
    LieDown,
    Look,
    /// It calls the kernel, which compares the word with this.
    Call(u32),
    Asleep,
    GetUp,
    Ended,
}

/// What a vCPU should have, by what was sent.
#[derive(Clone, Debug, Default)]
struct Owed {
    /// By vector: how often it was sent, and hasn't been taken for.
    sent: BTreeMap<u8, u32>,
    /// It was sent to a CPU that takes it, and hasn't been taken since.
    must: BTreeSet<u8>,
    nmis: u32,
    /// Of those, the ones it has to take: a third that comes before the first is taken is lost.
    must_nmis: u32,
    /// Vectors with a level-triggered interrupt whose end the I/O APIC waits for.
    must_end: BTreeSet<u8>,
    /// Those of them that the vCPU's APIC has, and vectors sent by an edge that the vCPU hasn't collected. An edge that is collected
    /// after the level takes the APIC's one bit for the mode, so that nobody hears of the level's end (SDM volume 3A, 13.8.4).
    requested: BTreeSet<u8>,
    edges: BTreeSet<u8>,
    /// An INIT was sent, and no startup IPI since.
    waits: bool,
    /// Where it was started.
    base: Option<u64>,
    /// Its interrupts are on, and no INIT was sent since.
    open: bool,
    /// An INIT was sent that it hasn't taken.
    resets: bool,
    timer: bool,
    stop: bool,
}

pub struct Rig {
    cpus: Vec<(Steps, At, Owed)>,
    senders: [Sender; SENDERS],
    unasked: bool,
}

type Outcome = Result<(), Failure>;

impl Rig {
    fn new(unasked: bool) -> Rig {
        let cpu = |v: usize| {
            let steps = Steps::new(v as u32);
            let owed = Owed { waits: v != 0, base: (v == 0).then(|| steps.base()), ..Owed::default() };
            (steps, At::Top, owed)
        };
        Rig { cpus: (0..CPUS).map(cpu).collect(), senders: [Sender::Idle; SENDERS], unasked }
    }

    /// The first step of a sender, and what the vCPU owes for it.
    fn send(&mut self, s: usize, v: usize, what: What) {
        let (cpu, _, owed) = &mut self.cpus[v];
        let mut bit = MAIL;
        match what {
            What::Interrupt(n) | What::Level(n) => {
                let (vector, level) = (VECTORS[n], matches!(what, What::Level(_)));
                cpu.leave(Letter::Interrupt { vector, level });
                *owed.sent.entry(vector).or_default() += 1;
                if owed.open {
                    owed.must.insert(vector);
                    if level {
                        owed.must_end.insert(vector);
                    }
                }
                if !level {
                    owed.edges.insert(vector);
                }
            }
            What::Nmi => {
                cpu.leave(Letter::Nmi);
                owed.nmis += 1;
                owed.must_nmis = (owed.must_nmis + 1).min(2);
            }
            What::Init => {
                cpu.leave(Letter::Init);
                *owed = Owed {
                    waits: v != 0,
                    base: (v == 0).then(|| Steps::new(0).base()),
                    must: BTreeSet::new(),
                    must_end: BTreeSet::new(),
                    requested: BTreeSet::new(),
                    edges: BTreeSet::new(),
                    resets: true,
                    must_nmis: 0,
                    open: false,
                    ..std::mem::take(owed)
                };
            }
            What::Start(page) => {
                cpu.leave(Letter::Start(page));
                if std::mem::take(&mut owed.waits) {
                    owed.base = Some(u64::from(page) << 12);
                }
            }
            What::Timer => {
                bit = TIMER;
                owed.timer = true;
            }
            What::Stop => {
                bit = STOP;
                owed.stop = true;
            }
        }
        self.senders[s] = Sender::Left(v, bit);
    }

    fn go(&mut self, s: usize) {
        self.senders[s] = match self.senders[s] {
            Sender::Idle => Sender::Idle,
            Sender::Left(v, bit) => {
                self.cpus[v].0.bell().set(bit);
                Sender::Set(v)
            }
            Sender::Set(v) if self.cpus[v].0.bell().is_asleep() => Sender::Wakes(v),
            Sender::Set(_) => Sender::Idle,
            Sender::Wakes(v) => {
                self.wake(v, false);
                Sender::Idle
            }
        };
    }

    /// Whoever sleeps in the kernel comes back.
    fn wake(&mut self, v: usize, time: bool) {
        let at = &mut self.cpus[v].1;
        if *at == At::Asleep {
            *at = if time { At::GetUp } else { At::Look };
        }
    }

    fn step(&mut self, v: usize) -> Outcome {
        let (cpu, at, owed) = &mut self.cpus[v];
        *at = match *at {
            At::Top if cpu.bell().look().is_some() => At::Serve,
            At::Top => {
                let bits = cpu.bell().take();
                if bits & TIMER != 0 {
                    owed.timer = false;
                }
                match bits {
                    _ if bits & STOP != 0 => At::Ended,
                    _ if bits & MAIL != 0 => At::Collect,
                    _ => At::Top,
                }
            }
            At::Collect => {
                cpu.collect();
                owed.resets = false;
                for vector in std::mem::take(&mut owed.edges) {
                    if owed.requested.remove(&vector) {
                        owed.must_end.remove(&vector);
                    }
                }
                owed.requested = owed.must_end.clone();
                At::Top
            }
            At::Serve => match cpu.take() {
                Some(took) => {
                    owed.took(v, took)?;
                    At::Top
                }
                None if cpu.runs() => At::Top,
                None => At::LieDown,
            },
            At::LieDown => {
                cpu.bell().lie_down();
                At::Look
            }
            At::Look => cpu.bell().look().map_or(At::GetUp, At::Call),
            At::Call(seen) if self.unasked || cpu.word() == seen => At::Asleep,
            At::Call(_) => At::Look,
            At::Asleep => At::Asleep,
            At::GetUp => {
                cpu.bell().get_up();
                At::Top
            }
            At::Ended => At::Ended,
        };
        Ok(())
    }

    fn act(&mut self, action: Act) -> Outcome {
        match action {
            Act::Send { s, v, what } if self.senders[s] == Sender::Idle => self.send(s, v, what),
            Act::Send { .. } => {}
            Act::Go { s } => self.go(s),
            Act::Step { v } => self.step(v)?,
            // Between two instructions: it has seen to everything else.
            Act::Open { v } => {
                let (cpu, at, owed) = &mut self.cpus[v];
                if *at == At::Serve && cpu.runs() {
                    cpu.open();
                    owed.open = !owed.resets;
                }
            }
            Act::Halt { v } => {
                let (cpu, at, _) = &mut self.cpus[v];
                if *at == At::Serve && cpu.runs() {
                    cpu.halt();
                }
            }
            Act::Wake { v, time } => self.wake(v, time),
            Act::Silent { v } => self.cpus[v].0.bell().set(SILENT),
            Act::Quiet => self.quiet()?,
        }
        Ok(())
    }

    fn quiet(&mut self) -> Outcome {
        // Nobody sends more, so each vCPU has a few rounds of its loop to go: one for each bit, one for each interrupt.
        for _ in 0..100 {
            (0..SENDERS).for_each(|s| self.go(s));
            for v in 0..CPUS {
                self.step(v)?;
            }
        }
        for (v, (cpu, at, owed)) in self.cpus.iter().enumerate() {
            if owed.stop != (*at == At::Ended) {
                return Err(fail("stopped", format!("vCPU {v} was told to stop: {}, and is at {at:?}", owed.stop)));
            }
            if owed.stop {
                continue;
            }
            let bits = cpu.word() & !SILENT;
            if bits != 0 || owed.timer {
                return Err(fail("lost", format!("vCPU {v} is at {at:?} with {bits:#x} in its request word")));
            }
            if owed.waits != cpu.waits_for_start() || !owed.waits && owed.base != Some(cpu.base()) {
                let is = if cpu.waits_for_start() { "waits".to_string() } else { format!("runs from {:#x}", cpu.base()) };
                return Err(fail("started", format!("vCPU {v} {is}, and should: waits {}, {:x?}", owed.waits, owed.base)));
            }
            if owed.waits {
                continue;
            }
            if let Some(vector) = owed.must.first() {
                return Err(fail("lost", format!("vCPU {v} never took {vector:#x}: {at:?}")));
            }
            if let Some(vector) = owed.must_end.first() {
                return Err(fail("lost", format!("the I/O APIC never heard of the end of {vector:#x} on vCPU {v}")));
            }
            if owed.must_nmis > 0 {
                return Err(fail("lost", format!("vCPU {v} never took {} of its NMIs: {at:?}", owed.must_nmis)));
            }
        }
        Ok(())
    }
}

impl Owed {
    fn took(&mut self, v: usize, took: Took) -> Outcome {
        match took {
            Took::Interrupt { vector, level } => {
                let sent = self.sent.entry(vector).or_default();
                if *sent == 0 {
                    return Err(fail("once", format!("vCPU {v} took {vector:#x}, which wasn't sent again")));
                }
                *sent -= 1;
                self.must.remove(&vector);
                self.requested.remove(&vector);
                if level {
                    self.must_end.remove(&vector);
                }
            }
            Took::Nmi => {
                if self.nmis == 0 {
                    return Err(fail("once", format!("vCPU {v} took an NMI that wasn't sent")));
                }
                self.nmis -= 1;
                self.must_nmis = self.must_nmis.saturating_sub(1);
            }
        }
        Ok(())
    }
}

pub struct SmpHost;

impl Host for SmpHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        Ok(Rig::new(ctx.bug.as_deref() == Some(UNASKED)))
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        rig.act(action)?;
        Ok(Value::Null)
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        let cpus: Vec<_> = rig.cpus.iter().map(|(cpu, at, _)| format!("{at:?}, request word {:#x}", cpu.word())).collect();
        Some(json!({ "cpus": cpus, "senders": format!("{:?}", rig.senders) }))
    }
}

pub struct SmpTest;

impl Test for SmpTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-smp".into(),
            description: Some("emu_x86soft's mailbox: interrupts, INIT, startup IPIs and stops against vCPUs that halt".into()),
            max_steps: Some(60),
            bug: Some(UNASKED.into()),
            hosts: vec!["smp".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("smp", SmpHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Quiet).weight(3)];
        for s in 0..SENDERS {
            c.push(Choice::exact(Act::Go { s }).weight(20));
            for v in 0..CPUS {
                let mut send = |what, weight| c.push(Choice::exact(Act::Send { s, v, what }).weight(weight));
                (0..VECTORS.len()).for_each(|n| send(What::Interrupt(n), 2));
                send(What::Level(0), 2);
                // Often enough for two to wait together.
                send(What::Nmi, 4);
                send(What::Init, 1);
                send(What::Start(0x9a), 2);
                send(What::Start(0x9b), 1);
                send(What::Timer, 1);
                send(What::Stop, 1);
            }
        }
        for v in 0..CPUS {
            c.push(Choice::exact(Act::Step { v }).weight(40));
            c.push(Choice::exact(Act::Open { v }).weight(8));
            c.push(Choice::exact(Act::Halt { v }).weight(8));
            c.push(Choice::exact(Act::Wake { v, time: false }).weight(1));
            c.push(Choice::exact(Act::Wake { v, time: true }).weight(1));
            c.push(Choice::exact(Act::Silent { v }).weight(1));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("smp", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
