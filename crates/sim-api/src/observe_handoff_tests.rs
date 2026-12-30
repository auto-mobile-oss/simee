use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted};
use sim_core::platform::Platform;

use super::*;
use crate::observe::{Automation, Reader};

/// A serial no other test hands off (hand-offs are per process).
pub(crate) fn serial(tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("emulator-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

/// A UI server that records what a hand-off asked of it.
#[derive(Default)]
struct FakeServer {
    running: bool,
    stop_fails: bool,
    start_fails: bool,
    log: Mutex<Vec<&'static str>>,
}

impl Server for FakeServer {
    fn running(&self) -> Result<bool, String> {
        self.log.lock().expect("lock").push("running?");
        Ok(self.running)
    }

    fn stop(&self) -> Result<bool, String> {
        self.log.lock().expect("lock").push("stop");
        if self.stop_fails { Err("the UI server (pid 9) didn't exit within 5s".into()) } else { Ok(true) }
    }

    fn start(&self) -> Result<(), String> {
        self.log.lock().expect("lock").push("start");
        if self.start_fails { Err("the UI server couldn't start".into()) } else { Ok(()) }
    }
}

impl FakeServer {
    fn log(&self) -> Vec<&'static str> {
        self.log.lock().expect("lock").clone()
    }
}

#[test]
fn a_running_server_is_stopped_for_the_stock_work_and_started_again() {
    let s = serial("order");
    let server = FakeServer { running: true, ..FakeServer::default() };
    let before = generation(&s);
    let out = released(&s, &server, || {
        server.log.lock().expect("lock").push("dump");
        Ok(7)
    });
    assert_eq!(out, Ok(7));
    assert_eq!(server.log(), ["running?", "stop", "dump", "start"]);
    assert_eq!(generation(&s), before + 1, "a hand-off was counted");
    assert_eq!(after(&s, before + 1, Duration::ZERO), None, "and has ended");
}

#[test]
fn without_a_server_the_stock_work_just_runs() {
    let s = serial("idle");
    let server = FakeServer::default();
    assert_eq!(released(&s, &server, || Ok("dumped")), Ok("dumped"));
    assert_eq!(server.log(), ["running?"]);
    assert_eq!(generation(&s), 0, "no hand-off");
}

#[test]
fn the_server_comes_back_whatever_the_stock_work_answered() {
    let s = serial("fails");
    let server = FakeServer { running: true, ..FakeServer::default() };
    assert_eq!(
        released::<()>(&s, &server, || Err("extract: uiautomator printed no dump".into())),
        Err("extract: uiautomator printed no dump".into())
    );
    assert_eq!(server.log(), ["running?", "stop", "start"]);
    // A server that won't start again doesn't turn a stock answer into an error.
    let server = FakeServer { running: true, start_fails: true, ..FakeServer::default() };
    assert_eq!(released(&s, &server, || Ok(1)), Ok(1));
}

#[test]
fn a_server_that_wont_stop_is_busy_and_nothing_runs() {
    let s = serial("stuck");
    let server = FakeServer { running: true, stop_fails: true, ..FakeServer::default() };
    let ran = std::cell::Cell::new(false);
    let err = released(&s, &server, || {
        ran.set(true);
        Ok(())
    })
    .expect_err("busy");
    assert!(err.starts_with("busy: ") && err.contains("didn't exit"), "{err}");
    assert!(!ran.get());
    assert_eq!(server.log(), ["running?", "stop"], "no start: the server still runs");
}

// ---- Watches across a hand-off --------------------------------------------------------------

fn frame(seq: u64, label: &str) -> Value {
    let mut w = json!({
        "id": 1, "kind": "app", "app": "com.example", "bounds": {"x": 0, "y": 0, "width": 100, "height": 100}, "display": 0,
        "layer": 1, "active": true, "focused": true, "pip": false,
        "root": {"key": "k", "role": "text", "label": label, "actions": [], "native": {}, "children": []}
    });
    w["hash"] = json!(sim_a11y::wire::window_hash(&w));
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": format!("e-{label}"), "seq": seq,
        "captured_ns": 1, "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3,
        "displays": [{"id": 0, "width": 100, "height": 100, "scale": 1.0, "rotation": 0}], "focus": null, "windows": [w]
    })
}

