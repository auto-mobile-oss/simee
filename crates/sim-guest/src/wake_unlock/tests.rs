use super::*;

/// A device with a keyguard: asleep or not, secure (with a PIN) or not, maybe with an activity
/// shown over it, and a clock that moves only when the plan waits or reads.
#[derive(Default)]
struct Fake {
    asleep: bool,
    keyguard: bool,
    /// The PIN that unlocks it; `None` is a swipe lock.
    pin: Option<&'static str>,
    /// `secure` reads as unknown.
    secure_unknown: bool,
    occluded: bool,
    /// Dismissals a swipe lock needs before it goes (a swipe that lands without dismissing).
    stubborn: u32,
    /// Dismissal alone clears a secure lock (a trusted device, a biometric).
    trusted: bool,
    /// The lock can't be read at all.
    unreadable: bool,
    /// The PIN bouncer is on screen.
    bouncer: bool,
    /// Bouncer reads after a dismissal before the bouncer shows (a slow bouncer); `u32::MAX`: it
    /// never does.
    bouncer_late: u32,
    /// The bouncer's state can't be read (`pin_bouncer` answers `None`).
    bouncer_unreadable: bool,
    /// Reads a swipe keyguard stays up after a dismissal before it goes (a slow swipe lock).
    slow_clear: u32,
    /// A PIN was typed while no PIN bouncer was on screen.
    typed_blind: bool,
    /// When the screen goes dark by itself (iOS, a moment after the side button locked it).
    blanks_at: Option<Duration>,
    /// Waking doesn't light it.
    dark: bool,
    clock: Duration,
    /// What reached the device, in order: `wake`, `dismiss`, `enter <digits>`.
    log: Vec<String>,
}

impl Unlock for Fake {
    fn read(&mut self) -> Result<Foreground, String> {
        self.clock += Duration::from_millis(40);
        if self.blanks_at.is_some_and(|at| self.clock >= at) {
            self.blanks_at = None;
            self.asleep = true;
        }
        if self.unreadable {
            return Ok(Foreground::default());
        }
        if self.keyguard && self.slow_clear > 0 && self.log.last().is_some_and(|l| l == "dismiss") {
            self.slow_clear -= 1;
            if self.slow_clear == 0 {
                self.keyguard = false;
            }
        }
        Ok(Foreground {
            screen_on: Some(!self.asleep),
            keyguard_showing: Some(self.keyguard),
            locked: Some(self.keyguard && !self.occluded),
            secure: if self.secure_unknown { None } else { Some(self.pin.is_some()) },
            ..Foreground::default()
        })
    }

    fn wake(&mut self) -> Result<(), String> {
        self.log.push("wake".into());
        self.asleep = self.dark;
        Ok(())
    }

    fn dismiss(&mut self) -> Result<(), String> {
        self.log.push("dismiss".into());
        if self.pin.is_some() && !self.trusted {
            self.bouncer = self.bouncer_late == 0;
        } else if self.slow_clear > 0 {
            // Goes after `slow_clear` reads.
        } else if self.stubborn > 0 {
            self.stubborn -= 1;
        } else {
            self.keyguard = false;
        }
        Ok(())
    }

    fn pin_bouncer(&mut self) -> Result<Option<bool>, String> {
        self.clock += Duration::from_millis(40);
        if self.bouncer_unreadable {
            return Ok(None);
        }
        if !self.bouncer && self.pin.is_some() && self.log.iter().any(|l| l == "dismiss") && self.bouncer_late != u32::MAX {
            self.bouncer_late = self.bouncer_late.saturating_sub(1);
            self.bouncer = self.bouncer_late == 0;
        }
        Ok(Some(self.bouncer))
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        self.log.push(format!("enter {}", pin.digits()));
        self.typed_blind |= !self.bouncer;
        if self.bouncer && self.pin == Some(pin.digits()) {
            self.keyguard = false;
        }
        Ok(())
    }

    fn pause(&mut self, d: Duration) {
        self.clock += d;
    }

    fn elapsed(&self) -> Duration {
        self.clock
    }
}

