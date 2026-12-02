//! The toolbar's Share control (#266): publish the selected device's screen over WHIP and hand
//! viewers the WHEP URL. It is offered on every running device of both platforms and every form
//! factor (iOS and Android; an iOS device only where the simulator service runs, macOS), because
//! `stream_start` streams any booted device's main display.
//!
//! A press on the button opens a popover under it: the WHIP URL to publish to (MediaMTX on this
//! host by default, `http://127.0.0.1:8889/<device>/whip`), **Start sharing**, and once live the
//! WHEP URL with a copy button, the stream's rate, and **Stop sharing**. Everything goes through
//! the API's `stream_start`, `stream_status` and `stream_stop` (docs/streaming.md, "The desktop's
//! Share control"), never a desktop-only path.
//!
//! Per device the control is a small state machine, [`Phase`]:
//!
//! ```text
//! Idle ─start─▶ Starting ─ok─▶ Live(url) ─stop─▶ Stopping ─ok─▶ Idle
//!                  │              │                  └─err─▶ Live (with the refusal)
//!                  └─err─▶ Failed(why) ◀─ended / lease gone
//! ```
//!
//! A stream lives in the process that started it, here the window's, and its 30 s lease is renewed
//! by `stream_status`: while a stream is live a thread of its own asks every third of the lease
//! (the CLI's `stream watch` does the same), so a window that draws nothing still keeps it, and a
//! stream that ended on its own comes back as `Failed` with the API's reason.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{Theme, radius, type_};
use rune::{Color, El, TextEdit, Tx, col, row, text};
use serde_json::{Value, json};
use sim_core::device::{DeviceInfo, DeviceState};

use crate::{Action, State, icons};

/// The toolbar button's key; the popover anchors to it.
pub const KEY: &str = "share-button";
/// The popover's key.
pub const POPOVER: &str = "share-popover";

/// A stream the API reported running.
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub stream_id: String,
    pub whip_url: String,
    /// Where viewers play it; `None` when the WHIP URL doesn't end in `/whip`
    /// (`sim_core::whep::whep_url`), so the player's URL isn't known.
    pub whep_url: Option<String>,
    /// How often to renew the lease: a third of `lease_ttl_s`.
    pub renew: Duration,
    /// The latest `stream_status` rates.
    pub fps: Option<f64>,
    pub bitrate_bps: Option<f64>,
    /// The last refusal while live (a failed renewal or stop), shown until the next answer.
    pub note: Option<String>,
}

impl Live {
    /// From a `stream_start` result; `whip_url` is what was asked for (the result doesn't echo it).
    fn from_start(v: &Value, whip_url: &str) -> Result<Live, String> {
        let stream_id = v["stream_id"].as_str().ok_or("stream_start answered without a stream_id")?.to_string();
        let ttl = v["lease_ttl_s"].as_u64().unwrap_or(30).max(3);
        Ok(Live {
            stream_id,
            whip_url: whip_url.to_string(),
            whep_url: v["whep_url"].as_str().map(str::to_string),
            renew: Duration::from_secs(ttl / 3),
            fps: None,
            bitrate_bps: None,
            note: None,
        })
    }
}

/// One device's Share control.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Idle,
    /// `stream_start` is running (it returns once the first frame is out and WHIP is connected,
    /// at most 40 s).
    Starting {
        whip_url: String,
    },
    Live(Live),
    Stopping(Live),
    /// The start was refused, or the stream ended on its own: the API's reason.
    Failed(String),
}

impl Phase {
    /// Start sharing to `whip_url`: from `Idle` or `Failed` only. The URL to call `stream_start`
    /// with, or `None` when nothing should be called (already starting or live, or no URL).
    pub fn start(&mut self, whip_url: &str) -> Option<String> {
        if !matches!(self, Phase::Idle | Phase::Failed(_)) {
            return None;
        }
        let url = whip_url.trim();
        if url.is_empty() {
            *self = Phase::Failed("Give the WHIP URL to publish to (a MediaMTX path ends in /whip)".into());
            return None;
        }
        *self = Phase::Starting { whip_url: url.to_string() };
        Some(url.to_string())
    }

    /// `stream_start` answered.
    pub fn started(&mut self, r: Result<Value, String>) {
        let Phase::Starting { whip_url } = self else { return };
        *self = match r.and_then(|v| Live::from_start(&v, whip_url)) {
            Ok(live) => Phase::Live(live),
            Err(why) => Phase::Failed(why),
        };
    }

