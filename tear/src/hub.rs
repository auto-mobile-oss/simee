//! `hub`: the encoder hub's subscribers (`crates/sim-encode/src/hub.rs`): viewers join and leave
//! one shared encoder, their queues fill and lose units, and each must start, and restart, on a
//! keyframe.
//!
//! The hub's encode loop runs on a thread of its own, so the model gives it a `Runner` that does
//! nothing but take one unit at a time from the model and hand it to the hub's sink, then
//! acknowledge. A `Frame` is finished (delivered to every queue) before the next action, and a
//! replay is exact. The runner is also the encoder: its frame is an IDR when the action says so (the
//! encoder's own GOP), when the hub asked (`Controls::take_keyframe`: a join's, a viewer that lost
//! units) and for the first frame. Frames are 400 ms apart, so the hub's one-second keyframe gap
//! and retry time, which run on presentation time, are crossed within a few frames. What reads the
//! wall clock (`request_keyframe`, the viewer's PLI) is left out: its outcome isn't replayable.
//!
//! Actions: `Join { v, big }` (viewer 0 to 3, with a queue of 2 or 6), `Leave { v }`, `Frame { key }`,
//! `Drain { v }` (the viewer reads everything queued).
//!
//! `--plant-bug` (`flag-every-unit`): the keyframe flag the hub gates on says IDR for every unit,
//! so a subscriber that waits for an IDR gets the next unit whatever it is.
//!
//! Invariants: `key-first`: a viewer's first unit, and the first after any it missed, is an IDR
//! (judged by the NAL type in its data); `in-order`: a viewer's units come in presentation order;
//! `loss-counted`: after a drain, units received plus `dropped()` equal the units delivered since
//! it joined; `last-out-closes`: the last viewer leaving stops the loop and closes the hub, a
//! later `subscribe` is refused, and while any viewer is left the hub stays open and counts it;
//! `loop-never-waits`: a frame is delivered whatever any viewer's queue holds.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hub, RecvError, Runner, SubscriberConfig, Subscription};
use sim_encode::stream::{AccessUnit, Flow};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "flag-every-unit";
const STEP_MS: u64 = 400;
const SMALL: usize = 2;
const BIG: usize = 6;
const VIEWERS: usize = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Join { v: u8, big: bool },
    Leave { v: u8 },
    Frame { key: bool },
    Drain { v: u8 },
}

/// One unit for the runner to deliver, and where to say what it was.
struct Cmd {
    n: u64,
    key: bool,
    ack: Sender<()>,
}

/// An IDR's data has the SPS, PPS and the IDR slice; a delta's is one non-IDR slice.
fn data(idr: bool, n: u64) -> Vec<u8> {
    if idr { vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88] } else { vec![0, 0, 0, 1, 0x41, n as u8] }
}

fn is_idr(unit: &AccessUnit) -> bool {
    unit.data.windows(5).any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1f == 5)
}

struct Viewer {
    sub: Subscription,
    /// Units delivered before it joined.
    since: u64,
    got: u64,
    prev: Option<u64>,
}

struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub struct Core {
    hub: Hub,
    cmds: Sender<Cmd>,
    gone: Arc<AtomicBool>,
    inner: Mutex<Model>,
}

#[derive(Default)]
struct Model {
    viewers: BTreeMap<usize, Viewer>,
    /// Units delivered so far.
    sent: u64,
    /// The last viewer left once: the hub is over.
    closed: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn runner(rx: Receiver<Cmd>, gone: Arc<AtomicBool>, bug: bool) -> Runner {
    Box::new(move |_, controls, sink| {
        let _gone = Gone(gone);
        while !controls.stopped() {
            let Ok(cmd) = rx.recv_timeout(Duration::from_millis(2)) else { continue };
            let idr = cmd.key || controls.take_keyframe() || cmd.n == 1;
            let unit = AccessUnit {
                data: data(idr, cmd.n),
                pts: Duration::from_millis(cmd.n * STEP_MS),
                keyframe: idr || bug,
                heartbeat: false,
                encode_time: Duration::ZERO,
            };
            let flow = sink(unit).map_err(|e| e.to_string())?;
            let _ = cmd.ack.send(());
            if flow == Flow::Stop {
                break;
            }
        }
        Ok(())
    })
}

impl Core {
    fn join(&self, v: usize, big: bool) -> Result<(), Failure> {
        let mut m = lock(&self.inner);
        if m.viewers.contains_key(&v) {
            return Ok(());
        }
        let config = SubscriberConfig { queue: if big { BIG } else { SMALL }, ..SubscriberConfig::default() };
        match (self.hub.subscribe(config), m.closed) {
            (Ok(sub), false) => {
                let since = m.sent;
                m.viewers.insert(v, Viewer { sub, since, got: 0, prev: None });
                Ok(())
            }
            (Ok(_), true) => Err(Failure::assert("last-out-closes", "subscribe succeeded on a hub whose last subscriber left")),
            (Err(_), true) => Ok(()),
            (Err(e), false) => Err(Failure::assert("last-out-closes", format!("subscribe was refused on an open hub: {e}"))),
        }
    }