fn android(pin: Option<&str>) -> Plan {
    Plan::new(Platform::Android, pin, None).expect("plan")
}

#[test]
fn an_unlocked_awake_device_is_left_alone() {
    let mut d = Fake::default();
    let out = run(&mut d, &android(None)).expect("unlocked");
    assert!(d.log.is_empty(), "{:?}", d.log);
    assert!(!out.was_asleep && !out.was_locked && out.steps.is_empty());
    assert_eq!(out.state.keyguard_showing, Some(false));
}

#[test]
fn an_asleep_swipe_locked_device_is_woken_and_dismissed() {
    let mut d = Fake { asleep: true, keyguard: true, ..Fake::default() };
    let out = run(&mut d, &android(None)).expect("unlocked");
    assert_eq!(d.log, ["wake", "dismiss"]);
    assert_eq!(out.steps, ["wake", "dismiss"]);
    assert!(out.was_asleep && out.was_locked);
    assert_eq!((out.state.screen_on, out.state.keyguard_showing), (Some(true), Some(false)));
}

#[test]
fn a_dismissal_that_lands_without_dismissing_is_tried_once_more() {
    let mut d = Fake { keyguard: true, stubborn: 1, ..Fake::default() };
    let out = run(&mut d, &android(None)).expect("second dismissal");
    assert_eq!(out.steps, ["dismiss", "dismiss"]);
    let mut d = Fake { keyguard: true, stubborn: 5, ..Fake::default() };
    let err = run(&mut d, &android(None)).expect_err("never dismissed");
    assert!(err.contains("still up"), "{err}");
    assert_eq!(d.log, ["dismiss", "dismiss"], "it dismissed more than twice");
}

#[test]
fn a_secure_lock_takes_the_pin_after_the_bouncer_is_up() {
    let mut d = Fake { asleep: true, keyguard: true, pin: Some("4821"), ..Fake::default() };
    let out = run(&mut d, &android(Some("4821"))).expect("unlocked");
    assert_eq!(d.log, ["wake", "dismiss", "enter 4821"]);
    assert_eq!(out.steps, ["wake", "dismiss", "enter_pin"]);
    assert_eq!(out.state.keyguard_showing, Some(false));
}

#[test]
fn a_secure_lock_without_a_pin_is_refused_before_anything_is_typed() {
    let mut d = Fake { keyguard: true, pin: Some("4821"), ..Fake::default() };
    let err = run(&mut d, &android(None)).expect_err("needs a pin");
    assert!(err.contains("pass its `pin`"), "{err}");
    assert_eq!(d.log, ["dismiss"], "only the dismissal that raised the bouncer");
}

#[test]
fn a_wrong_pin_is_an_error_that_never_holds_a_pin() {
    let mut d = Fake { keyguard: true, pin: Some("4821"), ..Fake::default() };
    let err = run(&mut d, &android(Some("1111"))).expect_err("wrong pin");
    assert!(err.contains("right PIN"), "{err}");
    assert!(!err.contains("1111") && !err.contains("4821"), "{err}");
    assert_eq!(d.log, ["dismiss", "enter 1111"], "the PIN was entered once, not retried");
}

#[test]
fn a_secure_lock_that_dismissal_cleared_gets_no_pin() {
    let mut d = Fake { keyguard: true, pin: Some("4821"), trusted: true, ..Fake::default() };
    let out = run(&mut d, &android(Some("4821"))).expect("trusted");
    assert_eq!(d.log, ["dismiss"], "a PIN was typed into an unlocked device");
    assert_eq!(out.steps, ["dismiss"]);
}

#[test]
fn an_occluded_keyguard_is_refused_with_nothing_sent() {
    let mut d = Fake { keyguard: true, occluded: true, pin: Some("4821"), ..Fake::default() };
    let err = run(&mut d, &android(Some("4821"))).expect_err("occluded");
    assert!(err.contains("shown over it"), "{err}");
    assert!(d.log.is_empty(), "{:?}", d.log);
    // A definitely non-secure keyguard behind an activity needs no credential: dismissed.
    let mut d = Fake { keyguard: true, occluded: true, ..Fake::default() };
    run(&mut d, &android(None)).expect("swipe lock behind an activity");
    assert_eq!(d.log, ["dismiss"]);
}

