use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};

use sim_core::ui_events::{Kind, UiEvent};

use super::*;
use crate::methods;

/// An observe frame of one window whose root's label is `label`, read `seq`.
fn frame(seq: u64, label: &str) -> Value {
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e1", "seq": seq,
        "captured_ns": 1, "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3, "displays": [], "focus": null,
        "windows": [{"id": 1, "kind": "app", "hash": "h", "root": {"key": "k", "label": label, "children": []}}]
    })
}

/// A diff frame from read `seq - 1` to `seq` (its content doesn't matter to the feed).
fn diff(seq: u64) -> Value {
    json!({"wire": 1, "frame": "diff", "epoch": "e1", "seq": seq, "base_seq": seq - 1, "windows": {"added": [], "removed": [], "changed": []}})
}

enum Step {
    /// A diff and the whole frame after it.
    Diff(Value, Value),
    /// A whole frame that replaced what the stream held.
    Reset(Value),
    /// A transient UI event (#3048).
    Event(UiEvent),
    Fail(String),
}

/// A reader whose watches give what the test sends them.
#[derive(Clone, Default)]
struct Fake {
    watches: Arc<AtomicUsize>,
    stops: Arc<AtomicUsize>,
    senders: Arc<Mutex<Vec<Sender<Step>>>>,
    /// What `observe` and `watch` refuse with, when set.
    refuse: Arc<Mutex<Option<String>>>,
    /// What `observe` answers instead of `frame(7, "now")`, when set.
    screen: Arc<Mutex<Option<Value>>>,
    /// Each action asked: the request frame's JSON.
    acted: Arc<Mutex<Vec<Value>>>,
    /// Each call's ask of automation mode: (`observe`, `watch` or `assert`, what).
    asserts: Arc<Mutex<Vec<(&'static str, Automation)>>>,
    /// The stock path's reads and actions (#2432): `observe` or the action's request.
    stock: Arc<Mutex<Vec<Value>>>,
    /// The frame a watch starts from, instead of `frame(1, "first")`.
    first: Arc<Mutex<Option<Value>>>,
    /// The package in front, as `dumpsys` says it, before and after each dump (the same, by default).
    front: Arc<Mutex<Vec<Option<String>>>>,
    /// What the stock path's observe answers, instead of a one-window stock `frame(4, "stock")`.
    dump: Arc<Mutex<Option<Result<Value, String>>>>,
}

impl Fake {
    /// Sends `step` to the latest watch.
    fn send(&self, step: Step) {
        let senders = self.senders.lock().expect("lock");
        senders.last().expect("a watch").send(step).expect("the stream is there");
    }

    fn watches(&self) -> usize {
        self.watches.load(Ordering::SeqCst)
    }
}

struct FakeStream {
    rx: Receiver<Step>,
    frame: Frame,
}

impl Reader for Fake {
    fn observe(&mut self, _: &str, automation: Automation) -> Result<Value, String> {
        self.asserts.lock().expect("lock").push(("observe", automation));
        match self.refuse.lock().expect("lock").clone() {
            Some(e) => Err(e),
            None => Ok(self.screen.lock().expect("lock").clone().unwrap_or_else(|| frame(7, "now"))),
        }
    }

    fn act(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        // The real reader's start on a device below its API level, before anything is sent.
        if act.key == "old-api" {
            return Err(reader_error("the UI server needs API 29 or later; this device is API 28".into()));
        }
        self.acted.lock().expect("lock").push(act.request());
        // The real reader's refusal, as `sim_android::ui` words it.
        if act.key == "gone" {
            return Err(reader_error(format!("the UI server refused `act` (stale): window {} has no node `gone` now", act.window)));
        }
        Ok(Acted { accepted: act.performs != "dismiss", offered: Some(true), held: None })
    }

    fn observe_stock(&mut self, _: &str) -> Result<Value, String> {
        self.stock.lock().expect("lock").push(json!("observe"));
        if let Some(dump) = self.dump.lock().expect("lock").clone() {
            return dump;
        }
        let mut f = frame(4, "stock");
        f["source"] = json!("uiautomator");
        Ok(f)
    }

    fn observe_stock_within(&mut self, device: &str, limit: Option<Duration>) -> Result<Value, String> {
        if let Some(limit) = limit {
            self.stock.lock().expect("lock").push(json!({"limit_ms": limit.as_millis() as u64}));
        }
        self.observe_stock(device)
    }

    fn foreground_package(&mut self, _: &str) -> Option<String> {
        // Each call takes the next answer, the last one for good; the default is the dump's app.
        let mut front = self.front.lock().expect("lock");
        if front.len() > 1 { front.remove(0) } else { front.first().cloned().unwrap_or_else(|| Some("com.example".to_owned())) }
    }

    fn act_stock(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.stock.lock().expect("lock").push(act.request());
        Ok(Acted { accepted: true, offered: Some(false), held: None })
    }

    fn global(&mut self, _: &str, global: &Global) -> Result<Acted, String> {
        self.acted.lock().expect("lock").push(global.request());
        Ok(Acted { accepted: true, offered: None, held: None })
    }

    fn watch(&mut self, _: &str, automation: Automation) -> Result<Box<dyn Stream>, String> {
        self.asserts.lock().expect("lock").push(("watch", automation));
        if let Some(e) = self.refuse.lock().expect("lock").clone() {
            return Err(e);
        }
        self.watches.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        self.senders.lock().expect("lock").push(tx);
        let first = self.first.lock().expect("lock").clone().unwrap_or_else(|| frame(1, "first"));
        Ok(Box::new(FakeStream { rx, frame: Frame::new(&first).expect("frame") }))
    }

    fn assert_automation(&mut self, _: &str, automation: Automation) -> Result<(), String> {
        self.asserts.lock().expect("lock").push(("assert", automation));
        Ok(())
    }

    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Ok(self.stops.fetch_add(1, Ordering::SeqCst) == 0)
    }
}

impl Stream for FakeStream {
    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(Step::Diff(d, f)) => {
                self.frame = Frame::new(&f)?;
                Ok(Some(Change::Diff(d)))
            }
            Ok(Step::Reset(f)) => {
                self.frame = Frame::new(&f)?;
                Ok(Some(Change::Reset))
            }
            Ok(Step::Event(e)) => Ok(Some(Change::Event(Box::new(e)))),
            Ok(Step::Fail(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("extract: the fake went away".into()),
        }
    }
}

/// A device name no other test's feed has (feeds are per process).
fn device(tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

fn watch(fake: &mut Fake, device: &str, params: Value) -> Value {
    call(fake, Platform::Android, device, "watch", &params).unwrap_or_else(|e| panic!("watch {params}: {e}"))
}

fn cursor(answer: &Value) -> String {
    answer["cursor"].as_str().expect("a cursor").to_owned()
}

/// [`next_frames`] of a view feed: `view` is the params that name it (`view`, `display`).
fn next_frames_of(fake: &mut Fake, device: &str, at: &str, view: Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut params = json!({"cursor": at, "wait_ms": 500});
        params.as_object_mut().expect("params").extend(view.as_object().expect("view").clone());
        let answer = watch(fake, device, params);
        if !answer["frames"].as_array().expect("frames").is_empty() || Instant::now() > deadline {
            return answer;
        }
    }
}

/// The (`base_seq`, `seq`) of the one diff in `answer`, which must change no window and nothing else.
fn only_carry(answer: &Value) -> (u64, u64) {
    let frames = answer["frames"].as_array().expect("frames");
    assert_eq!(frames.len(), 1, "{answer}");
    let d: sim_a11y::wire::DiffFrame = serde_json::from_value(frames[0].clone()).expect("a diff");
    assert!(d.is_empty(), "a carry changes nothing: {answer}");
    (d.base_seq, d.seq)
}

/// Polls with `at` until a frame comes (or 5 s pass): the feed's thread takes a change a moment
/// after the fake sends it.
fn next_frames(fake: &mut Fake, device: &str, at: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let answer = watch(fake, device, json!({"cursor": at, "wait_ms": 1000}));
        if !answer["frames"].as_array().expect("frames").is_empty() || answer.get("ended").is_some() || Instant::now() > deadline {
            return answer;
        }
    }
}

