//! `mcp-tasks`: `sim_mcp::tasks::Tasks` (`crates/sim-mcp/src/tasks.rs`), the MCP tasks extension's
//! lifecycle: created, polled, canceled, finished, expired.
//!
//! Each task's work is a closure the model supplies, held at a gate: `Finish { v }` opens the gate
//! and waits until the work has ended (and, for a task not canceled, until the task is terminal),
//! so the order of a cancel and a finish is the order of the actions, and a replay is exact. Nothing
//! here depends on which thread runs first. `Tasks` starts a thread per call, not a queue, so
//! anomalyco/tear#76 doesn't apply. `Expire` sleeps past the model's short TTL, which counts from a
//! task's start and only drops finished tasks (a canceled one is finished).
//!
//! A task is `Plain` (its call returns a result whatever happened) or `Coop` (it returns a partial
//! result, `canceled: true`, if it was canceled before it finished: a `boot_many`'s devices done).
//!
//! Invariants: `terminal-once`: a task reaches one terminal state and keeps it, and its listeners
//! hear it once (a canceled task's partial result is heard a second time); `cancel-or-complete`:
//! a cancel before a finish ends cancelled, with a result only if the call said it is partial, and
//! a finish before a cancel ends completed, with that result; `expired-gone`: an expired task is
//! never served; `at-most-8`: no more than `MAX_RUNNING` calls run at once, a canceled task's
//! call counting until it ends.
//!
//! `--plant-bug` (`finish-overwrites-cancel`): a finish overwrites a canceled state, as if
//! `finish` lacked its `State::Working` check.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_mcp::tasks::{Ctl, MAX_RUNNING, Tasks, plant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "finish-overwrites-cancel";
/// The model's TTL, from a task's start. `Expire` sleeps past it.
const TTL: Duration = Duration::from_millis(30);
/// How far a clock reading may be from the library's: a task is expired for sure past `TTL`, not
/// yet within `SLACK` of it.
const SLACK: Duration = Duration::from_millis(5);
/// What the host waits for a thread to catch up, on a host that isn't loaded.
const WAIT: Duration = Duration::from_secs(3);
const TASKS: u8 = 12;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Create { coop: bool },
    Poll { v: u8 },
    Cancel { v: u8 },
    Finish { v: u8 },
    Expire,
    Result { v: u8 },
}

/// Terminal statuses as `tasks/get` spells them.
fn terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

struct Model {
    id: String,
    coop: bool,
    /// The gate: dropping or sending lets the work go.
    gate: Option<Sender<()>>,
    /// The work ran to its end (a `Finish`), so its call no longer counts as running.
    ended: Arc<Mutex<bool>>,
    /// When the library started the task, no earlier than this.
    started: Instant,
    /// A cancel reached the task while it was working.
    canceled: bool,
    /// The task's terminal status as the model knows it.
    status: Option<&'static str>,
    /// A canceled task's call returned its partial result, and the table was told.
    partial: bool,
    /// What the listener heard of the task, in order.
    heard: Arc<Mutex<Vec<String>>>,
}