#[test]
fn an_unknown_secure_state_is_dismissed_and_then_needs_a_pin() {
    let mut d = Fake { keyguard: true, secure_unknown: true, ..Fake::default() };
    run(&mut d, &android(None)).expect("a swipe lock after all");
    let mut d = Fake { keyguard: true, secure_unknown: true, pin: Some("4821"), ..Fake::default() };
    let err = run(&mut d, &android(None)).expect_err("secure after all");
    assert!(err.contains("pass its `pin` if it has one"), "{err}");
    // With a PIN, the bouncer that dismissal raised takes it.
    let mut d = Fake { keyguard: true, secure_unknown: true, pin: Some("4821"), ..Fake::default() };
    run(&mut d, &android(Some("4821"))).expect("unlocked");
    assert_eq!(d.log, ["dismiss", "enter 4821"]);
}

#[test]
fn an_unreadable_lock_is_an_error_after_waking() {
    let mut d = Fake { unreadable: true, ..Fake::default() };
    let err = run(&mut d, &android(None)).expect_err("unreadable");
    assert!(err.contains("couldn't be read"), "{err}");
    assert!(d.log.is_empty());
}

#[test]
fn ios_dismisses_without_a_pin_and_refuses_one() {
    let ios = Plan::new(Platform::Ios, None, None).expect("plan");
    // iOS reads no `secure`: its lock screen is a swipe lock.
    let mut d = Fake { asleep: true, keyguard: true, secure_unknown: true, ..Fake::default() };
    let out = run(&mut d, &ios).expect("unlocked");
    assert_eq!(out.steps, ["wake", "dismiss"]);
    let err = Plan::new(Platform::Ios, Some("1234"), None).expect_err("pin on iOS");
    assert!(err.contains("no passcode") && !err.contains("1234"), "{err}");
}

/// #4749: a swipe on a lock screen that was still to go dark left the device unlocked and dark, and
/// the call said it was done.
#[test]
fn ios_waits_for_a_fresh_lock_to_go_dark_before_waking_it() {
    let ios = Plan::new(Platform::Ios, None, None).expect("plan");
    let fresh = || Fake { keyguard: true, blanks_at: Some(Duration::from_millis(1300)), ..Fake::default() };
    let mut d = fresh();
    let out = run(&mut d, &ios).expect("unlocked");
    assert_eq!(out.steps, ["wake", "dismiss"]);
    assert_eq!((out.state.screen_on, d.blanks_at), (Some(true), None), "nothing left to darken it");
    // One that stays lit is dismissed after the wait.
    let mut d = Fake { keyguard: true, ..Fake::default() };
    assert_eq!(run(&mut d, &ios).expect("unlocked").steps, ["dismiss"]);
}

#[test]
fn a_screen_that_stays_dark_is_an_error() {
    let mut d = Fake { asleep: true, dark: true, ..Fake::default() };
    let err = run(&mut d, &Plan::new(Platform::Ios, None, None).expect("plan")).expect_err("dark");
    assert!(err.contains("stayed dark"), "{err}");
}

#[test]
fn pins_are_checked_and_never_printed() {
    for bad in ["123", "12a4", "-1234", "12 34", &"1".repeat(PIN_MAX + 1)] {
        let err = Pin::parse(bad).expect_err(bad);
        assert!(err.contains("`pin`") && !err.contains(bad), "{err}");
    }
    let pin = Pin::parse("4821").expect("pin");
    assert_eq!(format!("{pin:?}"), "Pin(***)");
    assert_eq!(format!("{:?}", android(Some("4821"))).matches("4821").count(), 0);
    assert_eq!(pin.redact("input text 4821 failed"), "input text *** failed");
}

#[test]
fn waits_are_bounded_by_the_call_timeout() {
    let plan = Plan::new(Platform::Android, None, Some(Duration::from_millis(600))).expect("plan");
    let mut d = Fake { keyguard: true, stubborn: 5, ..Fake::default() };
    let _ = run(&mut d, &plan).expect_err("never dismissed");
    assert!(d.clock < Duration::from_secs(2), "waited {:?} on a 600 ms limit", d.clock);
    assert!(Plan::new(Platform::Android, None, Some(Duration::ZERO)).is_err());
}