#[test]
fn watch_args_default_cap_and_refuse() {
    assert_eq!(watch_args(&json!({})), Ok(WatchArgs { cursor: None, wait: Duration::ZERO, stop: false }));
    let a = watch_args(&json!({"cursor": "5:2", "wait_ms": 250})).expect("args");
    assert_eq!((a.cursor.as_deref(), a.wait), (Some("5:2"), Duration::from_millis(250)));
    // Over the cap waits the cap, as prefs_watch does.
    assert_eq!(watch_args(&json!({"cursor": "5:2", "wait_ms": 600_000})).expect("args").wait, MAX_WAIT);
    assert_eq!(watch_args(&json!({"cursor": null, "wait_ms": null})).expect("args").cursor, None);
    for (bad, says) in [
        (json!({"wait_ms": -1}), "wait_ms"),
        (json!({"wait_ms": 1.5}), "wait_ms"),
        (json!({"wait_ms": "10"}), "wait_ms"),
        (json!({"cursor": 3}), "cursor"),
        (json!({"cursor": ""}), "empty"),
        (json!({"stop": true}), "`stop` needs the `cursor`"),
        (json!({"cursor": "1:0", "stop": "yes"}), "stop"),
    ] {
        let e = watch_args(&bad).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
    assert!(watch_args(&json!({"cursor": "1:0", "stop": true})).expect("args").stop);
}

#[test]
fn errors_carry_a_code() {
    let busy = "the UI server couldn't start: another UiAutomation client holds the device's accessibility connection (uiautomator): x";
    assert_eq!(reader_error(busy.into()), format!("busy: {busy}"));
    assert!(reader_error("the UI server refused `observe` (busy): held".into()).starts_with("busy: "));
    assert!(reader_error("the UI server needs API 29 or later; this device is API 28".into()).starts_with("unsupported: "));
    assert!(reader_error("the UI server closed the connection".into()).starts_with("extract: "));
    // One code, never two.
    assert_eq!(coded(code::EXTRACT, "not_booted: pixel isn't running"), "not_booted: pixel isn't running");
    assert_eq!(coded(code::EXTRACT, "busyness: x"), "extract: busyness: x");
}

#[test]
fn a_platform_without_a_reader_here_says_so() {
    let mut none = Unavailable { why: IOS_NOT_HERE };
    for method in METHODS {
        let e = call(&mut none, Platform::Ios, "booted", method, &json!({})).expect_err(method);
        assert!(e.starts_with("unsupported: ") && e.contains("need macOS"), "{method}: {e}");
    }
    // `stop` too: it says the platform has no reader, not that a feed ended.
    let e = call(&mut none, Platform::Ios, "booted", "watch", &json!({"cursor": "1:0", "stop": true})).expect_err("stop on iOS");
    assert!(e.starts_with("unsupported: ") && e.contains("need macOS"), "{e}");
}

#[test]
fn automation_assert_reaches_the_reader_on_ios_and_is_refused_on_android() {
    use Automation::{Assert, Default, Off};
    // iOS asserts unless told not to (#2228); Android has nothing to set.
    assert_eq!(automation_arg(&json!({}), Platform::Ios), Ok(Default));
    assert_eq!(automation_arg(&json!({"automation": null}), Platform::Ios), Ok(Default));
    assert_eq!(automation_arg(&json!({}), Platform::Android), Ok(Off));
    assert_eq!(automation_arg(&json!({"automation": "off"}), Platform::Ios), Ok(Off));
    assert_eq!(automation_arg(&json!({"automation": "report"}), Platform::Ios), Ok(Off), "the older name");
    assert_eq!(automation_arg(&json!({"automation": "off"}), Platform::Android), Ok(Off));
    assert_eq!(automation_arg(&json!({"automation": "assert"}), Platform::Ios), Ok(Assert));
    assert!(automation_arg(&json!({"automation": "assert"}), Platform::Android).expect_err("Android").contains("iOS's"));
    assert!(automation_arg(&json!({"automation": true}), Platform::Ios).expect_err("a bool").contains("`assert` or `off`"));
    assert!(Default.asserts() && Assert.asserts() && !Off.asserts());

    let mut fake = Fake::default();
    let dev = device("automation");
    let assert = json!({"automation": "assert"});
    call(&mut fake, Platform::Ios, &dev, "observe", &assert).expect("observe");
    let e = call(&mut fake, Platform::Android, &dev, "observe", &assert).expect_err("Android");
    assert!(e.contains("iOS's") && !code::ALL.iter().any(|c| e.starts_with(&format!("{c}: "))), "a bad parameter, no code: {e}");
    // A watch that starts the feed asks its reader to assert; one that joins it asserts on the
    // running reader; one that doesn't ask changes nothing.
    let c = cursor(&call(&mut fake, Platform::Ios, &dev, "watch", &assert).expect("watch"));
    call(&mut fake, Platform::Ios, &dev, "watch", &json!({"cursor": c, "automation": "assert"})).expect("joins");
    call(&mut fake, Platform::Ios, &dev, "watch", &json!({"cursor": c, "automation": "off"})).expect("polls");
    // The default's poll of the feed doesn't ask again; its join without a cursor does.
    call(&mut fake, Platform::Ios, &dev, "watch", &json!({"cursor": c})).expect("polls");
    call(&mut fake, Platform::Ios, &dev, "watch", &json!({})).expect("joins");
    assert_eq!(*fake.asserts.lock().expect("lock"), [("observe", Assert), ("watch", Assert), ("assert", Assert), ("assert", Default)]);
    call(&mut fake, Platform::Ios, &dev, "observe_stop", &json!({})).expect("stops");
    // Left out, iOS's observe and watch ask the default; Android's ask nothing.
    let mut fake = Fake::default();
    call(&mut fake, Platform::Ios, &dev, "observe", &json!({})).expect("observe");
    call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect("observe");
    call(&mut fake, Platform::Ios, &dev, "watch", &json!({})).expect("watch");
    assert_eq!(*fake.asserts.lock().expect("lock"), [("observe", Default), ("observe", Off), ("watch", Default)]);
    call(&mut fake, Platform::Ios, &dev, "observe_stop", &json!({})).expect("stops");
}

#[test]
fn a_start_failure_is_not_built_only_when_the_dex_cant_be_built() {
    let unbuildable = || Err("the UI server is compiled on this host and found no javac: install a JDK".to_owned());
    let e = start_error("no javac".into(), false, unbuildable);
    assert!(e.starts_with("not_built: ") && e.contains("found no javac"), "{e}");
    // The host holds the dex, or it builds: the failure was something else, and says so.
    let closed = "the UI server closed the connection";
    assert_eq!(start_error(closed.into(), true, || panic!("a cached dex isn't built")), format!("extract: {closed}"));
    assert_eq!(start_error(closed.into(), false, || Ok("x.dex".into())), format!("extract: {closed}"));
    // A busy or too-old device keeps its code without building anything.
    let busy = "another UiAutomation client holds the device's accessibility connection";
    assert!(start_error(busy.into(), false, || panic!("not built for busy")).starts_with("busy: "));
    let old = "the UI server needs API 29 or later; this device is API 28";
    assert!(start_error(old.into(), false, || panic!("not built for an old device")).starts_with("unsupported: "));
}

#[test]
fn only_the_start_can_be_not_built() {
    // A connect or first frame that fails after the start keeps its cause, and builds nothing.
    let timeout = "the UI server didn't answer `watch` within 15s";
    let e = after_start(|| Ok(()), |_| panic!("the start succeeded"), || Err::<(), _>(timeout.to_owned())).expect_err("then failed");
    assert_eq!(e, format!("extract: {timeout}"));
    let busy = "the UI server refused `observe` (busy): held";
    assert!(after_start(|| Ok(()), |_| panic!("started"), || Err::<(), _>(busy.to_owned())).expect_err("busy").starts_with("busy: "));
    // The start's own failure goes to its classifier, and `then` doesn't run.
    let e = after_start(|| Err("no javac".to_owned()), |why| format!("not_built: {why}"), || -> Result<(), String> { panic!("ran") })
        .expect_err("start failed");
    assert_eq!(e, "not_built: no javac");
}

/// A connection a test counts: each `op` succeeds unless `fail` says otherwise.
struct Conn {
    id: usize,
    fail: Arc<Mutex<bool>>,
}

#[test]
fn a_kept_connection_is_reused_and_replaced_once_when_it_fails() {
    let conns: Conns<Conn> = Conns::new(|| true);
    let fail = Arc::new(Mutex::new(false));
    let made = AtomicUsize::new(0);
    let connect = || {
        let id = made.fetch_add(1, Ordering::SeqCst);
        Ok(Conn { id, fail: fail.clone() })
    };
    let read = |c: &mut Conn| if *c.fail.lock().expect("lock") { Err("extract: closed".to_owned()) } else { Ok(c.id) };
    // The first read connects; the next ones reuse it.
    for _ in 0..5 {
        assert_eq!(conns.with("a", connect, read), Ok(0));
    }
    assert_eq!(made.load(Ordering::SeqCst), 1, "one connection for five reads");
    // Another device has its own.
    assert_eq!(conns.with("b", connect, read), Ok(1));
    // The kept one fails (the reader restarted): one new connection, kept from then on.
    let old_fail = std::mem::replace(&mut *fail.lock().expect("lock"), true);
    assert!(!old_fail);
    let fresh = Arc::new(Mutex::new(false));
    let reconnect = || {
        let id = made.fetch_add(1, Ordering::SeqCst);
        Ok(Conn { id, fail: fresh.clone() })
    };
    assert_eq!(conns.with("a", reconnect, read), Ok(2));
    assert_eq!(conns.with("a", || panic!("kept"), read), Ok(2));
    // A connect that fails is the call's error, and nothing is kept.
    *fresh.lock().expect("lock") = true;
    assert_eq!(conns.with("a", || Err("not_booted: gone".to_owned()), read), Err("not_booted: gone".to_owned()));
    let made_before = made.load(Ordering::SeqCst);
    *fresh.lock().expect("lock") = false;
    assert_eq!(conns.with("a", reconnect, read), Ok(made_before), "nothing was kept: it connects");
    // A new connection whose read fails isn't kept either, and isn't retried.
    let tries = AtomicUsize::new(0);
    let failing = || {
        tries.fetch_add(1, Ordering::SeqCst);
        Ok(Conn { id: 99, fail: Arc::new(Mutex::new(true)) })
    };
    assert!(!conns.close("c"));
    assert_eq!(conns.with("c", failing, read), Err("extract: closed".to_owned()));
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    assert!(!conns.close("c"), "a connection whose read failed isn't kept");
    // close drops it: the next read connects.
    assert!(conns.close("a"));
    assert!(!conns.close("a"));
}

/// A connection that counts its drops (a real one removes its `adb forward` when dropped).
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_one_shot_process_keeps_no_connection() {
    // A CLI call in process: each call connects, and its connection (and forward) goes when it ends.
    let conns: Conns<Counted> = Conns::new(|| false);
    let (made, dropped) = (AtomicUsize::new(0), Arc::new(AtomicUsize::new(0)));
    let connect = || {
        made.fetch_add(1, Ordering::SeqCst);
        Ok(Counted(dropped.clone()))
    };
    for n in 1..=2 {
        assert_eq!(conns.with("a", connect, |_| Ok(())), Ok(()));
        assert_eq!((made.load(Ordering::SeqCst), dropped.load(Ordering::SeqCst)), (n, n), "call {n} closed its connection");
    }
    assert!(!conns.close("a"), "nothing was kept");
    // A long-lived process keeps it until it closes them all.
    let kept: Conns<Counted> = Conns::new(|| true);
    kept.with("a", connect, |_| Ok(())).expect("read");
    kept.with("b", connect, |_| Ok(())).expect("read");
    assert_eq!(dropped.load(Ordering::SeqCst), 2, "both kept");
    kept.close_all();
    assert_eq!(dropped.load(Ordering::SeqCst), 4, "the shutdown closed both");
    assert!(!kept.close("a"));
}

#[test]
fn a_read_waits_for_a_stop_in_progress() {
    // observe_stop stops the reader holding the device's slot: a read that comes meanwhile connects
    // only after the stop has finished, never to a reader that is exiting.
    let conns: Arc<Conns<Conn>> = Arc::new(Conns::new(|| true));
    let fail = Arc::new(Mutex::new(false));
    conns.with("a", || Ok(Conn { id: 0, fail: fail.clone() }), |c| Ok(c.id)).expect("kept");
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (inside, entered) = std::sync::mpsc::channel();
    let reader = {
        let (conns, stopped, fail) = (conns.clone(), stopped.clone(), fail.clone());
        std::thread::spawn(move || {
            entered.recv().expect("the stop began");
            conns.with("a", || Ok(Conn { id: 1, fail }), |c| Ok((c.id, stopped.load(Ordering::SeqCst))))
        })
    };
    let (had, ()) = conns.close_with("a", || {
        inside.send(()).expect("send");
        std::thread::sleep(Duration::from_millis(200));
        stopped.store(true, Ordering::SeqCst);
    });
    assert!(had, "the kept connection was closed");
    assert_eq!(reader.join().expect("join"), Ok((1, true)), "the read connected after the stop");
}

/// A fake iOS helper: one device-wide assert marker, and how many helpers run.
#[derive(Default)]
struct HelperHost {
    running: AtomicUsize,
    started: AtomicUsize,
    /// The generation that holds the device's assert marker.
    marker: Mutex<Option<usize>>,
}

/// One fake helper: its generation, whether its connection broke, whether it asserts.
struct FakeHelper {
    host: Arc<HelperHost>,
    generation: usize,
    broken: bool,
    stopped: bool,
}

impl HelperHost {
    /// Starts a helper; an assert claims the marker and is refused (`busy`) while one is held, by
    /// any helper, as `sim_coresim`'s claim does.
    fn start(self: &Arc<Self>, assert: bool) -> Result<FakeHelper, String> {
        let generation = self.started.fetch_add(1, Ordering::SeqCst);
        if assert {
            let mut marker = self.marker.lock().expect("marker");
            if let Some(held) = *marker {
                return Err(format!("busy: another simee process holds the marker ({held})"));
            }
            *marker = Some(generation);
        }
        self.running.fetch_add(1, Ordering::SeqCst);
        Ok(FakeHelper { host: self.clone(), generation, broken: false, stopped: false })
    }
}

impl FakeHelper {
    fn stop(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        self.broken = true;
        self.host.running.fetch_sub(1, Ordering::SeqCst);
        let mut marker = self.host.marker.lock().expect("marker");
        if *marker == Some(self.generation) {
            *marker = None;
        }
    }
}

impl Drop for FakeHelper {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn a_failed_read_restarts_the_helper_the_feed_shares_in_place() {
    // iOS's shape: the kept helper is shared (the watch feed holds it too); a read that fails on it
    // stops it and starts the new one in the same slot, so the feed sees the replacement, one
    // helper runs, and the new assert never meets this process's own marker.
    type Shared = Arc<Mutex<FakeHelper>>;
    let conns: Conns<Shared> = Conns::new(|| true);
    let host = Arc::new(HelperHost::default());
    let start = |assert: bool| host.start(assert);
    let connect = || start(true).map(|h| Arc::new(Mutex::new(h)));
    let renew = |assert: bool| {
        move |h: &mut Shared| {
            let mut helper = h.lock().expect("helper");
            helper.stop();
            *helper = start(assert)?;
            Ok(())
        }
    };
    let read = |h: &mut Shared| {
        let helper = h.lock().expect("helper");
        if helper.broken { Err("extract: the helper closed the connection".to_owned()) } else { Ok(helper.generation) }
    };
    // `watch {automation: "assert"}`: the feed holds the kept helper.
    let feed: Shared = conns.with_renew("d", connect, renew(true), |h| Ok(h.clone())).expect("watch");
    assert_eq!(*host.marker.lock().expect("marker"), Some(0));
    // One read fails; the next `observe {automation: "assert"}` restarts it in place.
    feed.lock().expect("helper").broken = true;
    assert_eq!(conns.with_renew("d", || panic!("kept"), renew(true), read), Ok(1));
    assert_eq!(host.running.load(Ordering::SeqCst), 1, "one helper per device");
    assert_eq!(feed.lock().expect("helper").generation, 1, "the feed reads through the replacement");
    assert_eq!(*host.marker.lock().expect("marker"), Some(1), "the new helper asserts: no busy against itself");
    // A restart that fails is the call's error; the stopped helper stays kept, and the next call
    // restarts it.
    feed.lock().expect("helper").broken = true;
    let gone = |h: &mut Shared| {
        h.lock().expect("helper").stop();
        Err::<(), _>("not_booted: the device shut down".to_owned())
    };
    assert_eq!(conns.with_renew("d", || panic!("kept"), gone, read), Err("not_booted: the device shut down".to_owned()));
    assert_eq!(host.running.load(Ordering::SeqCst), 0);
    assert_eq!(conns.with_renew("d", || panic!("kept"), renew(false), read), Ok(2));
    assert_eq!((host.running.load(Ordering::SeqCst), feed.lock().expect("helper").generation), (1, 2));
    // With nothing kept it connects, as `with` does.
    drop(feed);
    assert!(conns.close("d"));
    assert_eq!(host.running.load(Ordering::SeqCst), 0, "the last holder let go");
    assert_eq!(conns.with_renew("d", connect, renew(true), read), Ok(3));
}

#[test]
fn observe_stop_ends_the_devices_feed_and_stops_the_reader() {
    let mut fake = Fake::default();
    let dev = device("observe-stop");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let stopped = call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("observe_stop");
    assert_eq!(stopped, json!({"stopped": true, "watch_ended": true}));
    // The feed's cursor reads that it ended, with no error, and starts nothing.
    let a = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 1000}));
    assert_eq!((a["ended"].clone(), a["frames"].clone()), (json!(true), json!([])), "{a}");
    assert!(a.get("error").is_none(), "{a}");
    assert_eq!(fake.watches(), 1);
    // Again: nothing ran.
    let again = call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("observe_stop");
    assert_eq!(again, json!({"stopped": false, "watch_ended": false}));
    // Another device's feed isn't touched.
    let other = device("observe-stop-other");
    let c1 = cursor(&watch(&mut fake, &other, json!({})));
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("observe_stop");
    assert!(watch(&mut fake, &other, json!({"cursor": c1})).get("ended").is_none());
    // A watch without a cursor starts anew.
    watch(&mut fake, &dev, json!({}));
    assert_eq!(fake.watches(), 3);
}

