//! The recovery policy for a lost device and each AVD's restart budget over a rolling window
//! (#3571, part of #2466). Pure: the caller passes `now` in milliseconds, so a test drives a fake
//! clock and nothing here sleeps.
//!
//! The policy is `{on_loss, max_attempts}`. `max_attempts` is a strict integer from 1 to 10,
//! default 2; anything else falls back to the default with a warning. `on_loss` is `1`/`0` (or
//! `true`/`false` in a pool file's JSON); an explicit `0` also opts out of session continuity.
//!
//! The budget counts restart attempts per target and prunes those older than the window (15
//! minutes by default). A restart that never touched the emulator (cancelled, or refused
//! admission) is [refunded](RestartBudget::refund), and an admission refusal is retried within
//! its own [`AdmissionRetry`] deadline, so a host at its boot limit doesn't spend a device's
//! crash restarts.

use std::collections::HashMap;

use serde_json::Value;

/// Default `max_attempts`.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 2;
/// The largest `max_attempts`.
pub const MAX_ATTEMPTS: u32 = 10;
/// Default rolling window the budget counts attempts over: 15 minutes.
pub const DEFAULT_WINDOW_MS: u64 = 15 * 60 * 1000;
/// The wait before a restart that follows an earlier attempt in the window.
pub const BACKOFF_MS: u64 = 1_000;
/// Default wait before retrying a refused admission when the refusal carries no hint.
pub const DEFAULT_ADMISSION_RETRY_AFTER_MS: u64 = 5_000;
/// Default window an admission refusal is retried within (the device ready timeout).
pub const DEFAULT_ADMISSION_WINDOW_MS: u64 = 180_000;

/// What to do with a lost device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryPolicy {
    /// Restart devices that are lost while idle or unbound.
    pub on_loss: bool,
    /// Restart attempts per target within the window, 1 to 10.
    pub max_attempts: u32,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self { on_loss: false, max_attempts: DEFAULT_MAX_ATTEMPTS }
    }
}

/// A policy and what was wrong with the values it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPolicy {
    pub policy: RecoveryPolicy,
    /// One entry per rejected value; the policy already fell back for each.
    pub warnings: Vec<String>,
    /// Whether a session bound to a broker-owned device survives losing it: on unless `on_loss`
    /// was explicitly `0`.
    pub continuity: bool,
}

/// Strict base-ten integer: no sign, padding, fraction or leading zero.
fn strict_positive(s: &str) -> Option<u64> {
    let mut bytes = s.bytes();
    match bytes.next() {
        Some(b'1'..=b'9') if bytes.all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => None,
    }
}

impl RecoveryPolicy {
    /// Parses the two values as text: `on_loss` is `1` or `0`, `max_attempts` a strict integer
    /// from 1 to 10. A bad value keeps its default and adds a warning.
    pub fn from_values(on_loss: Option<&str>, max_attempts: Option<&str>) -> ParsedPolicy {
        let mut warnings = Vec::new();
        let mut policy = RecoveryPolicy::default();
        let mut continuity = true;
        match on_loss {
            Some("1") => policy.on_loss = true,
            Some("0") => continuity = false,
            Some(other) => warnings.push(format!("Invalid recovery on_loss value {other:?}; using 0.")),
            None => {}
        }
        if let Some(raw) = max_attempts {
            match strict_positive(raw).filter(|n| *n <= u64::from(MAX_ATTEMPTS)) {
                Some(n) => policy.max_attempts = n as u32,
                None => warnings.push(format!("Invalid recovery max_attempts value {raw:?}; using {DEFAULT_MAX_ATTEMPTS}.")),
            }
        }
        ParsedPolicy { policy, warnings, continuity }
    }

    /// Parses a pool file's JSON (the shape `pool_state` reads): `recovery_on_loss` and
    /// `recovery_max_attempts`, each a number, a boolean or a string, so a hand-written
    /// `"recovery_max_attempts": 3` and `"3"` read the same. Absent keys take the defaults.
    pub fn from_json(v: &Value) -> ParsedPolicy {
        fn text(v: Option<&Value>) -> Option<String> {
            match v? {
                Value::Null => None,
                Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_owned()),
                Value::Number(n) => Some(n.to_string()),
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            }
        }
        let on_loss = text(v.get("recovery_on_loss"));
        let max = text(v.get("recovery_max_attempts"));
        Self::from_values(on_loss.as_deref(), max.as_deref())
    }
}

