//! Key chords (Cmd+A, Cmd+V, Shift and an arrow) with the hardware keyboard connected (#4737). With
//! it disconnected iOS ignores them, so `type`'s paste was lost and its `clear` deleted one
//! character, while the call answered as if they had worked. A call that sends one reads whether
//! the keyboard is connected ([`ATTACHED`], the state UIKit itself reads), connects it when it
//! isn't, sends its keys and disconnects it again. Typed text alone needs none of this.
//!
//! Nothing is sent when the state can't be read or the keyboard doesn't connect: the call fails and
//! says why. A keyboard that couldn't be disconnected after the keys went is a `warning`, not a
//! failure: a client that sent the call again would type its text twice.

use std::time::Duration;

use serde_json::{Value, json};

/// The Darwin notification whose state is 1 while a hardware keyboard is attached (GraphicsServices'
/// `GSEventIsHardwareKeyboardAttached` reads it).
pub(super) const ATTACHED: &str = "GSEventHardwareKeyboardAttached";

/// How long the device has to report a change of its keyboard.
const WITHIN: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);
/// The wait after the keyboard connects, before the first key: the app in front hears of it a
/// moment after the device does, and drops a chord sent sooner.
const CONNECTED_SETTLE: Duration = Duration::from_millis(300);
/// The wait after the last key, before the keyboard goes: the app handles a chord after its report.
const SENT_SETTLE: Duration = Duration::from_millis(300);

/// The longest [`with_connected`] waits beyond what the keys take.
pub(super) const LONGEST: Duration = Duration::from_millis(
    2 * (WITHIN.as_millis() as u64 + POLL.as_millis() as u64) + CONNECTED_SETTLE.as_millis() as u64 + SENT_SETTLE.as_millis() as u64,
);

/// A device whose hardware keyboard can be read and switched, and which takes keys.
pub(super) trait Keyboard {
    fn attached(&mut self) -> Result<bool, String>;
    fn connect(&mut self, on: bool) -> Result<(), String>;
    fn pause(&mut self, d: Duration);
}

/// What a call did with the hardware keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Left {
    /// It was connected already.
    AsFound,
    /// Connected for the keys, then disconnected again.
    Restored,
    /// Connected for the keys, and still connected because of this.
    Connected(String),
}

impl Left {
    /// Adds what a caller should know to the call's answer: nothing when nothing was changed.
    pub(super) fn report(&self, mut out: Value) -> Value {
        if *self == Left::AsFound {
            return out;
        }
        if !out.is_object() {
            out = json!({});
        }
        match self {
            Left::AsFound => {}
            Left::Restored => {
                out["hardware_keyboard"] = json!("connected for the keys (iOS ignores key chords without it), then disconnected again")
            }
            Left::Connected(why) => {
                out["hardware_keyboard"] = json!("connected");
                out["warning"] = json!(format!(
                    "the keys were sent, but the hardware keyboard, connected for them, couldn't be disconnected again: {why}; `hardware_keyboard {{on: false}}` does it"
                ));
            }
        }
        out
    }
}

/// Runs `send`, which sends key chords, with the hardware keyboard connected, and leaves it as it
/// was found, also when `send` fails.
pub(super) fn with_connected<K: Keyboard, R>(kb: &mut K, send: impl FnOnce(&mut K) -> Result<R, String>) -> Result<(R, Left), String> {
    let why = "iOS ignores key chords such as Cmd+V without a hardware keyboard; nothing was sent";
    if kb.attached().map_err(|e| format!("couldn't read whether the hardware keyboard is connected: {e} ({why})"))? {
        return send(kb).map(|r| (r, Left::AsFound));
    }
    if let Err(e) = kb.connect(true).and_then(|()| reported(kb, true)) {
        let undone = match kb.connect(false) {
            Ok(()) => String::new(),
            Err(e) => format!("; it may be connected now: disconnecting it failed: {e}"),
        };
        return Err(format!("the hardware keyboard couldn't be connected: {e} ({why}{undone})"));
    }
    kb.pause(CONNECTED_SETTLE);
    let sent = send(kb);
    kb.pause(SENT_SETTLE);
    let left = match kb.connect(false).and_then(|()| reported(kb, false)) {
        Ok(()) => Left::Restored,
        Err(e) => Left::Connected(e),
    };
    match (sent, left) {
        (Ok(r), left) => Ok((r, left)),
        (Err(e), Left::Connected(why)) => Err(format!("{e}; also, the hardware keyboard was left connected: {why}")),
        (Err(e), _) => Err(e),
    }
}

