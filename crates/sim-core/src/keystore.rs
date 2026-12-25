//! CtrlProxy's keystore requests and their replies (#3575), from AutoMobile's `CtrlProxyStorage`:
//! `reset_keystore` (the outcome, reason and `deletedCount` of a reset), `discover_keystore` (the
//! scopes an app declares) and `export_attestation` (the base64 certificate chain, which
//! [`attestation::parse_base64`] reads). Requests are built with [`Request::new`], so
//! `ctrlproxy/spec.rs` checks them.
//!
//! `sim-api`'s `keystore` (#2517) sends `export_attestation` alone: CtrlProxy's reset and discovery
//! ask a provider the app must ship, and the host lists and deletes an app's keys without one
//! ([`cli`]). Resetting an app-declared scope goes through `sdk_request`'s `keystore.reset`
//! (docs/design/sdk-channel.md). The transport is `sim-android`'s: each reader here takes the reply
//! it got, or `None` when the wait timed out.
//!
//! A CtrlProxy that doesn't advertise a command is refused before anything is sent: reset and
//! discovery answer with the `unsupported` / `DECLARED_UNSUPPORTED` state, export with
//! [`Error::TooOld`]. A timeout is `unavailable` / `BRIDGE_UNAVAILABLE` for reset and
//! discovery, and [`Error::TimedOut`] for export. An `error` reply is `unavailable` for reset, and
//! [`Error::Device`] for discovery and export.

use crate::attestation::{self, Attestation};
use crate::ctrlproxy::{Incoming, ProtocolError, Request};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub mod cli;

/// First CtrlProxy release that implements `export_attestation`.
pub const EXPORT_ATTESTATION_MIN_CTRL_PROXY_VERSION: &str = "0.0.90";
/// The debug SDK's cap on injected Keystore delay per provider call.
const MAX_INJECTED_DELAY_MS: u64 = 10_000;
/// Deadline for `reset_keystore`: the whole injected-delay budget plus headroom for the real work.
pub const RESET_TIMEOUT_MS: u64 = MAX_INJECTED_DELAY_MS + 10_000;
/// Deadline for `export_attestation`.
pub const EXPORT_TIMEOUT_MS: u64 = 15_000;
/// Deadline for `discover_keystore`.
pub const DISCOVER_TIMEOUT_MS: u64 = 5_000;
/// The chain's length and each certificate's base64 length, as AutoMobile bounds them.
const CHAIN_LEN: std::ops::RangeInclusive<usize> = 2..=16;
const CERT_MAX_LEN: usize = 175_000;

/// Why a keystore request didn't produce a result.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The installed CtrlProxy doesn't know the command.
    TooOld {
        command: &'static str,
    },
    /// No reply within the deadline.
    TimedOut {
        command: &'static str,
    },
    /// CtrlProxy answered with an error.
    Device(String),
    /// A reply that doesn't have the documented shape.
    Malformed(String),
    Protocol(ProtocolError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let min = EXPORT_ATTESTATION_MIN_CTRL_PROXY_VERSION;
        match self {
            Error::TooOld { command } => write!(
                f,
                "The installed CtrlProxy is too old to export key attestation: {command} requires CtrlProxy {min} or newer. \
                 Install CtrlProxy {min}+ and retry."
            ),
            Error::TimedOut { command } => write!(f, "{command} timed out: CtrlProxy didn't answer in time"),
            Error::Device(e) => write!(f, "CtrlProxy reported: {e}"),
            Error::Malformed(why) => write!(f, "malformed keystore reply: {why}"),
            Error::Protocol(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<ProtocolError> for Error {
    fn from(e: ProtocolError) -> Self {
        Error::Protocol(e)
    }
}

/// `reset_keystore`: deletes an app's declared aliases through its debug bridge. `scope` and `alias`
/// narrow it; both are left out of the request when `None`.
pub fn reset_request(package: &str, scope: Option<&str>, alias: Option<&str>) -> Result<Request, ProtocolError> {
    let mut f = json!({ "packageName": package });
    if let Some(s) = scope {
        f["scope"] = s.into();
    }
    if let Some(a) = alias {
        f["alias"] = a.into();
    }
    Request::new("reset_keystore", f)
}

/// `discover_keystore`: the scopes the app declares.
pub fn discover_request(package: &str) -> Result<Request, ProtocolError> {
    Request::new("discover_keystore", json!({ "packageName": package }))
}

/// `export_attestation`: a public chain from a temporary key in CtrlProxy's own keystore.
pub fn export_request() -> Result<Request, ProtocolError> {
    Request::new("export_attestation", json!({}))
}

/// What a reset did (`outcome`), a closed set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetOutcome {
    Ok,
    Disabled,
    Unavailable,
    Unsupported,
    ScopeNotDeclared,
    AuthorizationDenied,
    InvalidSelector,
}

/// Why a reset or discovery didn't run (`reason`), a closed set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Reason {
    Disabled,
    BridgeNotInstalled,
    BridgeUnavailable,
    DeclaredUnsupported,
    ScopeNotDeclared,
    MutationNotAllowed,
    EmptySelector,
    KeystoreUnavailable,
    DeviceLocked,
    AuthenticationRequired,
}

/// The overall result of a reset that ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetStatus {
    Deleted,
    Partial,
    Failed,
}