#[test]
fn observe_reads_and_passes_the_readers_error_through() {
    let mut fake = Fake::default();
    let dev = device("observe");
    let got = call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect("observe");
    assert_eq!((got["wire"].as_u64(), got["frame"].as_str(), got["seq"].as_u64()), (Some(1), Some("observe"), Some(7)));
    *fake.refuse.lock().expect("lock") = Some("busy: another UiAutomation client holds it".into());
    let e = call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect_err("refused");
    assert!(e.starts_with("busy: "), "{e}");
    // A watch that can't start leaves no feed behind: the next call tries again.
    let e = call(&mut fake, Platform::Android, &dev, "watch", &json!({})).expect_err("refused");
    assert!(e.starts_with("busy: "), "{e}");
    *fake.refuse.lock().expect("lock") = None;
    assert_eq!(watch(&mut fake, &dev, json!({}))["frames"][0]["seq"], 1);
}

#[test]
fn observe_on_android_has_a_stock_path_and_ios_answers_unsupported_naming_what_is_missing() {
    let mut fake = Fake::default();
    let dev = device("backend");
    for platform in [Platform::Ios, Platform::Android] {
        for backend in [None, Some("auto"), Some("native")] {
            let p = backend.map_or_else(|| json!({}), |b| json!({"backend": b}));
            let got = call(&mut fake, platform, &dev, "observe", &p).expect("observe");
            assert_eq!(got["backend_used"], "native", "{platform:?} {backend:?}: {got}");
            assert!(got.get("fallback_reason").is_none(), "{got}");
        }
    }
    assert!(fake.stock.lock().expect("lock").is_empty(), "auto prefers native");
    // Android's stock path is `uiautomator dump` (#2432).
    let got = call(&mut fake, Platform::Android, &dev, "observe", &json!({"backend": "stock"})).expect("stock");
    assert_eq!((got["backend_used"].as_str(), got["source"].as_str()), (Some("stock"), Some("uiautomator")), "{got}");
    assert_eq!(fake.stock.lock().expect("lock").len(), 1);
    // Auto falls back to it when the native reader can't run here.
    *fake.refuse.lock().expect("lock") = Some(reader_error("the UI server needs API 29 or later; this device is API 28".into()));
    let got = call(&mut fake, Platform::Android, &dev, "observe", &json!({})).expect("fell back");
    assert_eq!(got["backend_used"], "stock", "{got}");
    assert!(got["fallback_reason"].as_str().is_some_and(|r| r.contains("needs API 29")), "{got}");
    let e = call(&mut fake, Platform::Android, &dev, "observe", &json!({"backend": "native"})).expect_err("native only");
    assert!(e.starts_with("unsupported: "), "{e}");
    *fake.refuse.lock().expect("lock") = None;
    // iOS has none: refused before anything is read.
    let reads = fake.asserts.lock().expect("lock").len();
    let e = call(&mut fake, Platform::Ios, &dev, "observe", &json!({"backend": "stock"})).expect_err("no stock path");
    assert!(e.starts_with("unsupported: observe has no stock path on iOS") && e.contains("`simctl` has no accessibility tree"), "{e}");
    assert_eq!(fake.asserts.lock().expect("lock").len(), reads, "nothing was read for a stock request");
    let e = call(&mut fake, Platform::Ios, &dev, "observe", &json!({"backend": "adb"})).expect_err("not a backend");
    assert!(e.contains("auto|native|stock"), "{e}");
}

#[test]
fn act_on_android_runs_the_reader_or_input_by_backend() {
    let fake = Fake::default();
    let dev = device("act-backend");
    let act = |p: Value| call(&mut fake.clone(), Platform::Android, &dev, "act", &p);
    let click = json!({"window": 3, "key": "p0.1", "action": "click"});
    let native = act(json!({"window": 3, "key": "p0.1", "action": "click", "backend": "native"})).expect("native");
    assert_eq!(native["backend_used"], "native", "{native}");
    assert_eq!(act(click.clone()).expect("auto")["backend_used"], "native", "auto prefers the reader");
    let stock = act(json!({"window": 3, "key": "p0.1", "action": "click", "backend": "stock"})).expect("stock");
    assert_eq!(
        stock,
        json!({"accepted": true, "offered": false, "window": 3, "key": "p0.1", "action": "click", "via": "input", "backend_used": "stock"})
    );
    assert_eq!(fake.stock.lock().expect("lock").clone(), [Act::new(3, "p0.1", "click", &Value::Null).expect("act").request()]);
    // A reader that can't start on this device sent nothing: auto acts through input instead.
    let old = act(json!({"window": 3, "key": "old-api", "action": "click"})).expect("fell back");
    assert_eq!(old["backend_used"], "stock", "{old}");
    assert!(old["fallback_reason"].as_str().is_some_and(|r| r.contains("needs API 29")), "{old}");
    // A refusal after the action reached the reader never falls back: it may have run.
    let e = act(json!({"window": 3, "key": "gone", "action": "click"})).expect_err("stale");
    assert!(e.starts_with("stale: "), "{e}");
    assert_eq!(fake.stock.lock().expect("lock").len(), 2, "only the old device's click went through input");
}

#[test]
fn a_cursor_gives_the_diffs_after_it_and_joining_gives_the_frame_now() {
    let mut fake = Fake::default();
    let dev = device("cursor");
    let first = watch(&mut fake, &dev, json!({}));
    assert_eq!(first["frames"].as_array().map(Vec::len), Some(1));
    assert_eq!((first["frames"][0]["frame"].as_str(), first["frames"][0]["seq"].as_u64()), (Some("observe"), Some(1)));
    assert!(first.get("reset").is_none() && first.get("ended").is_none(), "{first}");
    let c0 = cursor(&first);

    // Nothing yet: frames [] at once with no wait, and after the wait with one.
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["frames"], json!([]));
    let started = Instant::now();
    let waited = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 150}));
    assert!(started.elapsed() >= Duration::from_millis(140), "{:?}", started.elapsed());
    assert_eq!((waited["frames"].clone(), cursor(&waited)), (json!([]), c0.clone()));

    fake.send(Step::Diff(diff(2), frame(2, "second")));
    let got = next_frames(&mut fake, &dev, &c0);
    assert_eq!(got["frames"], json!([diff(2)]));
    let c1 = cursor(&got);
    assert_ne!(c1, c0);

    fake.send(Step::Diff(diff(3), frame(3, "third")));
    // The old cursor still reaches: both diffs, oldest first.
    let deadline = Instant::now() + Duration::from_secs(5);
    let both = loop {
        let a = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 100}));
        if a["frames"].as_array().map(Vec::len) == Some(2) || Instant::now() > deadline {
            break a;
        }
    };
    assert_eq!(both["frames"], json!([diff(2), diff(3)]));
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c1}))["frames"], json!([diff(3)]));

    // A second watcher joins the same feed and starts from the frame as of now.
    let joined = watch(&mut fake, &dev, json!({}));
    assert_eq!(fake.watches(), 1, "one reader watch per device");
    assert_eq!(joined["frames"][0]["windows"][0]["root"]["label"], "third");
    assert_eq!(joined["frames"][0]["seq"], 3);
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": cursor(&joined)}))["frames"], json!([]));
}

fn ui_event(kind: Kind, text: &str, uptime_ms: u64) -> UiEvent {
    UiEvent {
        kind,
        text: Some(text.into()),
        package: Some("com.example".into()),
        class: None,
        device_uptime_ms: Some(uptime_ms),
        captured_ns: uptime_ms * 1_000_000,
    }
}

/// Polls with `at` until `n` events have come (or 5 s pass).
fn next_events(fake: &mut Fake, device: &str, at: &str, n: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let answer = watch(fake, device, json!({"cursor": at, "wait_ms": 200}));
        if answer["events"].as_array().is_some_and(|e| e.len() >= n) || Instant::now() > deadline {
            return answer;
        }
    }
}

#[test]
fn ui_events_come_beside_the_frames_once_each_and_filtered_by_kind() {
    let mut fake = Fake::default();
    let dev = device("events");
    let first = watch(&mut fake, &dev, json!({}));
    assert_eq!(first["events"], json!([]), "a join answers no events from before it: {first}");
    let c0 = cursor(&first);

    // A toast wakes a waiting caller; it changes no frame.
    fake.send(Step::Event(ui_event(Kind::Toast, "Saved", 1000)));
    let got = next_events(&mut fake, &dev, &c0, 1);
    assert_eq!(got["frames"], json!([]));
    assert_eq!(
        got["events"],
        json!([{"kind": "toast", "text": "Saved", "package": "com.example", "device_uptime_ms": 1000,
        "captured_ns": 1_000_000_000_u64}])
    );
    let c1 = cursor(&got);
    assert_ne!(c1, c0);

    // The same snackbar twice in one appearance is one event; a diff and an announcement follow.
    fake.send(Step::Event(ui_event(Kind::Snackbar, "Archived", 2000)));
    fake.send(Step::Event(ui_event(Kind::Snackbar, "Archived", 2040)));
    fake.send(Step::Diff(diff(2), frame(2, "second")));
    fake.send(Step::Event(ui_event(Kind::Announcement, "Copied", 2100)));
    let after = next_events(&mut fake, &dev, &c1, 2);
    let kinds =
        |a: &Value| a["events"].as_array().expect("events").iter().map(|e| e["kind"].as_str().unwrap_or("").to_owned()).collect::<Vec<_>>();
    assert_eq!(kinds(&after), ["snackbar", "announcement"], "{after}");
    assert_eq!(after["frames"], json!([diff(2)]), "diffs keep following across events");

    // From the first cursor: every event since, oldest first; `kinds` picks.
    assert_eq!(kinds(&watch(&mut fake, &dev, json!({"cursor": c0}))), ["toast", "snackbar", "announcement"]);
    let only = watch(&mut fake, &dev, json!({"cursor": c0, "kinds": ["announcement", "toast"]}));
    assert_eq!(kinds(&only), ["toast", "announcement"]);
    assert_eq!(only["frames"], json!([diff(2)]), "kinds filters events, not frames");
    let err = call(&mut fake, Platform::Android, &dev, "watch", &json!({"cursor": c0, "kinds": ["popup"]})).expect_err("unknown kind");
    assert!(err.contains("`kinds`"), "{err}");
}

#[test]
fn an_event_of_a_kind_the_caller_filtered_out_doesnt_end_its_wait() {
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, FEED_IDLE).expect("feed");
    let c0 = feed.poll(None, Duration::ZERO, &Kind::ALL)["cursor"].as_str().expect("cursor").to_owned();
    // Taken before the wait starts: the caller is already behind a toast it doesn't want.
    assert!(feed.state().event(ui_event(Kind::Toast, "Saved", 10)));
    let poller = feed.clone();
    let at = c0.clone();
    let waiting = std::thread::spawn(move || {
        let started = Instant::now();
        let answer = poller.poll(Some(&at), Duration::from_secs(10), &[Kind::Announcement]);
        (answer, started.elapsed())
    });
    std::thread::sleep(Duration::from_millis(100));
    // Another toast comes during the wait, then a diff wakes it.
    assert!(feed.state().event(ui_event(Kind::Toast, "Sent", 5000)));
    feed.changed.notify_all();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!waiting.is_finished(), "a toast woke a caller that reads only announcements");
    feed.state().push(diff(2), Frame::new(&frame(2, "second")).expect("frame"));
    feed.changed.notify_all();
    let (answer, took) = waiting.join().expect("the waiting caller");
    assert!(took < Duration::from_secs(5), "the diff should have woken it: {took:?}");
    assert_eq!(answer["events"], json!([]), "{answer}");
    assert_eq!(answer["frames"], json!([diff(2)]), "{answer}");
    // An event of a kind it reads wakes it alone.
    let c1 = answer["cursor"].as_str().expect("cursor").to_owned();
    let poller = feed.clone();
    let waiting = std::thread::spawn(move || poller.poll(Some(&c1), Duration::from_secs(10), &[Kind::Announcement]));
    std::thread::sleep(Duration::from_millis(50));
    assert!(feed.state().event(ui_event(Kind::Announcement, "Copied", 9000)));
    feed.changed.notify_all();
    let answer = waiting.join().expect("the waiting caller");
    assert_eq!(answer["events"][0]["text"], "Copied", "{answer}");
    // With no wait, the cursor still moves past what the caller filtered out.
    let c2 = answer["cursor"].as_str().expect("cursor").to_owned();
    assert!(feed.state().event(ui_event(Kind::Toast, "Later", 20000)));
    let quick = feed.poll(Some(&c2), Duration::ZERO, &[Kind::Announcement]);
    assert_eq!(quick["events"], json!([]));
    assert_ne!(quick["cursor"].as_str(), Some(c2.as_str()));
    feed.end(None);
}

