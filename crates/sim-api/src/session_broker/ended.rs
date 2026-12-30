//! What a session's end left, as its `session_close` answers it: kept in the session's record, so a
//! second close answers the same (#5467), and `sessions` can say it of a session nobody closed.

use serde_json::{Value, json};
use sim_core::error_detail::classify;

use super::{Record, record_json};

/// Why the device isn't known to be as the session found it (`reset_reason`, #5517). None when it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    /// Nothing was ever captured to go back to: the device is as the session left it.
    NoBaseline,
    /// An app of the baseline is gone, which a reset can't put back. The rest was done.
    BaselineMismatch,
    /// The reset ended with an error: the device may be half reset.
    ResetFailed,
    /// The reset ran, and some of its steps failed.
    ResetIncomplete,
    DeviceGone,
    /// A provider's device, which goes back to its provider and isn't reset.
    Remote,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::NoBaseline => "no_baseline",
            Reason::BaselineMismatch => "baseline_mismatch",
            Reason::ResetFailed => "reset_failed",
            Reason::ResetIncomplete => "reset_incomplete",
            Reason::DeviceGone => "device_gone",
            Reason::Remote => "remote",
        }
    }

    /// Of a local device's `reset`; `apps_left` when an app the open installed is still there.
    pub fn of(reset: &Result<Value, String>, apps_left: bool) -> Option<Reason> {
        let listed = |r: &Value, key: &str| r[key].as_array().is_some_and(|a| !a.is_empty());
        match reset {
            Err(e) => Some(match classify(e).code {
                "no_baseline" => Reason::NoBaseline,
                "device_lost" | "device_not_found" => Reason::DeviceGone,
                _ => Reason::ResetFailed,
            }),
            Ok(_) if apps_left => Some(Reason::ResetIncomplete),
            Ok(r) if r["clean"] != false => None,
            Ok(r) if listed(r, "missing") && !listed(r, "failed") => Some(Reason::BaselineMismatch),
            Ok(_) => Some(Reason::ResetIncomplete),
        }
    }
}

/// What the close of a session that already ended answers: its end, as it was.
pub(super) fn again(r: &Record) -> Value {
    let mut out = record_json(r);
    // A session that ended before its end was kept has only its receipt.
    let clean = r.receipt.release.as_ref().is_some_and(|r| r.outcome == "clean");
    for (key, then) in [("released", true), ("reset", clean), ("clean", clean)] {
        if out[key].is_null() {
            out[key] = json!(then);
        }
    }
    out["already_closed"] = json!(true);
    out
}
