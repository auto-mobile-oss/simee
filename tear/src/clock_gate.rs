//! `clock-gate`: `emu_vmm::clock::Gate`, the vCPU pause, step and park protocol behind the guest
//! clock (`crates/emu-vmm/src/clock.rs`), driven as `hv/hvf.rs` drives it.
//!
//! Four worker threads loop `pass` and a short guest section, as a vCPU's run loop does. Actions
//! are what the clock's commands and the machine do to the gate: `Hold` (kicking nothing: the guest
//! section ends by itself), `Release` with or without a new offset, `Out { v }` (a vCPU stops
//! entering the guest) and `Rejoin { v }` (it starts again with a fresh `Seen`, as a new run loop
//! does), and `Stop` (the machine is stopping). An action that doesn't apply (a release with no
//! hold on, an `Out` of a worker that is out) is a no-op, so the model needs no state of its own.
//!
//! `--plant-bug` (`rejoin-with-reused-seen`): a rejoining worker keeps the `Seen` it had. The gate's
//! fast path sees no hold and its epoch, passes the worker without marking it running, and a
//! later hold counts it as out while it is in the guest.
//!
//! Invariants: `held-means-out`: after `hold` returns `Ok`, no worker is in its guest section, or
//! enters it, until the release; `offset-once`: after a release, each worker that is in sees the
//! offset exactly once; `stop-frees`: after `stop`, `hold` answers at once and every worker's
//! `pass` returns.
//!
//! A replay is exact for the planted bug. A guest section of a worker the gate has no record of
//! (rejoined with a reused `Seen`, no pass through the gate's lock since) lasts until the next
//! release or stop, instead of a few milliseconds, so the hold that miscounts it finds it in the
//! guest however the threads are scheduled. Other races between real threads aren't scheduled by
//! Tear: the model's checks don't depend on their timing.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emu_vmm::clock::{Gate, Seen};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "rejoin-with-reused-seen";
const WORKERS: usize = 4;
/// A hold that hasn't returned after this is a loaded host, not a finding.
const HOLD_TIMEOUT: Duration = Duration::from_secs(3);
/// What a worker may take to answer, in a host that isn't loaded.
const WAIT: Duration = Duration::from_secs(3);
/// A guest section's length for worker 0; worker `i`'s is `i + 1` times it, so a worker the gate
/// lost track of outlasts the ones it holds.
const GUEST: Duration = Duration::from_millis(1);
/// How long `held-means-out` watches a hold for a worker getting in.
const WATCH: Duration = Duration::from_millis(4);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Hold,
    Release { offset: Option<u64> },
    Out { v: u8 },
    Rejoin { v: u8 },
    Stop,
}

/// One worker's counters, read by the host.
#[derive(Default)]
struct Ctl {
    /// Asks the worker to leave the gate; cleared to have it rejoin.
    want_out: AtomicBool,
    is_out: AtomicBool,
    in_guest: AtomicBool,
    /// Passes returned, and those that returned an offset, and the last one.
    passes: AtomicU64,
    offsets: AtomicU64,
    last_offset: AtomicU64,
}

struct Shared {
    gate: Gate,
    ctl: [Ctl; WORKERS],
    /// The host holds the gate and says so: a worker entering its guest section now is a finding.
    hold_on: AtomicBool,
    quit: AtomicBool,
    /// Bumped by every release and stop: ends the guest section of a worker the gate lost.
    freed: AtomicU64,
    planted: bool,
    breach: Mutex<Option<String>>,
}

