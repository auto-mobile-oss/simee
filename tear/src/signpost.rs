//! `signpost`: iOS's signpost stream (`sim_api::frames::signposts`, `crates/sim-api/src/frames.rs`)
//! fed by a fake `log stream`.
//!
//! Actions are what the stream's users and timers do: `Stats` (a `frame_stats` call, which starts
//! the stream when none runs), `Join` (another consumer, as `ui_updates` is), `Drop` (that consumer
//! is done), `Feed` (the device logs a line), `Exit` (the device's `log` ends), `StopAll` (the
//! server's shutdown) and the watchdog's tick. The tick has a second form, `TickJoin`, in which a
//! `join` lands between the watchdog's look at the joiners and its stop: the idle limit is
//! the model's, so is the time (the seam is `sim_api`'s `tear` feature).
//!
//! Invariant `join-fed`: a `join` that returned a stream gets every line until its consumer drops
//! it or the device's `log` exits (or the server stops every stream). A stream stopped under a
//! joiner for any other reason ends the joiner's reader: `ui_updates` then reports `frames: null`.
//!
//! `TickJoin` finds that today: `expire_if_idle` looks, drops the lock and stops. The failure is
//! masked as a known bug (the issue has the trace). `--plant-bug` (`watchdog-ignores-joiners`)
//! makes the tick stop the stream without looking at the joiners; it fails on a plain `Tick`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::frames::signposts::{self, Stream};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "watchdog-ignores-joiners";
/// An idle limit the real watchdog thread never reaches inside a trial.
const HOUR: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Stats,
    Join,
    Drop,
    Feed,
    Exit,
    StopAll,
    Tick,
    TickJoin,
}

/// The device's `log` side of one fake stream: where its lines go in, and its stop flag.
struct Log {
    slot: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    stopped: Arc<AtomicBool>,
}

struct Chan(mpsc::Receiver<Vec<u8>>, Vec<u8>, usize);

impl Read for Chan {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.2 == self.1.len() {
            match self.0.recv() {
                Ok(bytes) => (self.1, self.2) = (bytes, 0),
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.1.len() - self.2);
        buf[..n].copy_from_slice(&self.1[self.2..self.2 + n]);
        self.2 += n;
        Ok(n)
    }
}

/// A stream of a device's `log` that stays open until stopped or the device's side is dropped.
fn fake() -> (Stream, Log) {
    let (tx, rx) = mpsc::channel();
    let slot = Arc::new(Mutex::new(Some(tx)));
    let stopped = Arc::new(AtomicBool::new(false));
    let log = Log { slot: slot.clone(), stopped: stopped.clone() };
    let stop = move || {
        stopped.store(true, Ordering::SeqCst);
        slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    };
    (Stream { reader: Box::new(Chan(rx, Vec::new(), 0)), stop: Box::new(stop) }, log)
}

struct Joiner {
    reader: BufReader<Box<dyn Read + Send>>,
    stop: Box<dyn Fn() + Send + Sync>,
}

pub struct Streams {
    udid: String,
    log: Option<Log>,
    joiners: BTreeMap<u64, Joiner>,
    next: u64,
    /// The stream ended for a reason that ends its joiners' readers too: the device's `log`
    /// exited, or the server stopped every stream.
    ended: bool,
    planted: bool,
}

impl Streams {
    fn stopped(&self) -> bool {
        self.log.as_ref().is_some_and(|l| l.stopped.load(Ordering::SeqCst))
    }

    fn status(&self) -> Value {
        json!({ "stopped": self.stopped(), "joiners": self.joiners.len(), "ended": self.ended })
    }

    /// Joins, reads the joiner's banner, and keeps it; whether `join` answered.
    fn join(&mut self) -> bool {
        let Some(stream) = signposts::join(&self.udid) else { return false };
        let mut reader = BufReader::new(stream.reader);
        let mut banner = String::new();
        let _ = reader.read_line(&mut banner);
        self.joiners.insert(self.next, Joiner { reader, stop: stream.stop });
        self.next += 1;
        true
    }

