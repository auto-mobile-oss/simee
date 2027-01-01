//! Who holds the selected device's lease (#3441, part of #2494): `device_lease {action: status}`
//! polled on a thread of its own, and what a person sees of it.
//!
//! - **No holder**: nothing changes; no notice, input flows.
//! - **This window holds it**: a quiet owner badge.
//! - **Another owner holds it**: a Viewing notice. Input is refused here (the API refuses it too:
//!   the window names no owner) and "Take over" asks first, then sends `device_lease {action:
//!   force}` as this window's owner.
//! - **Observers** the lease has are counted in the notice.
//!
//! [`Notice`] is pure state: the answers go in, the clock is a parameter, and a lease whose
//! `expires_in_s` ran out since the answer landed is no lease. [`Watch`] is the window's side:
//! the polling, the thread and the inbox, as `link_control` does it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Tx, el, row, text};
use serde_json::{Value, json};

use crate::State;

/// The owner name this window takes and forces a lease under.
pub const OWNER: &str = sim_core::device_lease::DESKTOP;

/// How long a force asks for, in seconds.
const FORCE_TTL_S: u64 = 60;

/// How often the selected device's status is read, in milliseconds.
const POLL_MS: u64 = 2000;

/// The lease on a device: who holds it, and how many watch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub owner: String,
    /// Seconds left when the answer was made.
    pub expires_in_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub device: String,
    pub holder: Option<Holder>,
    pub observers: usize,
}

impl Status {
    /// Reads a `device_lease` answer (`status`, `observe`, `acquire`, `force`...). `observers` is
    /// absent from the ones that don't count them: `fallback` stands in.
    pub fn parse(v: &Value, fallback: usize) -> Result<Status, String> {
        let device = v["device"].as_str().ok_or("device_lease: no device in the answer")?.to_owned();
        let holder = match &v["holder"] {
            Value::Null => None,
            h => Some(Holder {
                owner: h["owner"].as_str().filter(|o| !o.is_empty()).ok_or("device_lease: a holder with no owner")?.to_owned(),
                expires_in_s: h["expires_in_s"].as_u64().unwrap_or(0),
            }),
        };
        let observers = v["observers"].as_u64().map_or(fallback, |n| n as usize);
        Ok(Status { device, holder, observers })
    }
}

/// Who has the device, as this window sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    Nobody,
    /// This window's owner.
    Me,
    Other(String),
}

/// The view model: the last status, when it was read, and whether Take over is asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    me: String,
    status: Option<Status>,
    /// The clock (ms) when `status` was read.
    read_ms: u64,
    now_ms: u64,
    confirming: bool,
    /// The last force's failure, shown until the next answer.
    pub error: Option<String>,
}

impl Default for Notice {
    fn default() -> Self {
        Notice::new(OWNER)
    }
}

impl Notice {
    pub fn new(me: &str) -> Notice {
        Notice { me: me.to_owned(), status: None, read_ms: 0, now_ms: 0, confirming: false, error: None }
    }

    /// Moves the clock; an expired lease stops being one, and with it the question.
    pub fn tick(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
        if self.who() == Who::Nobody {
            self.confirming = false;
        }
    }

    /// Takes a status read at `now_ms`.
    pub fn apply(&mut self, status: Status, now_ms: u64) {
        self.status = Some(status);
        self.read_ms = now_ms;
        self.tick(now_ms);
        self.error = None;
    }

