//! `biometric {action: "enroll"}` on Android (#2473): one fingerprint enrolled through Settings'
//! own flow, as AutoMobile's `fingerprintSettingsEnrollment.ts` does it. No shell command enrolls a
//! fingerprint, so the plan opens Settings' enroll screen ([`START_COMMAND`]), confirms the screen
//! lock's PIN, moves through the intro and consent pages, and touches the emulator's sensor (the
//! console's `finger touch <id>`) until `dumpsys fingerprint` ([`enrolled_count`]) counts one more
//! enrollment. The step plan is here, over [`Enroll`], so it runs against a fake device in tests;
//! `sim-api`'s `android_fingerprint.rs` drives it over adb and the console.
//!
//! Screens are told apart ([`classify`]) by resource id where Settings has a stable one and by
//! English text otherwise, so a device in another language stops on a screen it names rather than
//! tapping a guess ([`unknown_screen`] names the app in front, and asks for English only on a
//! device in another language). The PIN is a secret: [`Pin`]'s `Debug` and every message here
//! leave it out.
//!
//! A call whose work is already done answers success with `already: true` (#4426, the idempotence
//! rule of #4205): with no `finger_id`, a device that already counts an enrollment opens nothing;
//! with one, Settings refusing that finger after it touched the sensor ("Can't complete fingerprint
//! setup", what the emulator's sensor does for a finger already enrolled) is that finger enrolled.
//! Another `finger_id` is enrolled beside the others until the device holds [`MAX_FINGERS`].

use std::time::Duration;

use sim_a11y::A11yNode;

pub use crate::wake_unlock::Pin;

/// Settings' public action for fingerprint enrollment (API 28+).
pub const ENROLL_ACTION: &str = "android.settings.FINGERPRINT_ENROLL";
/// Opens enrollment fresh: `-S` stops Settings first, so a finished enroll task left from an
/// earlier run can't be brought back instead.
pub const START_COMMAND: &str = "am start -S -W -a android.settings.FINGERPRINT_ENROLL";
/// The enrolled count's source ([`enrolled_count`]).
pub const COUNT_COMMAND: &str = "dumpsys fingerprint";
/// The user enrolled for: the one `locksettings` and the shell act on.
pub const USER: u64 = 0;
/// Screen reads at most: an emulator enrollment takes about a dozen sensor touches. Reads of about
/// 0.3 s reach [`DEFAULT_TIMEOUT`] before this.
pub const MAX_STEPS: u32 = 200;
/// Unrecognized screens in a row tolerated while Settings animates between pages, once they
/// have lasted [`UNKNOWN_FOR`].
pub const MAX_UNKNOWN_STREAK: u32 = 5;
/// How long unrecognized screens are tolerated at least: a fast reader sees five in 4 s, which a
/// loaded device can take to change pages.
pub const UNKNOWN_FOR: Duration = Duration::from_secs(10);
/// How long the confirm screen may stay after a PIN before the PIN is entered again: a read right
/// after it can still see the screen the PIN is about to close.
pub const CREDENTIAL_WAIT: Duration = Duration::from_secs(3);
/// PIN entries tolerated before the confirm screen is taken as refusing the PIN.
pub const MAX_PIN_ENTRIES: u32 = 2;
/// The pause after each step, for Settings to move on.
pub const SETTLE: Duration = Duration::from_millis(750);
/// The whole call's default limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
/// The most fingerprints Settings enrolls for one user (`config_fingerprintMaxTemplatesPerUser`).
pub const MAX_FINGERS: u64 = 5;
/// Settings' own package: a screen outside it means the enroll flow closed.
pub const SETTINGS_PACKAGE: &str = "com.android.settings";

