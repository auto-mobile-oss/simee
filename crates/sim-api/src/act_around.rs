//! What an `act`, `tap`, `swipe` or other input does around the gesture (#4465, #4471; iOS #4560), asked for by
//! optional parameters and left out of the call when none is given:
//!
//! - `wait_settled` (#4465, `act` and `tap`; AutoMobile settles after taps, not swipes): after the
//!   gesture, read the device's UI reader (`observe`, or `uiautomator dump` where the reader can't
//!   run, or when `backend: stock`) until the tree holds still for two reads, 150 ms apart, up to
//!   2.5 s: `sim_core::act_settle::wait`, AutoMobile's `SettleObserve`. The result says
//!   `settle {settled, waited_ms, polls, via, ...}`. A direct call asks with `wait_settled: true` (or
//!   an object: `timeout_ms`, `poll_ms`, `stable_reads`, `lead_ms`, `tick_extension_ms`); `false` is
//!   no wait. After an `act` through the reader, the reader itself holds the answer until the action's
//!   events stop (up to `lead_ms`, 200, for the first; then 50 ms quiet, 500 ms at most: AutoMobile's CtrlProxy,
//!   #4559), and `settle.reader {ms, changed, quiet}` says so; any other gesture is followed by a pause
//!   of `lead_ms`. `plan_run` and `plan_suite` ask it of their `tap` steps by default with AutoMobile's
//!   embedded gate instead (1 s, half a second more while only text ticks, at most 3 s raised;
//!   `plan_run.rs`).
//! - `retry_if_no_change` (#4465, #4639, `tap` only): read the tree before the tap (`plan_run` hands it the
//!   frame the target was found in instead, #4649: [`Found`]), and judge on one
//!   read 300 ms after it (1.5 s to answer) whether the screen changed; when it didn't, tap once more
//!   after 100 ms, and never when that read failed or ran out (`sim_core::act_retry`, AutoMobile's
//!   `androidGhostTapRetry.ts`). With `wait_settled`, that read is the wait's first, and the wait runs
//!   after the last tap sent; when that read failed or ran out the wait reads on its own, inside
//!   its timeout (#4657). The result says `retry {judged, retried, error?}`. A node action is never
//!   sent twice (it may have run) and a swipe is not idempotent, so `act` and `swipe` refuse it.
//! - `system_alerts` (#4471): a mode (`off`, `report`, `allow`, `deny`, `allow_once`) for this call,
//!   over the device's `system_alert_policy`, which applies without the parameter. Every method of
//!   [`METHODS`] takes it: `type`, `key`, `button` and the drags and pinches too (#4785). The policy
//!   answers an alert showing before the gesture (so it reaches the app) and one the gesture raised
//!   (after the wait), 3 at most each time, through `system_alert`'s own detection and press
//!   (`sim_core::alert_policy`). The result says `system_alerts {mode, before, after}`.
//!
//! - `frame` (#4470, `tap` and `swipe`): the `{epoch, seq}` of the observe frame the coordinates were
//!   computed from. Right before the gesture the device's reader says whether the screen has changed
//!   since that frame was read (AutoMobile's `frameContext`: any content, window-state, windows, text or
//!   scroll event), and when it has the gesture is refused with AutoMobile's error and nothing is sent
//!   (`sim_core::frame_stamp`). `backend: stock` has no events: it compares a fresh `uiautomator` read
//!   with what the stamped stock read looked like. The result says `frame {epoch, seq, current, via}`.
//!
//! Each reads and presses on the path the call's `backend` names, and the result says which. A
//! failed read is a field of the result, never a failure of a gesture that was sent. The pure
//! decisions are `sim_core`'s; this module sends the gesture and wires the reads to them.
//!
//! iOS runs the same wait and the same policy over its accessibility helper's frames, with a
//! button pressed as `act click` presses it (`ios::act_node`). What differs is AutoMobile's:
//!
//! - A tap is never retried there (`IosTapStrategy.retryTapIfNoChange` is false): the parameter is
//!   taken and the result's `retry` says it was skipped, so one plan runs on both platforms.
//! - No stock path: `simctl` reads no tree, so `backend: stock` is the gesture's own refusal.
//! - `frame` is refused: no iOS reader counts the changes since a frame was read (#4470).
//!
//! The lead pause stays, as AutoMobile's wait has no other cue on iOS: the helper's settle events
//! (`sim_a11y::watch::SETTLE_EVENTS`) reach only a device with a `watch` running.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_core::act_retry::{self, Clock, TapIo};
use sim_core::act_settle::{self, Options};
use sim_core::alert_policy::{self, Mode, Phase, Policy};
use sim_core::backend::Requested;
use sim_core::frame_stamp::{Stamp, stale_message};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::observe::{Automation, HELD, Reader, code, coded};
use crate::params::str_param;