    /// A `stream_status` for `id` answered (the lease renewer's).
    pub fn status(&mut self, id: &str, r: Result<Value, String>) {
        let Phase::Live(live) = self else { return };
        if live.stream_id != id {
            return;
        }
        match r {
            Ok(v) if v["state"] == "ended" => {
                let why = v["reason"].as_str().unwrap_or("no reason given");
                *self = Phase::Failed(format!("The stream ended: {why}"));
            }
            Ok(v) => {
                live.fps = v["stats"]["fps"].as_f64();
                live.bitrate_bps = v["stats"]["bitrate_bps"].as_f64();
                if let Some(w) = v["whep_url"].as_str() {
                    live.whep_url = Some(w.to_string());
                }
                live.note = None;
            }
            Err(why) if gone(&why) => *self = Phase::Failed(format!("The stream ended: {why}")),
            Err(why) => live.note = Some(format!("Couldn't renew the stream's lease: {why}")),
        }
    }

    /// Stop sharing: from `Live` only. The stream to call `stream_stop` for.
    pub fn stop(&mut self) -> Option<String> {
        let Phase::Live(live) = self else { return None };
        let id = live.stream_id.clone();
        *self = Phase::Stopping(live.clone());
        Some(id)
    }

    /// `stream_stop` for `id` answered. A stream the API no longer has is stopped too.
    pub fn stopped(&mut self, id: &str, r: Result<Value, String>) {
        let Phase::Stopping(live) = self else { return };
        if live.stream_id != id {
            return;
        }
        *self = match r {
            Ok(_) => Phase::Idle,
            Err(why) if gone(&why) => Phase::Idle,
            Err(why) => Phase::Live(Live { note: Some(format!("Couldn't stop: {why}")), ..live.clone() }),
        };
    }

    /// The running stream whose lease wants renewing, and how often.
    fn renewing(&self) -> Option<(&str, Duration)> {
        match self {
            Phase::Live(l) => Some((&l.stream_id, l.renew)),
            _ => None,
        }
    }
}

/// The API's answer for a stream it doesn't have (stopped, or its lease lapsed).
fn gone(why: &str) -> bool {
    why.starts_with("no stream `")
}

/// Whether `d` gets the control: any running device, iOS or Android, every form factor.
pub fn offered(d: &DeviceInfo) -> bool {
    d.state == DeviceState::Booted
}

/// The WHIP URL offered before one is typed: a MediaMTX on this host (its WebRTC port, 8889) at a
/// path named after the device (`iPhone 17 Pro` → `iphone-17-pro`).
pub fn default_whip_url(name: &str) -> String {
    let mut path = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            path.push(c);
        } else if !path.is_empty() && !path.ends_with('-') {
            path.push('-');
        }
    }
    let path = path.trim_end_matches('-');
    format!("http://127.0.0.1:8889/{}/whip", if path.is_empty() { "simee" } else { path })
}

/// What came back from the API, for the UI thread to apply ([`poll`]).
#[derive(Debug)]
pub enum Landed {
    Started(String, Result<Value, String>),
    Status(String, String, Result<Value, String>),
    Stopped(String, String, Result<Value, String>),
}

/// The calls [`Op`]s and the renewer make, run against any method table: the window's, or a
/// test's fake.
pub fn run_start(call: &dyn Fn(&str, &Value) -> Result<Value, String>, device: &str, whip_url: &str) -> Landed {
    Landed::Started(device.to_string(), call("stream_start", &json!({"device": device, "whip_url": whip_url})))
}

pub fn run_status(call: &dyn Fn(&str, &Value) -> Result<Value, String>, device: &str, id: &str) -> Landed {
    Landed::Status(device.to_string(), id.to_string(), call("stream_status", &json!({"stream_id": id})))
}

pub fn run_stop(call: &dyn Fn(&str, &Value) -> Result<Value, String>, device: &str, id: &str) -> Landed {
    Landed::Stopped(device.to_string(), id.to_string(), call("stream_stop", &json!({"stream_id": id})))
}

/// Applies `l` to the devices' phases.
pub fn apply(phases: &mut HashMap<String, Phase>, l: Landed) {
    match l {
        Landed::Started(d, r) => phases.entry(d).or_default().started(r),
        Landed::Status(d, id, r) => phases.entry(d).or_default().status(&id, r),
        Landed::Stopped(d, id, r) => phases.entry(d).or_default().stopped(&id, r),
    }
}