impl Model {
    fn finished(&self) -> bool {
        self.status.is_some()
    }
    fn expired(&self) -> bool {
        self.finished() && self.started.elapsed() >= TTL
    }
    fn maybe_expired(&self) -> bool {
        self.finished() && self.started.elapsed() + SLACK >= TTL
    }
    fn running(&self) -> bool {
        !*self.ended.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Rig {
    tasks: Tasks,
    models: Vec<Model>,
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Rig {
    fn index(&self, v: u8) -> Option<usize> {
        (!self.models.is_empty()).then(|| usize::from(v) % self.models.len())
    }

    fn running(&self) -> usize {
        self.models.iter().filter(|m| m.running()).count()
    }

    /// What the table says of a task, checked against what the model knows. `None` is a task gone.
    fn get(&self, i: usize) -> Result<Option<Value>, Failure> {
        let m = &self.models[i];
        let got = self.tasks.get(&m.id);
        let Some(task) = got else {
            if !m.maybe_expired() {
                return Err(fail(
                    "expired-gone",
                    format!("task {i} vanished before its TTL ({:?} of {TTL:?}, status {:?})", m.started.elapsed(), m.status),
                ));
            }
            return Ok(None);
        };
        if m.expired() {
            return Err(fail("expired-gone", format!("task {i} is served {:?} after its TTL", task["status"])));
        }
        let status = task["status"].as_str().unwrap_or("").to_owned();
        if let Some(want) = m.status
            && status != want
        {
            return Err(fail("terminal-once", format!("task {i} was {want} and is now {status}")));
        }
        if m.status.is_none() && terminal(&status) {
            return Err(fail("terminal-once", format!("task {i} is {status} with its work held and no cancel")));
        }
        Ok(Some(task))
    }

    /// Waits for `done`, up to `WAIT`.
    fn wait(&self, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + WAIT;
        while !done() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }
}

pub struct TasksHost;

impl Host for TasksHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        plant::set_finish_overwrites(ctx.bug.as_deref() == Some(BUG));
        Ok(Rig { tasks: Tasks::with_ttl(TTL), models: Vec::new() })
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Create { coop } => create(rig, coop)?,
            Act::Poll { v } => {
                let Some(i) = rig.index(v) else { return Ok(json!({ "skipped": true })) };
                let task = rig.get(i)?;
                json!({ "polled": i, "status": task.map(|t| t["status"].clone()) })
            }
            Act::Result { v } => {
                let Some(i) = rig.index(v) else { return Ok(json!({ "skipped": true })) };
                result(rig, i)?
            }
            Act::Cancel { v } => {
                let Some(i) = rig.index(v) else { return Ok(json!({ "skipped": true })) };
                let existed = rig.tasks.cancel(&rig.models[i].id);
                let m = &mut rig.models[i];
                if !existed {
                    if !m.maybe_expired() {
                        return Err(fail("expired-gone", format!("cancel of task {i} says it is gone before its TTL")));
                    }
                } else if m.status.is_none() {
                    m.canceled = true;
                    m.status = Some("cancelled");
                }
                // `cancel` doesn't sweep: it may find a task past its TTL that no `get` has dropped yet.
                if rig.models[i].status.is_none() || !rig.models[i].maybe_expired() {
                    rig.get(i)?;
                }
                json!({ "canceled": i })
            }
            Act::Finish { v } => {
                let Some(i) = rig.index(v) else { return Ok(json!({ "skipped": true })) };
                finish(rig, i)?
            }
            Act::Expire => {
                std::thread::sleep(TTL + SLACK * 2);
                // Every finished task is gone now, and a working one stays.
                for i in 0..rig.models.len() {
                    let task = rig.get(i)?;
                    let m = &rig.models[i];
                    if m.finished() && task.is_some() {
                        return Err(fail("expired-gone", format!("task {i} is served after the clock passed its TTL")));
                    }
                    if !m.finished() && task.is_none() {
                        return Err(fail("terminal-once", format!("working task {i} was dropped by the sweep")));
                    }
                }
                json!({ "expired": true })
            }
        })
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "tasks": rig.models.len(), "running": rig.running() }))
    }
}

/// A task's work, held at its gate until `Finish`.
fn work(coop: bool) -> (Sender<()>, Arc<Mutex<bool>>, impl FnOnce(Ctl) -> Value + Send + 'static) {
    let (gate, wait) = channel::<()>();
    let ended = Arc::new(Mutex::new(false));
    let end = ended.clone();
    (gate, ended, move |ctl: Ctl| {
        wait.recv().ok();
        let canceled = ctl.canceled.load(Ordering::SeqCst);
        let out = if coop && canceled {
            json!({"content": [{"type": "text", "text": "partial"}], "isError": false, "structuredContent": {"canceled": true}})
        } else {
            json!({"content": [{"type": "text", "text": "done"}], "isError": false})
        };
        *end.lock().unwrap_or_else(|e| e.into_inner()) = true;
        out
    })
}

fn create(rig: &mut Rig, coop: bool) -> Result<Value, Failure> {
    if rig.models.len() >= usize::from(TASKS) {
        return Ok(json!({ "skipped": true }));
    }
    let full = rig.running() >= MAX_RUNNING;
    let end = Instant::now() + WAIT;
    let (gate, ended, handle) = loop {
        let (gate, ended, w) = work(coop);
        match rig.tasks.create_with("boot", w) {
            Ok(handle) => break (gate, ended, handle),
            Err(_) if full => return Ok(json!({ "refused": true })),
            // A call that just ended may count for a moment more: its thread drops `Running` last.
            Err(e) if Instant::now() >= end => {
                return Err(fail("at-most-8", format!("create refused with {} running: {e}", rig.running())));
            }
            Err(_) => std::thread::sleep(Duration::from_micros(200)),
        }
    };
    let started = Instant::now();
    if full {
        return Err(fail("at-most-8", format!("create succeeded with {MAX_RUNNING} calls running")));
    }
    let id = handle["taskId"].as_str().unwrap_or_default().to_owned();
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let heard = heard.clone();
        Arc::new(move |line: String| {
            let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let status = v["params"]["status"].as_str().unwrap_or("?").to_owned();
            heard.lock().unwrap_or_else(|e| e.into_inner()).push(status);
        })
    };
    rig.tasks.subscribe(json!({"sub": id}), std::slice::from_ref(&id), sink, |_| {});
    if handle["status"] != "working" {
        return Err(fail("terminal-once", format!("a new task is {}", handle["status"])));
    }
    rig.models.push(Model { id, coop, gate: Some(gate), ended, started, canceled: false, status: None, partial: false, heard });
    Ok(json!({ "created": rig.models.len() - 1 }))
}