/// The methods that take the parameters.
/// `system_alerts` is on all of them, as AutoMobile's gate is around every tool that touches the
/// screen (#4785); the rest are on the ones each names, and a method's row says which it takes.
pub(crate) const METHODS: &[&str] = &["act", "tap", "swipe", "type", "key", "button", "drag_and_drop", "drag_path", "pinch", "multi_touch"];
/// The parameters.
pub(crate) const PARAMS: [&str; 4] = ["wait_settled", "retry_if_no_change", "system_alerts", "frame"];

fn named(p: &Value) -> bool {
    PARAMS.iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null()))
}

fn names_frame(p: &Value) -> bool {
    p.get("frame").is_some_and(|v| !v.is_null())
}

/// Whether the call needs this module's care: it names a parameter, or some
/// device has a policy (which the call's device may be). A `frame` is checked on any display: the
/// reader's count of changes is the device's, not a display's.
pub(crate) fn wanted(method: &str, p: &Value) -> bool {
    METHODS.contains(&method) && (names_frame(p) || (named(p) || crate::system_alert_policy::any_set()) && on_main_display(p))
}

/// A gesture on another display (`display: car`, the outer screen) leaves the main display's tree
/// as it was: nothing to wait for there, so the parameters (a plan adds them to every step) change
/// nothing.
fn on_main_display(p: &Value) -> bool {
    matches!(str_param(p, "display"), None | Some("main" | "active"))
}

/// The refusal for a parameter `platform` has nothing to run for.
fn refuse_for(p: &Value, platform: Platform) -> Result<(), String> {
    if platform != Platform::Android && names_frame(p) {
        return Err(format!(
            "`frame` is Android's: on {} no reader counts the changes a frame has seen since it was read, so a gesture can't be refused for a stale one (#4470)",
            platform.label()
        ));
    }
    Ok(())
}

/// The `retry` of a tap a screen reader's press stood for (`reader_press`): it isn't judged, since a press whose effect
/// doesn't show would be sent twice.
fn retry_not_sent() -> Value {
    json!({"judged": "skipped", "retried": false, "reason": "a screen reader's press is never sent twice: observe, then tap again"})
}

/// The `retry` of a tap on iOS, where AutoMobile never repeats one.
fn retry_skipped() -> Value {
    json!({"judged": "skipped", "retried": false, "reason": "a tap isn't repeated on iOS, as in AutoMobile: observe, then tap again"})
}

/// The device a call is for.
#[derive(Clone, Copy)]
pub(crate) struct Target<'a> {
    pub platform: Platform,
    pub udid: &'a str,
}

impl Target<'_> {
    /// The device's reader, on the call's device set.
    fn reader<'s>(&self, s: &'s mut Session) -> &'s mut dyn Reader {
        s.observe.reader(self.platform)
    }
}

/// What a call asked for.
struct Wants {
    settle: Option<Options>,
    retry: bool,
    alerts: Option<Policy>,
    frame: Option<Stamp>,
}