/// The Share control's state for every device the window has shared.
#[derive(Default)]
pub struct Shares {
    pub phases: HashMap<String, Phase>,
    /// The device whose popover is open.
    pub popover: Option<String>,
    /// The popover's WHIP URL field.
    pub url: TextEdit,
    /// Each device's last WHIP URL, so reopening the popover offers it again.
    urls: HashMap<String, String>,
    /// Each running renewer's stop flag, by stream id.
    renewers: HashMap<String, Arc<AtomicBool>>,
    inbox: Arc<Mutex<Vec<Landed>>>,
}

impl Shares {
    /// `device`'s phase (`Idle` when it never shared).
    pub fn phase(&self, device: &str) -> Phase {
        self.phases.get(device).cloned().unwrap_or_default()
    }
}

/// What the Share control does.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Open (or close) the popover on the device.
    Popover(String),
    /// Start sharing the device to the popover's WHIP URL.
    Start(String),
    Stop(String),
}

/// The toolbar button for `phase`: its label (also the tooltip), and whether it shows as on.
pub fn button(phase: &Phase) -> (String, bool) {
    match phase {
        Phase::Idle => ("Share screen over WebRTC (WHIP)".into(), false),
        Phase::Starting { .. } => ("Share: starting…".into(), false),
        Phase::Live(l) => (format!("Sharing live: {}", l.whep_url.as_deref().unwrap_or(&l.whip_url)), true),
        Phase::Stopping(_) => ("Share: stopping…".into(), true),
        Phase::Failed(why) => (format!("Share screen; the last try failed: {why}"), false),
    }
}

/// Runs `op`: calls on threads of their own in a live window; headless scenes and tests change
/// the state only (they have no API to call).
pub fn perform(s: &mut State, op: Op) {
    match op {
        Op::Popover(device) => {
            if s.shares.popover.as_deref() == Some(device.as_str()) {
                s.shares.popover = None;
                return;
            }
            let name = s.devices.iter().find(|d| d.udid == device).map_or_else(|| device.clone(), crate::list::display_name);
            let url = s.shares.urls.get(&device).cloned().unwrap_or_else(|| default_whip_url(&name));
            s.shares.url = TextEdit::new(url);
            s.shares.popover = Some(device);
        }
        Op::Start(device) => {
            let typed = s.shares.url.text.clone();
            let Some(url) = s.shares.phases.entry(device.clone()).or_default().start(&typed) else { return };
            s.shares.urls.insert(device.clone(), url.clone());
            spawn(s, move |call| run_start(call, &device, &url));
        }
        Op::Stop(device) => {
            let Some(id) = s.shares.phases.entry(device.clone()).or_default().stop() else { return };
            if let Some(flag) = s.shares.renewers.remove(&id) {
                flag.store(true, Ordering::Relaxed);
            }
            spawn(s, move |call| run_stop(call, &device, &id));
        }
    }
}

type ApiFn<'a> = &'a dyn Fn(&str, &Value) -> Result<Value, String>;