#[test]
fn a_slow_bouncer_gets_the_pin_only_once_it_is_on_screen() {
    // The bouncer shows on the 8th read after the dismissal, well past a fixed settle time.
    let mut d = Fake { keyguard: true, pin: Some("4821"), bouncer_late: 8, ..Fake::default() };
    let out = run(&mut d, &android(Some("4821"))).expect("unlocked");
    assert!(!d.typed_blind, "the PIN was typed before the bouncer was up");
    assert_eq!(d.log, ["dismiss", "enter 4821"]);
    assert_eq!(out.steps, ["dismiss", "enter_pin"]);
}

#[test]
fn a_bouncer_that_never_comes_up_is_an_error_with_nothing_typed() {
    for d in [
        Fake { keyguard: true, pin: Some("4821"), bouncer_late: u32::MAX, ..Fake::default() },
        Fake { keyguard: true, pin: Some("4821"), bouncer_unreadable: true, ..Fake::default() },
    ] {
        let mut d = d;
        let err = run(&mut d, &android(Some("4821"))).expect_err("no bouncer");
        assert!(err.contains("bouncer") && err.contains("wasn't entered"), "{err}");
        assert!(!err.contains("4821"), "{err}");
        assert_eq!(d.log, ["dismiss"], "something was typed without a bouncer");
        assert!(d.clock < DEFAULT_TIMEOUT, "waited {:?}", d.clock);
    }
}

#[test]
fn an_unknown_secure_state_with_a_pin_waits_out_a_slow_swipe_lock_without_typing() {
    let mut d = Fake { keyguard: true, secure_unknown: true, slow_clear: 6, ..Fake::default() };
    let out = run(&mut d, &android(Some("4821"))).expect("a slow swipe lock");
    assert_eq!(d.log, ["dismiss"], "a PIN was typed into a swipe lock");
    assert_eq!(out.steps, ["dismiss"]);
}

#[test]
fn the_bouncer_wait_is_bounded_by_the_call_timeout() {
    let plan = Plan::new(Platform::Android, Some("4821"), Some(Duration::from_millis(700))).expect("plan");
    let mut d = Fake { keyguard: true, pin: Some("4821"), bouncer_late: u32::MAX, ..Fake::default() };
    let _ = run(&mut d, &plan).expect_err("no bouncer");
    assert!(d.clock < Duration::from_millis(1500), "waited {:?} on a 700 ms limit", d.clock);
    assert_eq!(d.log, ["dismiss"]);
}

#[test]
fn the_pin_bouncer_is_read_from_systemui() {
    let shown = "      isBouncerShowing(): true\n                com.android.keyguard.KeyguardPINView{11163e8 V.E...... ........ 0,16-720,1072 #7f0a0464 app:id/keyguard_pin_view}\n";
    assert_eq!(android_pin_bouncer(shown), Some(true));
    // The bouncer is up but is a pattern, or its PIN view is hidden: no PIN goes in.
    let pattern = "      isBouncerShowing(): true\n   com.android.keyguard.KeyguardPatternView{1 V.E...... ........ 0,0-1,1}\n";
    assert_eq!(android_pin_bouncer(pattern), Some(false));
    let hidden = "      isBouncerShowing(): true\n   com.android.keyguard.KeyguardPINView{1 G.E...... ........ 0,0-1,1}\n";
    assert_eq!(android_pin_bouncer(hidden), Some(false));
    let down = "      isBouncerShowing(): false\n   com.android.keyguard.KeyguardPINView{1 V.E...... ........ 0,0-1,1}\n";
    assert_eq!(android_pin_bouncer(down), Some(false));
    // SystemUI said nothing about its bouncer: unknown, not "up".
    assert_eq!(android_pin_bouncer(""), None);
    assert_eq!(android_pin_bouncer("Can't find service: com.android.systemui"), None);
}