pub(crate) enum Step {
    Diff(Value),
    Fail(String),
}

/// A watch on a fake server: each step the test sends, in turn.
pub(crate) struct FakeWatch {
    rx: Receiver<Step>,
    frame: Frame,
}

impl UiWatch for FakeWatch {
    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(Step::Diff(d)) => Ok(Some(Change::Diff(d))),
            Ok(Step::Fail(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("extract: the UI server closed the connection".into()),
        }
    }
}

/// The device: each watch opened on it, and the label its next watch starts from.
#[derive(Clone, Default)]
pub(crate) struct Device {
    watches: Arc<Mutex<Vec<Sender<Step>>>>,
    pub(crate) label: Arc<Mutex<String>>,
}

impl Device {
    pub(crate) fn open(&self) -> Result<FakeWatch, String> {
        let (tx, rx) = channel();
        let mut watches = self.watches.lock().expect("lock");
        watches.push(tx);
        let label = self.label.lock().expect("lock").clone();
        Ok(FakeWatch { rx, frame: Frame::new(&frame(watches.len() as u64, &label))? })
    }

    pub(crate) fn send(&self, step: Step) {
        let _ = self.watches.lock().expect("lock").last().expect("a watch").send(step);
    }

    pub(crate) fn opened(&self) -> usize {
        self.watches.lock().expect("lock").len()
    }

    fn resuming(&self, serial: &str) -> Resuming<FakeWatch> {
        let device = self.clone();
        Resuming::new(self.open().expect("watch"), serial, Box::new(move |_: &AtomicBool| device.open()))
    }
}

pub(crate) fn label(stream: &dyn Stream) -> Option<String> {
    stream.frame().observe().expect("typed").windows[0].root.as_ref().expect("root").label.clone()
}

#[test]
fn a_watch_failing_with_no_hand_off_ends_as_before() {
    let s = serial("plain");
    let device = Device::default();
    let mut stream = device.resuming(&s);
    device.send(Step::Fail("extract: the UI server closed the connection".into()));
    assert_eq!(stream.next(Duration::from_secs(1)), Err("extract: the UI server closed the connection".into()));
    assert_eq!(device.opened(), 1, "not watched again");
}

#[test]
fn a_watch_waits_out_a_hand_off_and_resets_to_the_restarted_server() {
    let s = serial("resume");
    let device = Device::default();
    *device.label.lock().expect("lock") = "before".into();
    let mut stream = device.resuming(&s);
    assert_eq!(label(&stream).as_deref(), Some("before"));
    // The hand-off stops the server (the watch fails), the screen changes, and it starts again.
    let (stopped_tx, stopped_rx) = channel();
    let handing = {
        let (s, device) = (s.clone(), device.clone());
        std::thread::spawn(move || {
            struct Stops(Device, Sender<()>);
            impl Server for Stops {
                fn running(&self) -> Result<bool, String> {
                    Ok(true)
                }
                fn stop(&self) -> Result<bool, String> {
                    self.0.send(Step::Fail("extract: the UI server closed the connection".into()));
                    let _ = self.1.send(());
                    Ok(true)
                }
                fn start(&self) -> Result<(), String> {
                    *self.0.label.lock().expect("lock") = "after".into();
                    Ok(())
                }
            }
            released(&s, &Stops(device, stopped_tx), || {
                std::thread::sleep(Duration::from_millis(200));
                Ok(())
            })
        })
    };
    stopped_rx.recv().expect("stopped");
    assert_eq!(stream.next(Duration::from_secs(5)), Ok(Some(Change::Reset)), "a reset, not the end");
    assert_eq!(handing.join().expect("thread"), Ok(()));
    assert_eq!(device.opened(), 2, "watched again once the hand-off ended");
    assert_eq!(label(&stream).as_deref(), Some("after"), "the restarted server's frame");
    device.send(Step::Diff(json!({"seq": 3})));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Diff(json!({"seq": 3})))), "and it keeps streaming");
}