/// Waits until the device says its keyboard is connected (`on`) or not: a call that came sooner
/// would read the old state.
fn reported<K: Keyboard>(kb: &mut K, on: bool) -> Result<(), String> {
    let mut waited = Duration::ZERO;
    while kb.attached()? != on {
        if waited >= WITHIN {
            return Err(format!(
                "the device still reports it {} after {} ms",
                if on { "disconnected" } else { "connected" },
                WITHIN.as_millis()
            ));
        }
        kb.pause(POLL);
        waited += POLL;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device whose keyboard reports a change `lag` polls after it is made.
    #[derive(Default)]
    struct Fake {
        on: bool,
        reported: bool,
        lag: u32,
        unreadable: bool,
        /// The switch to this state is refused.
        refuse: Option<bool>,
        /// The device never reports a change.
        deaf: bool,
        log: Vec<String>,
        waited: Duration,
    }

    impl Fake {
        fn new(on: bool) -> Fake {
            Fake { on, reported: on, ..Fake::default() }
        }

        /// A chord: heard only with the keyboard connected.
        fn chord(&mut self) -> Result<bool, String> {
            self.log.push("chord".into());
            Ok(self.on)
        }
    }

    impl Keyboard for Fake {
        fn attached(&mut self) -> Result<bool, String> {
            if self.unreadable {
                return Err("no such selector".into());
            }
            if self.lag > 0 {
                self.lag -= 1;
            } else if !self.deaf {
                self.reported = self.on;
            }
            Ok(self.reported)
        }

        fn connect(&mut self, on: bool) -> Result<(), String> {
            self.log.push(format!("connect {on}"));
            if self.refuse == Some(on) {
                return Err("refused".into());
            }
            self.on = on;
            Ok(())
        }

        fn pause(&mut self, d: Duration) {
            self.waited += d;
        }
    }

    #[test]
    fn a_connected_keyboard_is_left_alone() {
        let mut kb = Fake::new(true);
        assert_eq!(with_connected(&mut kb, Fake::chord), Ok((true, Left::AsFound)));
        assert_eq!((kb.log, kb.waited), (vec!["chord".to_string()], Duration::ZERO), "no switch and no wait");
        assert_eq!(Left::AsFound.report(Value::Null), Value::Null);
    }

    #[test]
    fn a_disconnected_one_is_connected_for_the_keys_and_disconnected_again() {
        let mut kb = Fake { lag: 3, ..Fake::new(false) };
        assert_eq!(with_connected(&mut kb, Fake::chord), Ok((true, Left::Restored)), "the chord was heard");
        assert_eq!(kb.log, ["connect true", "chord", "connect false"]);
        assert!(!kb.on && !kb.reported, "the next call reads the mode it was found in");
        assert!(kb.waited >= CONNECTED_SETTLE + SENT_SETTLE && kb.waited <= LONGEST, "{:?}", kb.waited);
        let out = Left::Restored.report(json!({"clipboard_restored": true}));
        assert!(out["clipboard_restored"] == true && out["hardware_keyboard"].is_string() && out.get("warning").is_none(), "{out}");
    }

    #[test]
    fn a_failure_of_the_keys_still_disconnects_it() {
        let mut kb = Fake::new(false);
        assert_eq!(with_connected(&mut kb, |_| Err::<(), _>("hid gone".to_string())), Err("hid gone".to_string()));
        assert!(!kb.on);
    }

    #[test]
    fn nothing_is_sent_when_it_cannot_be_connected_or_read() {
        for mut kb in [
            Fake { unreadable: true, ..Fake::new(false) },
            Fake { refuse: Some(true), ..Fake::new(false) },
            Fake { deaf: true, ..Fake::new(false) },
        ] {
            let e = with_connected(&mut kb, Fake::chord).expect_err("not connected");
            assert!(e.contains("hardware keyboard") && e.contains("nothing was sent"), "{e}");
            assert!(!kb.log.contains(&"chord".to_string()) && !kb.on, "{:?}", kb.log);
        }
    }

    #[test]
    fn one_that_stays_connected_is_a_warning_since_the_text_was_entered() {
        let mut kb = Fake { refuse: Some(false), ..Fake::new(false) };
        let (heard, left) = with_connected(&mut kb, Fake::chord).expect("the keys went");
        assert!(heard);
        let out = left.report(Value::Null);
        assert_eq!(out["hardware_keyboard"], "connected");
        assert!(out["warning"].as_str().is_some_and(|w| w.contains("refused") && w.contains("hardware_keyboard {on: false}")), "{out}");
    }
}