fn wants(method: &str, udid: &str, p: &Value) -> Result<Wants, String> {
    let frame = Stamp::parse(p.get("frame"))?;
    if frame.is_some() && method == "act" {
        return Err(
            "`frame` is for `tap` and `swipe`: `act` names a node by its key, and refuses a key its window no longer holds (`stale`)"
                .into(),
        );
    }
    // A gesture on another display (`display: car`) leaves the main display's tree as it was.
    if !on_main_display(p) {
        return Ok(Wants { settle: None, retry: false, alerts: None, frame });
    }
    let settle = Options::parse(p.get("wait_settled"), false)?;
    let retry = match p.get("retry_if_no_change") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("`retry_if_no_change` is true or false, not {other}")),
    };
    if retry && method != "tap" {
        return Err(format!(
            "`retry_if_no_change` is for `tap`: {}",
            if method == "act" {
                "a node action is never sent twice (it may have run); observe, then act again"
            } else {
                "a swipe isn't safe to repeat"
            }
        ));
    }
    let device = crate::system_alert_policy::get(udid);
    let alerts = match p.get("system_alerts") {
        None | Some(Value::Null) => device,
        Some(Value::String(m)) => Mode::parse(m)?.map(|mode| Policy { mode, matches: device.map(|d| d.matches).unwrap_or_default() }),
        Some(other) => return Err(format!("`system_alerts` is one of {}, not {other}", Mode::CHOICES)),
    };
    Ok(Wants { settle, retry, alerts, frame })
}

/// Asks the path `backend` names whether the screen is still the frame `stamp`, right before `method`
/// is sent: the result's `frame` when it is, AutoMobile's refusal (`stale`) when it isn't. A path
/// that can't say (a reader that won't start, `auto` included: only a stock read's stamp can be
/// judged by the stock path) refuses with its own reason, as a gesture can't be vouched for.
fn check_frame(s: &mut Session, udid: &str, method: &str, stamp: &Stamp, backend: Option<&str>) -> Result<Value, String> {
    let reader = s.observe.reader(Platform::Android);
    let stock = match Requested::parse(backend)? {
        Requested::Stock => true,
        Requested::Native => false,
        Requested::Auto => reader.is_stock_frame(stamp),
    };
    let current = if stock { reader.frame_current_stock(udid, stamp)? } else { reader.frame_current(udid, stamp)? };
    if !current {
        return Err(coded(code::STALE, stale_message(method)));
    }
    Ok(json!({"epoch": stamp.epoch, "seq": stamp.seq, "current": true, "via": if stock { "uiautomator" } else { "reader" }}))
}

/// Which path reads the tree, and which it read by last.
struct Reads {
    platform: Platform,
    requested: Requested,
    /// `auto` found the reader unable to start: every later read is stock's.
    stock: bool,
    via: &'static str,
}

impl Reads {
    fn new(platform: Platform, backend: Option<&str>) -> Result<Reads, String> {
        Ok(Reads { platform, requested: Requested::parse(backend)?, stock: false, via: "reader" })
    }

    fn read(&mut self, reader: &mut dyn Reader, udid: &str) -> Result<Value, String> {
        if self.platform == Platform::Ios {
            // iOS answers no windows without its automation mode, and has one path.
            return reader.observe(udid, Automation::Default);
        }
        if self.requested == Requested::Stock || self.stock {
            self.via = "uiautomator";
            return reader.observe_stock(udid);
        }
        match reader.observe(udid, Automation::Off) {
            // A reader that couldn't start sent nothing: `auto` reads through `uiautomator`.
            Err(e) if self.requested == Requested::Auto && crate::observe::unstarted(&e) => {
                self.stock = true;
                self.via = "uiautomator";
                reader.observe_stock(udid)
            }
            other => {
                self.via = "reader";
                other
            }
        }
    }
}

fn settle_now(s: &mut Session, target: Target, reads: &mut Reads, options: Options, clock: &mut dyn Clock) -> act_settle::Outcome {
    let reader = target.reader(s);
    let started = clock.now_ms();
    let clock = std::cell::RefCell::new(clock);
    act_settle::wait(
        options,
        || reads.read(&mut *reader, target.udid),
        || clock.borrow_mut().now_ms().saturating_sub(started),
        |ms| clock.borrow_mut().sleep_ms(ms),
    )
}

/// One read as a fingerprint, `None` when it failed.
fn fingerprint(s: &mut Session, udid: &str, reads: &mut Reads) -> Option<u64> {
    let frame = reads.read(s.observe.reader(Platform::Android), udid).ok()?;
    act_retry::fingerprint_of(&frame)
}

