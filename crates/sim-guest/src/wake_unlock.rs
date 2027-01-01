//! `wake_and_unlock` (#2450): wake the screen, dismiss the keyguard (entering a PIN when the lock
//! is secure and one is given), and say what the screen shows afterwards. The step plan is here,
//! over [`Unlock`], so it runs against a fake device in tests; `sim-api` drives it on Android over
//! adb (`input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `input text`) and on iOS through
//! the HID (Home to wake, a swipe up from the bottom edge to dismiss). The lock state is
//! [`Foreground`]'s, as `foreground` reads it (#2447); whether the PIN bouncer is on screen is
//! SystemUI's own answer ([`ANDROID_BOUNCER_COMMAND`], [`android_pin_bouncer`]), and a PIN is typed
//! only once it says so: a keyguard that is merely still up (a bouncer slow to show, a swipe lock
//! slow to go) never gets one, since every attempt counts toward the lockout.
//!
//! The plan follows AutoMobile's (`AndroidWakeAndUnlock.ts`, `IosLockScreenUnlocker.ts`): nothing
//! is typed into a keyguard that an activity shows over (a call, an alarm, the secure camera), into
//! one whose state can't be read, or after dismissing already unlocked it; a definitely
//! non-secure keyguard is only dismissed. A PIN is a secret: [`Pin`]'s `Debug` and every message
//! here leave it out, and the recorded step is `enter_pin`, never the digits.

use std::time::Duration;

use sim_core::foreground::Foreground;
use sim_core::platform::Platform;

/// The shortest PIN Android accepts.
pub const PIN_MIN: usize = 4;
/// The longest PIN taken (`screen_lock`'s bound too; the settings UI stops at 16).
pub const PIN_MAX: usize = 64;

/// How long the screen gets to come on after the wake key before the lock is read again.
pub const WAKE_SETTLE: Duration = Duration::from_millis(500);
/// How long the PIN bouncer gets to come up after `wm dismiss-keyguard`; past it the call fails
/// and nothing is typed.
pub const BOUNCER_WAIT: Duration = Duration::from_secs(5);
/// How often the lock is read while waiting for it to clear.
pub const POLL: Duration = Duration::from_millis(250);
/// How long one wait for the keyguard to clear lasts.
pub const CLEAR_WAIT: Duration = Duration::from_millis(3000);
/// How long after iOS shows its lock screen the display may still go dark (a side button press locks
/// at once and blanks 1.2-1.3 s later, iOS 27.2).
pub const IOS_BLANK_LAG: Duration = Duration::from_millis(1600);
/// The whole call's default limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// SystemUI's bouncer state on Android: `StatusBarKeyguardViewManager`'s `isBouncerShowing()` and
/// the keyguard's security views from its view dump, everything else filtered out in the guest
/// (the whole dump is some 300 KB). [`android_pin_bouncer`] reads it.
pub const ANDROID_BOUNCER_COMMAND: &str = "dumpsys activity service com.android.systemui/.SystemUIService | grep -E 'isBouncerShowing|com.android.keyguard.Keyguard[A-Za-z]*View[{]'";

/// Whether [`ANDROID_BOUNCER_COMMAND`]'s output shows the PIN bouncer on screen: SystemUI says its
/// bouncer is showing and a `KeyguardPINView` is visible (a pattern or password bouncer, or a
/// hidden PIN view, is `false`). `None` when SystemUI said nothing about its bouncer (a SystemUI
/// whose dump differs): unknown, which never counts as up.
pub fn android_pin_bouncer(out: &str) -> Option<bool> {
    let mut showing = None;
    let mut pin_view = false;
    for line in out.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("isBouncerShowing():") {
            showing = Some(showing.unwrap_or(false) || v.trim() == "true");
        } else if let Some(rest) = line.strip_prefix("com.android.keyguard.KeyguardPINView{") {
            // `{<hash> V.E......`: the first flag is the view's visibility (V, I or G).
            pin_view |= rest.split_whitespace().nth(1).is_some_and(|flags| flags.starts_with('V'));
        }
    }
    showing.map(|s| s && pin_view)
}

/// A screen lock PIN: digits only. `Debug` prints no digit of it.
#[derive(Clone, PartialEq, Eq)]
pub struct Pin(String);

impl std::fmt::Debug for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pin(***)")
    }
}

