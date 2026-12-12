//! What `sdk_request` checks before anything is sent (#3338): the app's capability document from
//! `hello`, which kinds it needs, and the request's deadline.
//!
//! A kind is served only when the app declares the capability it belongs to. `capabilities` and
//! `screen_identity` need none (every SDK answers them); an app-defined kind is its own capability
//! id. The document is `{"capabilities": [{"id", "version"}, ...]}`, as in the golden `hello`.

use serde_json::Value;

use super::{MAX_DEADLINE_MS, RequestError, RequestKind};

/// How long `sdk_request` waits when it names no `timeout_ms`.
pub const REQUEST_DEFAULT_MS: u64 = 10_000;
const _: () = assert!(REQUEST_DEFAULT_MS <= MAX_DEADLINE_MS);

/// The capability ids a document declares, in its order.
pub fn declared(document: &Value) -> Vec<String> {
    document
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|c| c.get("id").and_then(Value::as_str)).map(str::to_owned).collect())
        .unwrap_or_default()
}

impl RequestKind {
    /// The capability an app must declare to be asked this, or `None` for a kind every SDK answers.
    pub fn capability(&self) -> Option<&str> {
        match self {
            Self::Capabilities | Self::ScreenIdentity => None,
            Self::Trigger => Some("trigger"),
            Self::ObservationSnapshot | Self::ObservationAction => Some("observation"),
            Self::WebviewSnapshot | Self::WebviewAction => Some("webview"),
            Self::CarTemplates | Self::CarAction => Some("car"),
            Self::AccessibilityFocus | Self::AccessibilityMagicTap => Some("accessibility"),
            Self::KeystoreReset => Some("keystore"),
            Self::Custom(id) => Some(id),
        }
    }
}

/// Why `sdk_request` refused before sending. [`Refusal::code`] is the error's leading word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The kind or its payload is wrong (the message names the field).
    InvalidPayload(String),
    /// The app doesn't declare what the kind needs; `declared` is what it does.
    CapabilityMissing { kind: String, needs: String, declared: Vec<String> },
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPayload(_) => "invalid_payload",
            Self::CapabilityMissing { .. } => "capability_missing",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPayload(why) => write!(f, "{}: {why}", self.code()),
            Self::CapabilityMissing { kind, needs, declared } => {
                let list = if declared.is_empty() { "none".to_owned() } else { declared.join(", ") };
                write!(f, "{}: the app doesn't declare `{needs}`, which `{kind}` needs (it declares: {list})", self.code())
            }
        }
    }
}

impl std::error::Error for Refusal {}

impl From<RequestError> for Refusal {
    fn from(e: RequestError) -> Self {
        Self::InvalidPayload(e.to_string())
    }
}

/// A request that may be sent: its kind and the deadline in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub kind: RequestKind,
    pub deadline_ms: u64,
}

/// Check `kind` and `payload` against the app's capability `document`, and settle the deadline:
/// `timeout_ms` (absent: [`REQUEST_DEFAULT_MS`]) clamped to [`MAX_DEADLINE_MS`]; 0 is refused.
pub fn plan(kind: &str, payload: &Value, document: &Value, timeout_ms: Option<u64>) -> Result<Planned, Refusal> {
    let kind = RequestKind::parse(kind)?;
    kind.validate(payload)?;
    if timeout_ms == Some(0) {
        return Err(Refusal::InvalidPayload("`timeout_ms` is at least 1".into()));
    }
    if let Some(needs) = kind.capability() {
        let declared = declared(document);
        if !declared.iter().any(|d| d == needs) {
            return Err(Refusal::CapabilityMissing { kind: kind.as_str().to_owned(), needs: needs.to_owned(), declared });
        }
    }
    let deadline_ms = timeout_ms.unwrap_or(REQUEST_DEFAULT_MS).min(MAX_DEADLINE_MS);
    Ok(Planned { kind, deadline_ms })
}

#[cfg(test)]
mod tests;