#[test]
fn events_outlive_a_reset_and_a_caller_behind_the_kept_ones_is_told() {
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, FEED_IDLE).expect("feed");
    let c0 = feed.poll(None, Duration::ZERO, &Kind::ALL)["cursor"].as_str().expect("cursor").to_owned();
    feed.state().event(ui_event(Kind::Toast, "one", 10));
    feed.state().reset(Frame::new(&frame(9, "whole")).expect("frame"));
    let a = feed.poll(Some(&c0), Duration::ZERO, &Kind::ALL);
    assert_eq!(a["reset"], true, "{a}");
    assert_eq!(a["events"][0]["text"], "one", "the event before the reset is still the caller's: {a}");
    assert!(a.get("events_dropped").is_none());
    let c1 = a["cursor"].as_str().expect("cursor").to_owned();
    for i in 0..=MAX_EVENTS as u64 {
        feed.state().event(ui_event(Kind::LiveRegion, &format!("n{i}"), 5000 + i * 2000));
    }
    let behind = feed.poll(Some(&c1), Duration::ZERO, &Kind::ALL);
    assert_eq!(behind["events_dropped"], true, "the first went: {behind}");
    assert_eq!(behind["events"].as_array().map(Vec::len), Some(MAX_EVENTS));
    assert!(behind.get("reset").is_none(), "dropped events reset no frame: {behind}");
    feed.end(None);
}

#[test]
fn a_feed_that_ends_with_unread_events_says_they_were_dropped() {
    let mut fake = Fake::default();
    let dev = device("ended-events");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    fake.send(Step::Event(ui_event(Kind::Toast, "read", 10)));
    let read = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 10_000}));
    assert_eq!(read["events"][0]["text"], "read", "{read}");
    let c1 = cursor(&read);
    fake.send(Step::Event(ui_event(Kind::Toast, "unread", 9000)));
    fake.send(Step::Fail("extract: gone".into()));
    // c1's caller comes back once the feed has ended.
    let deadline = Instant::now() + Duration::from_secs(10);
    let end = loop {
        let a = watch(&mut fake, &dev, json!({"cursor": c1}));
        if a["ended"] == true || Instant::now() > deadline {
            break a;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!((&end["ended"], &end["events_dropped"], &end["events"]), (&json!(true), &json!(true), &json!([])), "{end}");
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c1}))["events_dropped"], true, "from then on");

    // The feed itself, for a caller that waited on it, and one that had read them all.
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, FEED_IDLE).expect("feed");
    let c0 = cursor(&feed.poll(None, Duration::ZERO, &Kind::ALL));
    feed.state().event(ui_event(Kind::Toast, "one", 10));
    let c1 = cursor(&feed.poll(Some(&c0), Duration::ZERO, &Kind::ALL));
    let end = feed.end(None);
    let behind = feed.poll(Some(&c0), Duration::ZERO, &Kind::ALL);
    assert_eq!((&behind["ended"], &behind["events_dropped"]), (&json!(true), &json!(true)), "{behind}");
    let level = feed.poll(Some(&c1), Duration::ZERO, &Kind::ALL);
    assert_eq!((&level["ended"], level.get("events_dropped")), (&json!(true), None), "{level}");
    assert!(end.lost_events(Some(&c0)) && !end.lost_events(Some(&c1)) && !end.lost_events(None));
}

#[test]
fn a_cursor_the_feed_no_longer_holds_is_reset_with_the_whole_frame() {
    let mut fake = Fake::default();
    let dev = device("reset");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let (feed, _) = parse_cursor(&c0).expect("a cursor");
    for stale in ["garbage".to_owned(), format!("{}:0", feed + 1), format!("{feed}:99")] {
        let a = watch(&mut fake, &dev, json!({"cursor": stale}));
        assert_eq!(a["reset"], true, "{stale}: {a}");
        assert_eq!(a["frames"][0]["frame"], "observe");
        assert_eq!(cursor(&a), c0, "the reset's cursor is the feed's now");
    }
    // The reader resent its frame whole: cursors from before it can't take diffs.
    fake.send(Step::Diff(diff(2), frame(2, "second")));
    let c1 = cursor(&next_frames(&mut fake, &dev, &c0));
    fake.send(Step::Reset(frame(9, "whole")));
    let a = next_frames(&mut fake, &dev, &c1);
    assert_eq!(a["reset"], true, "{a}");
    assert_eq!((a["frames"][0]["seq"].as_u64(), a["frames"][0]["windows"][0]["root"]["label"].as_str()), (Some(9), Some("whole")));
    let c2 = cursor(&a);
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["reset"], true);
    // From the reset on, diffs again.
    fake.send(Step::Diff(diff(10), frame(10, "after")));
    assert_eq!(next_frames(&mut fake, &dev, &c2)["frames"], json!([diff(10)]));
}

#[test]
fn diffs_dropped_past_the_feeds_bytes_reset_a_caller_behind_them() {
    let mut fake = Fake::default();
    let stream = fake.watch("x", Automation::Off).expect("a stream");
    let one = serde_json::to_vec(&diff(2)).expect("bytes").len();
    let feed = Feed::start(stream, one * 2, FEED_IDLE).expect("feed");
    let c0 = feed.poll(None, Duration::ZERO, &Kind::ALL)["cursor"].as_str().expect("cursor").to_owned();
    for seq in 2..=4 {
        fake.send(Step::Diff(diff(seq), frame(seq, "n")));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while feed.state().head < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let a = feed.poll(Some(&c0), Duration::ZERO, &Kind::ALL);
    assert_eq!(a["reset"], true, "diff 2 went: {a}");
    assert_eq!(a["frames"][0]["seq"], 4);
    let at_one = format!("{}:1", feed.id);
    assert_eq!(feed.poll(Some(&at_one), Duration::ZERO, &Kind::ALL)["frames"], json!([diff(3), diff(4)]));
    feed.end(None);
}

#[test]
fn a_reader_that_fails_ends_the_feed_with_why_and_the_next_call_starts_anew() {
    let mut fake = Fake::default();
    let dev = device("fail");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    fake.send(Step::Fail("extract: the UI server closed the connection".into()));
    let a = next_frames(&mut fake, &dev, &c0);
    assert_eq!(a["ended"], true, "{a}");
    assert_eq!(a["error"], "extract: the UI server closed the connection");
    assert_eq!(a["frames"], json!([]));
    let again = watch(&mut fake, &dev, json!({}));
    assert!(again.get("ended").is_none(), "{again}");
    assert_eq!(fake.watches(), 2);
    assert_ne!(cursor(&again), c0);
}

#[test]
fn stop_ends_the_feed_now_and_a_stale_cursor_stops_nothing() {
    let mut fake = Fake::default();
    let dev = device("stop");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let (feed, _) = parse_cursor(&c0).expect("cursor");
    for stale in [format!("{}:0", feed + 1), "x".to_owned()] {
        let not_it = watch(&mut fake, &dev, json!({"cursor": stale, "stop": true}));
        assert!(not_it.get("ended").is_none(), "{stale}: {not_it}");
        assert_eq!(not_it["stopped"], false, "{stale}: {not_it}");
        assert!(not_it["note"].as_str().is_some_and(|n| n.contains("names no watch feed")), "{stale}: {not_it}");
    }
    assert!(watch(&mut fake, &dev, json!({"cursor": c0})).get("ended").is_none(), "a stale cursor stopped the feed");
    let stopped = watch(&mut fake, &dev, json!({"cursor": c0, "stop": true}));
    assert_eq!((stopped["ended"].clone(), stopped["stopped"].clone(), stopped["frames"].clone()), (json!(true), json!(true), json!([])));
    assert_eq!(stopped["events"], json!([]), "every answer carries `events`: {stopped}");
    // Stopping it again stops nothing, and says the feed had ended.
    let again = watch(&mut fake, &dev, json!({"cursor": c0, "stop": true}));
    assert!(again.get("ended").is_none() && again["stopped"] == false, "{again}");
    assert!(again["note"].as_str().is_some_and(|n| n.contains("already ended")), "{again}");
    // Its cursor reads that it ended, without starting a feed.
    assert_eq!(watch(&mut fake, &dev, json!({"cursor": c0}))["ended"], true);
    assert_eq!(fake.watches(), 1);
    watch(&mut fake, &dev, json!({}));
    assert_eq!(fake.watches(), 2, "a call without a cursor after a stop starts a new feed");
}

#[test]
fn a_waiting_caller_wakes_when_the_feed_ends() {
    let mut fake = Fake::default();
    let dev = device("wake");
    let c0 = cursor(&watch(&mut fake, &dev, json!({})));
    let sender = fake.clone();
    let failing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        sender.send(Step::Fail("extract: gone".into()));
    });
    let started = Instant::now();
    let a = watch(&mut fake, &dev, json!({"cursor": c0, "wait_ms": 10_000}));
    failing.join().expect("the failing thread");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(a["ended"], true, "{a}");
}

#[test]
fn a_feed_nobody_reads_ends_on_its_own() {
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, Duration::from_millis(40)).expect("feed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !feed.state().ended && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(feed.state().ended);
    assert!(feed.state().error.is_none(), "idle isn't an error");
}

#[test]
fn a_caller_back_after_its_feed_went_idle_reads_that_it_ended() {
    // The process's feeds, with a 40 ms idle time instead of 5 minutes.
    let feeds = Mutex::new(Some(Feeds::new(FEED_BYTES, Duration::from_millis(40), MAX_FEEDS)));
    let fake = Fake::default();
    let mut reader = fake.clone();
    let dev = device("idle");
    let mut call = |params: Value| {
        call_with(&feeds, &mut reader, Platform::Android, &dev, "watch", &params).unwrap_or_else(|e| panic!("watch {params}: {e}"))
    };
    let c0 = cursor(&call(json!({})));
    // Gone for many idle times: the feed ended on its own.
    std::thread::sleep(Duration::from_millis(400));
    let back = call(json!({"cursor": c0, "wait_ms": 1000}));
    assert_eq!((back["ended"].clone(), back["frames"].clone()), (json!(true), json!([])), "{back}");
    assert!(back.get("reset").is_none() && back.get("error").is_none(), "idle is no error, and no reset: {back}");
    assert_eq!(cursor(&back), c0);
    // Asking again still says so, and starts nothing.
    assert_eq!(call(json!({"cursor": c0}))["ended"], true);
    assert_eq!(fake.watches(), 1, "the ended feed's cursor started no reader watch");
    // Without a cursor, a new feed; the old cursor still reads that its feed ended.
    let fresh = call(json!({}));
    assert!(fresh.get("ended").is_none() && cursor(&fresh) != c0, "{fresh}");
    assert_eq!(fake.watches(), 2);
    assert_eq!(call(json!({"cursor": c0}))["ended"], true);
}

/// A session with one Android AVD, `pixel`, not running.
fn avd_session(tag: &str) -> (methods::Session, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("sim-api-observe-{}", device(tag)));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    (methods::Session::with_android(android), root)
}

