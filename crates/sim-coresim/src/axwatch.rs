//! iOS watch (#2119): reads the screen again when something may have changed it, and yields each
//! change with what caused it.
//!
//! The triggers are the helper's trigger stream ([`AxServer::triggers`]: the accessibility
//! notifications of spike S2, 1021 only for apps on screen) and simee's own calls on the device,
//! poked into `sim_core::a11y::watch::pokes` by the dispatcher and by front ends. The debounce,
//! the settle rule and the cause merging are `sim_core::a11y::watch`'s; this is the loop around
//! them: wait for a trigger, wait until the debounce says the read is due (by default until the
//! triggers have been quiet; when the device's automation mode is already on, the helper's settle
//! actions stand in for the quiet wait), settle, read, hash, and yield a [`Change`] when the screen
//! differs from the last one yielded. A static screen gets no read at all: there is no idle poll.
//! The one read without a trigger is a retry after a read in which a process couldn't be read
//! (`sim_core::a11y::watch::Retry`: backing off, and only for a bounded time).
//!
//! Transient UI events (#3048: an accessibility announcement, which leaves nothing on screen) come
//! on the same stream. They lead to no read: each is kept for [`Watch::take_events`], and a
//! [`Watch::next`] waiting for a change returns as one arrives.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use sim_core::a11y::ios_ax::Observation;
use sim_core::a11y::watch::pokes::{self, Event};
use sim_core::a11y::watch::{Cause, Causes, Debounce, Outcome, Retry, Settle, Settled, Timings, keep_failed, observation_hashes};
use sim_core::ui_events::{self, UiEvent};

use crate::axserver::{AxServer, Triggers};
use crate::{Device, Error, Result};

/// How long the settle actions may wait for the apps' answers.
const SETTLE_WITHIN: Duration = Duration::from_millis(1000);

/// One change to the screen.
#[derive(Clone, Debug)]
pub struct Change {
    /// The screen after the change.
    pub observation: Observation,
    /// What led to the read that found it, each once with its count.
    pub causes: Causes,
    /// Whether more than bounds changed (false: something moved, an animation's frame).
    pub structural: bool,
    /// How the read was let settle: `quiet`, or `actions` (automation mode was on).
    pub settle: Settle,
    /// The settle actions' answers, when they ran.
    pub settled: Option<Settled>,
    /// When the read that found it started and ended.
    pub read_started: Instant,
    pub read_ended: Instant,
}

/// A watch on one device's screen.
pub struct Watch {
    // Dropped before `server` (fields drop in order): the stream closes before the helper stops
    // (when this holds the last handle on it).
    _triggers: Triggers,
    server: Arc<Mutex<AxServer>>,
    rx: mpsc::Receiver<Event>,
    _poked: Option<pokes::Subscription>,
    debounce: Debounce,
    retry: Retry,
    settle: Settle,
    current: Observation,
    ended: Option<String>,
    reads: u64,
    /// The transient UI events not yet taken, oldest first (at most [`MAX_EVENTS`]).
    events: VecDeque<UiEvent>,
    /// An event came that has not ended a [`Watch::next`] yet, nor been taken.
    untold: bool,
}

/// The most transient UI events a watch holds for a caller that hasn't taken them; past it the
/// oldest go.
pub const MAX_EVENTS: usize = 256;