/// The screen a tap's target was found in (#4649), handed to `tap`'s retry in-process by `plan_run`
/// (a thread-local like `sim_android::ui::with_start_bound`; no public parameter carries it).
/// AutoMobile judges a tap against the hierarchy the target was resolved from
/// (`TapExecution.ts:788-790`), so this stands for the read before the tap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    /// [`act_retry::fingerprint_of`] of the frame, the same function the judging read goes through.
    pub print: u64,
    /// The frame was a `uiautomator dump`, not the resident reader's: the two list different
    /// windows and nodes for one screen, so only a read by the same path can be compared with it.
    pub stock: bool,
}

/// Whether `frame` is the stock path's.
fn is_stock(frame: &Value) -> bool {
    frame.get("source").and_then(Value::as_str) == Some(sim_core::a11y::uiautomator_wire::SOURCE)
}

impl Found {
    /// What an `observe` answered, `None` when it isn't a frame the judging read can be compared
    /// with: a viewed (`view`) or supplemented (`supplement`) one is another tree than the reader's.
    pub(crate) fn of(frame: &Value) -> Option<Found> {
        if frame.get("view").is_some() || frame.get("supplement").is_some() {
            return None;
        }
        act_retry::fingerprint_of(frame).map(|print| Found { print, stock: is_stock(frame) })
    }

    /// Whether a read by `requested`'s path can be compared with this screen.
    fn comparable(self, requested: Requested) -> bool {
        match requested {
            Requested::Stock => self.stock,
            Requested::Native => !self.stock,
            // Reader first, stock when it can't start: the frame was found by the same rule.
            Requested::Auto => true,
        }
    }
}

/// The judging read `frame`, or why it can't be judged against a screen read by the other path:
/// `auto` whose reader came up (or went) in between. Without this it would read as a change.
pub(crate) fn same_path(frame: Value, found_by_stock: bool) -> Result<Value, String> {
    if is_stock(&frame) == found_by_stock {
        return Ok(frame);
    }
    Err("the screen was read by another path (the UI reader or `uiautomator`) than the one the target was found by, so the two can't be compared".into())
}

thread_local! {
    static FOUND: std::cell::Cell<Option<Found>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `target` for the `tap` it makes (taken by that tap's retry, or dropped with `f`).
pub(crate) fn with_found<T>(target: Option<Found>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Found>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FOUND.with(|t| t.set(self.0));
        }
    }
    let _restore = Restore(FOUND.with(|t| t.replace(target)));
    f()
}

pub(crate) fn take_found() -> Option<Found> {
    FOUND.with(std::cell::Cell::take)
}

/// The host's clock.
struct Wall(Instant);

impl Clock for Wall {
    fn now_ms(&mut self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// A single tap's retry on the device: reads through the call's path, sends the call again.
struct OneTap<'a> {
    s: &'a mut Session,
    udid: &'a str,
    reads: &'a mut Reads,
    clock: &'a mut dyn Clock,
    send: &'a dyn Fn(&mut Session, &Value) -> Result<Value, String>,
    call: &'a Value,
    /// The second tap's answer, which stands for the call's when it went through.
    answer: Option<Value>,
    /// Until the judging read: the path (`true`: `uiautomator`) of the screen it is compared with.
    before_stock: Option<bool>,
}

impl Clock for OneTap<'_> {
    fn now_ms(&mut self) -> u64 {
        self.clock.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.clock.sleep_ms(ms);
    }
}

impl TapIo for OneTap<'_> {
    fn read(&mut self, limit_ms: Option<u64>) -> Result<Value, String> {
        let reader = self.s.observe.reader(Platform::Android);
        let read = match limit_ms {
            Some(ms) => sim_android::ui::with_answer_limit(Duration::from_millis(ms), || self.reads.read(reader, self.udid)),
            None => self.reads.read(reader, self.udid),
        };
        // The first read is the judging one; the wait's reads after it are compared with each other.
        match self.before_stock.take() {
            Some(stock) => read.and_then(|frame| same_path(frame, stock)),
            None => read,
        }
    }

    fn canceled(&mut self) -> bool {
        canceled()
    }

    fn resend(&mut self) -> Result<(), String> {
        // The first tap went through: its answer stands if the second doesn't.
        (self.send)(self.s, self.call).map(|again| self.answer = Some(again))
    }
}

/// The gate's reads and presses on an iOS device: the helper's frames, and `act click`.
struct IosGateIo<'a> {
    s: &'a mut Session,
    udid: &'a str,
}