#[test]
fn the_api_routes_each_method_to_the_devices_reader() {
    let (mut s, root) = avd_session("api");
    // The real Android reader: a device that isn't running says so, with its code.
    let whole = |method: &str| match method {
        "act" => json!({"device": "pixel", "window": 1, "key": "k", "action": "click"}),
        "global_action" => json!({"device": "pixel", "action": "back"}),
        "hit_test" => json!({"device": "pixel", "x": 1, "y": 1}),
        _ => json!({"device": "pixel"}),
    };
    for method in METHODS {
        let e = methods::call(&mut s, method, &whole(method)).expect_err(method);
        assert!(e.starts_with("not_booted: ") && e.contains("pixel"), "{method}: {e}");
    }
    let fake = Fake::default();
    s.observe.android = Box::new(fake.clone());
    assert_eq!(methods::call(&mut s, "observe", &json!({"device": "pixel"})).expect("observe")["seq"], 7);
    let first = methods::call(&mut s, "watch", &json!({"device": "pixel"})).expect("watch");
    assert_eq!(first["frames"][0]["frame"], "observe");
    let e = methods::call(&mut s, "watch", &json!({"device": "pixel", "wait_ms": "soon"})).expect_err("bad wait");
    assert!(e.contains("wait_ms"), "{e}");
    let stopped = methods::call(&mut s, "watch", &json!({"device": "pixel", "cursor": cursor(&first), "stop": true})).expect("stop");
    assert_eq!((stopped["ended"].clone(), stopped["stopped"].clone()), (json!(true), json!(true)));
    assert_eq!(fake.watches(), 1);
    assert_eq!(methods::call(&mut s, "observe_stop", &json!({"device": "pixel"})).expect("observe_stop")["stopped"], true);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn every_method_is_listed_for_its_platforms() {
    for method in METHODS {
        // iOS's `act` runs node actions and text edits (#2429, #2434), its `global_action` home.
        assert_eq!(crate::platforms(method), Platform::ALL, "{method}");
        assert!(crate::METHODS.iter().any(|(m, ..)| m == method), "{method} is in the method table");
    }
}

#[test]
fn act_checks_its_action_and_answers_whether_it_was_accepted() {
    let fake = Fake::default();
    let dev = device("act");
    let act = |p: Value| call(&mut fake.clone(), Platform::Android, &dev, "act", &p);
    let clicked = act(json!({"window": 3, "key": "ffffffff0000002a", "action": "click"})).expect("click");
    assert_eq!(
        clicked,
        json!({"accepted": true, "offered": true, "window": 3, "key": "ffffffff0000002a", "action": "click", "backend_used": "native"})
    );
    let typed = act(json!({"window": 3, "key": "k", "action": "set_text", "args": {"text": "wifi"}})).expect("set_text");
    assert_eq!(typed["action"], "set_text");
    assert_eq!(act(json!({"window": 3, "key": "k", "action": "dismiss"})).expect("dismiss")["accepted"], false);
    act(json!({"window": 3, "key": "k", "action": "click", "expect": {"label": "Battery", "identifier": null}})).expect("guarded");
    let sent = fake.acted.lock().expect("lock").clone();
    assert_eq!(sent[1]["bundle"][0]["value"], "wifi", "{sent:?}");
    assert_eq!(sent[3]["expect"], json!({"label": "Battery", "identifier": null}), "the guard goes to the reader");
    assert!(sent[0].get("expect").is_none(), "no guard, none sent");
    // Bad parameters never reach the reader, and carry no code.
    let before = fake.acted.lock().expect("lock").len();
    for (p, why) in [
        (json!({"key": "k", "action": "click"}), "`window`"),
        (json!({"window": "3", "key": "k", "action": "click"}), "`window`"),
        (json!({"window": 3, "action": "click"}), "key"),
        (json!({"window": 3, "key": "k", "action": "tap"}), "unknown action `tap`"),
        (json!({"window": 3, "key": "k", "action": "set_text"}), "args.text"),
        (json!({"window": 3, "key": "k", "action": "click", "expect": {"text": "x"}}), "`expect` has no field `text`"),
        (json!({"window": 3, "key": "k", "action": "click", "expect": "Battery"}), "`expect` must be an object"),
    ] {
        let e = act(p.clone()).expect_err("refused");
        assert!(e.contains(why) && !code::ALL.iter().any(|c| e.starts_with(&format!("{c}: "))), "{p}: {e}");
    }
    assert_eq!(fake.acted.lock().expect("lock").len(), before);
    // append_text is iOS's (#2434): it doesn't reach the reader.
    let e = act(json!({"window": 3, "key": "k", "action": "append_text", "args": {"text": "x"}})).expect_err("iOS's");
    assert!(e.starts_with("unsupported: ") && e.contains("append_text is iOS's"), "{e}");
    assert_eq!(fake.acted.lock().expect("lock").len(), before);
    // A key the window no longer holds is `stale`.
    let e = act(json!({"window": 3, "key": "gone", "action": "click"})).expect_err("stale");
    assert!(e.starts_with("stale: ") && e.contains("no node `gone`"), "{e}");
}

#[test]
fn global_action_sends_the_actions_id() {
    let fake = Fake::default();
    let dev = device("global");
    let answer = call(&mut fake.clone(), Platform::Android, &dev, "global_action", &json!({"action": "recents"})).expect("recents");
    assert_eq!(answer, json!({"accepted": true, "action": "recents"}));
    assert_eq!(fake.acted.lock().expect("lock")[0], json!({"op": "global", "action": "recents", "id": 3}));
    let e = call(&mut fake.clone(), Platform::Android, &dev, "global_action", &json!({"action": "explode"})).expect_err("unknown");
    assert!(e.contains("unknown global action"), "{e}");
}

#[test]
fn hit_test_answers_the_node_under_the_pixel() {
    let fake = Fake::default();
    let node = |key: &str, x: i32, y: i32, w: i32, h: i32, children: Value| {
        json!({"key": key, "role": "button", "bounds": {"x": x, "y": y, "width": w, "height": h},
               "native": {"flags": ["visible_to_user"]}, "children": children})
    };
    let screen = json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "d", "epoch": "e1", "seq": 9, "captured_ns": 1,
        "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3, "displays": [], "focus": null,
        "windows": [{"id": 4, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 100, "height": 100}, "display": 0, "layer": 1,
                     "active": true, "focused": true, "pip": false, "hash": "h",
                     "root": node("root", 0, 0, 100, 100, json!([node("ok", 10, 10, 20, 20, json!([]))]))}]
    });
    *fake.screen.lock().expect("lock") = Some(screen);
    let dev = device("hit");
    let hit = call(&mut fake.clone(), Platform::Android, &dev, "hit_test", &json!({"x": 15.7, "y": 12})).expect("hit");
    assert_eq!(
        (hit["hit"].clone(), hit["window"].clone(), hit["key"].clone(), hit["seq"].clone()),
        (json!(true), json!(4), json!("ok"), json!(9))
    );
    assert_eq!(hit["node"]["role"], "button");
    assert!(hit["node"]["children"].as_array().is_none_or(Vec::is_empty), "no children: {hit}");
    let miss = call(&mut fake.clone(), Platform::Android, &dev, "hit_test", &json!({"x": 500, "y": 12})).expect("miss");
    assert_eq!((miss["hit"].clone(), miss["key"].clone()), (json!(false), Value::Null));
    let e = call(&mut fake.clone(), Platform::Android, &dev, "hit_test", &json!({"x": 1})).expect_err("no y");
    assert!(e.contains("`y`"), "{e}");
}

#[test]
fn an_action_is_retried_on_a_new_connection_only_when_it_was_never_sent() {
    let conns: Conns<Conn> = Conns::new(|| true);
    let made = AtomicUsize::new(0);
    let connect = || Ok(Conn { id: made.fetch_add(1, Ordering::SeqCst), fail: Arc::new(Mutex::new(false)) });
    let not_sent = |e: &str| e.starts_with(sim_android::ui::NOT_SENT);
    conns.with("a", connect, |c| Ok(c.id)).expect("kept");
    // The kept connection may have acted: no second try, and it isn't kept.
    let e = conns.with_retry("a", || panic!("no retry"), |_| Err::<usize, _>("didn't answer within 15s".to_owned()), not_sent);
    assert_eq!(e, Err("didn't answer within 15s".to_owned()));
    assert!(!conns.close("a"), "a failed connection isn't kept");
    // One that never reached the reader is sent once more, on a new connection.
    conns.with("a", connect, |c| Ok(c.id)).expect("kept again");
    let sent = conns.with_retry(
        "a",
        connect,
        |c| if c.id == 1 { Err(format!("{}: closed", sim_android::ui::NOT_SENT)) } else { Ok(c.id) },
        not_sent,
    );
    assert_eq!(sent, Ok(2));
}

/// #2210's review: the kept connection's server reads the action and closes (another client's
/// `observe_stop`, a restart): it may have acted, so `action`'s retry rule doesn't send it again.
#[test]
fn an_action_read_before_a_close_is_never_sent_again() {
    use sim_a11y::wire::{FrameReader, encode_frame};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    let acts = Arc::new(AtomicUsize::new(0));
    let seen = acts.clone();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut reader = FrameReader::new();
        let mut buf = [0u8; 4096];
        loop {
            while let Ok(Some(body)) = reader.next_frame() {
                let request: Value = serde_json::from_slice(&body).expect("json");
                match request["op"].as_str() {
                    Some("ping") => conn.write_all(&encode_frame(br#"{"t":"pong","up":1}"#).expect("frame")).expect("pong"),
                    // Read, then gone without an answer.
                    _ => {
                        seen.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                }
            }
            match conn.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => reader.push(&buf[..n]),
            }
        }
    });
    let conns: Conns<sim_android::ui::UiClient> = Conns::new(|| true);
    let client = sim_android::ui::UiClient::new(TcpStream::connect(addr).expect("connect")).expect("client");
    conns.with("a", || Ok(client), |_| Ok(())).expect("kept");
    let click = Act::new(3, "k", "click", &Value::Null).expect("click");
    let not_sent = |e: &str| e.starts_with(sim_android::ui::NOT_SENT);
    let e = conns.with_retry("a", || panic!("an action that may have run is never sent again"), |c| c.act(&click), not_sent);
    let e = e.expect_err("closed after the read");
    assert!(e.starts_with(sim_android::ui::MAY_HAVE_RUN), "{e}");
    assert!(reader_error(e).starts_with("ambiguous: the action may or may not have run"));
    assert_eq!(acts.load(Ordering::SeqCst), 1);
}

/// An observe frame of one window holding `nodes` nodes under its root.
fn big_frame(nodes: usize) -> Value {
    let kids: Vec<Value> = (0..nodes)
        .map(|i| {
            json!({"key": format!("k{i}"), "id": format!("0.{i}"), "role": "button", "label": format!("Item {i}"), "value": null,
                   "bounds": {"x": 0, "y": i, "width": 100, "height": 20}, "enabled": true, "actions": ["press"], "order": i,
                   "native": {"class": "UIButton", "pid": 123}, "children": []})
        })
        .collect();
    let mut f = frame(1, "big");
    f["windows"][0]["root"] = json!({"key": "root", "id": "0", "role": "group", "children": kids});
    f
}

/// A diff of a window with a few node updates, as a watch gives it.
fn busy_diff(seq: u64) -> Value {
    let ops: Vec<Value> = (0..20)
        .map(|i| json!({"op": "update", "key": format!("k{i}"), "node": {"label": format!("Item {i} at {seq}"), "child_keys": []}}))
        .collect();
    json!({"wire": 1, "frame": "diff", "epoch": "e1", "seq": seq, "base_seq": seq - 1,
           "windows": {"added": [], "removed": [], "changed": [{"id": 1, "hash": "h", "ops": ops}]}})
}

#[test]
fn a_kept_diffs_size_is_its_json_length() {
    for d in [diff(2), busy_diff(3), json!({"é": ["a\"b", null, 1.5, {"x": -0.0}]})] {
        assert_eq!(json_len(&d), serde_json::to_vec(&d).expect("bytes").len(), "{d}");
    }
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, FEED_IDLE).expect("feed");
    let d = busy_diff(2);
    feed.state().push(d.clone(), Frame::new(&frame(2, "n")).expect("frame"));
    assert_eq!(feed.state().bytes, serde_json::to_vec(&d).expect("bytes").len());
    feed.end(None);
}

/// `cargo test -p simee-api --release --lib -- --ignored --nocapture feed_push_poll_bench`
#[test]
#[ignore = "a benchmark"]
fn feed_push_poll_bench() {
    let mut fake = Fake::default();
    let held = Frame::new(&big_frame(1500)).expect("frame");
    let diffs: Vec<Value> = (2..202).map(busy_diff).collect();
    let mut times = Vec::new();
    for _ in 0..200 {
        let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), usize::MAX, FEED_IDLE).expect("feed");
        let cursor = feed.poll(None, Duration::ZERO, &Kind::ALL)["cursor"].as_str().expect("cursor").to_owned();
        let at = Instant::now();
        for d in &diffs {
            // What the feed's thread does for each change: copy the stream's frame, then push.
            let copy = held.clone();
            feed.state().push(d.clone(), copy);
        }
        let got = feed.poll(Some(&cursor), Duration::ZERO, &Kind::ALL);
        times.push(at.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(got["frames"].as_array().map(Vec::len), Some(200));
        feed.end(None);
    }
    times.sort_by(f64::total_cmp);
    println!("FeedState::push x200 + poll, 1500-node frame: median of 200 runs {:.3} ms", times[100]);
}

#[test]
fn the_ios_reader_names_the_real_reason_on_a_runtime_it_does_not_know() {
    let why = check_ios_reader_runtime("com.apple.CoreSimulator.SimRuntime.bridgeOS-9-0").expect_err("bridgeOS");
    assert!(why.starts_with("unsupported: native observation isn't built for bridgeOS"), "{why}");
    assert!(!why.contains("network shaping"), "{why}");
}

#[test]
fn the_ios_reader_runs_on_every_apple_simulator_platform() {
    let rt = "com.apple.CoreSimulator.SimRuntime";
    for name in ["iOS-27-2", "tvOS-26-5", "watchOS-27-2", "xrOS-27-2"] {
        assert_eq!(check_ios_reader_runtime(&format!("{rt}.{name}")), Ok(()));
    }
}

// ---- AutoMobile's view (#4462), the windows with no root (#4468), the frame's own fields (#4469) ----

const RECORDED: &str = include_str!("../../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");

/// Chrome's address bar with Gboard up, as the reader sent it.
fn gboard() -> Value {
    serde_json::from_str(RECORDED.lines().nth(2).expect("the third frame")).expect("json")
}

fn bounds(x: i32, y: i32, w: i32, h: i32) -> Value {
    json!({"x": x, "y": y, "width": w, "height": h})
}

fn node(key: &str, text: Option<&str>, b: Value, flags: &[&str], children: Vec<Value>) -> Value {
    json!({"key": key, "role": "group", "label": text, "bounds": b, "enabled": true, "actions": [],
           "native": {"flags": flags, "text": text, "class": "android.widget.Button", "package": "com.example"}, "children": children})
}

/// A frame of one app window: a root, a wrapper that holds nothing AutoMobile keeps (at `x`), and a
/// button reading `label`; read `seq`, hashes as the reader writes them.
fn screen(seq: u64, label: &str, x: i32) -> Value {
    let button = node("btn", Some(label), bounds(10, 10, 100, 100), &["clickable"], vec![]);
    let root = node("a", None, bounds(0, 0, 1080, 2400), &[], vec![node("w", None, bounds(x, 0, 500, 500), &[], vec![button])]);
    let mut w = json!({"id": 1, "kind": "app", "app": "com.example", "bounds": bounds(0, 0, 1080, 2400), "display": 0, "layer": 0,
                       "active": true, "focused": true, "pip": false, "root": root});
    w["hash"] = json!(sim_a11y::wire::window_hash(&w));
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e1", "seq": seq, "captured_ns": 1,
        "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3, "focus": null, "windows": [w],
        "displays": [{"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0}]
    })
}

