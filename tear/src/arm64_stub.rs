//! `arm64-stub-*`: how the native arm64 stub's supervisor follows its vCPU threads (#6234):
//! `emu_stubproto`'s `Thread`, `report`, `ready`, `thread_id` and `mailbox_at`, which make every
//! decision of `emu-arm64stub`'s `stub`.
//!
//! What runs is `emu-stubproto`. `stub` itself does not: it builds only for arm64 Linux and makes
//! the system calls. The model has its order of calls in a few lines, each naming the lines of
//! `crates/emu-arm64stub/src/stub.rs` it follows (`started`, `poll`, `wait`, `event`, `resume`,
//! `kick`, `drop`), so a change to that order there is not seen here until it is made here too. The
//! kernel is a fake: a traced thread runs, is in a stop or has ended, `waitpid` hands each change
//! over once, `SIGKILL` replaces a stop not waited for with the thread's end, a kick to a stopped
//! thread waits for it to go on, and `ptrace` works only on a thread in a stop. A guest's writes to
//! its mailboxes go to a memory of the model's own.
//!
//! Not covered: `fork` (and so `forked_id`), the mapper (`acknowledged`, `mappable`), registers and
//! `trapped`, a `ptrace` request that fails for a thread in a stop other than the planned load
//! failure, `PTRACE_SEIZE` failing, and the real kernel's order of anything. No real threads: a
//! replay is exact.
//!
//! Actions: `Spawn { bad }` (a new stub; `bad` is a thread number its second vCPU says instead of
//! its own), `Trap`, `GroupStop`, `Exit`, `Killed`, `Vanish` (a thread the kernel no longer has, so
//! that `waitpid` fails), `Doom` (the thread is killed as soon as its next stop is waited for),
//! `Kick`, `Wait { vcpu }`, `Tick { late }` (the wait's next step; `late`: its limit has passed),
//! `Resume { vcpu, fails }` (whether or not the thread was stopped), `Stray` (any report, for a
//! thread that is gone), `Guest { vcpu, word, value }` (a write to a mailbox after start-up) and
//! `Drop`.
//!
//! `--plant-bug`: `resume-traced` (`arm64-stub-resume`) lets a resume through for any traced
//! thread; `tid-from-mailbox` (`arm64-stub-mailbox`) kicks the thread number the mailbox says.
//!
//! Invariants: `reported`: a stop the supervisor takes is one `waitpid` handed it, with that signal,
//! taken once; `kept`: a stop handed over is not forgotten before it is taken, and a wait does not
//! time out over one; `resume`: `PTRACE_CONT` only reaches a thread in a stop that was waited for,
//! and taken unless it is a group stop; `gone`: a thread heard to have ended stays gone; `mailbox`:
//! after start-up the supervisor's thread numbers stay the ones the threads said as they started, and
//! a kick names one of them; `reaped`: `drop` never waits for what can't come and leaves no thread
//! unwaited, and a process is reported ended only when every thread is gone.

use std::collections::BTreeMap;

use emu_stubproto::{Report, Thread};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const VCPUS: usize = 3;
const SIGTRAP: i32 = 5;
const SIGKILL: i32 = 9;
const SIGUSR1: i32 = 10;
const SIGSEGV: i32 = 11;
const SIGSTOP: i32 = 19;
/// `PTRACE_EVENT_STOP`: the event of a group stop and of `PTRACE_INTERRUPT`'s stop.
const EVENT_STOP: i32 = 128;
/// Offsets of a mailbox's words (`layout::mailbox`).
const READY: u64 = 0x00;
const TID: u64 = 0x08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bug {
    ResumeTraced,
    TidFromMailbox,
}

