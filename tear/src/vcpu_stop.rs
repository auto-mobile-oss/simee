//! `vcpu-stop`: how vCPUs on KVM start, are kicked out of the guest, stop and make way for a reset
//! (#4820): `emu_vmm::vcpu::Cpus`, which every backend stops with, and `emu_kvm::kick_table`, which
//! makes sure a kick reaches a vCPU about to enter the guest.
//!
//! The vCPU threads and `KVM_RUN` are fakes. A run returns at once if the exit flag is set, else it
//! stays until the guest does something or a signal lands, and a signal to a thread outside the
//! guest does nothing. Each thread walks the loop of `hv::kvm_x86` and `hv::kvm` in steps, so the
//! others' steps fall anywhere between, a kick's flag and its signal included. No real threads: a
//! replay is exact. Not covered: a host that can't start a thread (`vcpu::spawn_vcpus`, unit tested),
//! and the memory a kick touches as a thread ends.
//!
//! Actions: `Start { cpu }`, `Step { cpu }` (its thread's next step), `Exit { cpu, why }` (what the
//! guest does), `Stop` (from outside), `Poke` (a kick without a stop, as a profiler's), `Kick { slip }`
//! (the oldest kick asked for goes out, `slip` stepping between a flag and its signal), `Reset`.
//!
//! `--plant-bug` (`signal-only`): a kick only signals, once.
//!
//! Invariants: `lost`: a vCPU that was in the guest or going in when a kick was sent comes out;
//! `leaves`: after a stop every vCPU's thread ends, one that starts late included, and kicks reach
//! none of them; `early`: none ends without a stop; `reason`: the first stop's reason is kept;
//! `spin`: a kick makes a vCPU leave once, not every time it enters.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use emu_kvm::kick_table::{KickTable, Target, answered};
use emu_vmm::bus::Bus;
use emu_vmm::vcpu::{Cpus, ForceExit, StopReason};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "signal-only";
const CPUS: usize = 3;

/// Why a vCPU leaves the guest by itself.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Why {
    /// A device access, or `KVM_RUN` returning for the kernel's own reasons.
    Device,
    /// x86: a store to the reset port stops the machine from the vCPU's thread, which goes on.
    PowerOff,
    /// arm64: a PSCI reset stops the machine, and the thread ends there.
    SystemReset,
    /// `KVM_RUN` fails: the thread ends, and `Cpus::finish` stops the machine.
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Start { cpu: usize },
    Step { cpu: usize },
    Exit { cpu: usize, why: Why },
    Stop,
    Poke,
    Kick { slip: Option<usize> },
    Reset,
}

/// Where a vCPU's thread is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// No thread yet.
    Idle,
    /// Started; kicks don't reach it yet.
    Starting,
    /// About to look whether the machine is stopping.
    Loop,
    /// It isn't: about to call `KVM_RUN`.
    Entering,
    Guest,
    /// Back from `KVM_RUN` interrupted, the flag not cleared yet.
    Interrupted,
    /// Asked for a stop: its kick is still to go out. Then on in the loop, or out of it.
    Asking {
        ends: bool,
    },
    /// Out of the loop, about to unregister; `failed` with an error to report.
    Leaving {
        failed: bool,
    },
    Gone,
}

struct Cpu {
    at: At,
    /// A kick was sent and it hasn't come out since.
    due: bool,
    /// The flag was set since it last answered.
    kicked: bool,
}

