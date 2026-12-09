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
    bouncer: bool,
    clock: Duration,
    /// What reached the device, in order: `wake`, `dismiss`, `enter <digits>`.
    log: Vec<String>,
}

impl Unlock for Fake {
    fn read(&mut self) -> Result<Foreground, String> {
        self.clock += Duration::from_millis(40);
        if self.unreadable {
            return Ok(Foreground::default());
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
        self.asleep = false;
        Ok(())
    }

    fn dismiss(&mut self) -> Result<(), String> {
        self.log.push("dismiss".into());
        if self.pin.is_some() && !self.trusted {
            self.bouncer = true;
        } else if self.stubborn > 0 {
            self.stubborn -= 1;
        } else {
            self.keyguard = false;
        }
        Ok(())
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        self.log.push(format!("enter {}", pin.digits()));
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