impl alert_policy::Io for IosGateIo<'_> {
    fn read(&mut self) -> Result<Option<sim_core::system_alert::Alert>, String> {
        crate::system_alert_ios::read(&mut *self.s.observe.ios, self.udid)
    }

    fn press(&mut self, button: &sim_core::system_alert::Button) -> Result<(), String> {
        crate::system_alert_ios::press(&mut self.s.ios, &mut *self.s.observe.ios, self.udid, button).map(drop)
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// The gate's reads and presses over an Android device's reader.
struct GateIo<'a> {
    reader: &'a mut dyn Reader,
    udid: &'a str,
    backend: Option<&'a str>,
    /// The path the last read went by: its keys are the ones a press must name.
    used: String,
}

impl alert_policy::Io for GateIo<'_> {
    fn read(&mut self) -> Result<Option<sim_core::system_alert::Alert>, String> {
        let (alert, used) = crate::system_alert::read_alert(self.reader, Platform::Android, self.udid, self.backend)?;
        self.used = used;
        Ok(alert)
    }

    fn press(&mut self, button: &sim_core::system_alert::Button) -> Result<(), String> {
        crate::system_alert::press_button(self.reader, Platform::Android, self.udid, &self.used, button)
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

fn gate(s: &mut Session, target: Target, backend: Option<&str>, policy: &Policy, phase: Phase) -> alert_policy::Report {
    let udid = target.udid;
    if target.platform == Platform::Ios {
        return alert_policy::run(phase, policy, &mut IosGateIo { s, udid });
    }
    let mut io = GateIo { reader: s.observe.reader(Platform::Android), udid, backend, used: "native".into() };
    alert_policy::run(phase, policy, &mut io)
}

fn put(result: &mut Value, key: &str, value: Value) {
    if !result.is_object() {
        *result = json!({});
    }
    result[key] = value;
}

/// Whether the caller's cancel (`plan_run`'s, through the UI server start bound) has been asked for.
pub(crate) fn canceled() -> bool {
    sim_android::ui::start_bound().is_some_and(|b| (b.canceled)())
}

/// Runs `method` on the device `target` with what `p` asks around it. `send` is the method's
/// own dispatch (`p` without these parameters).
pub(crate) fn run(
    s: &mut Session,
    target: Target,
    method: &str,
    p: &Value,
    send: &dyn Fn(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    run_on(&mut Wall(Instant::now()), s, target, method, p, send)
}

/// [`run`] on the clock `clock`, which a test moves.
pub(crate) fn run_on(
    clock: &mut dyn Clock,
    s: &mut Session,
    target: Target,
    method: &str,
    p: &Value,
    send: &dyn Fn(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let udid = target.udid;
    // Everything is checked before anything is sent.
    refuse_for(p, target.platform)?;
    let mut want = wants(method, udid, p)?;
    let backend = str_param(p, "backend");
    let mut reads = Reads::new(target.platform, backend)?;
    let mut inner = p.clone();
    if let Some(o) = inner.as_object_mut() {
        PARAMS.iter().for_each(|k| {
            o.remove(*k);
        });
    }
    let mut skipped = None;
    if target.platform == Platform::Ios {
        // No stock path there: the gesture refuses the name itself, before any alert is pressed for it.
        if reads.requested == Requested::Stock {
            return send(s, &inner);
        }
        skipped = std::mem::take(&mut want.retry).then(retry_skipped);
    }
    if want.settle.is_none() && !want.retry && want.alerts.is_none() {
        let checked = want.frame.as_ref().map(|stamp| check_frame(s, udid, method, stamp, backend)).transpose()?;
        let mut result = send(s, &inner)?;
        if let Some(checked) = checked {
            put(&mut result, "frame", checked);
        }
        if let Some(skipped) = skipped {
            put(&mut result, "retry", skipped);
        }
        return Ok(result);
    }

    let before = want.alerts.as_ref().map(|policy| gate(s, target, backend, policy, Phase::Before));
    // The frame the target was found in, when the caller has one the judging read can be compared with
    // (`plan_run`, #4649): else the read before the tap. An alert the gate just answered is a change
    // the tap didn't make, so the screen is then read again.
    let answered = before.as_ref().is_some_and(alert_policy::Report::pressed);
    let handed = take_found().filter(|t| want.retry && !answered && t.comparable(reads.requested));
    let before_fp = match handed {
        Some(t) => Some(t.print),
        None if want.retry => fingerprint(s, udid, &mut reads),
        None => None,
    };

    // Right before the gesture: what the policy answered and the read above are part of the screen it lands on.
    let checked = want.frame.as_ref().map(|stamp| check_frame(s, udid, method, stamp, backend)).transpose()?;
    // A cancel that came during the reads before the gesture (they give way to it and go on) stops
    // the gesture: a run that was canceled doesn't tap. This check is last, straight before the
    // send: the frame check above reads the device, so a cancel can arrive while it runs.
    if canceled() {
        // The gesture is held back, but the alert check may already have answered an alert.
        let pressed =
            before.as_ref().map(|r| r.answered.iter().filter_map(|a| a.button.as_deref()).collect::<Vec<_>>()).unwrap_or_default();
        let also =
            if pressed.is_empty() { String::new() } else { format!(" (the alert check had already pressed {})", pressed.join(", ")) };
        return Err(format!("{}: canceled before the gesture{also}", sim_android::ui::NOT_SENT));
    }
    // A node action goes through the device's reader, which sees its events: it holds the answer
    // until the screen has gone quiet, and the wait below needs no pause of its own (#4559).
    if method == "act" && want.settle.is_some() {
        inner["wait_settled"] = p["wait_settled"].clone();
    }
    let mut result = send(s, &inner)?;
    let held = result.as_object_mut().and_then(|o| o.remove(HELD));
    let held_ms = held.as_ref().and_then(|h| h.get("ms")).and_then(Value::as_u64);

    // The time spent after the gesture, waiting: what the result reports.
    let mut waited = Duration::ZERO;
    let mut settled: Option<act_settle::Outcome> = None;
    let mut retry = None;
    if want.retry && crate::reader_press::pressed_by(&result) {
        want.retry = false;
        skipped = Some(retry_not_sent());
    }
    if want.retry {
        let mut io = OneTap { s, udid, reads: &mut reads, clock, send, call: &inner, answer: None, before_stock: handed.map(|t| t.stock) };
        let mut done = act_retry::after_tap(before_fp, want.settle, &mut io);
        if let Some(again) = io.answer.take() {
            result = again;
        }
        waited += Duration::from_millis(done.waited_ms);
        settled = done.settled.take();
        retry = Some(done.to_json());
    } else if let Some(options) = want.settle {
        let options = held_ms.map_or(options, |ms| options.after_held(ms));
        let mut o = settle_now(s, target, &mut reads, options, clock);
        o.waited_ms += held_ms.unwrap_or(0);
        waited += Duration::from_millis(o.waited_ms);
        settled = Some(o);
    }

    let after = want.alerts.as_ref().map(|policy| gate(s, target, backend, policy, Phase::After));
    // An answered alert changed the screen again: the settled frame is the one after it.
    if let (Some(options), true) = (want.settle, after.as_ref().is_some_and(alert_policy::Report::pressed)) {
        let o = settle_now(s, target, &mut reads, options, clock);
        waited += Duration::from_millis(o.waited_ms);
        settled = Some(o);
    }

    if let Some(o) = settled {
        let mut j = o.to_json(reads.via);
        // What the wait cost the caller, a retry's pauses included.
        if want.retry {
            j["waited_ms"] = json!(waited.as_millis() as u64);
        }
        if let Some(held) = held {
            j["reader"] = held;
        }
        put(&mut result, "settle", j);
    }
    if let Some(r) = retry.or(skipped) {
        put(&mut result, "retry", r);
    }
    if let Some(checked) = checked {
        put(&mut result, "frame", checked);
    }
    if let (Some(policy), Some(before), Some(after)) = (&want.alerts, before, after) {
        let mut o = Map::new();
        o.insert("mode".into(), json!(policy.mode.as_str()));
        o.insert("before".into(), before.to_json());
        o.insert("after".into(), after.to_json());
        put(&mut result, "system_alerts", Value::Object(o));
    }
    Ok(result)
}

#[cfg(test)]
#[path = "act_around_tests.rs"]
pub(crate) mod tests;
