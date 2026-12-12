//! The iOS CtrlProxy runner's wire messages (`ios_spec`: the request and response types), and what
//! its failures mean for a retry.
//!
//! The runner speaks the same envelope as Android's CtrlProxy (`type`, `requestId`, flat fields), so
//! [`Request`] and `Incoming` carry over; only the tables differ. The runner can answer a command
//! that ran past its deadline: whether it ever touched the screen depends on the code, and a retry
//! of a gesture that did land taps twice. [`failure`] turns a reply into its code and [`RetryClass`].

use std::time::Duration;

use serde_json::Value;

use super::ios_spec::{IOS_REQUESTS, IOS_RESPONSES};
use super::{MessageSpec, ProtocolError, Request};

/// The spec of iOS request type `name`.
pub fn request_spec(name: &str) -> Option<&'static MessageSpec> {
    IOS_REQUESTS.iter().find(|s| s.name == name)
}

/// The spec of iOS response or event type `name`.
pub fn response_spec(name: &str) -> Option<&'static MessageSpec> {
    IOS_RESPONSES.iter().find(|s| s.name == name)
}

/// A request of type `kind` for the iOS runner with `fields` (a JSON object; anything else is no
/// fields), checked against `ios_spec`. An unknown type is refused.
pub fn request(kind: &str, fields: Value) -> Result<Request, ProtocolError> {
    let spec = request_spec(kind).ok_or_else(|| ProtocolError::UnknownRequest(kind.into()))?;
    let mut fields = match fields {
        Value::Object(m) => m,
        _ => Default::default(),
    };
    spec.check(&fields)?;
    let request_id = fields.get("requestId").and_then(Value::as_str).map(str::to_owned);
    fields.remove("requestId");
    fields.remove("type");
    Ok(Request { kind: spec.name, request_id, fields })
}

/// Reads an iOS request back from its JSON text (the other half of [`Request::encode`]).
pub fn decode_request(text: &str) -> Result<Request, ProtocolError> {
    let Value::Object(mut m) = serde_json::from_str(text).map_err(|e| ProtocolError::Malformed(e.to_string()))? else {
        return Err(ProtocolError::Malformed("not a JSON object".into()));
    };
    let Some(kind) = m.remove("type").and_then(|t| t.as_str().map(str::to_owned)) else {
        return Err(ProtocolError::Malformed("no string `type`".into()));
    };
    request(&kind, Value::Object(m))
}

/// Whether the reply or event in `text` has the fields the runner always sends with its type. A type
/// this build doesn't know passes.
pub fn check_response(text: &str) -> Result<(), ProtocolError> {
    let Value::Object(mut m) = serde_json::from_str(text).map_err(|e| ProtocolError::Malformed(e.to_string()))? else {
        return Err(ProtocolError::Malformed("not a JSON object".into()));
    };
    let Some(kind) = m.remove("type").and_then(|t| t.as_str().map(str::to_owned)) else {
        return Err(ProtocolError::Malformed("no string `type`".into()));
    };
    response_spec(&kind).map_or(Ok(()), |spec| spec.check(&m))
}

/// What a caller may do after a command failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryClass {
    /// Nothing reached the app: the same command may be sent again.
    Safe,
    /// The command did not run, but the screen it was aimed at may have changed: observe, then decide.
    AfterObserve,
    /// The runner is still executing an earlier command: wait out [`Failure::retry_after`] and send again.
    WaitForRunner,
    /// The outcome is unknown or the call may still land: a retry could act twice.
    Never,
    /// The runner refused the command for what it is: sending it again fails the same way.
    Permanent,
}

impl RetryClass {
    /// Whether the same command may be sent again, once [`RetryClass::AfterObserve`] or
    /// [`RetryClass::WaitForRunner`]'s precondition holds.
    pub fn is_retryable(self) -> bool {
        matches!(self, RetryClass::Safe | RetryClass::AfterObserve | RetryClass::WaitForRunner)
    }
}

/// One of the runner's command errors (`CommandError`, `GestureError`).
#[derive(Debug, PartialEq, Eq)]
pub struct ErrorSpec {
    /// The name the contract fixture gives it; equal to `wire_code` where the runner sends one.
    pub name: &'static str,
    /// The reply's `errorCode`, absent for the errors that only carry text.
    pub wire_code: Option<&'static str>,
    /// Text the reply's `error` starts with or contains, to tell the errors with no code apart.
    pub marker: &'static str,
    pub retry: RetryClass,
}