impl Pin {
    /// A PIN checked: [`PIN_MIN`] to [`PIN_MAX`] ASCII digits. The error never holds the value.
    pub fn parse(v: &str) -> Result<Pin, String> {
        if v.len() < PIN_MIN || v.len() > PIN_MAX || !v.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("`pin` must be {PIN_MIN} to {PIN_MAX} digits"));
        }
        Ok(Pin(v.to_owned()))
    }

    /// The digits: only for the device.
    pub fn digits(&self) -> &str {
        &self.0
    }

    /// `text` with the PIN replaced by `***`: for an error a device command printed.
    pub fn redact(&self, text: &str) -> String {
        text.replace(&self.0, "***")
    }
}

/// One call: the platform, the PIN if given, and how long the whole call may take.
#[derive(Clone, Debug)]
pub struct Plan {
    pub platform: Platform,
    pub pin: Option<Pin>,
    pub timeout: Duration,
}

impl Plan {
    /// A call's plan, its parameters checked before the device is touched: iOS simulators have no
    /// passcode, so a PIN there is refused rather than ignored.
    pub fn new(platform: Platform, pin: Option<&str>, timeout: Option<Duration>) -> Result<Plan, String> {
        let pin = pin.map(Pin::parse).transpose()?;
        if platform == Platform::Ios && pin.is_some() {
            return Err("iOS simulators have no passcode: leave out `pin`".into());
        }
        let timeout = timeout.unwrap_or(DEFAULT_TIMEOUT);
        if timeout.is_zero() {
            return Err("`timeout_s` must be more than 0".into());
        }
        Ok(Plan { platform, pin, timeout })
    }
}

/// A device the plan drives. `elapsed` is the time since the call began (a fake clock in tests),
/// which every wait is measured against.
pub trait Unlock {
    /// The lock and screen state now.
    fn read(&mut self) -> Result<Foreground, String>;
    /// Turns the screen on (Android's wake key, iOS's Home button).
    fn wake(&mut self) -> Result<(), String>;
    /// Dismisses the keyguard (Android's `wm dismiss-keyguard`, iOS's swipe up from the bottom
    /// edge); a secure one raises its bouncer instead.
    fn dismiss(&mut self) -> Result<(), String>;
    /// Whether the PIN bouncer is on screen now ([`android_pin_bouncer`]); `None` when that can't
    /// be read.
    fn pin_bouncer(&mut self) -> Result<Option<bool>, String>;
    /// Types the PIN into the bouncer and confirms it.
    fn enter(&mut self, pin: &Pin) -> Result<(), String>;
    fn pause(&mut self, d: Duration);
    fn elapsed(&self) -> Duration;
}

/// What a call did and what the screen shows at its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The screen was off when the call began.
    pub was_asleep: bool,
    /// The keyguard was showing once the screen was on.
    pub was_locked: bool,
    /// `wake`, `dismiss` and `enter_pin`, in the order they ran.
    pub steps: Vec<&'static str>,
    /// The last read: unlocked (`keyguard_showing: false`).
    pub state: Foreground,
}

impl Outcome {
    /// The result as the API answers it: `{unlocked: true, was_asleep, was_locked, steps, state}`,
    /// `state` the last read as `foreground` answers it.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "unlocked": self.state.keyguard_showing == Some(false),
            "was_asleep": self.was_asleep,
            "was_locked": self.was_locked,
            "steps": self.steps,
            "state": self.state.to_json(),
        })
    }
}