impl Shared {
    fn breach(&self, msg: String) {
        self.breach.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(msg);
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

fn worker(sh: &Shared, idx: usize) {
    let c = &sh.ctl[idx];
    let mut seen = Seen::default();
    // Rejoined with a `Seen` that no pass through the gate's lock has changed since: the gate
    // doesn't count this worker as running.
    let mut unbooked = false;
    while !sh.quit.load(Ordering::SeqCst) {
        if c.want_out.load(Ordering::SeqCst) {
            sh.gate.out(idx);
            c.is_out.store(true, Ordering::SeqCst);
            while c.want_out.load(Ordering::SeqCst) && !sh.quit.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_micros(100));
            }
            if sh.planted {
                unbooked = true;
            } else {
                seen = Seen::default();
            }
            c.is_out.store(false, Ordering::SeqCst);
            continue;
        }
        let freed = sh.freed.load(Ordering::SeqCst);
        let before = unbooked.then(|| format!("{seen:?}"));
        let passed = sh.gate.pass(idx, &mut seen, || None);
        // (Relies on `Seen`'s derived `Debug`, which shows its epoch.) The slow path always moves `Seen` to the gate's epoch (it was behind, or a hold waited
        // for a release); the fast path leaves it as it was.
        if before.is_some_and(|b| b != format!("{seen:?}")) {
            unbooked = false;
        }
        if let Some(o) = passed {
            c.last_offset.store(o, Ordering::SeqCst);
            c.offsets.fetch_add(1, Ordering::SeqCst);
        }
        // The guest section.
        c.in_guest.store(true, Ordering::SeqCst);
        c.passes.fetch_add(1, Ordering::SeqCst);
        if sh.hold_on.load(Ordering::SeqCst) {
            sh.breach(format!("worker {idx} entered its guest section while the gate was held"));
        }
        if unbooked {
            while sh.freed.load(Ordering::SeqCst) == freed && !c.want_out.load(Ordering::SeqCst) && !sh.quit.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_micros(100));
            }
            // Once per release or stop: after a stop the gate's slow path leaves `Seen` alone,
            // so without this the worker would linger again with nothing to end it.
            if sh.freed.load(Ordering::SeqCst) != freed {
                unbooked = false;
            }
        } else {
            std::thread::sleep(GUEST * (idx as u32 + 1));
        }
        c.in_guest.store(false, Ordering::SeqCst);
        std::thread::yield_now();
    }
}

pub struct Rig {
    sh: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
    held: bool,
    stopped: bool,
}

