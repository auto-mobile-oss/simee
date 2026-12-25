//! A region that is emptied while the vCPUs go on: the machine of `x86-blocks` with other weights. Three tests, each with a bug of its own:
//!
//! - `x86-evict`, `empty-at-once`: nobody waits for the vCPUs to poll once its blocks are cleared out, and one is still there (`freed`);
//! - `x86-evict-notes`, `noted-too-early`: who is inside is noted when the clearing begins. A vCPU that goes in after that and finds a block
//!   that isn't cleared out yet isn't waited for (`freed`);
//! - `x86-evict-returns`, `stack-kept`: a vCPU takes the order to forget blocks, goes on in one of them and calls from there, and doesn't empty
//!   its return stack once more on the way out (`freed`).

use serde_json::Value;
use tear_host::{Choice, Failure, Hosts, Sent, Test, TestInfo, World};

use super::{Act, Answer, BlocksTest, Doing, LINES, Machine, MachineHost};

const AT_ONCE: &str = "empty-at-once";
const TOO_EARLY: &str = "noted-too-early";
const STACK: &str = "stack-kept";
/// More calls than that start the return stack over.
const CALLS: usize = 3;

impl Machine {
    pub(super) fn before_clearing(&self) {
        if self.planted(TOO_EARLY) {
            self.cache.note_early(self.grace);
        }
    }

    pub(super) fn after_clearing(&self) {
        if self.planted(TOO_EARLY) {
            self.cache.use_early_note();
        }
        if self.planted(AT_ONCE) {
            self.cache.skip_wait();
        }
    }

    /// `Area::obey` in emu-x86run, where `v` goes on in its block.
    pub(super) fn obey(&mut self, v: usize) {
        let Some(at) = self.memory.at[v].get() else { return };
        if self.memory.forget[v].take() {
            let gone = !self.memory.truth.lives(at);
            let cpu = &mut self.cpus[v];
            (cpu.jumps, cpu.forgot) = ([None; LINES], true);
            cpu.old = gone.then_some(at);
            self.memory.returns[v].take();
        }
    }

    pub(super) fn call(&mut self, v: usize) {
        let Some(at) = self.memory.at[v].get() else { return };
        let mut returns = self.memory.returns[v].borrow();
        if returns.len() == CALLS {
            returns.clear();
        }
        returns.push(at);
    }

    /// `v` leaves translated code, and hasn't polled yet: the end of `Area::go`.
    pub(super) fn goes_out(&mut self, v: usize) {
        self.cpus[v].old = None;
        if std::mem::take(&mut self.cpus[v].forgot) && !self.planted(STACK) {
            self.memory.returns[v].take();
        }
    }
}

/// What a test of the machine is after.
#[derive(Clone, Copy, PartialEq)]
pub enum Focus {
    Wait,
    Notes,
    Returns,
}

pub struct EvictTest(pub Focus);

impl Test for EvictTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let (id, what, bug) = match self.0 {
            Focus::Wait => ("x86-evict", "regions emptied while vCPUs run", AT_ONCE),
            Focus::Notes => ("x86-evict-notes", "vCPUs that go in while a region is cleared out", TOO_EARLY),
            Focus::Returns => ("x86-evict-returns", "calls from blocks whose region is emptied", STACK),
        };
        TestInfo {
            id: id.into(),
            description: Some(format!("emu_x86cache::Cache: {what}")),
            max_steps: Some(80),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost { warm: true, full: true })
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let m = w.app::<Machine>("machine");
        let mut c = BlocksTest { first: false, once: false }.offers(m, None);
        let mut add = |weight: u32, a: Act| c.push(Choice::exact(a).weight(weight));
        for (v, cpu) in m.cpus.iter().enumerate() {
            match &cpu.doing {
                Doing::Outside => add(20, Act::Slice { v, tell: 6 }),
                Doing::Inside(_) if self.0 == Focus::Returns && m.memory.at[v].get().is_some() => {
                    if cpu.landing.is_none() && cpu.answer == Answer::Done {
                        if m.memory.forget[v].get() {
                            add(30, Act::Obey { v });
                        }
                        add(if cpu.forgot { 40 } else { 4 }, Act::Call { v });
                    }
                }
                _ => {}
            }
        }
        add(10, Act::Fill { n: 2 });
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