    fn leave(&self, v: usize) -> Result<(), Failure> {
        let mut m = lock(&self.inner);
        // Dropping the subscription is the leave; the last one joins the loop's thread.
        if m.viewers.remove(&v).is_none() {
            return Ok(());
        }
        let left = m.viewers.len();
        if left == 0 {
            m.closed = true;
            if !self.hub.is_closed() || !self.gone.load(Ordering::SeqCst) {
                let why =
                    format!("the last subscriber left: closed {}, loop gone {}", self.hub.is_closed(), self.gone.load(Ordering::SeqCst));
                return Err(Failure::assert("last-out-closes", why));
            }
        } else if self.hub.is_closed() || self.hub.subscribers() != left {
            let why = format!("{left} viewers left: closed {}, subscribers {}", self.hub.is_closed(), self.hub.subscribers());
            return Err(Failure::assert("last-out-closes", why));
        }
        Ok(())
    }

    fn frame(&self, key: bool) -> Result<bool, Failure> {
        let mut m = lock(&self.inner);
        if m.viewers.is_empty() {
            return Ok(false);
        }
        let (ack, done) = channel();
        let n = m.sent + 1;
        let _ = self.cmds.send(Cmd { n, key, ack });
        done.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Failure::assert("loop-never-waits", format!("unit {n} was not delivered")))?;
        m.sent = n;
        Ok(true)
    }

    fn drain(&self, v: usize) -> Result<usize, Failure> {
        let mut m = lock(&self.inner);
        let sent = m.sent;
        let Some(view) = m.viewers.get_mut(&v) else { return Ok(0) };
        let mut read = 0;
        loop {
            let unit = match view.sub.try_recv() {
                Ok(u) => u,
                Err(RecvError::Timeout) => break,
                Err(RecvError::Ended(why)) => return Err(Failure::assert("last-out-closes", format!("viewer {v}'s hub ended: {why}"))),
            };
            let seq = unit.pts.as_millis() as u64 / STEP_MS;
            if view.prev.is_some_and(|p| seq <= p) || seq <= view.since {
                return Err(Failure::assert(
                    "in-order",
                    format!("viewer {v} got unit {seq} after {:?}, joined at {}", view.prev, view.since),
                ));
            }
            if view.prev.is_none_or(|p| seq != p + 1) && !is_idr(&unit) {
                let why =
                    format!("viewer {v} got delta unit {seq} after {:?} (joined at {}): garbage until the next IDR", view.prev, view.since);
                return Err(Failure::assert("key-first", why));
            }
            view.prev = Some(seq);
            view.got += 1;
            read += 1;
        }
        let (got, dropped, owed) = (view.got, view.sub.dropped(), sent - view.since);
        if got + dropped != owed {
            let why = format!("viewer {v}: {got} received and {dropped} dropped, {owed} delivered since it joined");
            return Err(Failure::assert("loss-counted", why));
        }
        Ok(read)
    }
}

pub struct HubHost;

impl Host for HubHost {
    type App = Core;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Core, Failure> {
        let (cmds, rx) = channel();
        let gone = Arc::new(AtomicBool::new(false));
        let run = runner(rx, gone.clone(), ctx.bug.as_deref() == Some(BUG));
        let hub = Hub::open_with("tear-device", EncoderConfig::default(), run);
        Ok(Core { hub, cmds, gone, inner: Mutex::new(Model::default()) })
    }

    fn act(&self, core: &mut Core, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let v = |v: u8| usize::from(v) % VIEWERS;
        Ok(match action {
            Act::Join { v: i, big } => {
                core.join(v(i), big)?;
                json!({ "viewers": lock(&core.inner).viewers.len() })
            }
            Act::Leave { v: i } => {
                core.leave(v(i))?;
                json!({ "viewers": lock(&core.inner).viewers.len() })
            }
            Act::Frame { key } => json!({ "delivered": core.frame(key)? }),
            Act::Drain { v: i } => json!({ "read": core.drain(v(i))? }),
        })
    }

    fn observe(&self, core: &Core, _ctx: &HostCtx) -> Option<Value> {
        let m = lock(&core.inner);
        Some(json!({ "viewers": m.viewers.keys().collect::<Vec<_>>(), "sent": m.sent, "closed": core.hub.is_closed() }))
    }
}

pub struct HubTest;

impl Test for HubTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "hub".into(),
            description: Some(
                "sim_encode::hub: viewers join, leave and fall behind on one shared encoder; each starts on a keyframe".into(),
            ),
            max_steps: Some(18),
            bug: Some(BUG.into()),
            hosts: vec!["hub".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("hub", HubHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Frame { key: false }).weight(6), Choice::exact(Act::Frame { key: true })];
        for v in 0..VIEWERS as u8 {
            c.push(Choice::exact(Act::Join { v, big: false }).weight(2));
            c.push(Choice::exact(Act::Join { v, big: true }).weight(2));
            c.push(Choice::exact(Act::Leave { v }));
            c.push(Choice::exact(Act::Drain { v }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("hub", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