    /// Waits for the stream's stop flag: the pump's stop after the device's `log` ended is its own thread's.
    fn await_stopped(&self) {
        let end = Instant::now() + Duration::from_secs(2);
        while !self.stopped() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn end(&mut self) {
        self.ended = true;
        self.joiners.clear();
    }
}

pub struct StreamsHost;

impl Host for StreamsHost {
    type App = Streams;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Streams, Failure> {
        static TRIAL: AtomicU64 = AtomicU64::new(0);
        let udid = format!("tear-{}-{}", std::process::id(), TRIAL.fetch_add(1, Ordering::Relaxed));
        Ok(Streams { udid, log: None, joiners: BTreeMap::new(), next: 0, ended: false, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, s: &mut Streams, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let mut reply = match action {
            Act::Stats => {
                let mut fresh = None;
                // No commits arrive, so the answer is an error either way; what matters is whether it opened.
                let _ = signposts::tear::frame_stats(&s.udid, HOUR, || {
                    let (stream, log) = fake();
                    fresh = Some(log);
                    Ok(stream)
                });
                let opened = fresh.is_some();
                if let Some(log) = fresh {
                    s.log = Some(log);
                    s.ended = false;
                    s.joiners.clear();
                }
                json!({ "opened": opened })
            }
            Act::Join => json!({ "joined": s.join() }),
            Act::Drop => {
                if let Some((_, j)) = s.joiners.pop_first() {
                    (j.stop)();
                }
                json!({})
            }
            Act::Feed => {
                if let Some(log) = s.log.as_ref().filter(|l| !l.stopped.load(Ordering::SeqCst))
                    && let Some(tx) = log.slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                {
                    let _ = tx.send(b"line\n".to_vec());
                }
                // Each joiner reads its line, or the end of its reader.
                let mut eof = Vec::new();
                for (id, j) in &mut s.joiners {
                    let mut line = String::new();
                    if j.reader.read_line(&mut line).unwrap_or(0) == 0 {
                        eof.push(*id);
                    }
                }
                json!({ "eof": eof })
            }
            Act::Exit => {
                if let Some(log) = &s.log {
                    log.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                }
                s.await_stopped();
                s.end();
                json!({})
            }
            Act::StopAll => {
                signposts::stop_all();
                s.end();
                json!({})
            }
            Act::Tick => {
                if s.planted {
                    // The watchdog without its look at the joiners.
                    signposts::stop_all();
                } else {
                    signposts::tear::watchdog_tick(&s.udid, Duration::ZERO, || {});
                }
                json!({})
            }
            Act::TickJoin => {
                let mut joined = None;
                signposts::tear::watchdog_tick(&s.udid, Duration::ZERO, || {
                    // The join of another consumer, in the watchdog's window.
                    joined = signposts::join(&s.udid).map(|j| {
                        let mut reader = BufReader::new(j.reader);
                        let mut banner = String::new();
                        let _ = reader.read_line(&mut banner);
                        Joiner { reader, stop: j.stop }
                    });
                });
                let race = joined.is_some() && s.stopped();
                if let Some(j) = joined {
                    if race {
                        // Its reader ended under it; the bug is reported, and the run goes on without it.
                        (j.stop)();
                    } else {
                        s.joiners.insert(s.next, j);
                        s.next += 1;
                    }
                }
                json!({ "race": race })
            }
        };
        reply["status"] = s.status();
        Ok(reply)
    }

    fn observe(&self, s: &Streams, _ctx: &HostCtx) -> Option<Value> {
        Some(s.status())
    }
}

pub struct SignpostTest;

impl Test for SignpostTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "signpost".into(),
            description: Some("the iOS signpost stream: frame_stats, join, stop_all and the idle watchdog".into()),
            max_steps: Some(10),
            hosts: vec!["streams".into()],
            bug: Some(BUG.into()),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("streams", StreamsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        [
            (Act::Stats, 3),
            (Act::Join, 3),
            (Act::Drop, 1),
            (Act::Feed, 2),
            (Act::Exit, 1),
            (Act::StopAll, 1),
            (Act::Tick, 2),
            (Act::TickJoin, 3),
        ]
        .into_iter()
        .map(|(a, weight)| Choice::exact(a).weight(weight))
        .collect()
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("streams", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let status = &reply["status"];
        if reply["race"] == json!(true) {
            let mut f = Failure::known_bug("join-lost-to-watchdog").with_issue("#3412");
            f.message = "a join that landed between the watchdog's look and its stop got a stream that was then stopped".into();
            return Err(f);
        }
        let joiners = status["joiners"].as_u64().unwrap_or(0);
        if joiners > 0 && status["stopped"] == json!(true) && status["ended"] != json!(true) {
            let act = sent.decode::<Act>().map_err(|e| Failure::assert("decode", e.to_string()))?;
            return Err(Failure::assert(
                "join-fed",
                format!("the stream was stopped under {joiners} joined consumer(s) with the device's log still open (after {act:?})"),
            ));
        }
        if reply["eof"].as_array().is_some_and(|e| !e.is_empty()) && status["ended"] != json!(true) {
            return Err(Failure::assert("join-fed", "a joined consumer's reader ended while the device's log was open"));
        }
        Ok(())
    }
}