    /// The device changed: nothing is known of the new one.
    pub fn reset(&mut self) {
        *self = Notice::new(&self.me.clone());
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn observers(&self) -> usize {
        self.status.as_ref().map_or(0, |s| s.observers)
    }

    /// Whole seconds the holder has left, rounded up; `None` with no holder.
    pub fn remaining_s(&self) -> Option<u64> {
        let h = self.status.as_ref()?.holder.as_ref()?;
        let left_ms = (h.expires_in_s * 1000).saturating_sub(self.now_ms.saturating_sub(self.read_ms));
        (left_ms > 0).then(|| left_ms.div_ceil(1000))
    }

    pub fn who(&self) -> Who {
        let Some(h) = self.status.as_ref().and_then(|s| s.holder.as_ref()) else { return Who::Nobody };
        if self.remaining_s().is_none() {
            return Who::Nobody;
        }
        if h.owner == self.me { Who::Me } else { Who::Other(h.owner.clone()) }
    }

    /// Whether this window's touches and keys may reach the device: not while another owner holds it.
    pub fn allows_input(&self) -> bool {
        !matches!(self.who(), Who::Other(_))
    }

    pub fn confirming(&self) -> bool {
        self.confirming
    }

    /// "Take over": asks first. Only another owner's lease is taken over.
    pub fn ask_take_over(&mut self) {
        self.confirming = matches!(self.who(), Who::Other(_));
    }

    pub fn cancel(&mut self) {
        self.confirming = false;
    }

    /// The confirmation: the `device_lease` parameters that force the lease, once, and only after
    /// [`ask_take_over`](Self::ask_take_over). `None` when nothing was asked or the lease is gone.
    pub fn confirm(&mut self) -> Option<Value> {
        let asked = std::mem::take(&mut self.confirming);
        let status = self.status.as_ref()?;
        (asked && matches!(self.who(), Who::Other(_)))
            .then(|| json!({"device": status.device, "action": "force", "owner": self.me, "ttl_s": FORCE_TTL_S}))
    }

    /// What a refused touch says.
    pub fn refusal(&self) -> Option<String> {
        match self.who() {
            Who::Other(o) => Some(format!("{o} holds this device: input is blocked. Take over to use it")),
            _ => None,
        }
    }
}

// ----- the window's side ------------------------------------------------------------------------

/// An answer from the API's thread.
enum Landed {
    Status(String, Result<Status, String>),
    Forced(String, Result<Status, String>),
}

#[derive(Default)]
pub struct Watch {
    pub notice: Notice,
    pub device: Option<String>,
    /// A read is on its way (or a force: the next read waits for it).
    busy: bool,
    next_ms: u64,
    inbox: Arc<Mutex<Vec<Landed>>>,
}

/// Milliseconds on this process's monotonic clock.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn spawn(s: &State, job: impl FnOnce(&dyn Fn(&Value) -> Result<Value, String>) -> Landed + Send + 'static) {
    let (call, inbox, waker) = (s.api, s.lease.inbox.clone(), s.waker.clone());
    std::thread::spawn(move || {
        let landed = job(&|p| call(&mut sim_api::Session::default(), "device_lease", p));
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push(landed);
        if let Some(w) = waker {
            w();
        }
    });
}

/// Every poll: lands what the thread answered, reads the selected device's status when it's due.
/// Returns whether something on screen changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let now = now_ms();
    let mut changed = false;
    let landed = std::mem::take(&mut *s.lease.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    for l in landed {
        changed = true;
        s.lease.busy = false;
        let (device, forced, answer) = match l {
            Landed::Status(d, a) => (d, false, a),
            Landed::Forced(d, a) => (d, true, a),
        };
        if s.lease.device.as_deref() != Some(device.as_str()) {
            continue;
        }
        match answer {
            Ok(st) => s.lease.notice.apply(st, now),
            // A failed read keeps the last status: a lease that stays held stays blocked.
            Err(e) if forced => s.lease.notice.error = Some(format!("Take over failed: {e}")),
            Err(_) => {}
        }
    }
    let selected = s.selected.clone().filter(|_| !s.offline);
    if s.lease.device != selected {
        s.lease.device = selected;
        s.lease.notice.reset();
        s.lease.busy = false;
        s.lease.next_ms = 0;
        changed = true;
    }
    let before = s.lease.notice.who();
    s.lease.notice.tick(now);
    changed |= s.lease.notice.who() != before;
    if let Some(device) = s.lease.device.clone() {
        if !s.lease.busy && now >= s.lease.next_ms {
            s.lease.busy = true;
            s.lease.next_ms = now + POLL_MS;
            let p = json!({"device": device, "action": "status"});
            let observers = s.lease.notice.observers();
            spawn(s, move |call| Landed::Status(device, call(&p).and_then(|v| Status::parse(&v, observers))));
        }
        let wait = s.lease.notice.remaining_s().map_or(POLL_MS, |r| (r * 1000).min(POLL_MS));
        tx.wake_after(Duration::from_millis(wait.max(250)));
    }
    changed
}