/// Why a restart isn't allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exhausted {
    pub used: u32,
    pub max: u32,
    pub window_minutes: u64,
}

impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "restart budget exhausted ({}/{} within the last {}m): recovery is off for this device until an attempt ages out",
            self.used, self.max, self.window_minutes
        )
    }
}

/// Restart attempts per target over a rolling window.
#[derive(Clone, Debug)]
pub struct RestartBudget {
    max_attempts: u32,
    window_ms: u64,
    attempts: HashMap<String, Vec<u64>>,
}

impl Default for RestartBudget {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ATTEMPTS, DEFAULT_WINDOW_MS)
    }
}

impl RestartBudget {
    pub fn new(max_attempts: u32, window_ms: u64) -> Self {
        Self { max_attempts, window_ms, attempts: HashMap::new() }
    }

    /// The key a target is counted under.
    pub fn key(platform: &str, name: &str) -> String {
        format!("{platform}:{name}")
    }

    /// Attempts of `key` still inside the window at `now`, oldest first; prunes the rest.
    pub fn used(&mut self, key: &str, now: u64) -> u32 {
        let window = self.window_ms;
        let Some(list) = self.attempts.get_mut(key) else { return 0 };
        list.retain(|at| now.saturating_sub(*at) < window);
        let n = list.len() as u32;
        if list.is_empty() {
            self.attempts.remove(key);
        }
        n
    }

    /// Whether a restart of `key` is allowed at `now`.
    pub fn check(&mut self, key: &str, now: u64) -> Result<(), Exhausted> {
        let used = self.used(key, now);
        if used >= self.max_attempts {
            return Err(Exhausted { used, max: self.max_attempts, window_minutes: (self.window_ms / 60_000).max(1) });
        }
        Ok(())
    }

    /// Spends one attempt at `now`, or says the budget is full. Returns the attempt's number,
    /// counting those still in the window.
    pub fn begin(&mut self, key: &str, now: u64) -> Result<u32, Exhausted> {
        self.check(key, now)?;
        let list = self.attempts.entry(key.to_owned()).or_default();
        list.push(now);
        Ok(list.len() as u32)
    }

    /// Gives back the latest attempt: the restart never touched the emulator (it was cancelled
    /// or admission refused it), so it isn't a crash.
    pub fn refund(&mut self, key: &str) {
        if let Some(list) = self.attempts.get_mut(key) {
            list.pop();
            if list.is_empty() {
                self.attempts.remove(key);
            }
        }
    }

    /// Forgets `key`, e.g. after its AVD is deleted.
    pub fn clear(&mut self, key: &str) {
        self.attempts.remove(key);
    }

    /// The wait before the next restart when `used` attempts are in the window: none for the
    /// first, [`BACKOFF_MS`] after.
    pub fn backoff_ms(used: u32) -> u64 {
        if used == 0 { 0 } else { BACKOFF_MS }
    }
}

/// The deadline an admission refusal is retried within, kept apart from the crash budget. It
/// starts at the first refusal of one recovery.
#[derive(Clone, Copy, Debug)]
pub struct AdmissionRetry {
    window_ms: u64,
    deadline: Option<u64>,
}

impl Default for AdmissionRetry {
    fn default() -> Self {
        Self::new(DEFAULT_ADMISSION_WINDOW_MS)
    }
}

impl AdmissionRetry {
    pub fn new(window_ms: u64) -> Self {
        Self { window_ms, deadline: None }
    }

    /// A refusal at `now` with the host's `retry_after_ms` hint: how long to wait, the hint
    /// clipped to what is left of the window.
    pub fn refused(&mut self, now: u64, retry_after_ms: Option<u64>) -> u64 {
        let deadline = *self.deadline.get_or_insert(now.saturating_add(self.window_ms));
        retry_after_ms.unwrap_or(DEFAULT_ADMISSION_RETRY_AFTER_MS).min(deadline.saturating_sub(now))
    }