/// #4524: the server ended with a framework restart. A watch it told (`restarted`) follows it to
/// its replacement and resets to its frame; one whose connection just closed does when the device
/// says the server left with the framework, and ends when it doesn't (another client's stop).
#[test]
fn a_watch_follows_the_server_across_a_framework_restart_and_not_across_a_stop() {
    let s = serial("framework");
    let device = Device::default();
    *device.label.lock().expect("lock") = "before".into();
    let mut stream = device.resuming(&s);
    *device.label.lock().expect("lock") = "after".into();
    device.send(Step::Fail("the UI server's watch failed (restarted): system_server restarted".into()));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Reset)));
    assert_eq!((device.opened(), label(&stream).as_deref()), (2, Some("after")));
    device.send(Step::Diff(json!({"seq": 9})));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Diff(json!({"seq": 9})))), "and it keeps streaming");

    let closed = "extract: the UI server closed the connection (is it running? `ui_start` starts it)";
    for (left_with_framework, opened) in [(true, 2), (false, 1)] {
        let device = Device::default();
        let mut stream = device.resuming(&s).after_restart(Box::new(move || left_with_framework));
        device.send(Step::Fail(closed.into()));
        let got = stream.next(Duration::from_secs(1));
        assert_eq!(got.is_ok(), left_with_framework, "{got:?}");
        assert_eq!(device.opened(), opened);
    }
    // With no word from the device, a bare close still ends the watch, as before.
    let device = Device::default();
    let mut stream = device.resuming(&s);
    device.send(Step::Fail(closed.into()));
    assert!(stream.next(Duration::from_secs(1)).is_err());
    // A restarted server that can't be watched ends the watch saying why.
    let mut stream = Resuming::new(device.open().expect("watch"), &s, Box::new(|_: &AtomicBool| Err("no d8".into())));
    device.send(Step::Fail("the UI server's watch failed (restarted): x".into()));
    let err = stream.next(Duration::from_secs(1)).expect_err("ended");
    assert!(err.contains("didn't come back after the framework restarted") && err.contains("no d8"), "{err}");
}

// ---- A watch across a framework restart that takes a while (#4524) ----------------------------

const RESTARTED: &str = "the UI server's watch failed (restarted): system_server restarted";
const DEAD: &str = "the UI server couldn't start: connect: UiAutomation didn't connect: android.os.DeadObjectException";

/// A watch whose frame has no window: what a server on a system_server still coming up reads.
fn empty_watch() -> FakeWatch {
    let mut f = frame(1, "empty");
    f["windows"] = json!([]);
    FakeWatch { rx: channel().1, frame: Frame::new(&f).expect("frame") }
}

/// A stream on `device` that reopens through `reopen` and pauses `pause` between tries.
fn restarting(device: &Device, serial: &str, wait: Duration, reopen: Reopen<FakeWatch>) -> Resuming<FakeWatch> {
    Resuming::new(device.open().expect("watch"), serial, reopen).waiting(wait).pausing(Duration::from_millis(5))
}

#[test]
fn a_watch_waits_for_a_server_that_answers_after_a_few_failures() {
    let s = serial("slow");
    let device = Device::default();
    *device.label.lock().expect("lock") = "before".into();
    let tries = Arc::new(AtomicUsize::new(0));
    let reopen = {
        let (device, tries) = (device.clone(), tries.clone());
        move |_: &AtomicBool| {
            if tries.fetch_add(1, Ordering::SeqCst) < 3 {
                return Err(DEAD.to_owned());
            }
            *device.label.lock().expect("lock") = "after".into();
            device.open()
        }
    };
    let mut stream = restarting(&device, &s, Duration::from_secs(10), Box::new(reopen));
    device.send(Step::Fail(RESTARTED.into()));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Reset)), "a whole frame after the gap, as a reset");
    assert_eq!((tries.load(Ordering::SeqCst), label(&stream).as_deref()), (4, Some("after")));
    device.send(Step::Diff(json!({"seq": 5})));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Diff(json!({"seq": 5})))), "and it goes on");
}