/// One alias's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AliasOutcome {
    Deleted,
    NotFound,
    Locked,
    AuthenticationRequired,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AliasResult {
    pub alias: String,
    pub outcome: AliasOutcome,
}

/// The `state` of a `keystore_reset` reply. Unknown fields are dropped.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reset {
    pub schema_version: u8,
    pub capability: String,
    pub outcome: ResetOutcome,
    #[serde(default)]
    pub reason: Option<Reason>,
    pub bridge_available: bool,
    #[serde(default)]
    pub requested_scope: Option<String>,
    #[serde(default)]
    pub requested_alias: Option<String>,
    #[serde(default)]
    pub status: Option<ResetStatus>,
    pub deleted_count: u64,
    #[serde(default)]
    pub aliases: Option<Vec<AliasResult>>,
}

const CAPABILITY: &str = "storage.keystore";

impl Reset {
    fn refusal(outcome: ResetOutcome, reason: Reason, scope: Option<&str>, alias: Option<&str>) -> Reset {
        Reset {
            schema_version: 1,
            capability: CAPABILITY.into(),
            outcome,
            reason: Some(reason),
            bridge_available: false,
            requested_scope: scope.map(str::to_owned),
            requested_alias: alias.map(str::to_owned),
            status: None,
            deleted_count: 0,
            aliases: None,
        }
    }

    /// The CtrlProxy doesn't advertise `reset_keystore`.
    pub fn unsupported(scope: Option<&str>, alias: Option<&str>) -> Reset {
        Reset::refusal(ResetOutcome::Unsupported, Reason::DeclaredUnsupported, scope, alias)
    }

    /// No bridge answered: a timeout, an error reply or an unreadable one.
    pub fn unavailable(scope: Option<&str>, alias: Option<&str>) -> Reset {
        Reset::refusal(ResetOutcome::Unavailable, Reason::BridgeUnavailable, scope, alias)
    }
}

/// Reads a `keystore_reset` reply (`None`: the wait timed out). It never fails: whatever doesn't
/// give a valid state is [`Reset::unavailable`], as AutoMobile answers.
pub fn read_reset(reply: Option<&Incoming>, scope: Option<&str>, alias: Option<&str>) -> Reset {
    reply
        .and_then(|r| state(r, "keystore_reset").ok())
        .and_then(|s| Reset::deserialize(s).ok())
        .filter(|r| r.schema_version == 1 && r.capability == CAPABILITY)
        .unwrap_or_else(|| Reset::unavailable(scope, alias))
}

/// What discovery found (`outcome`), a closed set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryOutcome {
    Ok,
    Disabled,
    Unavailable,
    Unsupported,
    Locked,
    AuthenticationRequired,
    ScopeNotDeclared,
}

/// Whether the device was locked when the bridge looked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceLocked {
    Locked,
    Unlocked,
    Unknown,
}

/// The `state` of a `keystore_discovery` reply. `metadata` (`supported`) and `mutation`
/// (`declared_unsupported`) are constants of schema 1 and checked, not kept.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Discovery {
    pub schema_version: u8,
    pub capability: String,
    pub outcome: DiscoveryOutcome,
    #[serde(default)]
    pub reason: Option<Reason>,
    pub bridge_available: bool,
    metadata: String,
    mutation: String,
    pub device_locked: DeviceLocked,
    /// The scopes the app declares.
    pub scopes: Vec<String>,
}

