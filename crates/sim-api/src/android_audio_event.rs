//! `audio_event` on Android (#2953): audio focus taken from the app that holds it and given back,
//! as another app or a voice call would, through simee's guest agent (the app_process server
//! `settings` uses, `audio_focus` op) calling AudioService as shell, from API 30 (the agent's
//! floor). No shell command takes audio focus, so there is no stock path. Headset and Bluetooth
//! kinds are refused before the device is touched, with the reason; the kinds, the agent's request
//! and the result are `sim_core::audio_event`'s.

use serde_json::Value;
use sim_android::{Android, Device};
use sim_core::audio_event::{self as event, Focus, Kind};

use crate::android_ime::{Agent, DeviceAgent};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["audio_event"];

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let kind = Kind::parse(p)?;
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    let focus = event::android(kind, api)?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    send(&DeviceAgent { adb, android }, kind, focus)
}

/// Sends `focus` through `agent` and reads its reply into the result.
pub(crate) fn send(agent: &impl Agent, kind: Kind, focus: Focus) -> Result<Value, String> {
    let reply = agent.request(&focus.agent_request()).map_err(|e| format!("audio_event {}: {e}", kind.name()))?;
    event::outcome(kind, focus, &reply)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::{Value, json};
    use sim_core::audio_event::{Focus, Kind};

    use super::send;
    use crate::android_ime::Agent;

    /// An agent that holds focus as the guest's does and keeps every request it was sent.
    #[derive(Default)]
    struct FakeAgent {
        sent: RefCell<Vec<Value>>,
        held: RefCell<bool>,
    }

    impl Agent for FakeAgent {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.sent.borrow_mut().push(req.clone());
            let was_held = *self.held.borrow();
            *self.held.borrow_mut() = req["action"] == "request";
            Ok(json!({"ok": true, "result": 1, "held": *self.held.borrow(), "was_held": was_held}))
        }
    }

    #[test]
    fn an_interruption_takes_transient_focus_as_a_call_and_its_end_gives_it_back() {
        let agent = FakeAgent::default();
        let begin = sim_core::audio_event::android(Kind::InterruptionBegin, Some(36)).expect("begin");
        let out = send(&agent, Kind::InterruptionBegin, begin).expect("begin");
        assert_eq!(out["sent"], "AUDIOFOCUS_LOSS_TRANSIENT to the app holding audio focus, if any (the agent can't tell whether one did)");
        let end = send(&agent, Kind::InterruptionEnd, Focus::Abandon).expect("end");
        assert!(end["sent"].as_str().is_some_and(|s| s.starts_with("AUDIOFOCUS_GAIN")), "{end}");
        assert_eq!(
            *agent.sent.borrow(),
            [json!({"op": "audio_focus", "action": "request", "gain": 2, "usage": 2}), json!({"op": "audio_focus", "action": "abandon"})]
        );
        let again = send(&agent, Kind::FocusGain, Focus::Abandon).expect("again");
        assert_eq!(again["sent"], "nothing: simee held no audio focus");
    }

    #[test]
    fn an_agent_failure_names_the_kind() {
        struct Down;
        impl Agent for Down {
            fn request(&self, _: &Value) -> Result<Value, String> {
                Err("the settings agent started but nothing serves its socket".into())
            }
        }
        let err = send(&Down, Kind::FocusLoss, Focus::Request { gain: 1, usage: 1 }).expect_err("down");
        assert!(err.starts_with("audio_event focus_loss: the settings agent"), "{err}");
    }
}