/// Text of the screens that wait for a sensor touch (find the sensor, the enrolling progress),
/// lowercase.
const TOUCH_TEXT: [&str; 8] = [
    "touch the sensor",
    "lift, then touch again",
    "keep lifting",
    "put your finger",
    "place your finger",
    "find the sensor",
    "touch & hold",
    "touch and hold",
];
/// Resource ids (after `:id/`) of the enrolling progress views.
const TOUCH_IDS: [&str; 2] = ["fingerprint_progress_bar", "fingerprint_animator"];
/// The confirm-credential screen's entry field.
const CREDENTIAL_ID: &str = "password_entry";
/// Buttons that move the flow on, most specific first; "More" scrolls the consent page.
const ADVANCE: [&str; 8] = ["I agree", "Agree", "Next", "Start", "Continue", "Got it", "OK", "More"];
/// What the dialog says when Settings gives up on an enrollment, lowercase, `'` for `’`.
const FAILED_TEXT: [&str; 2] = ["can't complete", "couldn't complete"];
/// `am start`'s word for a task it reused instead of starting the activity.
const STALE_TASK: &str = "current task has been brought to the front";

/// What a Settings screen asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The screen lock's confirm screen: the PIN.
    Credential,
    /// A sensor touch.
    TouchSensor,
    /// A button that moves on, and where to tap it.
    Advance { label: &'static str, x: i32, y: i32 },
    /// Settings gave up on the enrollment ("Can't complete fingerprint setup"): its title.
    Failed { title: String },
    /// Nothing known: its first texts, to say where the flow stopped.
    Unknown { summary: String },
}

/// The texts a node shows (label, value), each trimmed and non-empty.
fn texts(n: &A11yNode) -> impl Iterator<Item = &str> {
    [n.label.as_deref(), n.value.as_deref()].into_iter().flatten().map(str::trim).filter(|t| !t.is_empty())
}