impl Watch {
    /// Starts the helper (`program`, the built `AXSERVER_SOURCE`) on `device`, opens its trigger
    /// stream, takes simee's own pokes for the device, and reads the screen once: the base the
    /// first change is found against.
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        Self::over(AxServer::start(device, program)?, Timings::default())
    }

    /// The watch over an already started helper, with these timings.
    pub fn over(server: AxServer, timings: Timings) -> Result<Self> {
        Self::shared(Arc::new(Mutex::new(server)), timings)
    }

    /// The watch over a helper others use too (a caller that keeps one helper per device and
    /// observes through it between the watch's reads): each settle and read holds its lock, and the
    /// helper stops when the last handle on it goes.
    pub fn shared(server: Arc<Mutex<AxServer>>, timings: Timings) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut helper = lock(&server);
        let poked = helper.udid().map(|udid| pokes::subscribe(udid, tx.clone()));
        let (triggers, automation) = helper.triggers(tx)?;
        let mut debounce = Debounce::new(timings);
        let started = Instant::now();
        let current = helper.observe()?;
        drop(helper);
        let (structural, full) = observation_hashes(&current);
        debounce.base(started, structural, full);
        let mut retry = Retry::default();
        retry.after_read(Instant::now(), &current.failed_pids());
        let settle = if automation { Settle::Actions } else { Settle::Quiet };
        Ok(Self {
            server,
            rx,
            _triggers: triggers,
            _poked: poked,
            debounce,
            retry,
            settle,
            current,
            ended: None,
            reads: 1,
            events: VecDeque::new(),
            untold: false,
        })
    }

    /// The helper this watch reads through.
    pub fn server(&self) -> &Arc<Mutex<AxServer>> {
        &self.server
    }

    /// The screen as of the last change (or the first read).
    pub fn current(&self) -> &Observation {
        &self.current
    }

    /// How many reads the watch has made, the first included (an idle screen's cost).
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// The transient UI events that came since the last call, oldest first (#3048).
    pub fn take_events(&mut self) -> Vec<UiEvent> {
        while let Ok(event) = self.rx.try_recv() {
            self.take(event);
        }
        self.untold = false;
        self.events.drain(..).collect()
    }

    /// How reads are let settle now: [`Settle::Actions`] while the device's automation mode is on.
    pub fn settle_mode(&self) -> Settle {
        self.settle
    }

    /// The next change, or `None` when none came before `until`. `until` is checked before each
    /// read starts, so a call returns at most one read's length after it (a read under way is let
    /// finish; the triggers it didn't answer wait for the next call). The exception is a read
    /// already due when the call comes: that one runs even when `until` has passed, so
    /// `next(Instant::now())` (a `watch {wait_ms: 0}`) reads a due change instead of always
    /// answering `None` (#2180). A transient UI event ends the wait too: the call answers `None` when
    /// one came since the last call and no read is due, and [`Watch::take_events`] gives it. Each
    /// ends one wait, so a caller that never takes them still waits. An error ends the watch (the
    /// helper or its trigger stream is gone); start a new one.
    pub fn next(&mut self, until: Instant) -> Result<Option<Change>> {
        let mut read_once = false;
        loop {
            if let Some(why) = &self.ended {
                return Err(Error::Service { op: "watch", message: format!("the trigger stream ended: {why}") });
            }
            while let Ok(event) = self.rx.try_recv() {
                self.take(event);
            }
            // `until` before every read but a first one already due: a read that comes due later
            // waits for the next call once `until` has passed, so a steady stream of triggers that
            // change nothing (a playing video's 4002s), or reads slower than the debounce, can't
            // hold the caller past it.
            let now = Instant::now();
            if self.retry.take(now) {
                self.debounce.trigger(now, Cause::Retry);
            }
            let due = self.debounce.due(self.settle);
            let due_now = due.is_some_and(|at| at <= now);
            if now >= until && (read_once || !due_now) {
                return Ok(None);
            }
            if due_now {
                read_once = true;
                if let Some(change) = self.read()? {
                    return Ok(Some(change));
                }
                continue;
            }
            if std::mem::take(&mut self.untold) {
                return Ok(None);
            }
            let wake = [due, self.retry.due()].into_iter().flatten().fold(until, Instant::min);
            match self.rx.recv_timeout(wake.saturating_duration_since(now)) {
                Ok(event) => self.take(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => self.ended = Some("its channel closed".into()),
            }
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Trigger(cause) => self.debounce.trigger(Instant::now(), cause),
            Event::Ui { raw, captured_ns } => {
                if let Some(event) = ui_events::from_ios(&raw, captured_ns) {
                    if self.events.len() == MAX_EVENTS {
                        self.events.pop_front();
                    }
                    self.events.push_back(event);
                    self.untold = true;
                }
            }
            Event::Ended(why) => self.ended = Some(why),
        }
    }

    /// Settles, reads and compares; the change, if the screen differs.
    fn read(&mut self) -> Result<Option<Change>> {
        let read_started = Instant::now();
        self.debounce.begin_read(read_started);
        let settle = self.settle;
        let mut server = lock(&self.server);
        // Asked every time: the helper answers at once when automation mode is off, and says
        // whether it has been turned on (or off) since.
        let settled = server.settle(SETTLE_WITHIN)?;
        self.settle = if settled.automation { Settle::Actions } else { Settle::Quiet };
        let mut observation = server.observe()?;
        drop(server);
        // A process whose read failed keeps its last good windows: a failed read isn't a change.
        keep_failed(&self.current, &mut observation);
        self.reads += 1;
        let read_ended = Instant::now();
        self.retry.after_read(read_ended, &observation.failed_pids());
        let (structural, full) = observation_hashes(&observation);
        let (outcome, causes) = self.debounce.end_read(read_ended, structural, full);
        // `automation` is outside the hashes (it isn't the screen), but a read that finds it moved
        // is a change too: an assert (or a runner's session ending) shows on the next diff, not
        // only once a tree changes.
        let automation_moved = observation.automation.is_some() && observation.automation != self.current.automation;
        // So is an interface turned over (landscape left to right): a full-screen app's boxes stay
        // the same, and the frame's rotation doesn't.
        let turned = observation.turn.is_some() && self.current.turn.is_some() && observation.turn != self.current.turn;
        let structural = match outcome {
            Outcome::Changed { structural } => structural,
            Outcome::Same if automation_moved || turned => false,
            Outcome::Same => return Ok(None),
        };
        self.current = observation.clone();
        Ok(Some(Change {
            observation,
            causes,
            structural,
            settle,
            settled: settled.automation.then_some(settled),
            read_started,
            read_ended,
        }))
    }
}

