//! iOS automation mode (#2120): the device's `AutomationEnabled` and `ApplicationAccessibilityEnabled`
//! switches (`com.apple.Accessibility`), what the accessibility helper reports about them, what it
//! leaves them at when it stops, and the marker that lets the next start put them back after a crash.
//!
//! The switches belong to the whole device and persist across reboots. Turning automation mode on
//! turns ApplicationAccessibility on too; turning it off turns both off (spike S4,
//! `docs/research/a11y-tree.md`). On iOS 27.2, seen for this issue:
//! - an XCUITest runner (Maestro's driver, `xcodebuild test`) turns automation mode on while it runs
//!   and both switches off when its session ends;
//! - a process that created a pid-0 AXObserver (the helper, once it watches) turns both off when it
//!   exits, even by SIGKILL, but only while testmanagerd isn't running; once a runner has started
//!   testmanagerd, an observer's exit leaves them alone;
//! - a process that only reads or sets them leaves them as they are when it exits.
//!
//! By default the helper only reports automation mode ([`Mode::Report`]): every observation says
//! whether it was on, and it never sets the switches. [`Mode::Assert`] turns it on for the helper's
//! life (turning it on again when a runner's end turned it off), and puts the switches back when the
//! helper stops: as they were before, or both off when something turned automation mode off during
//! the assert ([`restore_target`]). One simee process at a time may assert it on a device: the
//! [`Marker`] is the claim, and a marker whose owner is gone (or that its owner released) is how
//! the next start finds a restore that didn't happen.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the helper does about automation mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Read it and report it; never set it, on stop either.
    #[default]
    Report,
    /// Turn it on for the helper's life, and restore the prior switches when it stops.
    Assert,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Report => "report",
            Mode::Assert => "assert",
        }
    }
}

/// The device's two switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switches {
    pub automation: bool,
    pub app_accessibility: bool,
}

impl Switches {
    /// Automation mode on implies ApplicationAccessibility on: what the device holds after setting
    /// these.
    pub fn normalized(self) -> Switches {
        Switches { automation: self.automation, app_accessibility: self.app_accessibility || self.automation }
    }
}

/// The helper's answer to `{"op":"automation"}`: the switches as it found them, before an assert
/// changed anything, and as they are now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub prior: Switches,
    pub now: Switches,
    /// While asserting, something turned automation mode off (an XCUITest runner's session ended):
    /// the helper turned it on again, or finds it off now.
    pub turned_off: bool,
}

/// The request that reads the switches.
pub fn request(mode: Mode) -> Vec<u8> {
    serde_json::json!({"op": "automation", "assert": mode == Mode::Assert}).to_string().into_bytes()
}

/// The request that turns automation mode on for the helper's life. The helper is handed the
/// marker (and its lock file and token) so that, stopped by its stdin's EOF without
/// [`stop_request`] (simee died), it removes the marker once its own restore took.
pub fn assert_request(marker: &str, lock: &str, token: &str) -> Vec<u8> {
    serde_json::json!({"op": "automation", "assert": true, "marker": marker, "lock": lock, "token": token}).to_string().into_bytes()
}

/// The request a stopping host sends first: the answer says whether something turned automation
/// mode off during the assert, and the helper leaves the marker to the host.
pub fn stop_request() -> Vec<u8> {
    serde_json::json!({"op": "automation", "stop": true}).to_string().into_bytes()
}

/// The arguments that run the helper as a one-shot setter (`axserver --switches <0|1> <0|1>`): it
/// sets automation mode, then ApplicationAccessibility, holds them for a moment against a reset
/// still on its way from a process that just exited, prints [`parse_set`]'s line and exits. It
/// creates no observer, so its own exit changes nothing.
pub fn set_args(to: Switches) -> Vec<String> {
    let bit = |b: bool| if b { "1" } else { "0" }.to_string();
    vec!["--switches".into(), bit(to.automation), bit(to.app_accessibility)]
}

/// The arguments that run the helper as a reader of the switches (`axserver --switches`): it prints
/// [`parse_set`]'s line and exits, changing nothing.
pub fn read_args() -> Vec<String> {
    vec!["--switches".into()]
}

/// Parses the helper's `{"t":"automation",...}` answer.
pub fn parse_answer(body: &[u8]) -> Result<Answer, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    match v.get("t").and_then(Value::as_str) {
        Some("automation") => {
            let flag = |k: &str| v.get(k).and_then(Value::as_bool).ok_or(format!("the automation answer has no `{k}`"));
            Ok(Answer {
                prior: Switches { automation: flag("prior_automation")?, app_accessibility: flag("prior_app_accessibility")? },
                now: Switches { automation: flag("automation")?, app_accessibility: flag("app_accessibility")? },
                turned_off: v.get("turned_off").and_then(Value::as_bool).unwrap_or(false),
            })
        }
        Some("error") => Err(format!(
            "the helper refused the request ({}): {}",
            v.get("code").and_then(Value::as_str).unwrap_or("error"),
            v.get("message").and_then(Value::as_str).unwrap_or("no message")
        )),
        Some(other) => Err(format!("the helper answered `{other}` to automation")),
        None => Err("the helper's answer has no `t`".into()),
    }
}