fn observe(fake: &mut Fake, params: Value) -> Value {
    call(fake, Platform::Android, "emulator-5554", "observe", &params).unwrap_or_else(|e| panic!("observe {params}: {e}"))
}

fn ids(frame: &Value) -> Vec<i64> {
    frame["windows"].as_array().expect("windows").iter().filter_map(|w| w["id"].as_i64()).collect()
}

#[test]
fn observe_without_a_view_is_the_frame_as_the_reader_read_it() {
    let mut fake = Fake::default();
    *fake.screen.lock().expect("lock") = Some(gboard());
    let raw = observe(&mut fake, json!({}));
    assert_eq!(ids(&raw), [15, 22], "the reader's order: topmost first");
    assert_eq!(raw["backend_used"], "native");
    assert!(raw.get("view").is_none() && raw.get("incomplete").is_none() && raw.get("truncation").is_none());
    assert_eq!(observe(&mut fake, json!({"view": "raw"})), raw, "`raw` is what none is");
}

#[test]
fn observe_with_the_automobile_view_is_its_tree_of_one_display() {
    let mut fake = Fake::default();
    *fake.screen.lock().expect("lock") = Some(gboard());
    let view = observe(&mut fake, json!({"view": "automobile"}));
    assert_eq!(ids(&view), [22, 15], "bottom first");
    assert_eq!(view["view"], json!({"name": "automobile", "display": 0, "api": null}));
    assert_eq!(view["primary_window"], json!({"window": 22, "app": "com.android.chrome"}));
    assert_eq!(
        (view["backend_used"].clone(), view["device"].clone()),
        (json!("native"), json!("emulator-5554")),
        "the answer's own members stay"
    );
    let raw_nodes: usize = observe(&mut fake, json!({}))["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .map(|w| w.to_string().matches("\"key\"").count())
        .sum();
    let view_nodes: usize = view["windows"].as_array().expect("windows").iter().map(|w| w.to_string().matches("\"key\"").count()).sum();
    assert!(view_nodes < raw_nodes, "{view_nodes} of {raw_nodes}: pruned");
    assert_eq!(view["view"]["api"], Value::Null, "the fake reader can't say the API level: the frame says the rules were assumed");
    sim_a11y::wire::Frame::new(&view).expect("a frame").verify().expect("its windows hash as written");
    // Another display than the frame has windows on is a bad parameter, not an `extract`.
    let e = call(&mut fake, Platform::Android, "emulator-5554", "observe", &json!({"view": "automobile", "display": 4}))
        .expect_err("no display 4");
    assert!(e.contains("display 4") && !code::ALL.iter().any(|c| e.starts_with(&format!("{c}: "))), "{e}");
}

/// #4552: AutoMobile's `display: "all"`, one frame for each display.
#[test]
fn the_automobile_view_of_every_display_is_a_frame_for_each() {
    let mut fake = Fake::default();
    let mut two = gboard();
    let mut display = two["displays"][0].clone();
    display["id"] = json!(2);
    two["displays"].as_array_mut().expect("displays").push(display);
    let mut window = two["windows"].as_array().expect("windows").iter().find(|w| w["id"] == 22).expect("Chrome's window").clone();
    (window["id"], window["display"], window["focused"], window["active"]) = (json!(40), json!(2), json!(false), json!(false));
    window["hash"] = json!(sim_a11y::wire::window_hash(&window));
    two["windows"].as_array_mut().expect("windows").push(window);
    *fake.screen.lock().expect("lock") = Some(two);
    let mut all = observe(&mut fake, json!({"view": "automobile", "display": "all"}));
    let others = all.as_object_mut().expect("a frame").remove("other_displays").expect("the other displays");
    assert_eq!(all, observe(&mut fake, json!({"view": "automobile"})), "the active display's is the answer itself");
    let [second] = others.as_array().expect("a list").as_slice() else { panic!("{others}") };
    assert_eq!((ids(second), &second["view"]["display"]), (vec![40], &json!(2)));
    assert_eq!(*second, observe(&mut fake, json!({"view": "automobile", "display": 2})));
    sim_a11y::wire::Frame::new(second).expect("a frame").verify().expect("its windows hash as written");
    // One display: nothing beside it.
    *fake.screen.lock().expect("lock") = Some(gboard());
    assert_eq!(observe(&mut fake, json!({"view": "automobile", "display": "all"}))["other_displays"], json!([]));
}

/// #5457: on iOS, AutoMobile's iOS hierarchy, on `observe` and as a feed of its own; `raw` stays the default.
#[test]
fn ios_answers_the_automobile_view_on_observe_and_watch() {
    let of = |text: &str| serde_json::from_str::<Value>(text).expect("json");
    let before = of(include_str!("../../../sim-core/testdata/observe/ios-settings-26.5.json"));
    let after = of(include_str!("../../../sim-core/testdata/observe/ios-settings-26.5-search.json"));
    let mut fake = Fake::default();
    let dev = device("ios-view");
    let view = json!({"view": "automobile"});
    let ask = |fake: &mut Fake, method: &str, p: Value| call(fake, Platform::Ios, &dev, method, &p).unwrap_or_else(|e| panic!("{e}"));
    *fake.screen.lock().expect("lock") = Some(before.clone());
    let raw = ask(&mut fake, "observe", json!({}));
    assert!(raw.get("view").is_none() && !raw.to_string().contains("\"$\""), "the frame as read");
    let seen = ask(&mut fake, "observe", view.clone());
    assert_eq!(seen["view"], json!({"name": "automobile", "display": 0, "api": null}));
    let text = seen["windows"].to_string();
    assert!(text.contains(r#""class":"UISearchBar""#), "{text}");

    *fake.first.lock().expect("lock") = Some(before);
    let started = ask(&mut fake, "watch", view.clone());
    let mut held = sim_a11y::wire::Frame::new(&started["frames"][0]).expect("a frame");
    fake.send(Step::Diff(diff(2), after.clone()));
    let next = ask(&mut fake, "watch", json!({"view": "automobile", "cursor": cursor(&started), "wait_ms": 5000}));
    let d: sim_a11y::wire::DiffFrame = serde_json::from_value(next["frames"][0].clone()).expect("a diff");
    held.apply(&d).expect("leads from the view held");
    held.verify().expect("and its hashes hold");
    assert_eq!(held.to_value()["windows"], sim_a11y::ios_automobile::view(&after).expect("view")["windows"]);
    ask(&mut fake, "observe_stop", json!({}));
}

#[test]
fn the_view_parameters_are_checked_where_they_would_mean_nothing() {
    let mut fake = Fake::default();
    for (platform, method, params, says) in [
        (Platform::Android, "observe", json!({"view": "tree"}), "`raw` or `automobile`"),
        (Platform::Ios, "observe", json!({"display": 0}), "`display` is Android's"),
        (Platform::Ios, "watch", json!({"display": "all"}), "`display` is Android's"),
        (Platform::Android, "observe", json!({"display": "main"}), "`active` or `all`"),
        (Platform::Android, "observe", json!({"view": "automobile", "display": "main"}), "`display`"),
        (Platform::Android, "watch", json!({"view": "automobile", "display": "all"}), "reads one display"),
        (Platform::Android, "observe", json!({"view": "automobile", "display": "all", "scope": {"text": "a"}}), "`scope` cuts one frame"),
        (Platform::Android, "watch", json!({"supplement": true}), "`observe`'s"),
        (Platform::Ios, "observe", json!({"supplement": true}), "Android's"),
        (Platform::Android, "observe", json!({"supplement": true, "backend": "stock"}), "the frame is the dump"),
    ] {
        let e = call(&mut fake, platform, "booted", method, &params).expect_err(&params.to_string());
        assert!(e.contains(says), "{params}: {e}");
    }
    let key = |automobile, display| Ok(ViewArgs { view: Some(ViewKey { automobile, display }), supplement: false });
    let args = |p: Value| view_args(&p, Platform::Android, "watch");
    assert_eq!(args(json!({"view": "automobile", "display": 2})), key(true, DisplaySel::Id(2)));
    assert_eq!(args(json!({"display": 1})), key(false, DisplaySel::Id(1)), "a display of the reader's frame");
    assert_eq!(args(json!({"view": "automobile"})), key(true, DisplaySel::Active), "AutoMobile's capture takes the active display");
    assert_eq!(args(json!({"display": "active"})), key(false, DisplaySel::Active));
    // What it was before `display`: none, or every display, is the frame as the reader read it.
    let plain = Ok(ViewArgs { view: None, supplement: false });
    assert_eq!(args(json!({"view": null, "supplement": false})), plain);
    assert_eq!(args(json!({"display": "all"})), plain);
    assert_eq!(args(json!({"view": "raw"})), plain);
}

/// Two displays: display 0's app (active, focused) as `screen` has it, display 1's app, and
/// display 1's keyboard and SystemUI windows, which display 0's read takes too.
fn two_displays(seq: u64, label: &str, focus_on: i64) -> Value {
    let mut f = screen(seq, label, 0);
    let window = |id: i64, kind: &str, app: &str, display: i64, layer: i64| {
        let button = node(&format!("b{id}"), Some(app), bounds(10, 10, 100, 100), &["clickable"], vec![]);
        let root = node(&format!("r{id}"), None, bounds(0, 0, 800, 600), &[], vec![button]);
        let here = focus_on == display && kind == "app";
        let mut w = json!({"id": id, "kind": kind, "app": app, "bounds": bounds(0, 0, 800, 600), "display": display, "layer": layer,
                           "active": here, "focused": here, "pip": false, "root": root});
        w["hash"] = json!(sim_a11y::wire::window_hash(&w));
        w
    };
    f["windows"][0]["focused"] = json!(focus_on == 0);
    f["windows"][0]["active"] = json!(focus_on == 0);
    f["windows"][0]["hash"] = json!(sim_a11y::wire::window_hash(&f["windows"][0]));
    let more = [
        window(2, "app", "com.other", 1, 0),
        window(3, "keyboard", "com.google.android.inputmethod.latin", 1, 1),
        window(4, "status_bar", "com.android.systemui", 1, 2),
    ];
    f["windows"].as_array_mut().expect("windows").extend(more);
    f["displays"].as_array_mut().expect("displays").push(json!({"id": 1, "width": 800, "height": 600, "scale": 2.0, "rotation": 0}));
    f
}

#[test]
fn observe_with_a_display_is_the_frame_cut_to_the_windows_the_display_reads() {
    let mut fake = Fake::default();
    *fake.screen.lock().expect("lock") = Some(two_displays(1, "Pay", 0));
    let all = observe(&mut fake, json!({}));
    assert_eq!(ids(&all), [1, 2, 3, 4], "no display: every window of every display, as it was");
    assert_eq!(observe(&mut fake, json!({"display": "all"})), all, "`all` is what none is");
    // Display 0 has the focus: its windows, and the keyboard and SystemUI windows of display 1.
    let zero = observe(&mut fake, json!({"display": 0}));
    assert_eq!(ids(&zero), [1, 3, 4]);
    assert_eq!(zero["view"], json!({"name": "raw", "display": 0, "api": null}));
    assert_eq!(zero["primary_window"], json!({"window": 1, "app": "com.example"}));
    assert_eq!(zero["backend_used"], "native");
    assert_eq!(zero["windows"][0]["hash"], all["windows"][0]["hash"], "the windows are the reader's, nodes and all");
    assert!(zero["windows"][0].to_string().contains("\"btn\""), "{zero}");
    // Display 1: its own windows only.
    let one = observe(&mut fake, json!({"display": 1}));
    assert_eq!(ids(&one), [2, 3, 4]);
    assert_eq!(one["primary_window"], json!({"window": 2, "app": "com.other"}));
    // `active` is the display AutoMobile's capture takes: 0 with a focused window there, else the focused one.
    assert_eq!(observe(&mut fake, json!({"display": "active"}))["view"]["display"], 0);
    *fake.screen.lock().expect("lock") = Some(two_displays(1, "Pay", 1));
    let active = observe(&mut fake, json!({"display": "active"}));
    assert_eq!((ids(&active), active["view"]["display"].clone()), (vec![2, 3, 4], json!(1)));
    // The AutoMobile tree takes it as its display, `active` when none is given.
    let tree = observe(&mut fake, json!({"view": "automobile"}));
    assert_eq!(tree["view"]["display"], 1);
    assert_eq!(tree["view"]["name"], "automobile");
    // A display the frame has no windows on is a bad parameter.
    let e = call(&mut fake, Platform::Android, "emulator-5554", "observe", &json!({"display": 7})).expect_err("no display 7");
    assert!(e.contains("display 7") && !code::ALL.iter().any(|c| e.starts_with(&format!("{c}: "))), "{e}");
}

#[test]
fn a_watch_with_a_display_is_its_own_feed_that_shows_only_that_displays_changes() {
    let mut fake = Fake::default();
    let dev = device("display");
    let (c, first) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), json!({"display": 1}));
    assert_eq!(first["view"], json!({"name": "raw", "display": 1, "api": null}));
    assert_eq!(ids(&first), [2, 3, 4]);
    // A change on display 0's window only: nothing this feed shows, but the read it moved the reader to
    // is carried (a diff with no changes), so a gesture naming this feed's frame names a current read.
    fake.send(Step::Diff(diff(2), two_displays(2, "Pay now", 0)));
    let quiet = next_frames_of(&mut fake, &dev, &c, json!({"display": 1}));
    assert_eq!(only_carry(&quiet), (1, 2), "display 0 changed, this feed shows display 1: {quiet}");
    // A fresh watch of the same feed starts from the read the reader is on, not the one before it.
    let fresh = watch(&mut fake, &dev, json!({"display": 1}));
    assert_eq!(fresh["frames"][0]["seq"], 2, "{fresh}");
    // The raw feed of the same device shows it.
    let (_, raw) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), json!({}));
    assert_eq!(ids(&raw), [1, 2, 3, 4]);
    assert_eq!(fake.watches(), 2, "one reader watch per view");
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

