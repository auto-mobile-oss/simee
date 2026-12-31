//! A fake reader that answers from what a test put in it.

use super::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use sim_core::ui_events::UiEvent;

/// An observe frame of one window whose root's label is `label`, read `seq`.
pub fn frame(seq: u64, label: &str) -> Value {
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e1", "seq": seq,
        "captured_ns": 1, "device_uptime_ms": 2, "source": "uiautomation", "read_ms": 3, "displays": [], "focus": null,
        "windows": [{"id": 1, "kind": "app", "hash": "h", "root": {"key": "k", "label": label, "children": []}}]
    })
}

/// A diff frame from read `seq - 1` to `seq` (its content doesn't matter to the feed).
pub fn diff(seq: u64) -> Value {
    json!({"wire": 1, "frame": "diff", "epoch": "e1", "seq": seq, "base_seq": seq - 1, "windows": {"added": [], "removed": [], "changed": []}})
}

pub enum Step {
    /// A diff and the whole frame after it.
    Diff(Value, Value),
    /// A whole frame that replaced what the stream held.
    Reset(Value),
    /// A transient UI event (#3048).
    Event(UiEvent),
    Fail(String),
}

#[derive(Clone, Default)]
pub struct Fake {
    pub watches: Arc<AtomicUsize>,
    pub stops: Arc<AtomicUsize>,
    pub senders: Arc<Mutex<Vec<Sender<Step>>>>,
    /// What `observe` and `watch` refuse with, when set.
    pub refuse: Arc<Mutex<Option<String>>>,
    /// What `observe` answers instead of `frame(7, "now")`, when set.
    pub screen: Arc<Mutex<Option<Value>>>,
    /// Each action asked: the request frame's JSON.
    pub acted: Arc<Mutex<Vec<Value>>>,
    /// Each call's ask of automation mode: (`observe`, `watch` or `assert`, what).
    pub asserts: Arc<Mutex<Vec<(&'static str, Automation)>>>,
    /// The stock path's reads and actions (#2432): `observe` or the action's request.
    pub stock: Arc<Mutex<Vec<Value>>>,
    /// The frame a watch starts from, instead of `frame(1, "first")`.
    pub first: Arc<Mutex<Option<Value>>>,
    /// The package in front, as `dumpsys` says it, before and after each dump (the same, by default).
    pub front: Arc<Mutex<Vec<Option<String>>>>,
    /// What the stock path's observe answers, instead of a one-window stock `frame(4, "stock")`.
    pub dump: Arc<Mutex<Option<Result<Value, String>>>>,
}

impl Fake {
    /// Sends `step` to the latest watch.
    pub fn send(&self, step: Step) {
        let senders = self.senders.lock().expect("lock");
        senders.last().expect("a watch").send(step).expect("the stream is there");
    }

    pub fn watches(&self) -> usize {
        self.watches.load(Ordering::SeqCst)
    }
}

pub struct FakeStream {
    pub rx: Receiver<Step>,
    pub frame: Frame,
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
pub fn device(tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

pub fn watch(fake: &mut Fake, device: &str, params: Value) -> Value {
    call(fake, Platform::Android, device, "watch", &params).unwrap_or_else(|e| panic!("watch {params}: {e}"))
}

pub fn cursor(answer: &Value) -> String {
    answer["cursor"].as_str().expect("a cursor").to_owned()
}