/// Take over, confirmed: forces the lease as this window's owner.
fn force(s: &mut State) {
    let Some(p) = s.lease.notice.confirm() else { return };
    let Some(device) = s.lease.device.clone() else { return };
    s.lease.busy = true;
    let observers = s.lease.notice.observers();
    spawn(s, move |call| Landed::Forced(device, call(&p).and_then(|v| Status::parse(&v, observers))));
}

/// Whether the window's input may reach the device now; a refusal says why on the status line.
pub fn allow_input(s: &State) -> bool {
    s.lease.notice.allows_input()
}

// ----- view -------------------------------------------------------------------------------------

/// `root` with the notice pinned over the top of the window, when there is one to show.
pub fn over(root: El, s: &State) -> El {
    let t = tok::theme(s.dark);
    match banner(&s.lease.notice, t) {
        Some(b) => root.child(b),
        None => root,
    }
}

fn button(key: &'static str, label: &str, primary: bool, t: Theme, on: fn(&mut State)) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .h(26.0)
        .px(10.0)
        .center_y()
        .radius(crate::host_look::control_radius())
        .fill(if primary { tok::accent(0, true) } else { t.control_off })
        .on_press(on)
        .child(text(label.to_owned()).font(type_::LABEL).color(if primary { Color::WHITE } else { t.text }))
}

fn observers_text(n: usize) -> Option<String> {
    (n > 0).then(|| format!("{n} observer{} watching", if n == 1 { "" } else { "s" }))
}

fn banner(n: &Notice, t: Theme) -> Option<El> {
    let bar = |key: &'static str, role: &'static str, label: String| {
        row()
            .key(key)
            .role(role)
            .label(label)
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .padding(8.0)
            .gap(10.0)
            .center_y()
            .fill(t.card)
            .border(1.0, t.card_border)
    };
    match n.who() {
        Who::Nobody => None,
        Who::Me => {
            let mut line = format!("Held by this window ({})", n.me);
            if let Some(o) = observers_text(n.observers()) {
                line = format!("{line} · {o}");
            }
            Some(
                el().key("lease-owner")
                    .role("status")
                    .label(line.clone())
                    .pin(None, Some(0.0), Some(8.0), None)
                    .padding(6.0)
                    .child(text(line).key("lease-owner-text").font(type_::LABEL).color(t.text_secondary)),
            )
        }
        Who::Other(owner) => {
            let left = n.remaining_s().map(|r| format!(" · {r}s left")).unwrap_or_default();
            let mut line = format!("Viewing: {owner} holds this device{left}. Input is blocked");
            if let Some(o) = observers_text(n.observers()) {
                line = format!("{line} · {o}");
            }
            let mut b = bar("lease-viewing", "status", line.clone())
                .child(text(line).key("lease-viewing-text").font(type_::BODY).color(t.text).wrap().grow(1.0).min_w(0.0));
            if n.confirming() {
                b = b
                    .child(text(format!("Take over from {owner}?")).key("lease-confirm-text").font(type_::LABEL).color(t.text))
                    .child(button("lease-cancel", "Cancel", false, t, |s| s.lease.notice.cancel()))
                    .child(button("lease-confirm", "Take over", true, t, force));
            } else {
                b = b.child(button("lease-take-over", "Take over", false, t, |s| s.lease.notice.ask_take_over()));
            }
            if let Some(e) = &n.error {
                b = b.child(text(e.clone()).key("lease-error").font(type_::LABEL).color(tok::accent(3, true)));
            }
            Some(b.radius(radius::MD))
        }
    }
}

// ----- scenes -----------------------------------------------------------------------------------

fn demo(s: &mut State, owner: Option<&str>, observers: usize) {
    crate::resources::scene(s);
    s.selected = Some("pixel_tablet".into());
    s.lease.device = s.selected.clone();
    let holder = owner.map(|o| Holder { owner: o.into(), expires_in_s: 42 });
    s.lease.notice.apply(Status { device: "pixel_tablet".into(), holder, observers }, 0);
}

fn viewing(s: &mut State) {
    demo(s, Some("ci-runner"), 0);
}