#[test]
fn a_server_that_never_comes_back_ends_the_watch_at_its_limit() {
    let s = serial("never");
    let device = Device::default();
    let tries = Arc::new(AtomicUsize::new(0));
    let reopen = {
        let tries = tries.clone();
        move |_: &AtomicBool| -> Result<FakeWatch, String> {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(DEAD.to_owned())
        }
    };
    let mut stream = restarting(&device, &s, Duration::from_millis(150), Box::new(reopen));
    device.send(Step::Fail(RESTARTED.into()));
    let began = Instant::now();
    let err = stream.next(Duration::from_secs(1)).expect_err("ended");
    assert!(err.contains("didn't come back after the framework restarted within 150ms") && err.contains("DeadObjectException"), "{err}");
    assert!(tries.load(Ordering::SeqCst) > 1, "tried more than once");
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
}

#[test]
fn a_device_that_is_gone_ends_the_watch_at_the_first_try() {
    let s = serial("gone-device");
    let device = Device::default();
    let tries = Arc::new(AtomicUsize::new(0));
    let reopen = {
        let tries = tries.clone();
        move |_: &AtomicBool| -> Result<FakeWatch, String> {
            tries.fetch_add(1, Ordering::SeqCst);
            Err("not_booted: adb: device 'emulator-5554' not found".to_owned())
        }
    };
    let mut stream = restarting(&device, &s, Duration::from_secs(60), Box::new(reopen));
    device.send(Step::Fail(RESTARTED.into()));
    let err = stream.next(Duration::from_secs(1)).expect_err("ended");
    assert!(err.contains("didn't come back") && err.contains("not found"), "{err}");
    assert_eq!(tries.load(Ordering::SeqCst), 1);
}

#[test]
fn a_cancel_in_the_gap_ends_the_watch_at_once() {
    let s = serial("cancel");
    let device = Device::default();
    let tries = Arc::new(AtomicUsize::new(0));
    let reopen = {
        let tries = tries.clone();
        move |_: &AtomicBool| -> Result<FakeWatch, String> {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(DEAD.to_owned())
        }
    };
    let mut stream = Resuming::new(device.open().expect("watch"), &s, Box::new(reopen)).waiting(Duration::from_secs(600));
    let flag = stream.end_flag().expect("flag");
    device.send(Step::Fail(RESTARTED.into()));
    let feed = std::thread::spawn(move || stream.next(Duration::from_secs(1)));
    while tries.load(Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    flag.store(true, Ordering::SeqCst);
    assert!(feed.join().expect("feed").is_err());
    assert!(began.elapsed() < Duration::from_secs(2), "ended in {:?}, not at the 600 s limit", began.elapsed());
}

#[test]
fn a_window_list_that_is_empty_while_the_framework_comes_up_isnt_the_screen() {
    let s = serial("empty");
    let device = Device::default();
    *device.label.lock().expect("lock") = "before".into();
    let tries = Arc::new(AtomicUsize::new(0));
    let reopen = {
        let (device, tries) = (device.clone(), tries.clone());
        move |_: &AtomicBool| {
            if tries.fetch_add(1, Ordering::SeqCst) < 2 {
                return Ok(empty_watch());
            }
            *device.label.lock().expect("lock") = "after".into();
            device.open()
        }
    };
    let mut stream = restarting(&device, &s, Duration::from_secs(10), Box::new(reopen));
    device.send(Step::Fail(RESTARTED.into()));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Reset)));
    assert_eq!((tries.load(Ordering::SeqCst), label(&stream).as_deref()), (3, Some("after")), "the empty ones were dropped");
}

/// A server that stays healthy but reads no windows (the screen is off) gives its frame at the
/// deadline, not an error.
#[test]
fn a_server_that_keeps_reading_no_windows_gives_its_frame_at_the_deadline() {
    let s = serial("empty-deadline");
    let device = Device::default();
    let reopen = |_: &AtomicBool| Ok(empty_watch());
    let mut stream = restarting(&device, &s, Duration::from_millis(100), Box::new(reopen));
    device.send(Step::Fail(RESTARTED.into()));
    assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Reset)));
    assert!(stream.frame().observe().expect("frame").windows.is_empty(), "the frame is given as it reads");
}