fn lock(server: &Mutex<AxServer>) -> MutexGuard<'_, AxServer> {
    server.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use sim_core::a11y::ios_ax::Turn;

    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use sim_core::a11y::ios_ax::{self, Screen};
    use sim_core::a11y::watch::Cause;
    use sim_core::ui_events;

    use super::*;

    const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

    /// What the stand-in helper shows and has done.
    #[derive(Default)]
    struct Device {
        label: Mutex<String>,
        observes: AtomicUsize,
        settles: AtomicUsize,
        /// How long each `observe` takes, in milliseconds.
        delay_ms: AtomicU64,
        /// The `automation` each `observe` answers, when it says.
        automation: Mutex<Option<bool>>,
        /// Whether `observe` answers that the app couldn't be read.
        failing: std::sync::atomic::AtomicBool,
    }

    fn read_frame(conn: &mut UnixStream) -> Option<serde_json::Value> {
        let mut header = [0u8; 4];
        conn.read_exact(&mut header).ok()?;
        let mut body = vec![0; ios_ax::frame_len(header).ok()?];
        conn.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn write_frame(conn: &mut UnixStream, body: &str) -> bool {
        conn.write_all(&ios_ax::encode_frame(body.as_bytes()).expect("frame")).is_ok()
    }

    /// A stand-in helper on its own threads: answers `observe` with one button labeled as `device`
    /// says, `settle` with automation off, and `watch` with the handshake and then each trigger
    /// sent on the returned channel.
    fn stand_in(udid: &str) -> (AxServer, Arc<Device>, mpsc::Sender<String>) {
        let socket = crate::axserver::socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (in_r, in_w) = std::io::pipe().expect("pipe");
        let (out_r, mut out_w) = std::io::pipe().expect("pipe");
        out_w.write_all(b"ready\n").expect("ready");
        let device = Arc::new(Device::default());
        *device.label.lock().expect("label") = "One".into();
        let (triggers_tx, triggers_rx) = mpsc::channel::<String>();
        let triggers_rx = Arc::new(Mutex::new(Some(triggers_rx)));
        let shown = Arc::clone(&device);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { return };
                let shown = Arc::clone(&shown);
                let triggers_rx = Arc::clone(&triggers_rx);
                std::thread::spawn(move || {
                    while let Some(req) = read_frame(&mut conn) {
                        let reply = match req["op"].as_str() {
                            Some("watch") => {
                                write_frame(&mut conn, r#"{"t":"watching","automation":false}"#);
                                let rx = triggers_rx.lock().expect("rx").take().expect("one watch");
                                for t in rx {
                                    if !write_frame(&mut conn, &t) {
                                        return;
                                    }
                                }
                                return;
                            }
                            Some("settle") => {
                                shown.settles.fetch_add(1, Ordering::SeqCst);
                                r#"{"t":"settle","automation":false,"apps":0,"idle":0,"animations_done":0,"ms":0}"#.to_string()
                            }
                            _ => {
                                std::thread::sleep(Duration::from_millis(shown.delay_ms.load(Ordering::SeqCst)));
                                shown.observes.fetch_add(1, Ordering::SeqCst);
                                let label = shown.label.lock().expect("label").clone();
                                let automation = match *shown.automation.lock().expect("automation") {
                                    Some(on) => format!(r#""automation":{on},"#),
                                    None => String::new(),
                                };
                                if shown.failing.load(Ordering::SeqCst) {
                                    format!(
                                        r#"{{"t":"observe","v":1,"ms":1,{automation}"processes":[{{"pid":9,"bundle":"a.b","role":"app","error":"-25218"}}]}}"#
                                    )
                                } else {
                                    format!(
                                        r#"{{"t":"observe","v":1,"ms":1,{automation}"processes":[{{"pid":9,"bundle":"a.b","role":"app","tree":
                                    {{"class":"App","type":1,"children":[{{"class":"UIWindow","type":2,"frame":[0,0,402,874],"children":
                                    [{{"class":"B","type":9,"label":"{label}","frame":[10,20,30,40]}}]}}]}}}}]}}"#
                                    )
                                }
                            }
                        };
                        if !write_frame(&mut conn, &reply) {
                            return;
                        }
                    }
                });
            }
        });
        // The helper "exits" when its stdin closes.
        std::thread::spawn(move || {
            let mut in_r = in_r;
            let mut rest = Vec::new();
            in_r.read_to_end(&mut rest).ok();
            drop(out_w);
        });
        let server = AxServer::from_parts(None, in_w, out_r, socket, Some(udid.to_string()), IPHONE_17).expect("connects");
        (server, device, triggers_tx)
    }

    fn fast() -> Timings {
        Timings {
            quick: Duration::from_millis(1),
            interval: Duration::from_millis(20),
            animation: Duration::from_millis(10),
            quiet: Duration::from_millis(30),
            quiet_cap: Duration::from_millis(200),
        }
    }

    fn label(o: &Observation) -> Option<&str> {
        o.windows.first()?.root.children.first()?.label.as_deref()
    }

    #[test]
    fn no_trigger_no_read() {
        let (server, device, _triggers) = stand_in("axwatch-test-idle");
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert_eq!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").map(|c| c.causes), None);
        assert_eq!(device.observes.load(Ordering::SeqCst), 1, "only the base read");
        assert_eq!(watch.reads(), 1);
    }

    #[test]
    fn a_notification_that_changed_the_screen_yields_a_change_with_its_cause() {
        let (server, device, triggers) = stand_in("axwatch-test-note");
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert_eq!(label(watch.current()), Some("One"));
        *device.label.lock().expect("label") = "Two".into();
        triggers.send(r#"{"t":"trigger","n":4002,"pid":9,"event":"TouchEventsCompleted"}"#.into()).expect("send");
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        assert_eq!(label(&change.observation), Some("Two"));
        assert!(change.structural);
        assert_eq!(change.settle, Settle::Quiet);
        assert_eq!(change.causes.causes.len(), 1);
        assert_eq!(change.causes.causes[0].cause, Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(9)));
        assert_eq!(device.settles.load(Ordering::SeqCst), 1, "asked whether automation is on");
        // A trigger that changed nothing yields nothing.
        triggers.send(r#"{"t":"trigger","n":1001,"pid":9}"#.into()).expect("send");
        assert!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").is_none());
        assert_eq!(device.observes.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn an_event_nobody_takes_ends_one_wait_only() {
        let (server, _device, triggers) = stand_in("axwatch-test-untaken");
        let mut watch = Watch::over(server, fast()).expect("watch");
        let say = |text: &str| triggers.send(format!(r#"{{"t":"event","type":"announcement","text":"{text}"}}"#)).expect("send");
        say("Saved");
        assert!(watch.next(Instant::now() + Duration::from_secs(5)).expect("next").is_none());
        // Still held, but told: the next call waits its time out instead of answering at once.
        let asked = Instant::now();
        assert!(watch.next(asked + Duration::from_millis(300)).expect("next").is_none());
        assert!(asked.elapsed() >= Duration::from_millis(300), "waited {:?}", asked.elapsed());
        // A new one ends a wait again, and both are there to take.
        say("Sent");
        let asked = Instant::now();
        assert!(watch.next(asked + Duration::from_secs(5)).expect("next").is_none());
        assert!(asked.elapsed() < Duration::from_secs(2), "the new event ended the wait");
        assert_eq!(watch.take_events().len(), 2);
    }

    #[test]
    fn an_announcement_is_an_event_at_once_and_no_read() {
        let (server, device, triggers) = stand_in("axwatch-test-announce");
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert!(watch.take_events().is_empty());
        triggers.send(r#"{"t":"event","type":"announcement","text":"Saved","pid":9,"bundle":"a.b","ms":81234.4}"#.into()).expect("send");
        // An event leads to no read: the wait ends as it arrives, well before `until`.
        let asked = Instant::now();
        assert!(watch.next(asked + Duration::from_secs(5)).expect("next").is_none(), "no change");
        assert!(asked.elapsed() < Duration::from_secs(2), "the event ended the wait");
        let events = watch.take_events();
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!((e.kind, e.text.as_deref(), e.package.as_deref()), (ui_events::Kind::Announcement, Some("Saved"), Some("a.b")));
        assert_eq!(e.device_uptime_ms, Some(81234));
        assert!(e.captured_ns > 0, "stamped as it arrived");
        assert!(watch.take_events().is_empty(), "taken once");
        assert_eq!(device.observes.load(Ordering::SeqCst), 1, "only the base read");
        // A trigger still reads.
        *device.label.lock().expect("label") = "Two".into();
        triggers.send(r#"{"t":"trigger","n":1001,"pid":9}"#.into()).expect("send");
        assert!(watch.next(Instant::now() + Duration::from_secs(5)).expect("next").is_some());
    }

    #[test]
    fn simees_own_input_is_a_trigger_and_triggers_merge() {
        let (server, device, triggers) = stand_in("axwatch-test-poke");
        let mut watch = Watch::over(server, fast()).expect("watch");
        *device.label.lock().expect("label") = "Two".into();
        pokes::poke("axwatch-test-poke", Cause::simee("tap"));
        pokes::poke("axwatch-test-other", Cause::simee("swipe"));
        triggers.send(r#"{"t":"trigger","n":4002,"pid":9,"event":"TouchEventsCompleted"}"#.into()).expect("send");
        pokes::poke("axwatch-test-poke", Cause::simee("tap"));
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        let causes: Vec<(String, u32)> = change
            .causes
            .causes
            .iter()
            .map(|c| {
                let name = match &c.cause {
                    Cause::Simee { method } => method.clone(),
                    Cause::Accessibility { notification, .. } => notification.to_string(),
                    Cause::Retry => "retry".into(),
                    Cause::Rotation => "rotation".into(),
                };
                (name, c.count)
            })
            .collect();
        assert_eq!(causes, vec![("tap".to_string(), 2), ("4002".to_string(), 1)]);
        assert_eq!(device.observes.load(Ordering::SeqCst), 2, "one read for all three");
    }

    #[test]
    fn steady_triggers_that_change_nothing_with_slow_reads_return_at_until() {
        let (server, device, triggers) = stand_in("axwatch-test-until");
        // No quick delay, quiet wait or animation window: the bound must not rest on the debounce
        // pushing the next read a little past the moment the loop looks (a trigger is stamped
        // when the loop takes it, after the read that it came during).
        let zero = Timings { quick: Duration::ZERO, animation: Duration::ZERO, quiet: Duration::ZERO, ..fast() };
        let mut watch = Watch::over(server, zero).expect("watch");
        // Each read outlasts the interval, and triggers keep coming during it (a playing video's
        // 4002s): every read ends with the next one already due, and none changes anything.
        device.delay_ms.store(300, Ordering::SeqCst);
        let stop = Instant::now() + Duration::from_secs(4);
        let feeder = std::thread::spawn(move || {
            while Instant::now() < stop {
                if triggers.send(r#"{"t":"trigger","n":4002,"pid":9,"event":"ViewDidAppear"}"#.into()).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let started = Instant::now();
        let until = started + Duration::from_millis(500);
        assert!(watch.next(until).expect("next").is_none(), "nothing changed");
        let late = Instant::now().saturating_duration_since(until);
        // At most one read (300 ms) under way at `until`, plus slack for a loaded host; unchecked,
        // it returned only once the triggers stopped, 3.5 s later.
        assert!(late < Duration::from_millis(700), "returned {late:?} after `until`");
        assert!(watch.reads() > 1, "it read meanwhile");
        drop(watch);
        feeder.join().expect("feeder");
    }

    #[test]
    fn a_read_already_due_runs_even_when_until_is_now() {
        let (server, device, triggers) = stand_in("axwatch-test-due");
        // A quiet wait well past the first call's 100 ms, so that call takes the trigger and
        // returns before the read comes due even when a loaded host wakes it late (200 ms here
        // failed on a busy CI Mac: the call woke past the due time and ran the read).
        let timings = Timings { quiet: Duration::from_millis(1500), quiet_cap: Duration::from_secs(3), ..fast() };
        let mut watch = Watch::over(server, timings).expect("watch");
        *device.label.lock().expect("label") = "Two".into();
        triggers.send(r#"{"t":"trigger","n":1001,"pid":9}"#.into()).expect("send");
        assert!(watch.next(Instant::now() + Duration::from_millis(100)).expect("next").is_none(), "not due yet");
        assert_eq!(device.observes.load(Ordering::SeqCst), 1, "only the base read");
        std::thread::sleep(Duration::from_millis(1700));
        // `wait_ms: 0`: the due read runs, once.
        let change = watch.next(Instant::now()).expect("next").expect("the due change");
        assert_eq!(label(&change.observation), Some("Two"));
        assert_eq!(device.observes.load(Ordering::SeqCst), 2);
        // Nothing is due now: it answers at once, reading nothing.
        assert!(watch.next(Instant::now()).expect("next").is_none());
        assert_eq!(device.observes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_read_that_finds_only_automation_moved_yields_a_change() {
        let (server, device, _triggers) = stand_in("axwatch-test-automation");
        *device.automation.lock().expect("automation") = Some(false);
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert_eq!(watch.current().automation, Some(false));
        // An assert turns it on and pokes the watch; no tree changed.
        *device.automation.lock().expect("automation") = Some(true);
        pokes::poke("axwatch-test-automation", Cause::simee("watch"));
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        assert_eq!(change.observation.automation, Some(true));
        assert!(!change.structural, "no tree changed");
        assert_eq!(watch.current().automation, Some(true));
        // The same again is no change.
        pokes::poke("axwatch-test-automation", Cause::simee("watch"));
        assert!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").is_none());
        assert_eq!(device.observes.load(Ordering::SeqCst), 3);
    }

    /// `server` with these turns, one per look; the last one stays.
    fn with_turns(mut server: AxServer, turns: &[Option<u8>]) -> AxServer {
        let mut turns = turns.to_vec();
        server.read_turns_with(Box::new(move || if turns.len() > 1 { turns.remove(0) } else { turns[0] }));
        server
    }

    #[test]
    fn a_read_the_interface_turned_under_is_made_again() {
        let (server, device, _triggers) = stand_in("axserver-test-turn");
        let mut server = with_turns(server, &[Some(0), Some(1), Some(1)]);
        assert_eq!(server.observe().expect("read").turn, Some(Turn::Steady(1)));
        assert_eq!(device.observes.load(Ordering::SeqCst), 2, "the first read's looks differed");
        assert_eq!(server.observe().expect("read").turn, Some(Turn::Steady(1)));
        assert_eq!(device.observes.load(Ordering::SeqCst), 3);
        // One that never holds still is given after three, and says so.
        let mut server = with_turns(server, &[Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(server.observe().expect("read").turn, Some(Turn::Turning(3)));
        assert_eq!(device.observes.load(Ordering::SeqCst), 6);
        // A look that failed says nothing of the read, and costs no other.
        let mut server = with_turns(server, &[Some(0), None]);
        assert_eq!(server.observe().expect("read").turn, None);
        assert_eq!(device.observes.load(Ordering::SeqCst), 7);
    }

    #[test]
    fn a_read_that_finds_only_the_interface_turned_over_yields_a_change() {
        let (server, _device, _triggers) = stand_in("axwatch-test-turn");
        // The base read is landscape left; every later one landscape right, with the same boxes.
        let mut watch = Watch::over(with_turns(server, &[Some(3), Some(3), Some(1)]), fast()).expect("watch");
        pokes::poke("axwatch-test-turn", Cause::simee("rotate"));
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        assert_eq!((change.observation.turn, change.structural), (Some(Turn::Steady(1)), false));
        pokes::poke("axwatch-test-turn", Cause::simee("rotate"));
        assert!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").is_none());
    }

    #[test]
    fn a_read_whose_app_failed_is_retried_without_a_trigger() {
        let (server, device, _triggers) = stand_in("axwatch-test-retry");
        device.failing.store(true, Ordering::SeqCst);
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert!(watch.current().windows.is_empty() && watch.current().errors.len() == 1, "the app's read failed");
        // The app's accessibility server comes up; nothing sends a trigger.
        device.failing.store(false, Ordering::SeqCst);
        let change = watch.next(Instant::now() + Duration::from_secs(3)).expect("next").expect("a change");
        assert_eq!(label(&change.observation), Some("One"));
        assert_eq!(change.causes.causes.len(), 1);
        assert_eq!(change.causes.causes[0].cause, Cause::Retry);
        assert_eq!(watch.reads(), 2, "the base read and one retry");
        // A good read retries nothing: the screen is static again.
        assert!(watch.next(Instant::now() + Duration::from_millis(1200)).expect("next").is_none());
        assert_eq!(device.observes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_closed_trigger_stream_ends_the_watch() {
        let (server, _device, triggers) = stand_in("axwatch-test-end");
        let mut watch = Watch::over(server, fast()).expect("watch");
        drop(triggers);
        match watch.next(Instant::now() + Duration::from_secs(5)) {
            Err(Error::Service { op: "watch", message }) => assert!(message.contains("ended"), "{message}"),
            other => panic!("{:?}", other.map(|c| c.map(|c| c.causes))),
        }
    }
}