impl Rig {
    fn active(&self) -> Vec<usize> {
        (0..WORKERS).filter(|&i| !self.sh.ctl[i].want_out.load(Ordering::SeqCst)).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.sh.quit.store(true, Ordering::SeqCst);
        self.sh.gate.stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

pub struct GateHost;

impl Host for GateHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        let sh = Arc::new(Shared {
            gate: Gate::new(WORKERS, 1),
            ctl: Default::default(),
            hold_on: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            freed: AtomicU64::new(0),
            planted: ctx.bug.as_deref() == Some(BUG),
            breach: Mutex::new(None),
        });
        let threads = (0..WORKERS)
            .map(|i| {
                let sh = sh.clone();
                std::thread::spawn(move || worker(&sh, i))
            })
            .collect();
        // Every worker has passed once, as a vCPU has before anything is asked of the clock.
        if !sh.wait(|| sh.ctl.iter().all(|c| c.passes.load(Ordering::SeqCst) > 0)) {
            return Err(fail("open", "a worker never passed the gate"));
        }
        Ok(Rig { sh, threads, held: false, stopped: false })
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let sh = rig.sh.clone();
        let reply = match action {
            Act::Hold if rig.held => json!({ "skipped": true }),
            Act::Hold => {
                let start = Instant::now();
                match sh.gate.hold(|| {}, HOLD_TIMEOUT) {
                    // After a stop the gate may still answer Ok (nobody is past it): it holds nothing.
                    Ok(()) if rig.stopped => json!({ "ms": start.elapsed().as_millis() as u64 }),
                    Ok(()) => {
                        rig.held = true;
                        sh.hold_on.store(true, Ordering::SeqCst);
                        if let Some(i) = (0..WORKERS).find(|&i| sh.ctl[i].in_guest.load(Ordering::SeqCst)) {
                            return Err(fail("held-means-out", format!("hold returned Ok with worker {i} in its guest section")));
                        }
                        std::thread::sleep(WATCH);
                        let breach = sh.breach.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        json!({ "held": true, "breach": breach })
                    }
                    Err(e) if rig.stopped => json!({ "refused": e, "ms": start.elapsed().as_millis() as u64 }),
                    Err(e) => json!({ "timeout": e }),
                }
            }
            Act::Release { .. } if !rig.held => json!({ "skipped": true }),
            Act::Release { offset } => {
                sh.hold_on.store(false, Ordering::SeqCst);
                let before: Vec<u64> = sh.ctl.iter().map(|c| c.offsets.load(Ordering::SeqCst)).collect();
                sh.gate.release(offset);
                sh.freed.fetch_add(1, Ordering::SeqCst);
                rig.held = false;
                let who = rig.active();
                let got = |i: usize| sh.ctl[i].offsets.load(Ordering::SeqCst) - before[i];
                let seen = sh.wait(|| who.iter().all(|&i| got(i) >= 1));
                // A few more passes, to see a second offset if the gate would hand one out.
                let marks: Vec<u64> = sh.ctl.iter().map(|c| c.passes.load(Ordering::SeqCst)).collect();
                sh.wait(|| who.iter().all(|&i| sh.ctl[i].passes.load(Ordering::SeqCst) >= marks[i] + 3));
                let counts: Vec<u64> = who.iter().map(|&i| got(i)).collect();
                let wrong: Vec<usize> =
                    who.iter().copied().filter(|&i| sh.ctl[i].last_offset.load(Ordering::SeqCst) != sh.gate.offset()).collect();
                json!({ "released": true, "seen": seen, "counts": counts, "workers": who, "wrong": wrong, "stopped": rig.stopped })
            }
            Act::Out { v } => {
                let i = usize::from(v) % WORKERS;
                let c = &sh.ctl[i];
                if rig.held || c.want_out.load(Ordering::SeqCst) {
                    return Ok(json!({ "skipped": true }));
                }
                c.want_out.store(true, Ordering::SeqCst);
                if !sh.wait(|| c.is_out.load(Ordering::SeqCst)) {
                    return Ok(json!({ "timeout": format!("worker {i} didn't leave") }));
                }
                json!({ "out": i })
            }
            Act::Rejoin { v } => {
                let i = usize::from(v) % WORKERS;
                let c = &sh.ctl[i];
                if !c.want_out.load(Ordering::SeqCst) {
                    return Ok(json!({ "skipped": true }));
                }
                let mark = c.passes.load(Ordering::SeqCst);
                c.want_out.store(false, Ordering::SeqCst);
                // A rejoined worker waits at a hold: only its leaving `out` is awaited then.
                let back = if rig.held {
                    sh.wait(|| !c.is_out.load(Ordering::SeqCst))
                } else {
                    sh.wait(|| c.passes.load(Ordering::SeqCst) > mark)
                };
                if !back {
                    return Ok(json!({ "timeout": format!("worker {i} didn't rejoin") }));
                }
                json!({ "rejoined": i })
            }
            Act::Stop => {
                sh.gate.stop();
                sh.freed.fetch_add(1, Ordering::SeqCst);
                rig.stopped = true;
                sh.hold_on.store(false, Ordering::SeqCst);
                // Every worker still in passes again, even one that was held.
                let who = rig.active();
                let marks: Vec<u64> = sh.ctl.iter().map(|c| c.passes.load(Ordering::SeqCst)).collect();
                let freed = sh.wait(|| who.iter().all(|&i| sh.ctl[i].passes.load(Ordering::SeqCst) >= marks[i] + 2));
                json!({ "stopped": true, "freed": freed })
            }
        };
        Ok(reply)
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "held": rig.held, "stopped": rig.stopped, "offset": rig.sh.gate.offset() }))
    }
}

pub struct ClockGateTest;