fn viewing_observers(s: &mut State) {
    demo(s, Some("ci-runner"), 2);
}

fn confirm(s: &mut State) {
    viewing(s);
    s.lease.notice.ask_take_over();
}

fn mine(s: &mut State) {
    demo(s, Some(OWNER), 1);
}

fn free(s: &mut State) {
    demo(s, None, 0);
}

/// The lease notice's headless scenes.
pub static SCENES: &[crate::Scene] = &[
    ("lease-confirm", confirm),
    ("lease-free", free),
    ("lease-mine", mine),
    ("lease-viewing", viewing),
    ("lease-viewing-observers", viewing_observers),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn status(owner: Option<&str>, secs: u64, observers: usize) -> Status {
        Status { device: "d".into(), holder: owner.map(|o| Holder { owner: o.into(), expires_in_s: secs }), observers }
    }

    fn notice(owner: Option<&str>) -> Notice {
        let mut n = Notice::new("me");
        n.apply(status(owner, 30, 0), 1000);
        n
    }

    #[test]
    fn lease_notice_parses_the_api_shapes() {
        let held = json!({"device": "d", "action": "status", "held": true,
            "holder": {"owner": "alice", "expires_in_s": 30, "persist": false}, "observers": 2, "observing": false});
        assert_eq!(Status::parse(&held, 0), Ok(status(Some("alice"), 30, 2)));
        let free = json!({"device": "d", "action": "status", "held": false, "holder": null, "observers": 0});
        assert_eq!(Status::parse(&free, 0), Ok(status(None, 0, 0)));
        // A force's answer counts no observers: the last count stands.
        let forced = json!({"device": "d", "action": "force", "held": true, "holder": {"owner": "me", "expires_in_s": 60, "persist": true}, "previous": null});
        assert_eq!(Status::parse(&forced, 3), Ok(status(Some("me"), 60, 3)));
        assert!(Status::parse(&json!({"holder": null}), 0).is_err());
        assert!(Status::parse(&json!({"device": "d", "holder": {"expires_in_s": 1}}), 0).is_err());
    }

    #[test]
    fn lease_notice_who_holds() {
        assert_eq!(notice(None).who(), Who::Nobody);
        assert_eq!(notice(Some("me")).who(), Who::Me);
        assert_eq!(notice(Some("alice")).who(), Who::Other("alice".into()));
        assert_eq!(Notice::new("me").who(), Who::Nobody, "before the first answer");
    }

    #[test]
    fn lease_notice_refuses_input_while_another_owner_holds() {
        assert!(notice(None).allows_input());
        assert!(notice(Some("me")).allows_input());
        let n = notice(Some("alice"));
        assert!(!n.allows_input());
        assert!(n.refusal().is_some_and(|m| m.contains("alice")));
        assert_eq!(notice(Some("me")).refusal(), None);
    }

    #[test]
    fn lease_notice_take_over_asks_first_then_forces() {
        let mut n = notice(Some("alice"));
        assert_eq!(n.confirm(), None, "nothing asked yet: nothing sent");
        n.ask_take_over();
        assert!(n.confirming());
        n.cancel();
        assert_eq!(n.confirm(), None, "canceled");
        n.ask_take_over();
        assert_eq!(n.confirm(), Some(json!({"device": "d", "action": "force", "owner": "me", "ttl_s": 60})));
        assert_eq!(n.confirm(), None, "once");
    }

    #[test]
    fn lease_notice_only_takes_over_another_owners_lease() {
        for owner in [None, Some("me")] {
            let mut n = notice(owner);
            n.ask_take_over();
            assert!(!n.confirming());
            assert_eq!(n.confirm(), None);
        }
    }

    #[test]
    fn lease_notice_clears_when_the_lease_expires() {
        let mut n = notice(Some("alice"));
        n.ask_take_over();
        n.tick(1000 + 29_000);
        assert_eq!((n.who(), n.remaining_s()), (Who::Other("alice".into()), Some(1)));
        n.tick(1000 + 30_000);
        assert_eq!((n.who(), n.remaining_s()), (Who::Nobody, None));
        assert!(n.allows_input());
        assert!(!n.confirming(), "the question goes with the lease");
        assert_eq!(n.confirm(), None);
    }

    #[test]
    fn lease_notice_a_new_answer_replaces_the_old() {
        let mut n = notice(Some("alice"));
        n.apply(status(Some("me"), 60, 1), 5000);
        assert_eq!((n.who(), n.observers()), (Who::Me, 1));
        n.reset();
        assert_eq!((n.who(), n.status()), (Who::Nobody, None));
    }

    #[test]
    fn lease_notice_banner_per_holder() {
        let t = tok::theme(true);
        assert!(banner(&notice(None), t).is_none(), "no holder: nothing changes");
        assert!(banner(&notice(Some("me")), t).is_some());
        assert!(banner(&notice(Some("alice")), t).is_some());
        assert_eq!(observers_text(0), None);
        assert_eq!(observers_text(1).as_deref(), Some("1 observer watching"));
        assert_eq!(observers_text(2).as_deref(), Some("2 observers watching"));
    }

    mod scenes {
        use super::*;
        use rune::{Env, Runtime};
        use std::sync::Mutex;

        static SENT: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

        fn api(_: &mut sim_api::Session, method: &str, p: &Value) -> Result<Value, String> {
            SENT.lock().unwrap().push((method.to_owned(), p.clone()));
            Ok(json!({"device": "pixel_tablet", "action": "force", "held": true,
                "holder": {"owner": OWNER, "expires_in_s": 60, "persist": true}, "previous": {"owner": "ci-runner"}}))
        }

        fn runtime(scene: fn(&mut State)) -> Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            s.api = api;
            let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 900.0), Env::new(true, 2.0));
            rt.frame(0.0);
            rt
        }

        fn press(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        }

        #[test]
        fn lease_notice_every_holder_state_renders_its_scene() {
            type Case<'a> = (fn(&mut State), &'a [&'a str], &'a [&'a str]);
            let keys: [Case; 5] = [
                (free, &[], &["lease-owner", "lease-viewing", "lease-take-over"]),
                (mine, &["lease-owner", "lease-owner-text"], &["lease-viewing"]),
                (viewing, &["lease-viewing", "lease-viewing-text", "lease-take-over"], &["lease-owner", "lease-confirm"]),
                (viewing_observers, &["lease-viewing", "lease-take-over"], &["lease-owner"]),
                (confirm, &["lease-viewing", "lease-confirm-text", "lease-confirm", "lease-cancel"], &["lease-take-over"]),
            ];
            for (scene, on, off) in keys {
                let rt = runtime(scene);
                for k in on {
                    assert!(rt.find(k).is_some(), "{k} is shown");
                }
                for k in off {
                    assert!(rt.find(k).is_none(), "{k} is not shown");
                }
            }
        }

        #[test]
        fn lease_notice_blocks_the_windows_input() {
            assert!(!allow_input(&runtime(viewing).state));
            assert!(!allow_input(&runtime(confirm).state));
            for scene in [free, mine] {
                assert!(allow_input(&runtime(scene).state));
            }
            let mut rt = runtime(viewing);
            rt.state.lease.notice.tick(60_000);
            assert!(allow_input(&rt.state), "the lease expired");
        }

        #[test]
        fn lease_notice_take_over_asks_before_it_sends_force() {
            let mut rt = runtime(viewing);
            SENT.lock().unwrap().clear();
            press(&mut rt, "lease-take-over");
            assert!(rt.find("lease-confirm").is_some() && rt.state.lease.notice.confirming());
            std::thread::sleep(Duration::from_millis(100));
            assert!(SENT.lock().unwrap().is_empty(), "asking sends nothing");
            press(&mut rt, "lease-cancel");
            assert!(rt.find("lease-take-over").is_some() && !rt.state.lease.notice.confirming());
            press(&mut rt, "lease-take-over");
            press(&mut rt, "lease-confirm");
            for _ in 0..200 {
                if !SENT.lock().unwrap().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let sent = SENT.lock().unwrap().clone();
            assert_eq!(
                sent,
                [("device_lease".to_owned(), json!({"device": "pixel_tablet", "action": "force", "owner": OWNER, "ttl_s": 60}))]
            );
        }
    }
}