/// What the threads share with whoever kicks them.
struct Board {
    cpus: Cpus,
    vcpus: Mutex<Vec<Cpu>>,
    flags: [AtomicU8; CPUS],
    /// The vCPU that takes a step before the next signal.
    slip: Mutex<Option<usize>>,
    /// Set by the bug: kicks set this instead of the vCPU's flag.
    decoy: Option<AtomicU8>,
    failure: Mutex<Option<Failure>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts the kicks `Cpus` asks for; the model sends each when an action says so.
#[derive(Default)]
struct Asks(AtomicUsize);

impl ForceExit for Asks {
    fn force_exit_all(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Board {
    /// The steps a thread takes without the kick table's lock, which a kick holds. Whether it did.
    fn step(&self, cpu: usize) -> bool {
        let mut vcpus = lock(&self.vcpus);
        let c = &mut vcpus[cpu];
        c.at = match c.at {
            At::Loop if self.cpus.is_stopping() => At::Leaving { failed: false },
            At::Loop => At::Entering,
            At::Entering if self.flags[cpu].load(Ordering::SeqCst) != 0 => {
                if !c.kicked {
                    let why = format!("vcpu{cpu} enters with its flag set by a kick it has answered");
                    lock(&self.failure).get_or_insert(Failure::assert("spin", why));
                }
                c.due = false;
                At::Interrupted
            }
            At::Entering => At::Guest,
            At::Interrupted => {
                answered(&self.flags[cpu]);
                c.kicked = false;
                At::Loop
            }
            _ => return false,
        };
        true
    }
}

struct Thread {
    board: Arc<Board>,
    cpu: usize,
}

impl Target for Thread {
    fn exit_flag(&self) -> &AtomicU8 {
        let mut vcpus = lock(&self.board.vcpus);
        let c = &mut vcpus[self.cpu];
        c.kicked = true;
        c.due |= matches!(c.at, At::Entering | At::Guest);
        self.board.decoy.as_ref().unwrap_or(&self.board.flags[self.cpu])
    }

    fn signal(&self) {
        if let Some(cpu) = lock(&self.board.slip).take() {
            self.board.step(cpu);
        }
        let mut vcpus = lock(&self.board.vcpus);
        let c = &mut vcpus[self.cpu];
        if c.at == At::Guest {
            (c.at, c.due) = (At::Interrupted, false);
        }
    }
}

pub struct Machine {
    board: Arc<Board>,
    kicks: KickTable<Thread>,
    asks: Arc<Asks>,
    /// Who asked for each kick not sent yet: a vCPU, which waits to send it, or nobody inside.
    owed: VecDeque<Option<usize>>,
    first: Option<StopReason>,
    bug: bool,
}

impl Machine {
    fn new(bug: bool) -> Machine {
        let asks = Arc::new(Asks::default());
        let board = Board {
            cpus: Cpus::new(Bus::new(), CPUS, asks.clone()),
            vcpus: Mutex::new((0..CPUS).map(|_| Cpu { at: At::Idle, due: false, kicked: false }).collect()),
            flags: [const { AtomicU8::new(0) }; CPUS],
            slip: Mutex::new(None),
            decoy: bug.then(|| AtomicU8::new(0)),
            failure: Mutex::new(None),
        };
        Machine { board: Arc::new(board), kicks: KickTable::new(CPUS), asks, owed: VecDeque::new(), first: None, bug }
    }

    fn at(&self, cpu: usize) -> At {
        lock(&self.board.vcpus)[cpu].at
    }

    fn go(&self, cpu: usize, at: At) {
        lock(&self.board.vcpus)[cpu].at = at;
    }

    /// `cpu`'s thread's next step, unless it is in the guest or waits to send a kick.
    fn step(&mut self, cpu: usize) {
        match self.at(cpu) {
            At::Starting => {
                self.kicks.register(cpu, Thread { board: self.board.clone(), cpu });
                self.go(cpu, At::Loop);
            }
            At::Leaving { failed } => {
                self.kicks.unregister(cpu);
                self.go(cpu, At::Gone);
                if failed {
                    self.stop(Some(cpu), StopReason::Fault(format!("vcpu{cpu}: broken")), |cpus| cpus.finish(cpu, Err("broken")));
                } else {
                    self.board.cpus.finish(cpu, Ok::<(), &str>(()));
                }
            }
            _ => {
                self.board.step(cpu);
            }
        }
    }

    /// `ask` stops the machine for `reason`, from `by`'s thread.
    fn stop(&mut self, by: Option<usize>, reason: StopReason, ask: impl FnOnce(&Cpus)) {
        ask(&self.board.cpus);
        self.first.get_or_insert(reason);
        for _ in 0..self.asks.0.swap(0, Ordering::SeqCst) {
            self.owed.push_back(by);
        }
    }

    fn exit(&mut self, cpu: usize, why: Why) {
        if self.at(cpu) != At::Guest {
            return;
        }
        lock(&self.board.vcpus)[cpu].due = false;
        let (reason, ends) = match why {
            Why::Device => return self.go(cpu, At::Loop),
            Why::Error => return self.go(cpu, At::Leaving { failed: true }),
            Why::PowerOff => (StopReason::PowerOff, false),
            Why::SystemReset => (StopReason::Reset, true),
        };
        self.go(cpu, At::Asking { ends });
        self.stop(Some(cpu), reason.clone(), |cpus| cpus.request_stop(reason));
    }

    /// Sends the oldest kick asked for.
    fn kick(&mut self, slip: Option<usize>) {
        let Some(by) = self.owed.pop_front() else { return };
        *lock(&self.board.slip) = slip;
        self.kicks.kick_running();
        *lock(&self.board.slip) = None;
        if let Some(cpu) = by
            && let At::Asking { ends } = self.at(cpu)
        {
            self.go(cpu, if ends { At::Leaving { failed: false } } else { At::Loop });
        }
    }

    /// Stops the machine and waits for every thread, as emu does to start the next one.
    fn reset(&mut self) -> Result<(), Failure> {
        self.stop(None, StopReason::Requested, |cpus| cpus.request_stop(StopReason::Requested));
        // More rounds than a thread has steps left, with kicks its error may still ask for.
        for _ in 0..12 {
            while !self.owed.is_empty() {
                self.kick(None);
            }
            (0..CPUS).for_each(|cpu| self.step(cpu));
        }
        let left: Vec<_> = (0..CPUS).map(|cpu| self.at(cpu)).filter(|at| !matches!(at, At::Idle | At::Gone)).collect();
        let reached = self.kicks.kick_running();
        if !left.is_empty() || reached != 0 {
            return Err(Failure::assert("leaves", format!("stopped, but threads are at {left:?} and a kick reaches {reached}")));
        }
        self.check()?;
        *self = Machine::new(self.bug);
        Ok(())
    }

    fn check(&self) -> Result<(), Failure> {
        if let Some(f) = lock(&self.board.failure).take() {
            return Err(f);
        }
        let vcpus = lock(&self.board.vcpus);
        if let Some(cpu) = vcpus.iter().position(|c| c.due && c.at == At::Guest) {
            return Err(Failure::assert("lost", format!("vcpu{cpu} was kicked and is still in the guest")));
        }
        if self.first.is_none()
            && let Some(cpu) = vcpus.iter().position(|c| matches!(c.at, At::Leaving { failed: false } | At::Gone))
        {
            return Err(Failure::assert("early", format!("vcpu{cpu} ends, and nobody asked for a stop")));
        }
        let told = self.board.cpus.wait_stop(Duration::ZERO);
        if told != self.first {
            return Err(Failure::assert("reason", format!("stopped first for {:?}, told {told:?}", self.first)));
        }
        Ok(())
    }
}

pub struct MachineHost;

impl Host for MachineHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        Ok(Machine::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Start { cpu } if m.at(cpu) == At::Idle => m.go(cpu, At::Starting),
            Act::Start { .. } => {}
            Act::Step { cpu } => m.step(cpu),
            Act::Exit { cpu, why } => m.exit(cpu, why),
            Act::Stop => m.stop(None, StopReason::Requested, |cpus| cpus.request_stop(StopReason::Requested)),
            Act::Poke => m.owed.push_back(None),
            Act::Kick { slip } => m.kick(slip),
            Act::Reset => m.reset()?,
        }
        m.check()?;
        Ok(json!({ "stopping": m.board.cpus.is_stopping() }))
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        let vcpus = lock(&m.board.vcpus);
        Some(json!({ "vcpus": vcpus.iter().map(|c| format!("{:?}", c.at)).collect::<Vec<_>>(), "kicks owed": m.owed.len() }))
    }
}

pub struct VcpuStopTest;

impl Test for VcpuStopTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "vcpu-stop".into(),
            description: Some(
                "emu_vmm::vcpu::Cpus and emu_kvm::kick_table as vCPUs start, enter the guest, are kicked, stop and are reset".into(),
            ),
            max_steps: Some(60),
            bug: Some(BUG.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Stop).weight(2),
            Choice::exact(Act::Poke).weight(4),
            Choice::exact(Act::Kick { slip: None }).weight(6),
            Choice::exact(Act::Reset).weight(3),
        ];
        for cpu in 0..CPUS {
            c.push(Choice::exact(Act::Start { cpu }).weight(6));
            c.push(Choice::exact(Act::Step { cpu }).weight(16));
            c.push(Choice::exact(Act::Kick { slip: Some(cpu) }).weight(3));
            c.push(Choice::exact(Act::Exit { cpu, why: Why::Device }).weight(4));
            for why in [Why::PowerOff, Why::SystemReset, Why::Error] {
                c.push(Choice::exact(Act::Exit { cpu, why }).weight(1));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("machine", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
