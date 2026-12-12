//! `audio_event` (#2953): audio interruptions, audio focus changes and headset route changes, sent
//! so an app reacts as it would on a phone. This is the pure part: the kinds, what each platform
//! can send for each (and why not, when it can't), the guest agent's focus request, and its reply
//! read into the result.
//!
//! Android sends focus changes the way another app would: simee's guest agent (the app_process
//! server `settings` uses) asks AudioService for audio focus as shell, so the app that holds it
//! gets `onAudioFocusChange`, and gives it back. An interruption is the focus a voice call takes
//! (`AUDIOFOCUS_GAIN_TRANSIENT` with `USAGE_VOICE_COMMUNICATION`). Headset kinds need a decision:
//! the stock images' audio policy declares no wired headset output (measured on API 36:
//! `/vendor/etc/primary_audio_policy_configuration.xml` lists only the speaker and telephony
//! ports, and AudioService's `setWiredDeviceConnectionState` ends in the policy manager's "could not
//! find HW module for device type AUDIO_DEVICE_OUT_WIRED_HEADSET"), so neither a jack on emu's
//! sound card nor AudioService can add the route an `AudioDeviceCallback` sees. Bluetooth kinds
//! wait for emu's Bluetooth controller (#2960). iOS waits for the in-process audio shim (#2948):
//! an app's `AVAudioSession` notifications are posted in its own process, and the simulator runs
//! no audio session daemon simee could drive from outside.

use serde_json::{Value, json};

/// `AudioManager.AUDIOFOCUS_GAIN`.
pub const GAIN: i32 = 1;
/// `AudioManager.AUDIOFOCUS_GAIN_TRANSIENT`.
pub const GAIN_TRANSIENT: i32 = 2;
/// `AudioAttributes.USAGE_MEDIA`.
pub const USAGE_MEDIA: i32 = 1;
/// `AudioAttributes.USAGE_VOICE_COMMUNICATION`.
pub const USAGE_VOICE_COMMUNICATION: i32 = 2;
/// The lowest API the guest agent runs on, and so the focus kinds.
pub const MIN_API: u32 = 30;

/// Why the headset kinds are refused on Android.
const NO_HEADSET: &str = "the image's audio policy declares no wired headset output (its primary module has only the \
     speaker and telephony ports), so no route change can reach an AudioDeviceCallback: adding one needs a decision on \
     changing the guest's audio policy (#2953)";
/// Why the Bluetooth kinds are refused on Android.
const NO_BLUETOOTH: &str = "emu has no Bluetooth controller yet: a virtual A2DP/HFP headset comes with #2960";
/// Why every kind is refused on iOS.
pub const IOS_UNSUPPORTED_WHY: &str = "not on iOS yet: AVAudioSession's interruption and route-change notifications are posted inside the \
     app's own process, so they come with the in-process audio shim (#2948)";

/// One event `audio_event` sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    InterruptionBegin,
    InterruptionEnd,
    HeadsetConnect,
    HeadsetDisconnect,
    BluetoothConnect,
    BluetoothDisconnect,
    FocusLoss,
    FocusLossTransient,
    FocusGain,
}

impl Kind {
    /// Every kind, in the order `help` lists them.
    pub const ALL: [Kind; 9] = [
        Kind::InterruptionBegin,
        Kind::InterruptionEnd,
        Kind::HeadsetConnect,
        Kind::HeadsetDisconnect,
        Kind::BluetoothConnect,
        Kind::BluetoothDisconnect,
        Kind::FocusLoss,
        Kind::FocusLossTransient,
        Kind::FocusGain,
    ];

    /// The kind as the API names it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::InterruptionBegin => "interruption_begin",
            Kind::InterruptionEnd => "interruption_end",
            Kind::HeadsetConnect => "headset_connect",
            Kind::HeadsetDisconnect => "headset_disconnect",
            Kind::BluetoothConnect => "bluetooth_connect",
            Kind::BluetoothDisconnect => "bluetooth_disconnect",
            Kind::FocusLoss => "focus_loss",
            Kind::FocusLossTransient => "focus_loss_transient",
            Kind::FocusGain => "focus_gain",
        }
    }

    /// The `kind` parameter of a call.
    pub fn parse(p: &Value) -> Result<Kind, String> {
        let names = || Kind::ALL.map(Kind::name).join(", ");
        let kind = match p.get("kind") {
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Err("audio_event: `kind` is a string".into()),
            None => return Err(format!("audio_event: missing `kind` ({})", names())),
        };
        Kind::ALL.into_iter().find(|k| k.name() == kind).ok_or_else(|| format!("audio_event: unknown kind `{kind}` ({})", names()))
    }
}