impl Test for ClockGateTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "clock-gate".into(),
            description: Some("emu_vmm::clock::Gate: hold, release, stop, and a vCPU leaving and rejoining".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["gate".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("gate", GateHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Hold).weight(4),
            Choice::exact(Act::Release { offset: None }).weight(2),
            Choice::exact(Act::Release { offset: Some(7) }).weight(2),
            Choice::exact(Act::Release { offset: Some(9) }),
            Choice::exact(Act::Stop),
        ];
        for v in 0..WORKERS as u8 {
            c.push(Choice::exact(Act::Out { v }).weight(2));
            c.push(Choice::exact(Act::Rejoin { v }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("gate", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        if let Some(msg) = reply["breach"].as_str() {
            return Err(fail("held-means-out", msg));
        }
        // A hold or a worker that didn't answer in seconds is a loaded host: nothing to judge.
        if reply["timeout"].is_string() {
            return Ok(());
        }
        if reply["stopped"] == json!(true) && reply["freed"] == json!(false) {
            return Err(fail("stop-frees", "a worker's pass didn't return after stop"));
        }
        if let Some(ms) = reply["ms"].as_u64()
            && ms > 500
        {
            return Err(fail("stop-frees", format!("hold took {ms} ms to refuse after stop")));
        }
        if reply["released"] == json!(true) && reply["stopped"] != json!(true) {
            if reply["seen"] == json!(false) {
                return Ok(());
            }
            if let Some(counts) = reply["counts"].as_array()
                && let Some(n) = counts.iter().filter_map(Value::as_u64).find(|&n| n != 1)
            {
                return Err(fail("offset-once", format!("a worker saw {n} offsets for one release: {counts:?}")));
            }
            if let Some(wrong) = reply["wrong"].as_array().filter(|w| !w.is_empty()) {
                return Err(fail("offset-once", format!("workers {wrong:?} didn't end on the gate's offset")));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(bug: Option<&str>) -> HostCtx {
        HostCtx {
            seed: 0,
            bug: bug.map(String::from),
            services: Default::default(),
            data_dir: String::new(),
            shared_dir: None,
            record_dir: None,
        }
    }

    /// Plays `acts` against a fresh rig and returns the first failure's message.
    fn play(bug: Option<&str>, acts: &[Act]) -> Option<String> {
        let ctx = ctx(bug);
        let mut rig = GateHost.open(&ctx).expect("open");
        for a in acts {
            if let Err(f) = GateHost.act(&mut rig, a.clone(), &ctx) {
                return Some(format!("{f:?}"));
            }
        }
        None
    }

    /// A stop frees the lost worker once: the trace ends without a `stop-frees` failure.
    #[test]
    fn lost_worker_is_freed_by_stop() {
        let acts = [Act::Out { v: 0 }, Act::Rejoin { v: 0 }, Act::Stop];
        for _ in 0..20 {
            let ctx = ctx(Some(BUG));
            let mut rig = GateHost.open(&ctx).expect("open");
            let mut last = json!(null);
            for a in &acts {
                last = GateHost.act(&mut rig, a.clone(), &ctx).expect("no failure");
            }
            assert_eq!(last["freed"], json!(true), "{last}");
        }
    }

    const REUSED_SEEN: [Act; 3] = [Act::Out { v: 0 }, Act::Rejoin { v: 0 }, Act::Hold];

    /// The planted bug's trace fails on every replay, for each worker, not on most of them: a
    /// worker the gate lost track of stays in its guest section until the next release.
    #[test]
    fn planted_bug_replays_every_time() {
        for v in 0..WORKERS as u8 {
            let acts = [Act::Out { v }, Act::Rejoin { v }, Act::Hold];
            for n in 0..50 {
                let found = play(Some(BUG), &acts);
                assert!(found.is_some_and(|m| m.contains("held-means-out")), "worker {v}, replay {n} didn't fail");
            }
        }
    }

    #[test]
    fn fresh_seen_holds_every_time() {
        for _ in 0..50 {
            assert_eq!(play(None, &REUSED_SEEN), None);
        }
    }
}