impl Discovery {
    fn refusal(outcome: DiscoveryOutcome, reason: Reason) -> Discovery {
        Discovery {
            schema_version: 1,
            capability: CAPABILITY.into(),
            outcome,
            reason: Some(reason),
            bridge_available: false,
            metadata: "supported".into(),
            mutation: "declared_unsupported".into(),
            device_locked: DeviceLocked::Unknown,
            scopes: Vec::new(),
        }
    }

    /// The CtrlProxy doesn't advertise `discover_keystore`.
    pub fn unsupported() -> Discovery {
        Discovery::refusal(DiscoveryOutcome::Unsupported, Reason::DeclaredUnsupported)
    }

    /// The wait timed out.
    pub fn unavailable() -> Discovery {
        Discovery::refusal(DiscoveryOutcome::Unavailable, Reason::BridgeUnavailable)
    }
}

/// Reads a `keystore_discovery` reply (`None`: the wait timed out, which is `unavailable`). An
/// `error` reply or a state that isn't schema 1 is an [`Error`].
pub fn read_discovery(reply: Option<&Incoming>) -> Result<Discovery, Error> {
    let Some(reply) = reply else { return Ok(Discovery::unavailable()) };
    let d = Discovery::deserialize(state(reply, "keystore_discovery")?).map_err(|e| Error::Malformed(e.to_string()))?;
    if d.schema_version != 1 || d.capability != CAPABILITY || d.metadata != "supported" || d.mutation != "declared_unsupported" {
        return Err(Error::Malformed("not a schema 1 storage.keystore discovery state".into()));
    }
    Ok(d)
}

/// Reads an `attestation_chain` reply (`None`: the wait timed out) into its base64 certificates,
/// leaf first: 2 to 16 non-empty strings.
pub fn read_chain(reply: Option<&Incoming>) -> Result<Vec<String>, Error> {
    const COMMAND: &str = "export_attestation";
    let Some(reply) = reply else { return Err(Error::TimedOut { command: COMMAND }) };
    let body = body(reply, "attestation_chain")?;
    if let Some(e) = body.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        return Err(Error::Device(e.to_owned()));
    }
    let chain: Vec<String> = body
        .get("certificateChainBase64")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Malformed("`certificateChainBase64` must be an array".into()))?
        .iter()
        .map(|c| c.as_str().map(str::to_owned).ok_or_else(|| Error::Malformed("a certificate isn't a string".into())))
        .collect::<Result<_, _>>()?;
    if !CHAIN_LEN.contains(&chain.len()) {
        return Err(Error::Malformed(format!("a chain has 2 to 16 certificates, got {}", chain.len())));
    }
    if chain.iter().any(|c| c.is_empty() || c.len() > CERT_MAX_LEN) {
        return Err(Error::Malformed(format!("a certificate must be 1 to {CERT_MAX_LEN} base64 characters")));
    }
    Ok(chain)
}

/// [`read_chain`], then the chain read by [`attestation::parse_base64`].
pub fn read_attestation(reply: Option<&Incoming>) -> Result<(Vec<String>, Attestation), Error> {
    let chain = read_chain(reply)?;
    let parsed = attestation::parse_base64(&chain).map_err(Error::Malformed)?;
    Ok((chain, parsed))
}

/// The refusal of a command the CtrlProxy doesn't list in its `connected` message's
/// `supportedCommands`: `export_attestation` has no state to carry it, so it's an error.
pub fn require_export(supported: &[String]) -> Result<(), Error> {
    if supported.iter().any(|c| c == "export_attestation") { Ok(()) } else { Err(Error::TooOld { command: "export_attestation" }) }
}

fn body<'a>(reply: &'a Incoming, kind: &str) -> Result<&'a Map<String, Value>, Error> {
    match reply {
        Incoming::Error { error, .. } => Err(Error::Device(error.clone())),
        Incoming::Message { kind: k, body, .. } if k == kind => Ok(body),
        Incoming::Message { kind: k, .. } => Err(Error::Malformed(format!("expected `{kind}`, got `{k}`"))),
        Incoming::Connected { .. } => Err(Error::Malformed(format!("expected `{kind}`, got `connected`"))),
    }
}

fn state<'a>(reply: &'a Incoming, kind: &str) -> Result<&'a Value, Error> {
    body(reply, kind)?.get("state").ok_or_else(|| Error::Malformed("the reply has no `state`".into()))
}

#[cfg(test)]
mod tests;