/// What the guest agent does with audio focus for one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// Take focus with this `durationHint` and usage, holding it until an abandon.
    Request { gain: i32, usage: i32 },
    /// Give back the focus simee holds.
    Abandon,
}

impl Focus {
    /// The guest agent's request (without its version, which the client adds).
    pub fn agent_request(self) -> Value {
        match self {
            Focus::Request { gain, usage } => json!({"op": "audio_focus", "action": "request", "gain": gain, "usage": usage}),
            Focus::Abandon => json!({"op": "audio_focus", "action": "abandon"}),
        }
    }
}

/// What Android does for `kind` on an image of API `api` (when known), or why it can't.
pub fn android(kind: Kind, api: Option<u32>) -> Result<Focus, String> {
    let focus = match kind {
        Kind::FocusLoss => Focus::Request { gain: GAIN, usage: USAGE_MEDIA },
        Kind::FocusLossTransient => Focus::Request { gain: GAIN_TRANSIENT, usage: USAGE_MEDIA },
        Kind::InterruptionBegin => Focus::Request { gain: GAIN_TRANSIENT, usage: USAGE_VOICE_COMMUNICATION },
        Kind::FocusGain | Kind::InterruptionEnd => Focus::Abandon,
        Kind::HeadsetConnect | Kind::HeadsetDisconnect => return Err(format!("audio_event {}: {NO_HEADSET}", kind.name())),
        Kind::BluetoothConnect | Kind::BluetoothDisconnect => return Err(format!("audio_event {}: {NO_BLUETOOTH}", kind.name())),
    };
    match api {
        Some(api) if api < MIN_API => {
            Err(format!("audio_event {}: needs API {MIN_API} or later (simee's guest agent); this device is API {api}", kind.name()))
        }
        _ => Ok(focus),
    }
}

/// The result of `kind` on Android, from the agent's `reply` to `focus`.
pub fn outcome(kind: Kind, focus: Focus, reply: &Value) -> Result<Value, String> {
    let code = reply.get("result").and_then(Value::as_i64).ok_or("audio_event: the guest agent's reply has no `result`")?;
    let was_held = reply.get("was_held").and_then(Value::as_bool).unwrap_or(false);
    let held = reply.get("held").and_then(Value::as_bool).unwrap_or(false);
    let mut limits = vec![
        "app-visible through audio focus only: the app that holds focus gets onAudioFocusChange; no route or device changes",
        "simee holds the focus while its guest agent runs: a new simee build or a reboot restarts the agent, which gives the focus back",
    ];
    let (sent, request) = match focus {
        Focus::Request { gain, usage } => {
            if code != 1 {
                return Err(format!(
                    "audio_event {}: AudioService refused the focus request (result {code}): an app holding exclusive focus or a call in progress can refuse it",
                    kind.name()
                ));
            }
            let lost = if gain == GAIN { "AUDIOFOCUS_LOSS" } else { "AUDIOFOCUS_LOSS_TRANSIENT" };
            if gain == GAIN {
                limits.push("a permanent loss takes the app out of the focus stack: a later focus_gain sends it nothing until it asks for focus again");
            }
            let request = json!({
                "action": "request",
                "gain": if gain == GAIN { "AUDIOFOCUS_GAIN" } else { "AUDIOFOCUS_GAIN_TRANSIENT" },
                "usage": if usage == USAGE_VOICE_COMMUNICATION { "USAGE_VOICE_COMMUNICATION" } else { "USAGE_MEDIA" },
            });
            let sent = if was_held {
                "nothing: simee already held audio focus, so its own request was replaced and no app lost focus".to_owned()
            } else {
                format!("{lost} to the app holding audio focus, if any (the agent can't tell whether one did)")
            };
            (sent, request)
        }
        Focus::Abandon => {
            let sent = if was_held {
                "AUDIOFOCUS_GAIN to the app that lost focus transiently (one that lost it for good gets nothing)".to_owned()
            } else {
                "nothing: simee held no audio focus".to_owned()
            };
            (sent, json!({"action": "abandon"}))
        }
    };
    Ok(json!({
        "kind": kind.name(),
        "platform": "android",
        "sent": sent,
        "request": request,
        "held": held,
        "backend": "guest_agent",
        "limits": limits,
    }))
}

#[cfg(test)]
mod tests;