/// Runs the plan: wake if the screen is off; done if no keyguard shows; refuse when an activity
/// shows over a keyguard that may be secure; dismiss; a non-secure keyguard is then waited out
/// (dismissed once more if it stays), a secure one gets the PIN once the PIN bouncer is on screen
/// (waited for up to [`BOUNCER_WAIT`]; if it never shows, nothing is typed). Ok only
/// when the last read says the keyguard is gone; every other end is an error saying why.
pub fn run(u: &mut impl Unlock, plan: &Plan) -> Result<Outcome, String> {
    let mut steps = Vec::new();
    let mut first = u.read()?;
    if plan.platform == Platform::Ios {
        // A lit lock screen may be one about to go dark. Dismissed before it does, the device ends
        // unlocked behind a dark screen that Home no longer wakes: wait the blanking out first.
        let until = (u.elapsed() + IOS_BLANK_LAG).min(plan.timeout);
        while first.keyguard_showing == Some(true) && first.screen_on == Some(true) && u.elapsed() < until {
            u.pause(POLL);
            first = u.read()?;
        }
    }
    let was_asleep = first.screen_on == Some(false);
    let mut now = first;
    if was_asleep {
        u.wake()?;
        steps.push("wake");
        u.pause(WAKE_SETTLE);
        now = u.read()?;
        // iOS's lock state can lag the screen coming on: read it until the screen says it is on.
        let until = u.elapsed() + CLEAR_WAIT;
        while now.screen_on == Some(false) && u.elapsed() < until.min(plan.timeout) {
            u.pause(POLL);
            now = u.read()?;
        }
    }
    let done = |steps: Vec<&'static str>, was_locked: bool, state: Foreground| Ok(Outcome { was_asleep, was_locked, steps, state });
    match now.keyguard_showing {
        None => return Err(format!("the lock state couldn't be read{}", if was_asleep { " (the screen was woken)" } else { "" })),
        Some(false) if now.screen_on == Some(false) => {
            return Err(format!("the device has no lock screen up, but its screen stayed dark for {CLEAR_WAIT:?} after waking it"));
        }
        Some(false) => return done(steps, false, now),
        Some(true) => {}
    }
    // iOS simulators have no passcode: their lock screen is never secure.
    let secure = if plan.platform == Platform::Ios { Some(false) } else { now.secure };
    if now.locked == Some(false) && secure != Some(false) {
        return Err("the keyguard is up behind an activity shown over it (a call, an alarm, the secure camera): finish \
                    or dismiss that activity, then call wake_and_unlock again; nothing was typed"
            .into());
    }
    u.dismiss()?;
    steps.push("dismiss");
    if secure == Some(false) {
        if let Some(state) = cleared(u, plan)? {
            return done(steps, true, state);
        }
        // A swipe that landed but didn't dismiss (iOS) or a keyguard slow to go: once more.
        u.dismiss()?;
        steps.push("dismiss");
        return match cleared(u, plan)? {
            Some(state) => done(steps, true, state),
            None => Err("the lock screen is still up after dismissing it twice".into()),
        };
    }
    let Some(pin) = &plan.pin else {
        if secure == Some(true) {
            return Err("the device has a secure lock (PIN, pattern or password): pass its `pin`".into());
        }
        // Not known to be secure: dismissing may have been enough.
        return match cleared(u, plan)? {
            Some(state) => done(steps, true, state),
            None => Err("the device is still locked and whether its lock is secure couldn't be read: pass its `pin` if it has one".into()),
        };
    };
    // Typed only once SystemUI says the PIN bouncer is on screen: a keyguard still showing is not
    // enough (a bouncer slow to come up, a swipe lock slow to go), and a misdirected attempt still
    // counts toward the lockout.
    let started = u.elapsed();
    let until = (started + BOUNCER_WAIT).min(plan.timeout);
    loop {
        let now = u.read()?;
        match (now.keyguard_showing, now.locked, now.secure) {
            (Some(false), _, _) => return done(steps, true, now),
            (Some(true), Some(true), secure) if secure != Some(false) => {}
            (None, _, _) => return Err("the lock state couldn't be read after dismissing the keyguard; the PIN wasn't entered".into()),
            _ => return Err("the keyguard isn't waiting for a PIN after dismissing it; the PIN wasn't entered".into()),
        }
        let bouncer = u.pin_bouncer()?;
        if bouncer == Some(true) {
            break;
        }
        if u.elapsed() >= until {
            return Err(match bouncer {
                None => "whether the PIN bouncer is on screen couldn't be read (SystemUI's dump said nothing about it); the PIN \
                         wasn't entered"
                    .into(),
                Some(_) => format!(
                    "the PIN bouncer didn't come up in the {:.1} s after dismissing the keyguard (a pattern or password lock, or \
                     a slow device); the PIN wasn't entered",
                    u.elapsed().saturating_sub(started).as_secs_f64()
                ),
            });
        }
        u.pause(POLL);
    }
    if u.elapsed() >= plan.timeout {
        return Err(timed_out(plan));
    }
    u.enter(pin).map_err(|e| pin.redact(&e))?;
    steps.push("enter_pin");
    match cleared(u, plan)? {
        Some(state) => done(steps, true, state),
        None => {
            Err("the device is still locked after the PIN was entered: is it the right PIN? (a wrong one counts toward the lockout)".into())
        }
    }
}

/// Reads until the keyguard is gone ([`CLEAR_WAIT`], within the call's limit): the read that says
/// so, or `None`. One read always happens, however little time is left.
fn cleared(u: &mut impl Unlock, plan: &Plan) -> Result<Option<Foreground>, String> {
    let until = (u.elapsed() + CLEAR_WAIT).min(plan.timeout);
    loop {
        let f = u.read()?;
        if f.keyguard_showing == Some(false) {
            return Ok(Some(f));
        }
        if u.elapsed() >= until {
            return Ok(None);
        }
        u.pause(POLL);
    }
}

fn timed_out(plan: &Plan) -> String {
    format!("wake_and_unlock ran out of its {} s; the device is still locked", plan.timeout.as_secs_f64())
}

#[cfg(test)]
mod tests;