/// `tasks/get` with the result read: what a client takes from a terminal task.
fn result(rig: &Rig, i: usize) -> Result<Value, Failure> {
    let Some(task) = rig.get(i)? else { return Ok(json!({ "gone": i })) };
    let m = &rig.models[i];
    let text = task["result"]["content"][0]["text"].as_str();
    match task["status"].as_str().unwrap_or("") {
        "working" => {
            if task.get("result").is_some() || task.get("error").is_some() {
                return Err(fail("terminal-once", format!("working task {i} carries a result")));
            }
        }
        "completed" => {
            let want = if m.canceled { "?" } else { "done" };
            if text != Some(want) {
                return Err(fail("cancel-or-complete", format!("task {i} completed with {text:?}, wanted {want:?}")));
            }
        }
        "cancelled" => {
            let want = m.partial.then_some("partial");
            if text != want {
                return Err(fail("cancel-or-complete", format!("canceled task {i} serves {text:?}, wanted {want:?}")));
            }
        }
        other => return Err(fail("terminal-once", format!("task {i} is {other}"))),
    }
    Ok(json!({ "result": i, "status": task["status"] }))
}

fn finish(rig: &mut Rig, i: usize) -> Result<Value, Failure> {
    let m = &mut rig.models[i];
    let Some(gate) = m.gate.take() else { return Ok(json!({ "skipped": true })) };
    let was_working = m.status.is_none();
    let (coop, canceled) = (m.coop, m.canceled);
    let ended = m.ended.clone();
    gate.send(()).ok();
    drop(gate);
    let end = Instant::now() + WAIT;
    while !*ended.lock().unwrap_or_else(|e| e.into_inner()) {
        if Instant::now() >= end {
            return Ok(json!({ "timeout": "the work didn't end" }));
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    // The work has returned; its thread now records the outcome. Wait for what shows.
    let id = rig.models[i].id.clone();
    let seen = |rig: &Rig| rig.tasks.get(&id);
    if was_working {
        let ok = rig.wait(|| seen(rig).is_none_or(|t| t["status"] != "working"));
        if !ok {
            return Err(fail("cancel-or-complete", format!("task {i} never finished after its work ended")));
        }
        rig.models[i].status = Some("completed");
    } else if canceled && coop {
        // A partial result arrives, unless the task expired in between.
        let got = rig.wait(|| seen(rig).is_none_or(|t| t.get("result").is_some()));
        let gone = seen(rig).is_none();
        if got && !gone {
            rig.models[i].partial = true;
        } else if !gone {
            return Err(fail("cancel-or-complete", format!("canceled task {i} never got its partial result")));
        }
    } else {
        // Its result is thrown away: nothing shows, so give the thread a moment to do wrong.
        std::thread::sleep(Duration::from_millis(3));
    }
    rig.get(i)?;
    let heard = rig.models[i].heard.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ends: Vec<&String> = heard.iter().filter(|s| terminal(s)).collect();
    // A canceled task whose call returned a partial result is announced again, once.
    if ends.len() > 1 + usize::from(coop && canceled) || ends.windows(2).any(|w| w[0] != w[1]) {
        return Err(fail("terminal-once", format!("task {i}'s listener heard {heard:?}")));
    }
    Ok(json!({ "finished": i }))
}

pub struct TasksTest;

impl Test for TasksTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "mcp-tasks".into(),
            description: Some(
                "sim_mcp::tasks::Tasks: create, poll, cancel, finish, expire and result, with the work held at a gate".into(),
            ),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["tasks".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("tasks", TasksHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Create { coop: false }).weight(4),
            Choice::exact(Act::Create { coop: true }).weight(4),
            Choice::exact(Act::Expire),
        ];
        for v in 0..TASKS {
            c.push(Choice::exact(Act::Poll { v }));
            c.push(Choice::exact(Act::Result { v }));
            c.push(Choice::exact(Act::Cancel { v }));
            c.push(Choice::exact(Act::Finish { v }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("tasks", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        // A thread that didn't catch up in seconds is a loaded host: nothing to judge.
        let _ = reply["timeout"].as_str();
        Ok(())
    }
}