/// Two feeds on one device (two views of it) both recover, and one server starts for both: their
/// reopens take turns in the device's slot, and the second finds the server the first started.
#[test]
fn two_callers_recover_and_start_one_server() {
    static CONNS: crate::observe::Conns<()> = crate::observe::Conns::new(|| false);
    let s = serial("two");
    let dev = s.clone();
    let device = Device::default();
    let (tries, started) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let up = Arc::new(AtomicBool::new(false));
    let stream = || {
        let (opener, tries, started, up, dev) = (device.clone(), tries.clone(), started.clone(), up.clone(), dev.clone());
        let reopen = move |ended: &AtomicBool| {
            reopen_unless_ended(&CONNS, &dev, ended, || {
                if tries.fetch_add(1, Ordering::SeqCst) < 2 {
                    return Err(DEAD.to_owned());
                }
                if !up.swap(true, Ordering::SeqCst) {
                    started.fetch_add(1, Ordering::SeqCst);
                }
                opener.open()
            })
        };
        restarting(&device, &s, Duration::from_secs(10), Box::new(reopen))
    };
    let (mut a, mut b) = (stream(), stream());
    // Each stream's own watch fails with the restart.
    let watches = device.watches.lock().expect("lock").clone();
    for tx in watches {
        let _ = tx.send(Step::Fail(RESTARTED.into()));
    }
    let a = std::thread::spawn(move || a.next(Duration::from_secs(5)));
    let b = std::thread::spawn(move || b.next(Duration::from_secs(5)));
    assert_eq!(a.join().expect("a"), Ok(Some(Change::Reset)));
    assert_eq!(b.join().expect("b"), Ok(Some(Change::Reset)));
    assert_eq!(started.load(Ordering::SeqCst), 1, "one server for both");
}

#[test]
fn a_server_that_doesnt_come_back_ends_the_watch_saying_so() {
    let s = serial("gone");
    let device = Device::default();
    let mut stream = Resuming::new(device.open().expect("watch"), &s, Box::new(|_: &AtomicBool| Err("busy: uiautomator holds it".into())));
    let server = FakeServer { running: true, ..FakeServer::default() };
    released(&s, &server, || Ok(())).expect("handed off");
    device.send(Step::Fail("extract: the UI server closed the connection".into()));
    let err = stream.next(Duration::from_secs(1)).expect_err("ended");
    assert!(err.contains("didn't come back") && err.contains("uiautomator holds it"), "{err}");
}

// ---- Through the API: a feed and a stock observe on one device --------------------------------

/// An Android reader whose watches resume across hand-offs and whose stock path hands the device
/// over, as `AndroidReader`'s do, over a fake device.
struct Handing {
    serial: String,
    device: Device,
    server: Arc<Mutex<Vec<&'static str>>>,
}

struct SharedServer<'a>(&'a Handing);

impl Server for SharedServer<'_> {
    fn running(&self) -> Result<bool, String> {
        Ok(true)
    }

    fn stop(&self) -> Result<bool, String> {
        self.0.server.lock().expect("lock").push("stop");
        self.0.device.send(Step::Fail("extract: the UI server closed the connection".into()));
        Ok(true)
    }

    fn start(&self) -> Result<(), String> {
        self.0.server.lock().expect("lock").push("start");
        *self.0.device.label.lock().expect("lock") = "after".into();
        Ok(())
    }
}

impl Reader for Handing {
    fn observe(&mut self, _: &str, _: Automation) -> Result<Value, String> {
        Ok(frame(1, "native"))
    }