#[test]
fn a_watch_of_the_active_display_starts_over_when_the_active_display_moves() {
    let mut fake = Fake::default();
    let dev = device("display-active");
    let params = json!({"display": "active"});
    let (c, first) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), params.clone());
    assert_eq!(first["view"]["display"], 0);
    fake.send(Step::Diff(diff(2), two_displays(2, "Pay", 1)));
    let deadline = Instant::now() + Duration::from_secs(5);
    let moved = loop {
        let a = watch(&mut fake, &dev, json!({"cursor": c, "wait_ms": 500, "display": "active"}));
        if !a["frames"].as_array().expect("frames").is_empty() || Instant::now() > deadline {
            break a;
        }
    };
    assert_eq!(moved["reset"], true, "{moved}");
    assert_eq!((ids(&moved["frames"][0]), moved["frames"][0]["view"]["display"].clone()), (vec![2, 3, 4], json!(1)));
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

/// The app window Settings left with no root, under a status bar.
fn unread() -> Value {
    let mut f = screen(1, "x", 0);
    f["windows"][0]["root"] = Value::Null;
    f["windows"][0]["app"] = Value::Null;
    f["windows"][0]["incomplete"] = json!("null_root");
    f["windows"][0]["hash"] = json!(sim_a11y::wire::window_hash(&f["windows"][0]));
    f
}

fn dump_of(label: &str) -> Value {
    let mut f = screen(9, label, 0);
    f["source"] = json!("uiautomator");
    f["windows"][0]["incomplete"] = Value::Null;
    f
}

/// #4785: the suggestions come from the frame as read, and a `scope` cuts the tree beside them.
#[test]
fn suggest_adds_the_likeliest_actions_of_the_whole_screen() {
    let mut fake = Fake::default();
    let recorded = RECORDED.lines().nth(3).expect("a frame");
    *fake.screen.lock().expect("lock") = Some(serde_json::from_str(recorded).expect("json"));
    let all = observe(&mut fake, json!({"suggest": 50}));
    let list = all["suggestions"].as_array().expect("a list");
    assert_eq!((&list[0]["type"], &list[0]["label"], &list[0]["method"]), (&json!("toggle"), &json!("Use location"), &json!("tap")));
    let cut = observe(&mut fake, json!({"suggest": 2, "scope": {"focus": {"text": "See all"}}}));
    assert_eq!(cut["suggestions"].as_array().expect("a list")[..], list[..2]);
    assert!(cut["scope"]["nodes_after"].as_u64() < cut["scope"]["nodes_before"].as_u64(), "{}", cut["scope"]);
    assert!(observe(&mut fake, json!({})).get("suggestions").is_none());
    for bad in [json!(0), json!(51), json!("5"), json!(true)] {
        let e = call(&mut fake, Platform::Android, &device("suggest"), "observe", &json!({"suggest": bad})).expect_err("refused");
        assert!(e.contains("`suggest`") && e.contains("1 to 50"), "{e}");
    }
}

#[test]
fn stock_timeout_ms_reaches_the_stock_read_and_bad_ones_are_refused() {
    let mut fake = Fake::default();
    let stock = |fake: &mut Fake, p: Value| call(fake, Platform::Android, "pixel", "observe", &p);
    stock(&mut fake, json!({"backend": "stock"})).expect("no limit");
    stock(&mut fake, json!({"backend": "stock", "stock_timeout_ms": 5000})).expect("a limit");
    assert_eq!(*fake.stock.lock().expect("lock"), [json!("observe"), json!({"limit_ms": 5000}), json!("observe")]);
    for bad in [json!(0), json!(90_001), json!("5 s"), json!(-1)] {
        let e = stock(&mut fake, json!({"backend": "stock", "stock_timeout_ms": bad})).expect_err("refused");
        assert!(e.contains("from 1 to 90000"), "{e}");
    }
    let e = call(&mut fake, Platform::Ios, "phone", "observe", &json!({"stock_timeout_ms": 5000})).expect_err("iOS");
    assert!(e.contains("no stock read"), "{e}");
}

#[test]
fn supplement_reads_a_dump_only_for_a_frame_that_is_short_and_merges_what_the_reader_missed() {
    let mut fake = Fake::default();
    *fake.dump.lock().expect("lock") = Some(Ok(dump_of("Pay")));
    // A complete frame: no dump is read, and the answer says why.
    let done = observe(&mut fake, json!({"supplement": true}));
    assert_eq!(done["supplement"]["merged"], false);
    assert!(fake.stock.lock().expect("lock").is_empty(), "no hand-off of the reader's connection for nothing");
    // A window with no root: the dump's nodes go under it.
    *fake.screen.lock().expect("lock") = Some(unread());
    let short = observe(&mut fake, json!({"supplement": true}));
    assert_eq!(short["supplement"]["merged"], true, "{short}");
    assert_eq!(short["supplement"]["reason"], "active_window_null_root");
    assert_eq!(short["sources"], json!(["uiautomation", "uiautomator"]));
    assert_eq!(fake.stock.lock().expect("lock").len(), 1);
    assert!(short["windows"][0].get("incomplete").is_none_or(Value::is_null), "the window that took the nodes has a tree now");
    let nodes = short["windows"][0]["root"].to_string();
    assert!(nodes.contains("uia:") && nodes.contains("coordinate_only") && nodes.contains("Pay"), "{nodes}");
    // Without `supplement` the same frame stays as it was, and says why it has no tree.
    let plain = observe(&mut fake, json!({}));
    assert!(plain.get("supplement").is_none() && plain["windows"][0]["incomplete"] == "null_root");
    // With the view, the frame says what is short, and the dump fills it in all the same.
    let both = observe(&mut fake, json!({"view": "automobile", "supplement": true}));
    assert_eq!((both["incomplete"].clone(), both["supplement"]["merged"].clone()), (json!("active_window_null_root"), json!(true)));
    // The app in front changed between the two reads of it, or couldn't be read: nothing is merged.
    for front in [vec![Some("com.example".to_owned()), Some("com.other".to_owned())], vec![None]] {
        *fake.front.lock().expect("lock") = front.clone();
        let tied = observe(&mut fake, json!({"supplement": true}));
        assert_eq!(tied["supplement"]["merged"], false, "{front:?}: {tied}");
        assert!(tied["supplement"]["why"].as_str().is_some_and(|w| w.contains("foreground")), "{tied}");
    }
    *fake.front.lock().expect("lock") = vec![];
    // A dump that can't be read leaves the frame as it was and says so; the observe is not an error.
    *fake.dump.lock().expect("lock") = Some(Err("busy: another client".into()));
    let failed = observe(&mut fake, json!({"supplement": true}));
    assert_eq!(failed["supplement"]["merged"], false);
    assert!(failed["supplement"]["why"].as_str().is_some_and(|w| w.contains("couldn't be read") && w.contains("busy")), "{failed}");
    assert_eq!(failed["windows"], plain["windows"]);
}

/// Watches `view` of `fake`'s device, started from `first`; the cursor and the first frame.
fn watch_view(fake: &mut Fake, dev: &str, first: Value, params: Value) -> (String, Value) {
    *fake.first.lock().expect("lock") = Some(first);
    let answer = watch(fake, dev, params);
    (cursor(&answer), answer["frames"][0].clone())
}

#[test]
fn a_watch_of_the_view_diffs_its_views_and_skips_changes_it_doesnt_show() {
    let mut fake = Fake::default();
    let dev = device("view");
    let view = json!({"view": "automobile"});
    let (c, first) = watch_view(&mut fake, &dev, screen(1, "Pay", 0), view.clone());
    assert_eq!(first["view"], json!({"name": "automobile", "display": 0, "api": null}));
    let mut held = sim_a11y::wire::Frame::new(&first).expect("frame");
    held.verify().expect("hashes");
    // The reader's diff moved a wrapper the view prunes: no frame for the caller.
    fake.send(Step::Diff(diff(2), screen(2, "Pay", 5)));
    let quiet = next_frames_of(&mut fake, &dev, &c, view.clone());
    // Nothing the view shows changed, so the diff is empty, but it moves the caller to read 2: the
    // reader's `frame` check vouches for the read it is on, not for read 1.
    assert_eq!(only_carry(&quiet), (1, 2), "{quiet}");
    let carry: sim_a11y::wire::DiffFrame = serde_json::from_value(quiet["frames"][0].clone()).expect("a diff");
    held.apply(&carry).expect("the carry leads from the view held");
    let fresh = watch(&mut fake, &dev, view.clone());
    assert_eq!(fresh["frames"][0]["seq"], 2, "a fresh watch starts from the read the reader is on: {fresh}");
    // A label changed: a diff, from the view the caller holds (read 2, which the carry gave it).
    fake.send(Step::Diff(diff(3), screen(3, "Pay now", 5)));
    let moved = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let a = watch(&mut fake, &dev, json!({"cursor": cursor(&quiet), "wait_ms": 500, "view": "automobile"}));
            if !a["frames"].as_array().expect("frames").is_empty() || Instant::now() > deadline {
                break a;
            }
        }
    };
    let frames = moved["frames"].as_array().expect("frames");
    assert_eq!(frames.len(), 1, "{moved}");
    assert_eq!((frames[0]["frame"].clone(), frames[0]["base_seq"].clone(), frames[0]["seq"].clone()), (json!("diff"), json!(2), json!(3)));
    let d: sim_a11y::wire::DiffFrame = serde_json::from_value(frames[0].clone()).expect("a diff");
    held.apply(&d).expect("the diff leads from the view held");
    held.verify().expect("and its hashes hold");
    assert!(held.to_value().to_string().contains("Pay now"));
    // The raw feed of the same device is its own: it joins with the reader's order.
    let (_, raw) = watch_view(&mut fake, &dev, screen(1, "Pay", 0), json!({}));
    assert!(raw.get("view").is_none());
    assert_eq!(fake.watches(), 2, "one reader watch per view");
    // `stop` with the view feed's cursor, whatever view the call names, and `observe_stop` ends them all.
    let stopped = watch(&mut fake, &dev, json!({"cursor": cursor(&moved), "stop": true}));
    assert_eq!(stopped["stopped"], true);
    let gone = call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
    assert_eq!(gone["watch_ended"], true, "the raw feed was still running");
}

/// The frames of `answer` as diffs.
fn diffs_of(answer: &Value) -> Vec<sim_a11y::wire::DiffFrame> {
    answer["frames"].as_array().expect("frames").iter().map(|f| serde_json::from_value(f.clone()).expect("a diff")).collect()
}

#[test]
fn carries_merge_into_one_diff_and_come_before_the_next_real_diff() {
    let mut fake = Fake::default();
    let dev = device("carry");
    let (c, first) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), json!({"display": 1}));
    let mut held = sim_a11y::wire::Frame::new(&first).expect("frame");
    // Six reads that change display 0 only: one diff with no changes for all of them, at the caller's timeout.
    for seq in 2..=7 {
        fake.send(Step::Diff(diff(seq), two_displays(seq, &format!("Pay {seq}"), 0)));
    }
    let carried = watch(&mut fake, &dev, json!({"cursor": c, "wait_ms": 500, "display": 1}));
    assert_eq!(only_carry(&carried), (1, 7), "{carried}");
    held.apply(&diffs_of(&carried)[0]).expect("the carry leads from the view held");
    // A fresh watch of the feed starts from the read the reader is on.
    assert_eq!(watch(&mut fake, &dev, json!({"display": 1}))["frames"][0]["seq"], 7);
    // Another empty read, then a change of display 1 before anyone polls: the carry comes first, and the diff leads from it.
    fake.send(Step::Diff(diff(8), two_displays(8, "Pay 8", 0)));
    fake.send(Step::Diff(diff(9), with_pane_title(two_displays(9, "Pay 8", 0), 2, "Other")));
    let both = next_frames_of(&mut fake, &dev, &cursor(&carried), json!({"display": 1}));
    let both = diffs_of(&both);
    assert_eq!(both.iter().map(|d| (d.base_seq, d.seq)).collect::<Vec<_>>(), [(7, 8), (8, 9)]);
    assert!(both[0].is_empty() && !both[1].is_empty());
    for d in &both {
        held.apply(d).expect("each leads from the one before");
    }
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

