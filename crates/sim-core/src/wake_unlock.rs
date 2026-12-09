//! `wake_and_unlock` (#2450): wake the screen, dismiss the keyguard (entering a PIN when the lock
//! is secure and one is given), and say what the screen shows afterwards. The step plan is here,
//! over [`Unlock`], so it runs against a fake device in tests; `sim-api` drives it on Android over
//! adb (`input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `input text`) and on iOS through
//! the HID (Home to wake, a swipe up from the bottom edge to dismiss). The lock state is
//! [`Foreground`]'s, as `foreground` reads it (#2447).
//!
//! The plan follows AutoMobile's (`AndroidWakeAndUnlock.ts`, `IosLockScreenUnlocker.ts`): nothing
//! is typed into a keyguard that an activity shows over (a call, an alarm, the secure camera), into
//! one whose state can't be read, or after dismissing already unlocked it; a definitely
//! non-secure keyguard is only dismissed. A PIN is a secret: [`Pin`]'s `Debug` and every message
//! here leave it out, and the recorded step is `enter_pin`, never the digits.

use std::time::Duration;

use crate::foreground::Foreground;
use crate::platform::Platform;

/// The shortest PIN Android accepts.
pub const PIN_MIN: usize = 4;
/// The longest PIN taken (`screen_lock`'s bound too; the settings UI stops at 16).
pub const PIN_MAX: usize = 64;

/// How long the screen gets to come on after the wake key before the lock is read again.
pub const WAKE_SETTLE: Duration = Duration::from_millis(500);
/// How long the bouncer gets to come up after `wm dismiss-keyguard` before a PIN is typed.
pub const BOUNCER_SETTLE: Duration = Duration::from_millis(900);
/// How often the lock is read while waiting for it to clear.
pub const POLL: Duration = Duration::from_millis(250);
/// How long one wait for the keyguard to clear lasts.
pub const CLEAR_WAIT: Duration = Duration::from_millis(3000);
/// The whole call's default limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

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
/// (dismissed once more if it stays), a secure one gets the PIN once the bouncer is up. Ok only
/// when the last read says the keyguard is gone; every other end is an error saying why.
pub fn run(u: &mut impl Unlock, plan: &Plan) -> Result<Outcome, String> {
    let mut steps = Vec::new();
    let first = u.read()?;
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
    u.pause(BOUNCER_SETTLE);
    let bouncer = u.read()?;
    match (bouncer.keyguard_showing, bouncer.locked, bouncer.secure) {
        (Some(false), _, _) => return done(steps, true, bouncer),
        (Some(true), Some(true), secure) if secure != Some(false) => {}
        (None, _, _) => return Err("the lock state couldn't be read after dismissing the keyguard; the PIN wasn't entered".into()),
        _ => return Err("the keyguard isn't waiting for a PIN after dismissing it; the PIN wasn't entered".into()),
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