impl Bug {
    fn name(self) -> &'static str {
        match self {
            Bug::ResumeTraced => "resume-traced",
            Bug::TidFromMailbox => "tid-from-mailbox",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Word {
    Ready,
    Tid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Spawn {
        bad: Option<u32>,
    },
    Trap {
        vcpu: usize,
        signal: i32,
    },
    GroupStop {
        vcpu: usize,
    },
    Exit {
        vcpu: usize,
    },
    Killed {
        vcpu: usize,
    },
    Vanish {
        vcpu: usize,
    },
    Doom {
        vcpu: usize,
    },
    Kick {
        vcpu: usize,
    },
    Wait {
        vcpu: usize,
    },
    Tick {
        late: bool,
    },
    /// Another vCPU's `Wake::post` while the wait is in its call.
    Wake,
    Resume {
        vcpu: usize,
        fails: bool,
    },
    Stray {
        vcpu: usize,
        result: i32,
        status: i32,
    },
    Guest {
        vcpu: usize,
        word: Word,
        value: u32,
    },
    Drop,
}

fn stop_status(signal: i32, event: i32) -> i32 {
    event << 16 | signal << 8 | 0x7f
}

fn fail(name: &str, why: String) -> Failure {
    Failure::assert(name, why)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum In {
    Running,
    /// A signal's stop, or `PTRACE_INTERRUPT`'s.
    Stop,
    GroupStop,
    Ended,
}

/// A thread as the kernel has it.
struct Tracee {
    state: In,
    /// The status `waitpid` hands over next.
    news: Option<i32>,
    /// The signal of a stop handed over and not taken yet: the model's own account.
    handed: Option<i32>,
    /// `waitpid` has no more to say of it.
    reaped: bool,
    kick_pending: bool,
    doomed: bool,
}

impl Tracee {
    fn end(&mut self, status: i32) {
        if self.state != In::Ended {
            self.state = In::Ended;
            self.news = Some(status);
            self.kick_pending = false;
        }
    }

    fn stop(&mut self, state: In, status: i32) {
        self.state = state;
        self.news = Some(status);
    }

    /// `waitpid(tid, WNOHANG)`: what it returns and writes.
    fn wait(&mut self, tid: i32) -> (i32, i32) {
        if self.reaped {
            return (-1, 0);
        }
        let Some(status) = self.news.take() else { return (0, 0) };
        if self.state == In::Ended {
            self.reaped = true;
        } else {
            if self.state == In::Stop && status >> 16 == 0 {
                self.handed = Some((status >> 8) & 0xff);
            }
            if self.doomed {
                self.doomed = false;
                self.end(SIGKILL);
            }
        }
        (tid, status)
    }

    fn in_stop(&self) -> bool {
        matches!(self.state, In::Stop | In::GroupStop)
    }

    fn kick(&mut self) {
        match self.state {
            In::Running => self.stop(In::Stop, stop_status(SIGUSR1, 0)),
            In::Stop | In::GroupStop => self.kick_pending = true,
            In::Ended => {}
        }
    }

    /// `PTRACE_CONT`: whether it worked, or why the supervisor should not have made it.
    fn cont(&mut self) -> Result<bool, Failure> {
        if !self.in_stop() {
            return Ok(false);
        }
        if self.news.is_some() {
            return Err(fail("resume", "a thread went on from a stop that was not waited for".into()));
        }
        if self.handed.is_some() {
            return Err(fail("resume", "a thread went on from a stop that was not taken".into()));
        }
        self.state = In::Running;
        if std::mem::take(&mut self.kick_pending) {
            self.kick();
        }
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Poll,
    Alive,
    Check,
}

/// What the supervisor has of a vCPU (`stub.rs`'s `Vcpu`).
#[derive(Clone, Copy, Default)]
struct Vcpu {
    tid: i32,
    thread: Thread,
}

pub struct Stub {
    vcpus: [Vcpu; VCPUS],
    kernel: [Tracee; VCPUS],
    /// The numbers the threads said as they started.
    said: [i32; VCPUS],
    /// Vcpus heard to have ended.
    ended: [bool; VCPUS],
    mailboxes: BTreeMap<u64, u32>,
    killed: bool,
    waiting: Option<(usize, Phase)>,
    /// A wake posted since the wait began.
    woken: bool,
    last: String,
}

fn word_at(vcpu: usize, word: u64) -> u64 {
    emu_stubproto::mailbox_at(vcpu as u64).expect("a vCPU the stub has") + word
}

impl Stub {
    /// `Stub::spawn`'s `started` (stub.rs:547-590). `None` if the stub was refused, after it was dropped.
    fn spawn(generation: i32, bad: Option<u32>) -> Result<Option<Stub>, Failure> {
        let tracee = || Tracee { state: In::Running, news: None, handed: None, reaped: false, kick_pending: false, doomed: false };
        let mut stub = Stub {
            vcpus: [Vcpu::default(); VCPUS],
            kernel: std::array::from_fn(|_| tracee()),
            said: [0; VCPUS],
            ended: [false; VCPUS],
            mailboxes: BTreeMap::new(),
            killed: false,
            waiting: None,
            woken: false,
            last: "spawned".into(),
        };
        // What the stub's own code writes before any guest code runs in its process.
        for i in 0..VCPUS {
            let own = (generation * 10 + 100) as u32 + i as u32;
            let tid = bad.filter(|_| i == 1).unwrap_or(own);
            stub.mailboxes.insert(word_at(i, TID), tid);
            stub.mailboxes.insert(word_at(i, READY), 1);
        }
        for i in 0..VCPUS {
            if !emu_stubproto::ready(stub.mailboxes[&word_at(i, READY)]) {
                return Err(fail("mailbox", format!("vcpu{i} said it is ready and was not heard")));
            }
            let word = stub.mailboxes[&word_at(i, TID)];
            let Some(tid) = emu_stubproto::thread_id(word) else {
                stub.drop_stub()?;
                return Ok(None);
            };
            if tid <= 0 || tid as u32 != word {
                return Err(fail("mailbox", format!("word {word:#x} was taken as thread {tid}")));
            }
            stub.said[i] = tid;
            stub.vcpus[i] = Vcpu { tid, thread: Thread::default().seized() };
            stub.kernel[i].stop(In::Stop, stop_status(SIGTRAP, EVENT_STOP));
            let (_, status) = stub.kernel[i].wait(tid);
            stub.vcpus[i].thread = stub.vcpus[i].thread.first_stop(status);
            if !stub.vcpus[i].thread.may_resume() {
                return Err(fail("kept", format!("vcpu{i} is in its first stop and may not be resumed")));
            }
        }
        Ok(Some(stub))
    }

    /// `Stub::poll` (stub.rs:701-715).
    fn poll(&mut self, i: usize) -> Result<(), Failure> {
        let v = &mut self.vcpus[i];
        if !v.thread.traced() {
            return Ok(());
        }
        let (result, status) = self.kernel[i].wait(v.tid);
        let heard = v.thread.heard(emu_stubproto::report(result, v.tid, status));
        v.thread = heard.thread;
        if heard.go_on {
            self.kernel[i].cont()?;
        }
        Ok(())
    }

    /// The process's end is reported once every traced thread was waited for (stub.rs:346-347).
    fn process_ended(&self) -> bool {
        (self.killed || self.kernel.iter().all(|t| t.state == In::Ended)) && self.kernel.iter().all(|t| t.reaped)
    }

    fn kill(&mut self) {
        self.killed = true;
        self.kernel.iter_mut().for_each(|t| t.end(SIGKILL));
    }

    /// One step of `Stub::wait`'s loop (stub.rs:737-761). The wait's answer, once it has one.
    fn tick(&mut self, late: bool) -> Result<(), Failure> {
        let Some((i, phase)) = self.waiting else { return Ok(()) };
        let answer = match phase {
            // stub.rs:738-743, and `event` (stub.rs:764-779).
            Phase::Poll => {
                self.poll(i)?;
                let taken = self.vcpus[i].thread.take();
                self.vcpus[i].thread = taken.thread;
                match taken.signal {
                    Some(signal) => {
                        let t = &mut self.kernel[i];
                        let handed = t.handed.take();
                        if handed != Some(signal) {
                            return Err(fail("reported", format!("vcpu{i} took {signal}, waitpid handed {handed:?}")));
                        }
                        // `PTRACE_GETSIGINFO` and the registers work only on a thread in a stop.
                        if t.in_stop() { Some(format!("event {signal}")) } else { Some("io error".into()) }
                    }
                    None => None,
                }
            }
            // stub.rs:757, `alive` (stub.rs:724-730).
            Phase::Alive => {
                for n in 0..VCPUS {
                    self.poll(n)?;
                }
                if self.process_ended() {
                    if let Some(n) = self.vcpus.iter().position(|v| v.thread.traced()) {
                        return Err(fail("reaped", format!("the process ended with vcpu{n} still traced")));
                    }
                    Some("died".into())
                } else {
                    None
                }
            }
            // stub.rs:758-764: a wake ends the wait unless a stop is there, and is not lost: the caller waits again.
            Phase::Check => {
                if self.woken && self.vcpus[i].thread.take().signal.is_none() {
                    self.woken = false;
                    Some("woken".into())
                } else if late && self.vcpus[i].thread.take().signal.is_none() {
                    if self.vcpus[i].thread.traced()
                        && let Some(signal) = self.kernel[i].handed
                    {
                        return Err(fail("kept", format!("vcpu{i}'s wait times out over a stop with {signal}")));
                    }
                    Some("timeout".into())
                } else {
                    None
                }
            }
        };
        match answer {
            Some(answer) => {
                self.waiting = None;
                self.last = answer;
            }
            None => {
                let next = match phase {
                    Phase::Poll => Phase::Alive,
                    Phase::Alive => Phase::Check,
                    Phase::Check => Phase::Poll,
                };
                self.waiting = Some((i, next));
            }
        }
        Ok(())
    }

    /// `Stub::resume` (stub.rs:830-842). `fails`: the registers can't be written.
    fn resume(&mut self, i: usize, fails: bool, bug: Option<Bug>) -> Result<(), Failure> {
        let thread = self.vcpus[i].thread;
        let may = if bug == Some(Bug::ResumeTraced) { thread.traced() } else { thread.may_resume() };
        // `load`'s first request fails for a thread that is in no stop.
        let done = may && !fails && self.kernel[i].in_stop() && self.kernel[i].cont()?;
        if done {
            self.vcpus[i].thread = thread.resumed();
        } else {
            self.kill();
        }
        Ok(())
    }

    /// `Drop for Stub` (stub.rs:959-970).
    fn drop_stub(&mut self) -> Result<(), Failure> {
        self.kill();
        for i in 0..VCPUS {
            if !self.vcpus[i].thread.traced() {
                continue;
            }
            loop {
                let (result, status) = self.kernel[i].wait(self.vcpus[i].tid);
                if result == 0 {
                    return Err(fail("reaped", format!("drop waits for vcpu{i}, which has nothing to say")));
                }
                if result != self.vcpus[i].tid || !emu_stubproto::is_stop(status) {
                    break;
                }
            }
        }
        // A thread never seized is not the supervisor's to wait for: it goes with the process.
        for i in 0..VCPUS {
            if self.vcpus[i].tid != 0 && !self.kernel[i].reaped {
                return Err(fail("reaped", format!("drop leaves vcpu{i}, so the process's end never comes")));
            }
        }
        Ok(())
    }

    fn check(&mut self) -> Result<(), Failure> {
        for i in 0..VCPUS {
            let v = self.vcpus[i];
            if v.tid != self.said[i] {
                return Err(fail("mailbox", format!("vcpu{i}'s thread is {}, and said {}", v.tid, self.said[i])));
            }
            if self.ended[i] && v.thread != Thread::Gone {
                return Err(fail("gone", format!("vcpu{i} was heard to end and is {:?}", v.thread)));
            }
            self.ended[i] |= v.thread == Thread::Gone;
            let t = &self.kernel[i];
            if let Some(signal) = t.handed
                && v.thread.traced()
                && v.thread != Thread::Unread(signal)
            {
                return Err(fail("kept", format!("vcpu{i} was handed a stop with {signal} and is {:?}", v.thread)));
            }
            if v.thread == Thread::Gone && t.state != In::Ended {
                return Err(fail("gone", format!("vcpu{i} is taken for gone while it is {:?}", t.state)));
            }
        }
        Ok(())
    }
}

pub struct Supervisor {
    stub: Option<Stub>,
    generation: i32,
    bug: Option<Bug>,
}

impl Supervisor {
    fn apply(&mut self, action: Act) -> Result<(), Failure> {
        if let Act::Spawn { bad } = action {
            if self.stub.is_none() {
                self.generation += 1;
                self.stub = Stub::spawn(self.generation, bad)?;
            }
            return Ok(());
        }
        let bug = self.bug;
        let Some(stub) = self.stub.as_mut() else { return Ok(()) };
        // One thread makes every request: while it waits, only the kernel, a kick from another thread and the guest act.
        let free = stub.waiting.is_none();
        match action {
            Act::Spawn { .. } => {}
            Act::Trap { vcpu, signal } => {
                let t = &mut stub.kernel[vcpu];
                if t.state == In::Running {
                    t.stop(In::Stop, stop_status(signal, 0));
                }
            }
            Act::GroupStop { vcpu } => {
                let t = &mut stub.kernel[vcpu];
                if t.state == In::Running {
                    t.stop(In::GroupStop, stop_status(SIGSTOP, EVENT_STOP));
                }
            }
            Act::Exit { vcpu } => stub.kernel[vcpu].end(0),
            Act::Killed { vcpu } => stub.kernel[vcpu].end(SIGKILL),
            Act::Vanish { vcpu } => {
                let t = &mut stub.kernel[vcpu];
                t.end(0);
                t.news = None;
                t.reaped = true;
            }
            Act::Doom { vcpu } => stub.kernel[vcpu].doomed = true,
            // `Stub::kick` (stub.rs:940-943).
            Act::Kick { vcpu } => {
                let mut tid = stub.vcpus[vcpu].tid;
                if bug == Some(Bug::TidFromMailbox) {
                    tid = stub.mailboxes[&word_at(vcpu, TID)] as i32;
                }
                if tid != stub.said[vcpu] {
                    return Err(fail("mailbox", format!("a kick of vcpu{vcpu} names thread {tid}")));
                }
                stub.kernel[vcpu].kick();
            }
            Act::Wait { vcpu } if free => {
                stub.waiting = Some((vcpu, Phase::Poll));
                stub.woken = false;
            }
            Act::Wake => stub.woken |= stub.waiting.is_some(),
            Act::Wait { .. } => {}
            Act::Tick { late } => stub.tick(late)?,
            Act::Resume { vcpu, fails } if free => stub.resume(vcpu, fails, bug)?,
            Act::Resume { .. } => {}
            Act::Stray { vcpu, result, status } => {
                let v = &mut stub.vcpus[vcpu];
                if v.thread == Thread::Gone {
                    let report: Report = emu_stubproto::report(result, v.tid, status);
                    let heard = v.thread.heard(report);
                    if heard.go_on {
                        return Err(fail("gone", format!("vcpu{vcpu} is gone and {report:?} lets it go on")));
                    }
                    let taken = heard.thread.first_stop(status).take();
                    if taken.signal.is_some() || taken.thread.may_resume() {
                        return Err(fail("gone", format!("vcpu{vcpu} is gone and {report:?} gives it a stop")));
                    }
                    v.thread = taken.thread.resumed();
                }
            }
            Act::Guest { vcpu, word, value } => {
                let at = match word {
                    Word::Ready => READY,
                    Word::Tid => TID,
                };
                stub.mailboxes.insert(word_at(vcpu, at), value);
            }
            Act::Drop if free => {
                stub.drop_stub()?;
                self.stub = None;
                return Ok(());
            }
            Act::Drop => {}
        }
        stub.check()
    }
}

pub struct SupervisorHost(Bug);

impl Host for SupervisorHost {
    type App = Supervisor;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Supervisor, Failure> {
        let bug = (ctx.bug.as_deref() == Some(self.0.name())).then_some(self.0);
        Ok(Supervisor { stub: Stub::spawn(0, None)?, generation: 0, bug })
    }

    fn act(&self, s: &mut Supervisor, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        s.apply(action)?;
        Ok(Value::Null)
    }

    fn observe(&self, s: &Supervisor, _ctx: &HostCtx) -> Option<Value> {
        let stub = s.stub.as_ref()?;
        Some(json!({
            "supervisor": stub.vcpus.iter().map(|v| format!("{:?}", v.thread)).collect::<Vec<_>>(),
            "kernel": stub.kernel.iter().map(|t| format!("{:?}", t.state)).collect::<Vec<_>>(),
            "waiting": format!("{:?}", stub.waiting),
            "last wait": stub.last,
        }))
    }
}

pub struct StubTest(pub Bug);

impl Test for StubTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let id = match self.0 {
            Bug::ResumeTraced => "arm64-stub-resume",
            Bug::TidFromMailbox => "arm64-stub-mailbox",
        };
        TestInfo {
            id: id.into(),
            description: Some(
                "emu_stubproto as the arm64 stub's supervisor uses it, under kernel reports, kicks, resumes, timeouts and guest writes"
                    .into(),
            ),
            max_steps: Some(80),
            bug: Some(self.0.name().into()),
            hosts: vec!["supervisor".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("supervisor", SupervisorHost(self.0))
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Spawn { bad: None }).weight(6),
            Choice::exact(Act::Tick { late: false }).weight(30),
            Choice::exact(Act::Tick { late: true }).weight(8),
            Choice::exact(Act::Wake).weight(3),
            Choice::exact(Act::Drop).weight(1),
        ];
        for bad in [0, 0x8000_0000, u32::MAX] {
            c.push(Choice::exact(Act::Spawn { bad: Some(bad) }).weight(1));
        }
        for vcpu in 0..VCPUS {
            for signal in [SIGTRAP, SIGSEGV, emu_stubproto::SIGSYS] {
                c.push(Choice::exact(Act::Trap { vcpu, signal }).weight(2));
            }
            c.push(Choice::exact(Act::GroupStop { vcpu }).weight(3));
            c.push(Choice::exact(Act::Exit { vcpu }).weight(1));
            c.push(Choice::exact(Act::Killed { vcpu }).weight(1));
            c.push(Choice::exact(Act::Vanish { vcpu }).weight(1));
            c.push(Choice::exact(Act::Doom { vcpu }).weight(1));
            c.push(Choice::exact(Act::Kick { vcpu }).weight(4));
            c.push(Choice::exact(Act::Wait { vcpu }).weight(8));
            c.push(Choice::exact(Act::Resume { vcpu, fails: false }).weight(5));
            c.push(Choice::exact(Act::Resume { vcpu, fails: true }).weight(1));
            for (result, status) in [(-1, 0), (0, 0), (100 + vcpu as i32, stop_status(SIGSEGV, 0))] {
                c.push(Choice::exact(Act::Stray { vcpu, result, status }).weight(1));
            }
            for value in [0, 100, 101, 102, 0x7fff_ffff, u32::MAX] {
                c.push(Choice::exact(Act::Guest { vcpu, word: Word::Tid, value }).weight(1));
            }
            for value in [0, u32::MAX] {
                c.push(Choice::exact(Act::Guest { vcpu, word: Word::Ready, value }).weight(1));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("supervisor", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}

pub fn tests() -> [StubTest; 2] {
    [StubTest(Bug::ResumeTraced), StubTest(Bug::TidFromMailbox)]
}