/// #4612: one caller's answer gives the empty diff a position, which is no news to another caller
/// blocked on the same feed. The polling caller answers at once and often while only content outside
/// the view changes (and events a blocked caller didn't ask for notify it); the blocked one keeps
/// waiting for its time or a real change, and the diffs each applies lead from the frame it holds.
#[test]
fn two_callers_on_one_view_feed_dont_wake_each_other_with_an_empty_diff() {
    let mut fake = Fake::default();
    let dev = device("two-callers");
    let (c, first) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), json!({"display": 1}));
    let mut blocked_holds = sim_a11y::wire::Frame::new(&first).expect("frame");
    let mut polling_holds = sim_a11y::wire::Frame::new(&first).expect("frame");
    let started = Instant::now();
    let blocked = {
        let (mut fake, dev, c) = (fake.clone(), dev.clone(), c.clone());
        std::thread::spawn(move || {
            let answer = watch(&mut fake, &dev, json!({"cursor": c, "wait_ms": 1500, "display": 1, "kinds": ["toast"]}));
            (answer, started.elapsed())
        })
    };
    let mut at = c.clone();
    for seq in 2..=7 {
        // Content outside the view, and an event the blocked caller didn't ask for (it notifies it).
        fake.send(Step::Diff(diff(seq), two_displays(seq, &format!("Pay {seq}"), 0)));
        fake.send(Step::Event(ui_event(Kind::Announcement, &format!("Copied {seq}"), 1000 * seq)));
        std::thread::sleep(Duration::from_millis(80));
        let answer = watch(&mut fake, &dev, json!({"cursor": at, "wait_ms": 20, "display": 1}));
        for d in diffs_of(&answer) {
            polling_holds.apply(&d).expect("each diff leads from the frame the polling caller holds");
        }
        at = cursor(&answer);
    }
    assert!(!blocked.is_finished(), "an empty diff ended the blocked caller's wait after {:?}", started.elapsed());
    let (answer, took) = blocked.join().expect("the blocked caller");
    assert!(took >= Duration::from_millis(1400), "woken after {took:?}: {answer}");
    assert_eq!(answer["events"], json!([]), "it asked for toasts only: {answer}");
    let got = diffs_of(&answer);
    assert!(!got.is_empty() && got.iter().all(|d| d.is_empty()), "only what the polling caller settled: {answer}");
    assert_eq!(got.last().map(|d| d.seq), Some(7), "the answer at its time carries the newer seq: {answer}");
    for d in &got {
        blocked_holds.apply(d).expect("each diff leads from the frame the blocked caller holds");
    }
    // A real change of the view wakes a blocked caller at once.
    let blocked = {
        let (mut fake, dev, c) = (fake.clone(), dev.clone(), cursor(&answer));
        std::thread::spawn(move || {
            let started = Instant::now();
            let answer = watch(&mut fake, &dev, json!({"cursor": c, "wait_ms": 10_000, "display": 1, "kinds": ["toast"]}));
            (answer, started.elapsed())
        })
    };
    std::thread::sleep(Duration::from_millis(150));
    fake.send(Step::Diff(diff(8), with_pane_title(two_displays(8, "Pay 7", 0), 2, "Other")));
    let (real, took) = blocked.join().expect("the blocked caller");
    assert!(took < Duration::from_secs(5), "{took:?}: {real}");
    let diffs = diffs_of(&real);
    assert!(diffs.last().is_some_and(|d| !d.is_empty() && d.seq == 8), "{real}");
    for d in &diffs {
        blocked_holds.apply(d).expect("the real diff leads from the frame held");
    }
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

/// #4612: the merged empty diff names every cause of the reads it stands for, not the first's.
#[test]
fn a_merged_carry_keeps_the_causes_of_every_read_it_stands_for() {
    let mut fake = Fake::default();
    let feed = Feed::start(fake.watch("x", Automation::Off).expect("stream"), FEED_BYTES, FEED_IDLE).expect("feed");
    let c0 = feed.poll(None, Duration::ZERO, &Kind::ALL)["cursor"].as_str().expect("cursor").to_owned();
    let cause = |source: &str, count: u64| json!({"source": source, "count": count});
    let carry = |seq: u64, causes: Value| {
        let mut d = diff(seq);
        d["causes"] = causes;
        d
    };
    let frame = |seq| Frame::new(&frame(seq, "same")).expect("frame");
    {
        let mut state = feed.state();
        state.carry(carry(2, json!([cause("a", 2), cause("b", 1)])), frame(2));
        state.carry(carry(3, json!([cause("b", 4), cause("c", 1)])), frame(3));
        // A read that says nothing of its causes leaves the held ones as they are.
        state.carry(diff(4), frame(4));
        let many: Vec<Value> = (0..20).map(|i| cause(&format!("s{i}"), 1)).chain([cause("more", 3)]).collect();
        state.carry(carry(5, json!(many)), frame(5));
    }
    let answer = feed.poll(Some(&c0), Duration::ZERO, &Kind::ALL);
    let frames = answer["frames"].as_array().expect("frames");
    assert_eq!(frames.len(), 1, "{answer}");
    assert_eq!(frames[0]["seq"], 5);
    let causes = frames[0]["causes"].as_array().expect("causes");
    // a, b (counts added), c, then s0..s12 fill the 16, and the other 7 s's and the 3 `more` are one `more`.
    assert_eq!(causes.len(), 17, "{causes:?}");
    assert_eq!((causes[0].clone(), causes[1].clone(), causes[2].clone()), (cause("a", 2), cause("b", 5), cause("c", 1)));
    assert_eq!(causes[3], cause("s0", 1));
    assert_eq!(causes[16], cause("more", 10));
    feed.end(None);
}

/// The reader's reads are 250 ms apart at the least: a screen that changes outside the view every 300 ms
/// must not end a blocked watch each time, or a clock ticking would wake a caller every second.
#[test]
fn a_busy_screen_outside_the_view_does_not_end_a_blocked_watch_until_its_time_or_a_real_change() {
    let mut fake = Fake::default();
    let dev = device("carry-wait");
    let (c, _) = watch_view(&mut fake, &dev, two_displays(1, "Pay", 0), json!({"display": 1}));
    let sender = fake.clone();
    let busy = std::thread::spawn(move || {
        // All within the first quarter of the wait: a loaded host still reads the last one in time.
        for seq in 2..=6 {
            std::thread::sleep(Duration::from_millis(100));
            sender.send(Step::Diff(diff(seq), two_displays(seq, &format!("Pay {seq}"), 0)));
        }
    });
    let started = Instant::now();
    let answer = watch(&mut fake, &dev, json!({"cursor": c, "wait_ms": 2000, "display": 1}));
    busy.join().expect("sender");
    assert!(started.elapsed() >= Duration::from_millis(1900), "woken by an empty diff after {:?}: {answer}", started.elapsed());
    assert_eq!(only_carry(&answer), (1, 6), "one diff, with the read the reader is on: {answer}");
    // A real change of the view wakes it at once, whatever the wait.
    let sender = fake.clone();
    let change = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        sender.send(Step::Diff(diff(7), with_pane_title(two_displays(7, "Pay", 0), 2, "Other")));
    });
    let started = Instant::now();
    let real = watch(&mut fake, &dev, json!({"cursor": cursor(&answer), "wait_ms": 10_000, "display": 1}));
    change.join().expect("sender");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    let diffs = diffs_of(&real);
    assert_eq!(diffs.len(), 1, "{real}");
    assert_eq!((diffs[0].base_seq, diffs[0].seq, diffs[0].is_empty()), (6, 7, false));
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

/// `frame`'s window `id` with `title` as the pane title its app set on the root node, rehashed.
fn with_pane_title(mut frame: Value, id: i64, title: &str) -> Value {
    for w in frame["windows"].as_array_mut().expect("windows") {
        if w["id"] == id {
            w["root"]["native"]["pane_title"] = json!(title);
            w["hash"] = json!(sim_a11y::wire::window_hash(w));
        }
    }
    frame
}

#[test]
fn observe_of_a_view_says_the_screens_identity_from_the_tree_it_read_and_none_without_a_pane_title() {
    let mut fake = Fake::default();
    // Chrome has set no pane title: AutoMobile has no identity then, and so has the frame (null, so a diff can say it went).
    *fake.screen.lock().expect("lock") = Some(gboard());
    for params in [json!({"view": "automobile"}), json!({"display": 0})] {
        let plain = observe(&mut fake, params.clone());
        assert_eq!(plain["screen_identity"], Value::Null, "{params}");
        assert!(plain.as_object().expect("a frame").contains_key("screen_identity"), "{params}");
    }
    // The foreground app is Chrome, the keyboard's window is Gboard's: only Chrome's pane title names the screen.
    *fake.screen.lock().expect("lock") = Some(with_pane_title(with_pane_title(gboard(), 22, "New tab"), 15, "Gboard"));
    for params in [json!({"view": "automobile"}), json!({"display": 0})] {
        let titled = observe(&mut fake, params.clone());
        assert_eq!(
            titled["screen_identity"],
            json!({"platform": "android", "source": "heuristic", "key": r#"[["package","com.android.chrome"],["paneTitle","New tab"]]"#,
                   "confidence": "medium", "components": {"bundle_id": "com.android.chrome", "navigation_title": "New tab"}}),
            "{params}"
        );
    }
}

#[test]
fn a_watch_of_a_view_says_the_identity_in_its_first_frame_and_in_the_diff_that_changes_it() {
    let mut fake = Fake::default();
    let dev = device("view-identity");
    let view = json!({"view": "automobile"});
    let (c, first) = watch_view(&mut fake, &dev, with_pane_title(screen(1, "Pay", 0), 1, "Checkout"), view.clone());
    assert_eq!(first["screen_identity"]["components"], json!({"bundle_id": "com.example", "navigation_title": "Checkout"}));
    let mut held = sim_a11y::wire::Frame::new(&first).expect("frame");
    // The screen changes under the same package: a diff names the new identity.
    fake.send(Step::Diff(diff(2), with_pane_title(screen(2, "Pay", 0), 1, "Receipt")));
    let moved = next_frames_view(&mut fake, &dev, &c);
    let d: sim_a11y::wire::DiffFrame = serde_json::from_value(moved["frames"][0].clone()).expect("a diff");
    assert_eq!(d.screen_identity.as_ref().and_then(|i| i.as_ref()).and_then(|i| i.components.navigation_title.as_deref()), Some("Receipt"));
    held.apply(&d).expect("the diff leads from the view held");
    assert_eq!(held.to_value()["screen_identity"]["key"], r#"[["package","com.example"],["paneTitle","Receipt"]]"#);
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

#[test]
fn a_watch_of_the_view_follows_a_reset_and_the_frame_the_reader_holds() {
    let mut fake = Fake::default();
    let dev = device("view-reset");
    let (c, _) = watch_view(&mut fake, &dev, screen(1, "Pay", 0), json!({"view": "automobile"}));
    fake.send(Step::Reset(screen(9, "Reset", 0)));
    let after = next_frames_view(&mut fake, &dev, &c);
    assert_eq!(after["reset"], true);
    let frame = &after["frames"][0];
    assert_eq!((frame["view"]["name"].clone(), frame["seq"].clone()), (json!("automobile"), json!(9)));
    assert!(frame.to_string().contains("Reset"));
    call(&mut fake, Platform::Android, &dev, "observe_stop", &json!({})).expect("stops");
}

fn next_frames_view(fake: &mut Fake, dev: &str, at: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let a = watch(fake, dev, json!({"cursor": at, "wait_ms": 500, "view": "automobile"}));
        if !a["frames"].as_array().expect("frames").is_empty() || a.get("ended").is_some() || Instant::now() > deadline {
            return a;
        }
    }
}

/// Two overlapping views whose draw orders are `(a, b)`.
fn overlapping(a: u64, b: u64) -> ObserveFrame {
    let view = |key: &str, order: u64| {
        json!({"key": key, "role": "button", "label": key, "bounds": {"x": 0, "y": 0, "width": 100, "height": 100},
               "native": {"drawing-order": order}, "actions": ["click"], "children": []})
    };
    let mut f = frame(1, "root");
    f["windows"][0] = json!({"id": 1, "kind": "app", "app": "com.example", "title": null, "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280},
                             "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h"});
    f["windows"][0]["root"] = json!({"key": "root", "role": "group", "label": "", "bounds": {"x": 0, "y": 0, "width": 100, "height": 100},
                                          "native": {}, "actions": [], "children": [view("a", a), view("b", b)]});
    ObserveFrame::from_value(&f).expect("frame")
}

#[test]
fn a_stock_frame_is_stale_when_two_overlapping_views_swap_their_drawing_order() {
    // The check compares reads with the draw order kept (#4679)...
    assert_ne!(stock_print(&overlapping(1, 2)), stock_print(&overlapping(2, 1)));
    assert_eq!(stock_print(&overlapping(1, 2)), stock_print(&overlapping(1, 2)));
    // ...while the tap's own judgment (retry_if_no_change) still leaves it out (#4660).
    let judged = |f: &ObserveFrame| sim_core::act_settle::Snapshot::of(f).fingerprint();
    assert_eq!(
        sim_core::act_settle::judge(Some(judged(&overlapping(1, 2))), Some(judged(&overlapping(2, 1)))),
        sim_core::act_settle::Judgment::Unchanged
    );
}