fn spawn(s: &mut State, job: impl FnOnce(ApiFn<'_>) -> Landed + Send + 'static) {
    if s.offline {
        return;
    }
    let (call, inbox, waker) = (s.api, s.shares.inbox.clone(), s.waker.clone());
    std::thread::spawn(move || {
        let landed = job(&|method, p| call(&mut sim_api::Session::default(), method, p));
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push(landed);
        if let Some(w) = waker {
            w();
        }
    });
}

/// Renews `id`'s lease every `every` until `stop` is set or the API says the stream is over,
/// pushing each answer to `inbox` (then `wake`).
pub fn renew(
    call: impl Fn(&str, &Value) -> Result<Value, String>,
    device: &str,
    id: &str,
    every: Duration,
    stop: &AtomicBool,
    inbox: &Mutex<Vec<Landed>>,
    wake: &dyn Fn(),
) {
    const STEP: Duration = Duration::from_millis(100);
    loop {
        let mut waited = Duration::ZERO;
        while waited < every {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(STEP.min(every - waited));
            waited += STEP;
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let landed = run_status(&call, device, id);
        let over = match &landed {
            Landed::Status(_, _, Ok(v)) => v["state"] == "ended",
            Landed::Status(_, _, Err(why)) => gone(why),
            _ => false,
        };
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push(landed);
        wake();
        if over {
            return;
        }
    }
}

/// Applies what the API answered and starts a renewer for each stream that went live; whether
/// anything changed.
pub fn poll(s: &mut State) -> bool {
    let landed = std::mem::take(&mut *s.shares.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    let changed = !landed.is_empty();
    for l in landed {
        apply(&mut s.shares.phases, l);
    }
    if changed {
        // A renewer per live stream; the ones whose stream isn't live any more stop.
        let live: Vec<(String, String, Duration)> =
            s.shares.phases.iter().filter_map(|(d, p)| p.renewing().map(|(id, every)| (d.clone(), id.to_string(), every))).collect();
        s.shares.renewers.retain(|id, flag| {
            let keep = live.iter().any(|(_, l, _)| l == id);
            if !keep {
                flag.store(true, Ordering::Relaxed);
            }
            keep
        });
        for (device, id, every) in live {
            if s.offline || s.shares.renewers.contains_key(&id) {
                continue;
            }
            let flag = Arc::new(AtomicBool::new(false));
            s.shares.renewers.insert(id.clone(), flag.clone());
            let (call, inbox, waker) = (s.api, s.shares.inbox.clone(), s.waker.clone());
            std::thread::spawn(move || {
                let wake = || {
                    if let Some(w) = &waker {
                        w();
                    }
                };
                renew(|m, p| call(&mut sim_api::Session::default(), m, p), &device, &id, every, &flag, &inbox, &wake);
            });
        }
    }
    changed
}

/// A rate as the popover shows it: `30 fps · 2.4 Mbit/s`.
pub fn rate(fps: Option<f64>, bitrate_bps: Option<f64>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(f) = fps {
        parts.push(format!("{f:.0} fps"));
    }
    if let Some(b) = bitrate_bps {
        parts.push(if b >= 1_000_000.0 { format!("{:.1} Mbit/s", b / 1_000_000.0) } else { format!("{:.0} kbit/s", b / 1000.0) });
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The popover under the Share button while it's open.
pub fn popover(s: &State, t: Theme) -> Option<El> {
    let device = s.shares.popover.as_deref()?;
    let d = s.devices.iter().find(|d| d.udid == device).filter(|d| offered(d))?;
    let name = crate::list::display_name(d);
    let error = rune::tok::accent(2, s.dark);
    let note = |key: &str, line: &str| text(line.to_owned()).key(key.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap();
    let mut c = col()
        .key(POPOVER)
        .role("dialog")
        .label(format!("Share {name}"))
        .anchored(KEY, rune::Side::Bottom, rune::Align::End, 4.0)
        .modal(true, |s: &mut State| s.shares.popover = None)
        .w(360.0)
        .padding(12.0)
        .gap(8.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
        .child(text(format!("Share {name}")).key("share-title").font(type_::BODY).color(t.text));
    let dev = device.to_string();
    match s.shares.phase(device) {
        phase @ (Phase::Idle | Phase::Failed(_)) => {
            c = c.child(note("share-what", "Publishes the screen as H.264 over WHIP to a media server; viewers play it over WHEP.")).child(
                rune::text_input(&s.shares.url, type_::MONO_CAPTION)
                    .key("share-url")
                    .label("WHIP URL")
                    .placeholder("http://127.0.0.1:8889/<path>/whip", t.text_secondary)
                    .single_line()
                    .color(t.text)
                    .w_full()
                    .h(24.0)
                    .px(4.0)
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .on_edit(|s: &mut State| &mut s.shares.url),
            );
            if let Phase::Failed(why) = phase {
                c = c.child(text(why.clone()).key("share-error").label(why).font(type_::LABEL).color(error).wrap());
            }
            c = c.child(crate::debug::icon_button("share-start", &icons::SHARE, "Start sharing", true, t, move |s: &mut State| {
                s.actions.push(Action::Share(Op::Start(dev.clone())))
            }));
        }
        Phase::Starting { whip_url } => {
            c = c.child(note(
                "share-starting",
                &format!("Starting: waiting for the first frame and the WHIP connection to {whip_url} (up to 40 s)…"),
            ));
        }
        Phase::Stopping(_) => c = c.child(note("share-stopping", "Stopping: ending the stream and deleting its WHIP resource…")),
        Phase::Live(l) => {
            let red = crate::hud::jank_color(Some(sim_core::frames::Jank::Bad));
            let mut live = row()
                .key("share-live")
                .gap(6.0)
                .center_y()
                .child(rune::icon(&icons::RECORD_DOT, 12.0).color(red))
                .child(text("Live".to_owned()).font(type_::LABEL).color(t.text));
            if let Some(r) = rate(l.fps, l.bitrate_bps) {
                live = live.child(text(r).key("share-rate").font(type_::LABEL).color(t.text_secondary));
            }
            c = c.child(live);
            match &l.whep_url {
                Some(whep) => {
                    let copied = whep.clone();
                    c = c.child(note("share-viewers", "Viewers play it at (WHEP):")).child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(whep.clone())
                                    .key("share-whep-url")
                                    .label(whep.clone())
                                    .font(type_::MONO_CAPTION)
                                    .color(t.text)
                                    .wrap()
                                    .min_w(0.0)
                                    .grow(1.0),
                            )
                            .child(
                                row()
                                    .key("share-copy")
                                    .role("button")
                                    .label("Copy the WHEP URL")
                                    .help("Copy the WHEP URL to the clipboard".to_owned())
                                    .size(24.0, 24.0)
                                    .center()
                                    .radius(radius::SM)
                                    .fill(t.control_off)
                                    .hover(t.hover)
                                    .on_press_tx(move |_: &mut State, tx: &mut Tx| tx.copy(copied.clone()))
                                    .child(rune::icon(&icons::COPY, 14.0).color(t.text)),
                            ),
                    );
                }
                None => {
                    let line = format!(
                        "Publishing to {}. Its path doesn't end in /whip, so the player's URL isn't known: give viewers your server's WHEP URL.",
                        l.whip_url
                    );
                    c = c.child(note("share-no-whep", &line));
                }
            }
            if let Some(n) = &l.note {
                c = c.child(text(n.clone()).key("share-error").label(n.clone()).font(type_::LABEL).color(error).wrap());
            }
            c = c.child(crate::debug::icon_button("share-stop", &icons::STOP, "Stop sharing", true, t, move |s: &mut State| {
                s.actions.push(Action::Share(Op::Stop(dev.clone())))
            }));
        }
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const WHIP: &str = "http://127.0.0.1:8889/iphone-17/whip";
    const WHEP: &str = "http://127.0.0.1:8889/iphone-17/whep";

    /// A fake method table: answers each method from `answers` (in order per method) and logs
    /// every call.
    struct FakeApi {
        answers: RefCell<HashMap<&'static str, Vec<Result<Value, String>>>>,
        log: RefCell<Vec<(String, Value)>>,
    }

    impl FakeApi {
        fn new(answers: Vec<(&'static str, Result<Value, String>)>) -> FakeApi {
            let mut by: HashMap<&'static str, Vec<Result<Value, String>>> = HashMap::new();
            for (m, a) in answers {
                by.entry(m).or_default().push(a);
            }
            FakeApi { answers: RefCell::new(by), log: RefCell::default() }
        }

        fn call(&self, method: &str, p: &Value) -> Result<Value, String> {
            self.log.borrow_mut().push((method.to_string(), p.clone()));
            let mut a = self.answers.borrow_mut();
            let queue = a.get_mut(method).unwrap_or_else(|| panic!("unexpected call {method}"));
            assert!(!queue.is_empty(), "no answer left for {method}");
            queue.remove(0)
        }

        fn methods(&self) -> Vec<String> {
            self.log.borrow().iter().map(|(m, _)| m.clone()).collect()
        }
    }

    fn started() -> Value {
        json!({"stream_id": "stream-1", "whip_resource": format!("{WHIP}/session-0"), "lease_ttl_s": 30, "device": "A1", "whep_url": WHEP})
    }

    fn running(fps: f64, bps: f64) -> Value {
        json!({"stream_id": "stream-1", "state": "running", "whep_url": WHEP, "stats": {"fps": fps, "bitrate_bps": bps}})
    }

    #[test]
    fn idle_starting_live_stopping_idle_through_the_api() {
        let api = FakeApi::new(vec![
            ("stream_start", Ok(started())),
            ("stream_status", Ok(running(29.6, 2_412_000.0))),
            ("stream_stop", Ok(json!({"stream_id": "stream-1", "state": "ended", "deleted": true}))),
        ]);
        let call = |m: &str, p: &Value| api.call(m, p);
        let mut phases = HashMap::new();
        let phase = phases.entry("A1".to_string()).or_insert_with(Phase::default);
        assert_eq!(*phase, Phase::Idle);
        let url = phase.start(&format!("  {WHIP} ")).expect("idle starts");
        assert_eq!(url, WHIP, "the URL is trimmed where it enters");
        assert_eq!(*phase, Phase::Starting { whip_url: WHIP.into() });
        assert_eq!(phase.start(WHIP), None, "a second start while starting calls nothing");
        apply(&mut phases, run_start(&call, "A1", &url));
        let Phase::Live(live) = phases["A1"].clone() else { panic!("live: {:?}", phases["A1"]) };
        assert_eq!((live.stream_id.as_str(), live.whep_url.as_deref()), ("stream-1", Some(WHEP)));
        assert_eq!(live.renew, Duration::from_secs(10), "a third of the lease");
        assert_eq!(button(&phases["A1"]), (format!("Sharing live: {WHEP}"), true));

        apply(&mut phases, run_status(&call, "A1", "stream-1"));
        let Phase::Live(live) = phases["A1"].clone() else { panic!() };
        assert_eq!(rate(live.fps, live.bitrate_bps).as_deref(), Some("30 fps · 2.4 Mbit/s"));

        let id = phases.get_mut("A1").expect("test").stop().expect("live stops");
        assert!(matches!(phases["A1"], Phase::Stopping(_)));
        apply(&mut phases, run_stop(&call, "A1", &id));
        assert_eq!(phases["A1"], Phase::Idle);

        assert_eq!(api.methods(), ["stream_start", "stream_status", "stream_stop"]);
        let log = api.log.borrow();
        assert_eq!(log[0].1, json!({"device": "A1", "whip_url": WHIP}));
        assert_eq!(log[1].1, json!({"stream_id": "stream-1"}));
        assert_eq!(log[2].1, json!({"stream_id": "stream-1"}));
    }

    #[test]
    fn a_refused_start_fails_with_the_apis_reason_and_can_start_again() {
        let refusal = "iPhone 17 isn't booted (Shutdown): boot it before streaming it";
        let api = FakeApi::new(vec![("stream_start", Err(refusal.into())), ("stream_start", Ok(started()))]);
        let call = |m: &str, p: &Value| api.call(m, p);
        let mut phases = HashMap::from([("A1".to_string(), Phase::Idle)]);
        let url = phases.get_mut("A1").expect("test").start(WHIP).expect("test");
        apply(&mut phases, run_start(&call, "A1", &url));
        assert_eq!(phases["A1"], Phase::Failed(refusal.into()));
        assert!(button(&phases["A1"]).0.ends_with(refusal));
        // Failed is where a new try starts.
        let url = phases.get_mut("A1").expect("test").start(WHIP).expect("a failed share starts again");
        apply(&mut phases, run_start(&call, "A1", &url));
        assert!(matches!(phases["A1"], Phase::Live(_)));
    }

    #[test]
    fn an_empty_url_is_refused_before_any_call() {
        let mut p = Phase::Idle;
        assert_eq!(p.start("   "), None);
        assert!(matches!(&p, Phase::Failed(why) if why.starts_with("Give the WHIP URL")), "{p:?}");
    }

    #[test]
    fn a_stream_that_ends_on_its_own_or_loses_its_lease_fails_with_why() {
        let live = || {
            let mut p = Phase::Starting { whip_url: WHIP.into() };
            p.started(Ok(started()));
            p
        };
        let mut p = live();
        p.status("stream-1", Ok(json!({"state": "ended", "reason": "the viewer's peer disconnected"})));
        assert_eq!(p, Phase::Failed("The stream ended: the viewer's peer disconnected".into()));
        let mut p = live();
        p.status("stream-1", Err("no stream `stream-1` (it was stopped, or its lease lapsed); `streams` lists the running ones".into()));
        assert!(matches!(&p, Phase::Failed(w) if w.starts_with("The stream ended: no stream")), "{p:?}");
        // A transient refusal keeps it live, with a note; the next answer clears it.
        let mut p = live();
        p.status("stream-1", Err("the server is busy".into()));
        assert!(matches!(&p, Phase::Live(l) if l.note.as_deref() == Some("Couldn't renew the stream's lease: the server is busy")));
        p.status("stream-1", Ok(running(30.0, 900_000.0)));
        assert!(matches!(&p, Phase::Live(l) if l.note.is_none() && rate(l.fps, l.bitrate_bps).as_deref() == Some("30 fps · 900 kbit/s")));
        // Another stream's answer changes nothing.
        let before = p.clone();
        p.status("stream-9", Ok(json!({"state": "ended"})));
        assert_eq!(p, before);
    }

    #[test]
    fn a_refused_stop_stays_live_and_a_vanished_stream_counts_as_stopped() {
        let mut p = Phase::Starting { whip_url: WHIP.into() };
        p.started(Ok(started()));
        let id = p.stop().expect("test");
        p.stopped(&id, Err("the WHIP DELETE timed out".into()));
        assert!(matches!(&p, Phase::Live(l) if l.note.as_deref() == Some("Couldn't stop: the WHIP DELETE timed out")), "{p:?}");
        let id = p.stop().expect("live again, so stop again");
        p.stopped(&id, Err(format!("no stream `{id}` (it was stopped, or its lease lapsed)")));
        assert_eq!(p, Phase::Idle);
        assert_eq!(p.stop(), None, "nothing to stop when idle");
    }

    #[test]
    fn a_whip_url_without_a_whip_segment_shows_no_whep_url() {
        let mut p = Phase::Starting { whip_url: "http://127.0.0.1:8889/publish".into() };
        p.started(Ok(json!({"stream_id": "stream-2", "lease_ttl_s": 30})));
        let Phase::Live(l) = &p else { panic!() };
        assert_eq!(l.whep_url, None);
        assert_eq!(button(&p).0, "Sharing live: http://127.0.0.1:8889/publish", "the button names where it publishes");
    }

    #[test]
    fn the_renewer_renews_until_stopped_or_the_stream_ends() {
        // Two renewals, then the stream ends: the renewer pushes three answers and returns.
        let answers = Mutex::new(vec![Ok(running(30.0, 1e6)), Ok(running(30.0, 1e6)), Ok(json!({"state": "ended", "reason": "gone"}))]);
        let calls = Mutex::new(0);
        let inbox = Mutex::new(Vec::new());
        let wakes = Mutex::new(0);
        let stop = AtomicBool::new(false);
        renew(
            |m, p| {
                assert_eq!((m, p), ("stream_status", &json!({"stream_id": "stream-1"})));
                *calls.lock().expect("test") += 1;
                answers.lock().expect("test").remove(0)
            },
            "A1",
            "stream-1",
            Duration::from_millis(1),
            &stop,
            &inbox,
            &|| *wakes.lock().expect("test") += 1,
        );
        assert_eq!((*calls.lock().expect("test"), inbox.lock().expect("test").len(), *wakes.lock().expect("test")), (3, 3, 3));
        // Stopped before its first interval: no call.
        stop.store(true, Ordering::Relaxed);
        renew(|_, _| panic!("no call once stopped"), "A1", "stream-1", Duration::from_millis(1), &stop, &inbox, &|| {});
    }

    #[test]
    fn every_running_device_of_both_platforms_gets_the_control() {
        use sim_core::form_factor::FormFactor;
        use sim_core::platform::Platform;
        let dev = |platform, form_factor, state| DeviceInfo {
            udid: "x".into(),
            name: "x".into(),
            state,
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: true,
            platform,
            form_factor: Some(form_factor),
            sub_platform: None,
            runner: None,
        };
        for platform in [Platform::Ios, Platform::Android] {
            for ff in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Watch, FormFactor::Tv, FormFactor::Vision] {
                assert!(offered(&dev(platform, ff, DeviceState::Booted)), "{platform:?} {ff:?}");
                assert!(!offered(&dev(platform, ff, DeviceState::Shutdown)), "{platform:?} {ff:?} not running");
            }
        }
    }

    #[test]
    fn the_default_url_is_a_local_mediamtx_path_named_after_the_device() {
        assert_eq!(default_whip_url("iPhone 17 Pro"), "http://127.0.0.1:8889/iphone-17-pro/whip");
        assert_eq!(default_whip_url("Pixel_9 (API 36)"), "http://127.0.0.1:8889/pixel-9-api-36/whip");
        assert_eq!(default_whip_url("—"), "http://127.0.0.1:8889/simee/whip");
        assert_eq!(sim_core::whep::whep_url(&default_whip_url("iPhone 17")).as_deref(), Some(WHEP), "viewers get a WHEP URL");
    }
}