    /// Whether the window is used up at `now`, after the wait: stop retrying.
    pub fn expired(&self, now: u64) -> bool {
        self.deadline.is_some_and(|d| now >= d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- deviceRecoveryPolicy.test.ts ---

    #[test]
    fn broad_recovery_off_while_continuity_defaults_on() {
        let p = RecoveryPolicy::from_values(None, None);
        assert_eq!(p.policy, RecoveryPolicy { on_loss: false, max_attempts: DEFAULT_MAX_ATTEMPTS });
        assert!(p.warnings.is_empty());
        assert!(p.continuity);
    }

    #[test]
    fn accepts_only_strict_values() {
        let p = RecoveryPolicy::from_values(Some("1"), Some("3"));
        assert_eq!(p.policy, RecoveryPolicy { on_loss: true, max_attempts: 3 });
        assert!(p.warnings.is_empty());
        assert_eq!(RecoveryPolicy::from_values(None, Some("10")).policy.max_attempts, 10);
    }

    #[test]
    fn zero_is_an_explicit_opt_out() {
        let p = RecoveryPolicy::from_values(Some("0"), None);
        assert_eq!(p.policy, RecoveryPolicy::default());
        assert!(p.warnings.is_empty());
        assert!(!p.continuity);
    }

    #[test]
    fn bad_values_fall_back_with_one_warning() {
        for (on_loss, max) in [
            (Some(" 1 "), None),
            (Some("true"), None),
            (None, Some("1.5")),
            (None, Some("0")),
            (None, Some("999")),
            (None, Some("11")),
            (None, Some("01")),
            (None, Some("-1")),
            (None, Some(" 2")),
            (None, Some("")),
        ] {
            let p = RecoveryPolicy::from_values(on_loss, max);
            assert_eq!(p.policy, RecoveryPolicy::default(), "{on_loss:?} {max:?}");
            assert_eq!(p.warnings.len(), 1, "{on_loss:?} {max:?}");
            assert!(p.continuity);
        }
    }

    #[test]
    fn a_pool_file_carries_the_policy() {
        let v: Value = serde_json::from_str(r#"{"recovery_on_loss": true, "recovery_max_attempts": 3}"#).expect("test input");
        let p = RecoveryPolicy::from_json(&v);
        assert_eq!(p.policy, RecoveryPolicy { on_loss: true, max_attempts: 3 });
        assert!(p.warnings.is_empty());
        let v: Value = serde_json::from_str(r#"{"recovery_on_loss": "0", "recovery_max_attempts": "4"}"#).expect("test input");
        let p = RecoveryPolicy::from_json(&v);
        assert_eq!(p.policy, RecoveryPolicy { on_loss: false, max_attempts: 4 });
        assert!(!p.continuity);
        let v: Value = serde_json::from_str(r#"{"recovery_max_attempts": 1.5}"#).expect("test input");
        assert_eq!(RecoveryPolicy::from_json(&v).warnings.len(), 1);
        assert_eq!(RecoveryPolicy::from_json(&serde_json::json!({})), RecoveryPolicy::from_values(None, None));
    }

    // --- androidDeviceReboot.test.ts: its `run`, on a fake clock ---

    #[derive(Debug, PartialEq)]
    enum Outcome {
        Done,
        Cancelled,
        Failed,
        Refused(Option<u64>),
    }

    struct Clock {
        now: u64,
        sleeps: Vec<u64>,
    }

    impl Clock {
        fn new() -> Self {
            Self { now: 0, sleeps: Vec::new() }
        }
        fn sleep(&mut self, ms: u64) {
            self.sleeps.push(ms);
            self.now += ms;
        }
    }

    /// `BoundedAndroidDeviceReboot.run`: true when a restart succeeded.
    fn run(
        budget: &mut RestartBudget,
        clock: &mut Clock,
        key: &str,
        max: u32,
        admission_window: u64,
        mut reboot: impl FnMut(&Clock) -> Outcome,
    ) -> bool {
        let mut admission = AdmissionRetry::new(admission_window);
        let mut retry = true;
        if budget.check(key, clock.now).is_err() {
            return false;
        }
        let used = budget.used(key, clock.now);
        if used > 0 {
            clock.sleep(RestartBudget::backoff_ms(used));
        }
        while budget.used(key, clock.now) < max && retry {
            budget.begin(key, clock.now).expect("test input");
            match reboot(clock) {
                Outcome::Done => return true,
                Outcome::Cancelled => {
                    budget.refund(key);
                    return false;
                }
                Outcome::Refused(hint) => {
                    budget.refund(key);
                    let wait = admission.refused(clock.now, hint);
                    clock.sleep(wait);
                    retry = !admission.expired(clock.now);
                }
                Outcome::Failed => {
                    let used = budget.used(key, clock.now);
                    if used < max {
                        clock.sleep(RestartBudget::backoff_ms(used));
                    }
                }
            }
        }
        false
    }

    const KEY: &str = "android:Pixel 8";
    const READY: u64 = 180_000;

    fn run_ok(b: &mut RestartBudget, c: &mut Clock, max: u32) -> bool {
        run(b, c, KEY, max, READY, |_| Outcome::Done)
    }

    #[test]
    fn success_after_a_successful_reboot() {
        let mut b = RestartBudget::new(1, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        let mut n = 0;
        assert!(run(&mut b, &mut c, KEY, 1, READY, |_| {
            n += 1;
            Outcome::Done
        }));
        assert_eq!(n, 1);
    }

    #[test]
    fn stops_after_the_configured_failed_attempts() {
        let mut b = RestartBudget::new(1, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        let mut n = 0;
        assert!(!run(&mut b, &mut c, KEY, 1, READY, |_| {
            n += 1;
            Outcome::Failed
        }));
        assert_eq!(n, 1);
    }

    #[test]
    fn backs_off_once_before_the_final_retry() {
        let mut b = RestartBudget::new(2, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        let mut n = 0;
        assert!(!run(&mut b, &mut c, KEY, 2, READY, |_| {
            n += 1;
            Outcome::Failed
        }));
        assert_eq!(n, 2);
        assert_eq!(c.sleeps, [1_000]);
    }

    #[test]
    fn back_to_back_cycles_exhaust_the_target_budget() {
        let mut b = RestartBudget::new(2, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        assert!(run_ok(&mut b, &mut c, 2));
        assert!(run_ok(&mut b, &mut c, 2));
        assert!(!run_ok(&mut b, &mut c, 2));
        assert_eq!(c.sleeps, [1_000]);
    }

    #[test]
    fn attempts_age_out_of_the_window() {
        let hour = 60 * 60 * 1000;
        let mut b = RestartBudget::new(2, hour);
        let mut c = Clock::new();
        assert!(run_ok(&mut b, &mut c, 2));
        assert!(run_ok(&mut b, &mut c, 2));
        assert!(!run_ok(&mut b, &mut c, 2));
        c.now += 24 * hour;
        assert!(run_ok(&mut b, &mut c, 2));
    }

    #[test]
    fn the_window_edge_is_exclusive() {
        let mut b = RestartBudget::new(1, 1_000);
        b.begin(KEY, 0).expect("test input");
        assert_eq!(b.used(KEY, 999), 1);
        assert_eq!(b.used(KEY, 1_000), 0);
    }

    #[test]
    fn a_cancelled_recovery_is_not_charged() {
        let mut b = RestartBudget::new(1, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        assert!(!run(&mut b, &mut c, KEY, 1, READY, |_| Outcome::Cancelled));
        assert!(run_ok(&mut b, &mut c, 1));
    }

    #[test]
    fn backoff_that_crosses_the_window_boundary_re_prunes() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        assert!(run_ok(&mut b, &mut c, 2));
        c.now += 899_500;
        let mut n = 0;
        assert!(run(&mut b, &mut c, KEY, 2, READY, |_| {
            n += 1;
            if n == 1 { Outcome::Failed } else { Outcome::Done }
        }));
        assert_eq!(n, 2);
        assert_eq!(c.now, 901_500);
    }

    #[test]
    fn clear_forgets_a_target() {
        let mut b = RestartBudget::new(1, DEFAULT_WINDOW_MS);
        let mut c = Clock::new();
        assert!(run_ok(&mut b, &mut c, 1));
        assert!(!run_ok(&mut b, &mut c, 1));
        b.clear(KEY);
        assert!(run_ok(&mut b, &mut c, 1));
    }

    #[test]
    fn exhaustion_says_what_was_used() {
        let mut b = RestartBudget::default();
        b.begin(KEY, 0).expect("test input");
        b.begin(KEY, 1).expect("test input");
        let e = b.begin(KEY, 2).expect_err("budget full");
        assert_eq!(e, Exhausted { used: 2, max: 2, window_minutes: 15 });
        assert!(e.to_string().contains("2/2 within the last 15m"));
    }

    #[test]
    fn targets_are_counted_apart() {
        let mut b = RestartBudget::new(1, DEFAULT_WINDOW_MS);
        b.begin(&RestartBudget::key("android", "A"), 0).expect("test input");
        assert!(b.check(&RestartBudget::key("android", "B"), 0).is_ok());
        assert!(b.check(&RestartBudget::key("ios", "A"), 0).is_ok());
        assert!(b.check(&RestartBudget::key("android", "A"), 0).is_err());
    }

    // --- recoveryRelaunchCapacityRefusalSpendsCrashBudget.test.ts ---

    fn always_refused(hint: Option<u64>) -> (RestartBudget, Clock, Vec<u64>, bool) {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        let mut at = Vec::new();
        let ok = run(&mut b, &mut c, KEY, 2, READY, |c| {
            at.push(c.now);
            Outcome::Refused(hint)
        });
        (b, c, at, ok)
    }

    #[test]
    fn capacity_refusals_do_not_spend_the_crash_budget() {
        let (mut b, mut c, at, ok) = always_refused(Some(5_000));
        assert!(!ok);
        assert_eq!(c.now, READY);
        assert_eq!(at, (0..36).map(|i| i * 5_000).collect::<Vec<_>>());
        assert_eq!(b.used(KEY, c.now), 0);
        c.now += 60_000;
        assert!(run_ok(&mut b, &mut c, 2));
        assert_eq!(b.used(KEY, c.now), 1);
    }

    #[test]
    fn control_a_launch_that_crashes_twice_exhausts_the_budget() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        let mut launches = 0;
        for _ in 0..2 {
            assert!(!run(&mut b, &mut c, KEY, 2, READY, |_| {
                launches += 1;
                Outcome::Failed
            }));
        }
        assert_eq!((launches, c.now), (2, 1_000));
    }

    #[test]
    fn capacity_frees_mid_window() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        let mut calls = 0;
        assert!(run(&mut b, &mut c, KEY, 2, 12_000, |_| {
            calls += 1;
            if calls == 1 { Outcome::Refused(Some(7_000)) } else { Outcome::Done }
        }));
        assert_eq!((c.sleeps.clone(), c.now), (vec![7_000], 7_000));
    }

    #[test]
    fn discovery_refusals_without_a_hint_clip_the_last_wait() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        let mut at = Vec::new();
        assert!(!run(&mut b, &mut c, KEY, 2, 12_000, |c| {
            at.push(c.now);
            Outcome::Refused(None)
        }));
        assert_eq!(at, [0, 5_000, 10_000]);
        assert_eq!(c.sleeps, [5_000, 5_000, 2_000]);
        assert_eq!(c.now, 12_000);
        assert_eq!(b.used(KEY, c.now), 0);
        assert!(run_ok(&mut b, &mut c, 2));
    }

    #[test]
    fn refusals_then_one_crash_charge_one_failed_launch() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        let mut calls = 0;
        let mut numbers = Vec::new();
        assert!(run(&mut b, &mut c, KEY, 2, 12_000, |_| {
            calls += 1;
            match calls {
                1 | 2 => Outcome::Refused(None),
                3 => Outcome::Failed,
                _ => Outcome::Done,
            }
        }));
        assert_eq!(c.sleeps, [5_000, 5_000, 1_000]);
        assert_eq!(calls, 4);
        numbers.push(b.used(KEY, c.now));
        assert_eq!(numbers, [2]);
    }

    #[test]
    fn a_long_hint_is_clipped_to_the_remaining_window() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        assert!(!run(&mut b, &mut c, KEY, 2, 7_000, |_| Outcome::Refused(None)));
        assert_eq!(c.sleeps, [5_000, 2_000]);
        assert_eq!(c.now, 7_000);
    }

    #[test]
    fn the_refusal_window_starts_after_the_backoff_and_preserves_the_budget() {
        let mut b = RestartBudget::default();
        let mut c = Clock::new();
        assert!(run_ok(&mut b, &mut c, 2));
        let mut at = Vec::new();
        assert!(!run(&mut b, &mut c, KEY, 2, 7_000, |c| {
            at.push(c.now);
            Outcome::Refused(None)
        }));
        assert_eq!(at, [1_000, 6_000]);
        assert_eq!(c.now, 8_000);
        assert!(run_ok(&mut b, &mut c, 2));
        // Only the two genuine launches spent the two-attempt budget.
        assert!(!run_ok(&mut b, &mut c, 2));
    }

    #[test]
    fn admission_retry_starts_its_deadline_at_the_first_refusal() {
        let mut a = AdmissionRetry::new(10_000);
        assert!(!a.expired(1_000_000));
        assert_eq!(a.refused(100, Some(3_000)), 3_000);
        assert_eq!(a.refused(3_100, Some(30_000)), 7_000);
        assert!(!a.expired(10_099));
        assert!(a.expired(10_100));
    }
}