    fn watch(&mut self, _: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        Ok(Box::new(self.device.resuming(&self.serial)))
    }

    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Ok(true)
    }

    fn observe_stock(&mut self, _: &str) -> Result<Value, String> {
        released(&self.serial, &SharedServer(self), || {
            self.server.lock().expect("lock").push("dump");
            let mut f = frame(1, "stock");
            f["source"] = json!("uiautomator");
            Ok(f)
        })
    }

    fn act_stock(&mut self, _: &str, _: &Act) -> Result<Acted, String> {
        released(&self.serial, &SharedServer(self), || {
            self.server.lock().expect("lock").push("input");
            Ok(Acted { accepted: true, offered: Some(false), held: None })
        })
    }
}

/// Polls the feed with `at` until it gives a frame (or 5 s pass).
fn poll(reader: &mut Handing, device: &str, at: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let a = crate::observe::call(reader, Platform::Android, device, "watch", &json!({"cursor": at, "wait_ms": 500})).expect("watch");
        if !a["frames"].as_array().expect("frames").is_empty() || a.get("ended").is_some() || Instant::now() > deadline {
            return a;
        }
    }
}

/// #2114's pin: a stock observe and a stock act on a device whose watch feed runs answer, and the
/// feed keeps streaming after them (a reset to the restarted reader's frame, then its diffs)
/// instead of ending.
#[test]
fn a_watch_feed_keeps_streaming_across_stock_calls() {
    let s = serial("feed");
    let dev = format!("feed-{s}");
    let mut reader = Handing { serial: s, device: Device::default(), server: Arc::default() };
    *reader.device.label.lock().expect("lock") = "before".into();
    let first = crate::observe::call(&mut reader, Platform::Android, &dev, "watch", &json!({})).expect("watch");
    let c0 = first["cursor"].as_str().expect("cursor").to_owned();
    let stock = crate::observe::call(&mut reader, Platform::Android, &dev, "observe", &json!({"backend": "stock"})).expect("stock observe");
    assert_eq!((stock["source"].as_str(), stock["backend_used"].as_str()), (Some("uiautomator"), Some("stock")));
    assert_eq!(*reader.server.lock().expect("lock"), ["stop", "dump", "start"]);
    let reset = poll(&mut reader, &dev, &c0);
    assert!(reset.get("ended").is_none(), "the feed didn't end: {reset}");
    assert_eq!(reset["reset"], true, "{reset}");
    assert_eq!(reset["frames"][0]["windows"][0]["root"]["label"], "after", "{reset}");
    let c1 = reset["cursor"].as_str().expect("cursor").to_owned();
    // A stock act hands over again; the feed resets once more and then streams its diffs.
    let acted = crate::observe::call(
        &mut reader,
        Platform::Android,
        &dev,
        "act",
        &json!({"backend": "stock", "window": 1, "key": "p0", "action": "click"}),
    )
    .expect("stock act");
    assert_eq!((acted["accepted"].as_bool(), acted["via"].as_str()), (Some(true), Some("input")));
    let again = poll(&mut reader, &dev, &c1);
    assert_eq!(again["reset"], true, "{again}");
    let c2 = again["cursor"].as_str().expect("cursor").to_owned();
    let next = Frame::new(&frame(9, "later")).expect("frame");
    let diff = reader_frame(&reader).diff(&next);
    reader.device.send(Step::Diff(serde_json::to_value(&diff).expect("diff")));
    let streamed = poll(&mut reader, &dev, &c2);
    assert!(streamed.get("ended").is_none() && streamed.get("reset").is_none(), "{streamed}");
    assert_eq!(streamed["frames"][0]["frame"], "diff", "{streamed}");
    let stopped = crate::observe::call(&mut reader, Platform::Android, &dev, "watch", &json!({"cursor": c2, "stop": true})).expect("stop");
    assert_eq!(stopped["stopped"], true);
}

/// The frame the latest watch started from (what the feed holds after its reset).
fn reader_frame(reader: &Handing) -> Frame {
    let label = reader.device.label.lock().expect("lock").clone();
    Frame::new(&frame(reader.device.opened() as u64, &label)).expect("frame")
}

// ---- observe_stop against a hand-off (#2114 review) -------------------------------------------