/// Parses the setter's output: its last line, `{"automation":bool,"app_accessibility":bool}`, the
/// switches it left.
pub fn parse_set(stdout: &str) -> Result<Switches, String> {
    let line = stdout.lines().rev().find(|l| !l.trim().is_empty()).ok_or("the setter printed nothing")?;
    serde_json::from_str(line.trim()).map_err(|e| format!("the setter's line `{}` isn't its JSON: {e}", line.trim()))
}

/// What an assert leaves the switches at when it stops: what the device would hold had simee not
/// asserted. That is the prior switches, unless something turned automation mode off during the
/// assert (`turned_off`): an XCUITest runner's session that was on when the assert started has
/// ended, and its end turns both switches off, so both go off rather than back to the runner's on.
/// Only an assert restores; a reporter never writes the switches.
pub fn restore_target(prior: Switches, turned_off: bool) -> Switches {
    if turned_off { Switches::default() } else { prior.normalized() }
}

/// The record of one asserting helper: `<state dir>/ios-automation/<udid>.json`, created (under
/// `<udid>.lock`) before it turns automation mode on and removed once the switches are back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub udid: String,
    /// The simee process that holds the assert; 0 once released (its restore failed: the next
    /// start undoes it).
    pub owner_pid: u32,
    /// When that process started, on the host's process clock: with the pid it names one process,
    /// so a pid reused after the owner died doesn't hold the device.
    pub owner_start_ns: u64,
    /// This claim's token: what the owner (and its helper) compare before removing the marker, so
    /// neither removes a later claim's.
    pub token: String,
    /// The switches before the assert.
    pub prior: Switches,
    /// Something turned automation mode off during the assert: the helper records it here when it
    /// sees it, so its stop, and a later start's recovery, restore both off
    /// ([`restore_target`]) even when the helper's answer is lost.
    #[serde(default)]
    pub turned_off: bool,
}

impl Marker {
    /// The marker of an owner whose restore failed: no process holds it, so the next start puts
    /// `prior` back.
    pub fn released(&self) -> Marker {
        Marker { owner_pid: 0, owner_start_ns: 0, ..self.clone() }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Marker, String> {
        serde_json::from_str(text).map_err(|e| format!("an automation marker this simee can't read: {e}"))
    }
}

/// The marker's file name for `udid`, or `None` for a UDID that isn't one (it names a file).
pub fn marker_name(udid: &str) -> Option<String> {
    let ok = !udid.is_empty() && udid.len() <= 64 && udid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    ok.then(|| format!("{}.json", udid.to_ascii_uppercase()))
}

/// The lock file beside a marker (`<UDID>.lock`): every read, write and removal of the marker
/// holds it, the helper's included.
pub fn lock_name(marker_name: &str) -> String {
    format!("{}.lock", marker_name.strip_suffix(".json").unwrap_or(marker_name))
}

/// What a start does about a marker it finds for its device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// No marker: nothing to undo, and an assert may claim the device.
    None,
    /// The marker's owner is gone (it crashed, or was killed, and its helper's restore didn't take)
    /// or released it: put `prior` back and remove the marker before anything else.
    Recover(Switches),
    /// A live simee process asserts automation mode on this device.
    Held { owner_pid: u32 },
    /// The marker can't be read: removed and ignored (a start that asserts writes its own).
    Unreadable(String),
}

/// Decides what a marker's text means. `alive(pid, start_ns)` says whether that pid is running
/// and started then; this process's own marker is held (a second assert in the same process is
/// refused too). A released marker (owner 0) is never held.
pub fn found(text: Option<&str>, alive: impl Fn(u32, u64) -> bool) -> Found {
    let Some(text) = text else { return Found::None };
    match Marker::from_json(text) {
        Err(e) => Found::Unreadable(e),
        Ok(m) if m.owner_pid != 0 && alive(m.owner_pid, m.owner_start_ns) => Found::Held { owner_pid: m.owner_pid },
        Ok(m) => Found::Recover(restore_target(m.prior, m.turned_off)),
    }
}

/// Whether something turned automation mode off during an assert, at its stop, which decides
/// [`restore_target`]. The helper's answer to the stop request (`answer`) says it. Without one (the
/// request failed, or the connection broke earlier), the host must not fall back to the prior
/// switches over a helper that saw a runner's end: the assert's marker (`marker`'s text, read under
/// its lock before the helper's stdin closes; only this claim's `token` counts) holds what the
/// helper recorded, and automation mode read off now (`now`) while the helper still runs and
/// asserts means something turned it off since its last reassert.
pub fn turned_off_at_stop(answer: Option<bool>, marker: Option<&str>, token: &str, now: Option<Switches>) -> bool {
    let recorded = marker.and_then(|t| Marker::from_json(t).ok()).is_some_and(|m| m.token == token && m.turned_off);
    recorded || answer.unwrap_or_else(|| now.is_some_and(|s| !s.automation))
}

/// The refusal an assert gets while another simee process holds it on the device.
pub fn held_message(udid: &str, owner_pid: u32) -> String {
    format!(
        "busy: automation mode on {udid} is asserted by simee process {owner_pid}; observe without asserting it, \
         or stop that process first"
    )
}

#[cfg(test)]
#[path = "ios_automation_tests.rs"]
mod tests;