fn nodes(root: &A11yNode) -> Vec<&A11yNode> {
    fn walk<'a>(n: &'a A11yNode, out: &mut Vec<&'a A11yNode>) {
        out.push(n);
        for c in &n.children {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// Whether `n`'s resource id is `<package>:id/<name>`.
fn has_id(n: &A11yNode, name: &str) -> bool {
    n.identifier.as_deref().and_then(|id| id.rsplit_once(":id/")).is_some_and(|(_, tail)| tail == name)
}

/// The windows the flow reads: Settings' own when it has one on screen, else every window but
/// the software keyboard's. A read through simee's UI server holds every window (#2114), and a
/// keyboard's "Next" key or a status bar text mustn't be taken for Settings' button. AutoMobile's
/// lookups prefer the app the same way: the active window first, and no keyboard key for a text.
fn settings_windows(root: &A11yNode) -> std::borrow::Cow<'_, A11yNode> {
    let package = |w: &A11yNode| w.native.get("package").and_then(serde_json::Value::as_str) == Some(SETTINGS_PACKAGE);
    let keep: Vec<&A11yNode> = if root.children.iter().any(package) {
        root.children.iter().filter(|w| package(w)).collect()
    } else {
        root.children.iter().filter(|w| !sim_a11y::is_keyboard_window(w)).collect()
    };
    if keep.len() == root.children.len() {
        return std::borrow::Cow::Borrowed(root);
    }
    let mut scoped = root.without_children();
    scoped.children = keep.into_iter().cloned().collect();
    std::borrow::Cow::Owned(scoped)
}

/// What the screen `root` asks for: the PIN, nothing (Settings gave up), a sensor touch, a button
/// that moves on (the first of `ADVANCE` on screen with a box), or nothing known. Read in
/// Settings' windows when it has any on screen (`settings_windows`).
pub fn classify(root: &A11yNode) -> Screen {
    let root = settings_windows(root);
    let all = nodes(&root);
    if all.iter().any(|n| has_id(n, CREDENTIAL_ID)) {
        return Screen::Credential;
    }
    // Before the touch screen: the dialog shows over the enrolling page, whose texts a read of
    // every window still holds.
    let failed = all.iter().flat_map(|n| texts(n)).find(|t| {
        let t = t.to_lowercase().replace('\u{2019}', "'");
        FAILED_TEXT.iter().any(|f| t.contains(f))
    });
    if let Some(title) = failed {
        return Screen::Failed { title: title.to_owned() };
    }
    let touch = |n: &&A11yNode| {
        TOUCH_IDS.iter().any(|id| has_id(n, id)) || texts(n).any(|t| TOUCH_TEXT.iter().any(|w| t.to_lowercase().contains(w)))
    };
    if all.iter().any(touch) {
        return Screen::TouchSensor;
    }
    for label in ADVANCE {
        let button =
            all.iter().find(|n| n.bounds.is_some_and(|b| b.width > 0 && b.height > 0) && texts(n).any(|t| t.eq_ignore_ascii_case(label)));
        if let Some(b) = button.and_then(|n| n.bounds) {
            let (x, y) = b.center();
            return Screen::Advance { label, x, y };
        }
    }
    let summary: Vec<&str> = all.iter().flat_map(|n| texts(n)).take(6).collect();
    Screen::Unknown { summary: if summary.is_empty() { "no readable text".into() } else { summary.join(" | ") } }
}

/// The enrolled fingerprints of `user` from `dumpsys fingerprint`, which prints one JSON object
/// per sensor with a `prints` array of `{id: <user>, count, ...}`: the largest count, or `None`
/// when no line says (no sensor, or a dump in another shape).
pub fn enrolled_count(dump: &str, user: u64) -> Option<u64> {
    dump.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') && l.contains("\"prints\""))
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .flat_map(|v| v.get("prints").and_then(|p| p.as_array()).cloned().unwrap_or_default())
        .filter(|p| p.get("id").and_then(serde_json::Value::as_u64) == Some(user))
        .filter_map(|p| p.get("count").and_then(serde_json::Value::as_u64))
        .max()
}

/// Whether `locale` (`en-US`, `en_GB`, `fr-FR`) is an English one.
pub fn english(locale: &str) -> bool {
    let lang = locale.trim().split(['-', '_']).next().unwrap_or_default();
    lang.eq_ignore_ascii_case("en")
}

/// Why the walk stopped on a screen [`classify`] doesn't know: the app in front (`foreground`,
/// `package/activity`) and the screen's first texts. When Settings isn't in front any more the
/// flow closed, which says so. English is asked for only when `locale` is known and isn't English:
/// on an English device the screen is simply one the flow doesn't know.
pub fn unknown_screen(summary: &str, foreground: Option<&str>, locale: Option<&str>) -> String {
    let package = foreground.map(|f| f.split('/').next().unwrap_or(f));
    let mut why = match (foreground, package) {
        (Some(front), Some(p)) if p != SETTINGS_PACKAGE => {
            format!("fingerprint enrollment stopped: Settings closed its enroll flow and {front} is in front ({summary})")
        }
        (Some(front), _) => format!("fingerprint enrollment stopped on a Settings screen it doesn't know ({front}: {summary})"),
        (None, _) => format!("fingerprint enrollment stopped on a screen it doesn't know ({summary})"),
    };
    if let Some(locale) = locale.filter(|l| !l.trim().is_empty() && !english(l)) {
        why.push_str(&format!(
            "; the flow is matched in English and this device's language is {}, so set it to English and try again",
            locale.trim()
        ));
    }
    why
}

/// Whether `am start`'s output says it brought an old task to the front instead of starting one.
pub fn stale_task(am_output: &str) -> bool {
    am_output.to_lowercase().contains(STALE_TASK)
}

/// One call: the screen lock's PIN, the finger the sensor is touched with, the call's limit.
#[derive(Clone, Debug)]
pub struct Plan {
    pub pin: Pin,
    pub finger: u32,
    /// The caller named the finger (`finger_id`); without one, any enrolled finger is the work done.
    pub finger_given: bool,
    pub timeout: Duration,
}

impl Plan {
    /// A call's plan, checked before the device is touched. Settings won't enroll without a
    /// screen lock, and confirms it first, so the PIN is required. No message holds the PIN.
    pub fn new(pin: Option<&str>, finger: Option<u32>, timeout: Option<Duration>) -> Result<Plan, String> {
        let pin = Pin::parse(pin.ok_or(
            "`enroll` on Android needs `pin`: the screen lock's PIN, which Settings confirms before it enrolls (set one \
             with `screen_lock` first; Settings won't enroll a fingerprint without a screen lock)",
        )?)?;
        let finger_given = finger.is_some();
        let finger = finger.unwrap_or(1);
        if finger == 0 {
            return Err("finger_id must be an integer, at least 1".into());
        }
        let timeout = timeout.unwrap_or(DEFAULT_TIMEOUT);
        if timeout.is_zero() {
            return Err("`timeout_s` must be more than 0".into());
        }
        Ok(Plan { pin, finger, finger_given, timeout })
    }
}

/// A device the plan drives. `elapsed` is the time since the call began (a fake clock in tests).
pub trait Enroll {
    /// Runs [`START_COMMAND`]: `am start`'s output.
    fn start(&mut self) -> Result<String, String>;
    /// [`COUNT_COMMAND`]'s output.
    fn dump(&mut self) -> Result<String, String>;
    /// The screen's accessibility tree.
    fn screen(&mut self) -> Result<A11yNode, String>;
    /// Types the PIN into the focused field and confirms it.
    fn enter(&mut self, pin: &Pin) -> Result<(), String>;
    /// Touches the sensor with `finger`, then lifts it.
    fn touch(&mut self, finger: u32) -> Result<(), String>;
    fn tap(&mut self, x: i32, y: i32) -> Result<(), String>;
    /// Leaves Settings (Home).
    fn home(&mut self) -> Result<(), String>;
    fn pause(&mut self, d: Duration);
    fn elapsed(&self) -> Duration;
    /// The device's locale (`en-US`), when it can be read: whether to ask for English.
    fn locale(&mut self) -> Option<String> {
        None
    }
    /// The activity in front (`package/activity`), when it can be read: where the flow stopped.
    fn foreground(&mut self) -> Option<String> {
        None
    }
}

/// What a call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub finger: u32,
    /// The finger the caller named; `false` when none was (`finger_id` is then null).
    pub finger_given: bool,
    /// The work was already done (#4426): nothing was enrolled, and `note` says how that was told.
    pub already: bool,
    pub note: Option<String>,
    /// Fingerprints enrolled before and after.
    pub before: u64,
    pub after: u64,
    /// Sensor touches, button taps (by label, in order) and PIN entries.
    pub touches: u32,
    pub taps: Vec<&'static str>,
    pub pin_entries: u32,
}