/// A watch whose feed `observe_stop` ended while a hand-off held the device doesn't reopen when the
/// hand-off ends: it ends, and nothing starts the server after the stop.
#[test]
fn a_watch_ended_during_a_hand_off_doesnt_start_the_server_again() {
    let s = serial("ended");
    let device = Device::default();
    let mut stream = device.resuming(&s);
    let flag = stream.end_flag().expect("a resuming watch has an end flag");
    let (stock_go, stock_wait) = channel::<()>();
    let handing = {
        let s = s.clone();
        std::thread::spawn(move || {
            let server = FakeServer { running: true, ..FakeServer::default() };
            released(&s, &server, || stock_wait.recv().map_err(|e| e.to_string())).map(|()| server.log())
        })
    };
    while after(&s, 0, Duration::ZERO).is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    device.send(Step::Fail("extract: the UI server closed the connection".into()));
    let feed = std::thread::spawn(move || {
        let out = stream.next(Duration::from_secs(5));
        (out, stream)
    });
    // observe_stop: the feed ends (its flag set) while the hand-off still runs; then it ends.
    std::thread::sleep(Duration::from_millis(50));
    flag.store(true, Ordering::SeqCst);
    stock_go.send(()).expect("stock");
    assert_eq!(handing.join().expect("thread"), Ok(vec!["running?", "stop", "start"]));
    let (out, _) = feed.join().expect("feed");
    assert_eq!(out, Err("extract: the UI server closed the connection".into()), "ended, not reset");
    assert_eq!(device.opened(), 1, "not watched (or started) again");
}

/// The reopen and `observe_stop`'s stop take turns in the device's slot: a reopen that began
/// before the feed ended finishes its start before the stop runs; one after it starts nothing.
#[test]
fn a_reopen_and_observe_stop_take_turns_in_the_devices_slot() {
    static CONNS: crate::observe::Conns<()> = crate::observe::Conns::new(|| false);
    let dev = serial("slot");
    let ended = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (in_open, opening) = channel::<()>();
    let (finish, finish_wait) = channel::<()>();
    let reopen = {
        let (dev, ended, log) = (dev.clone(), ended.clone(), log.clone());
        std::thread::spawn(move || {
            reopen_unless_ended(&CONNS, &dev, &ended, || {
                in_open.send(()).expect("in");
                finish_wait.recv().expect("finish");
                log.lock().expect("lock").push("start");
                Ok(())
            })
        })
    };
    opening.recv().expect("the reopen holds the slot");
    // observe_stop: the feed ends, then the server stops in the slot, after the reopen's start.
    ended.store(true, Ordering::SeqCst);
    let stop = {
        let (dev, log) = (dev.clone(), log.clone());
        std::thread::spawn(move || CONNS.close_with(&dev, || log.lock().expect("lock").push("stop")))
    };
    std::thread::sleep(Duration::from_millis(50));
    assert!(log.lock().expect("lock").is_empty(), "the stop waits for the reopen's slot");
    finish.send(()).expect("finish");
    assert_eq!(reopen.join().expect("reopen"), Ok(()));
    stop.join().expect("stop");
    assert_eq!(*log.lock().expect("lock"), ["start", "stop"], "the stop comes last");
    // A reopen after the feed ended starts nothing.
    let err = reopen_unless_ended(&CONNS, &dev, &ended, || -> Result<(), String> { panic!("started after the stop") }).expect_err("ended");
    assert!(err.contains("watch ended"), "{err}");
}

/// #4389: the wait for a hand-off covers the server's restart, so it grows with the device's start
/// budget; with the default 20 s limit it is the 60 s it was.
#[test]
fn the_hand_off_wait_follows_the_start_budget() {
    assert_eq!(wait_limit(Duration::from_secs(20)), WAIT_LIMIT);
    assert_eq!(WAIT_LIMIT, Duration::from_secs(60));
    let software = wait_limit(sim_android::apps::SOFTWARE_UI_START);
    assert!(software >= sim_android::apps::SOFTWARE_UI_START + Duration::from_secs(40), "{software:?}");
}