/// Every command error the runner reports, with its retry class.
pub const COMMAND_ERRORS: &[ErrorSpec] = &[
    // The gesture finished after its deadline: it may have landed, and the host gave up on it.
    ErrorSpec { name: "deadline_completed_late", wire_code: Some("deadline_completed_late"), marker: "", retry: RetryClass::Never },
    // The deadline passed while the command was queued: nothing was sent.
    ErrorSpec { name: "deadline_not_started", wire_code: Some("deadline_not_started"), marker: "", retry: RetryClass::Safe },
    // The XCUITest call is still running and may complete the gesture.
    ErrorSpec { name: "gesture_bound_exceeded", wire_code: Some("gesture_bound_exceeded"), marker: "", retry: RetryClass::Never },
    // A query hung, probably on a suspended app; the runner is busy until it returns.
    ErrorSpec { name: "query_bound_exceeded", wire_code: None, marker: "exceeded execution bound", retry: RetryClass::AfterObserve },
    // The frame context could not be checked, so the gesture was not sent.
    ErrorSpec { name: "hierarchy_capture_failed", wire_code: Some("hierarchy_capture_failed"), marker: "", retry: RetryClass::Safe },
    ErrorSpec { name: "unknown_command", wire_code: None, marker: "Unknown command type: ", retry: RetryClass::Permanent },
    ErrorSpec { name: "missing_parameter", wire_code: None, marker: "Missing required parameter: ", retry: RetryClass::Permanent },
    ErrorSpec { name: "invalid_parameter", wire_code: None, marker: "Invalid value ", retry: RetryClass::Permanent },
    // The handler threw somewhere in the command: how far it got is unknown.
    ErrorSpec { name: "execution_failed", wire_code: None, marker: "Command execution failed: ", retry: RetryClass::Never },
    // The key was not sent: the UI changed while the runner looked for the focused input.
    ErrorSpec { name: "focus_query_failed", wire_code: Some("focus_query_failed"), marker: "", retry: RetryClass::AfterObserve },
    // No input was sent, and none ever will be for a stroke that starts on a SpringBoard icon.
    ErrorSpec { name: "springboard_icon_drag", wire_code: Some("springboard_icon_drag"), marker: "", retry: RetryClass::Permanent },
];

/// The `error` value of the reply the runner sends while an earlier command still runs.
pub const RUNNER_BUSY: &str = "runner_busy";

/// The command error a reply's `errorCode` and `error` text name.
pub fn classify(error: &str, error_code: Option<&str>) -> Option<&'static ErrorSpec> {
    if let Some(code) = error_code {
        return COMMAND_ERRORS.iter().find(|e| e.wire_code == Some(code));
    }
    COMMAND_ERRORS.iter().find(|e| e.wire_code.is_none() && !e.marker.is_empty() && error.contains(e.marker))
}

/// What the `runner_busy` reply says about the command in the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Busy {
    pub blocking_command_type: String,
    pub blocking_elapsed_ms: i64,
    /// Negative once the blocking command is past its own deadline.
    pub blocking_deadline_remaining_ms: i64,
}

/// A failed reply, read for a retry decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The runner's text.
    pub message: String,
    /// The error's name, `runner_busy` for a busy reply; `None` for a failure the runner gives no code.
    pub code: Option<&'static str>,
    pub retry: RetryClass,
    pub busy: Option<Busy>,
}

impl Failure {
    /// How long to wait before a [`RetryClass::WaitForRunner`] retry: the blocking command's
    /// remaining deadline, nothing once that has passed.
    pub fn retry_after(&self) -> Option<Duration> {
        let busy = self.busy.as_ref()?;
        Some(Duration::from_millis(busy.blocking_deadline_remaining_ms.max(0).unsigned_abs()))
    }
}

/// The failure the reply in `text` reports, or `None` for a reply that succeeded (or isn't JSON). A
/// failure that carries no code the runner is known to send is [`RetryClass::Never`]: nothing says
/// the command didn't run. Read the raw text rather than an [`super::Incoming`], which drops the busy
/// reply's fields.
pub fn failure(text: &str) -> Option<Failure> {
    let Value::Object(body) = serde_json::from_str(text).ok()? else { return None };
    let is_error = body.get("type").and_then(Value::as_str) == Some("error");
    if !is_error && body.get("success") != Some(&Value::Bool(false)) {
        return None;
    }
    let message = body.get("error").and_then(Value::as_str).unwrap_or("the request failed").to_owned();
    if is_error && message == RUNNER_BUSY {
        let ms = |key: &str| body.get(key).and_then(Value::as_i64).unwrap_or_default();
        let busy = Busy {
            blocking_command_type: body.get("blockingCommandType").and_then(Value::as_str).unwrap_or_default().to_owned(),
            blocking_elapsed_ms: ms("blockingElapsedMs"),
            blocking_deadline_remaining_ms: ms("blockingDeadlineRemainingMs"),
        };
        return Some(Failure { message, code: Some(RUNNER_BUSY), retry: RetryClass::WaitForRunner, busy: Some(busy) });
    }
    let spec = classify(&message, body.get("errorCode").and_then(Value::as_str));
    Some(Failure { message, code: spec.map(|s| s.name), retry: spec.map_or(RetryClass::Never, |s| s.retry), busy: None })
}

#[cfg(test)]
mod tests;