impl Outcome {
    /// `{enrolled, finger_id, enrolled_before, enrolled_count, touches, taps, pin_entries}`, and
    /// `already: true` with a `note` when the work was already done (`enrolled` is then false, and
    /// `finger_id` null when the caller named none).
    pub fn to_json(&self) -> serde_json::Value {
        let mut out = serde_json::json!({
            "enrolled": self.after > self.before,
            "finger_id": (self.finger_given || !self.already).then_some(self.finger),
            "enrolled_before": self.before,
            "enrolled_count": self.after,
            "touches": self.touches,
            "taps": self.taps,
            "pin_entries": self.pin_entries,
        });
        if self.already {
            out["already"] = true.into();
            out["note"] = self.note.clone().into();
        }
        out
    }
}

fn count(e: &mut impl Enroll) -> Result<u64, String> {
    enrolled_count(&e.dump()?, USER).ok_or_else(|| {
        "`dumpsys fingerprint` gave no enrolled count: this image may have no fingerprint sensor (or a dump in another shape)".into()
    })
}

/// Runs the plan: count the enrollments, open Settings' enroll screen, then read and act on one
/// screen at a time (PIN, touch, tap) until the count goes up, and go Home (on every exit, error or not). Every other end is an
/// error saying why and where; none holds the PIN.
pub fn run(e: &mut impl Enroll, plan: &Plan) -> Result<Outcome, String> {
    let before = count(e)?;
    let base = Outcome { finger: plan.finger, finger_given: plan.finger_given, before, after: before, ..Outcome::default() };
    // Read before Settings is opened (#4426): touching a finger Settings already enrolled walks the
    // flow to its failure dialog and out of Settings.
    if before > 0 && !plan.finger_given {
        let note = format!(
            "{before} fingerprint{} already enrolled, so Settings wasn't opened; pass finger_id to enroll another finger",
            if before == 1 { " is" } else { "s are" }
        );
        return Ok(Outcome { already: true, note: Some(note), ..base });
    }
    if before >= MAX_FINGERS {
        return Err(format!(
            "{before} fingerprints are enrolled, the most Settings takes, so finger {} can't be added; `unenroll` removes them",
            plan.finger
        ));
    }
    let started = e.start()?;
    if stale_task(&started) {
        return Err("Settings brought an earlier fingerprint enrollment to the front instead of starting a new one; stop \
                    Settings (`am force-stop com.android.settings`) and try again"
            .into());
    }
    // Every exit from here leaves Settings' enroll flow, so a later `finger touch` isn't taken as
    // an enrollment sample; a failure to leave never masks the walk's own result.
    let result = walk(e, plan, base);
    let left = e.home();
    match result {
        Ok(out) => left.map(|()| out),
        Err(err) => Err(err),
    }
}

/// The screen-by-screen walk of [`run`], once Settings' enroll screen is open.
fn walk(e: &mut impl Enroll, plan: &Plan, mut out: Outcome) -> Result<Outcome, String> {
    let before = out.before;
    let (mut unknown, mut unknown_since, mut last) = (0u32, Duration::ZERO, None::<String>);
    let mut entered = None::<Duration>;
    for _ in 0..MAX_STEPS {
        out.after = count(e)?;
        if out.after > before {
            return Ok(out);
        }
        if e.elapsed() >= plan.timeout {
            return Err(stopped(&format!("ran out of its {} s", plan.timeout.as_secs_f64()), &out, last.as_deref()));
        }
        let screen = classify(&e.screen()?);
        unknown = if matches!(screen, Screen::Unknown { .. }) { unknown + 1 } else { 0 };
        if unknown == 1 {
            unknown_since = e.elapsed();
        }
        match screen {
            Screen::Credential if entered.is_some_and(|at| e.elapsed().saturating_sub(at) < CREDENTIAL_WAIT) => {}
            Screen::Credential => {
                if out.pin_entries >= MAX_PIN_ENTRIES {
                    return Err("Settings kept asking for the screen lock after the PIN was entered twice: is it the right PIN? \
                                (a wrong one counts toward the lockout)"
                        .into());
                }
                e.enter(&plan.pin).map_err(|err| plan.pin.redact(&err))?;
                out.pin_entries += 1;
                entered = Some(e.elapsed());
            }
            Screen::TouchSensor => {
                e.touch(plan.finger)?;
                out.touches += 1;
            }
            Screen::Advance { label, x, y } => {
                e.tap(x, y)?;
                out.taps.push(label);
            }
            // Only a device that already has a fingerprint (and still has the same count) can be
            // refusing a duplicate; on a device with none, the dialog is a real failure (a timeout,
            // a sensor error, a touch that didn't register).
            Screen::Failed { title } if out.touches > 0 && before > 0 && out.after == before => {
                out.already = true;
                out.note = Some(format!(
                    "Settings stopped the enrollment after {} touches of finger {} (\"{title}\"), which the emulator's sensor \
                     does for a finger already enrolled",
                    out.touches, plan.finger
                ));
                return Ok(out);
            }
            Screen::Failed { title } if out.touches > 0 => {
                return Err(format!(
                    "Settings stopped the enrollment after {} touches of finger {} (\"{title}\") with no fingerprint \
                     enrolled, so nothing is enrolled",
                    out.touches, plan.finger
                ));
            }
            Screen::Failed { title } => {
                return Err(format!("Settings gave up on the enrollment before the sensor was touched (\"{title}\")"));
            }
            Screen::Unknown { summary } => {
                if unknown >= MAX_UNKNOWN_STREAK && e.elapsed().saturating_sub(unknown_since) >= UNKNOWN_FOR {
                    let (front, locale) = (e.foreground(), e.locale());
                    return Err(unknown_screen(&summary, front.as_deref(), locale.as_deref()));
                }
                last = Some(summary);
            }
        }
        e.pause(SETTLE);
    }
    Err(stopped(&format!("didn't finish in {MAX_STEPS} Settings steps"), &out, last.as_deref()))
}

fn stopped(why: &str, out: &Outcome, last: Option<&str>) -> String {
    format!(
        "fingerprint enrollment {why} ({} touches, {} taps, still {} enrolled){}",
        out.touches,
        out.taps.len(),
        out.after,
        last.map(|s| format!("; the last screen it didn't know: {s}")).unwrap_or_default()
    )
}

#[cfg(test)]
mod tests;
