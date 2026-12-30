//! What a `session_open` asks for besides its device (#5516): the rules that end the session, and the
//! `owner` and `label` its client names it by. And what a `sessions` call picks (#5467).
//!
//! A client's `owner` is a name to find sessions by, no right: the session's device lease stays the
//! broker's own (`lease.owner`, `session:<id>`), and that is what the calls in the session carry. An
//! `owner` that starts with `session:` is how a call says which session it belongs to, so it names
//! no client (the CLI's `--owner` sends it with every command).

use serde_json::{Value, json};
use sim_core::broker::admission::Code;
use sim_core::broker::artifacts;
use sim_core::broker::liveness::{Rules, WINDOWS_ENV, Windows};
use sim_core::broker::receipt::NO_PROFILE;
use sim_core::launchd_profiles::IOS_PROFILES;

use super::request::Request;
use super::{OWNER, Record, State, refuse};

/// The longest `owner` or `label`, in characters.
const MAX_NAME: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub rules: Rules,
    pub heartbeat_s: u64,
    pub owner: Option<String>,
    pub label: Option<String>,
    pub artifacts: Option<artifacts::Config>,
    /// As the session's record keeps it.
    pub system_alert_policy: Option<Value>,
    /// The launchd profile its boot of an iOS device uses, or [`NO_PROFILE`]; none: the golden's.
    pub profile: Option<String>,
    pub request: Option<Request>,
    /// Only the session `request` opened, never a new one.
    pub reissue: bool,
}

/// A text parameter; one of another type is refused, none and null are none.
pub(super) fn text(p: &Value, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(v) => Err(format!("`{key}` must be a string, not {v}")),
    }
}

fn name(p: &Value, key: &str) -> Result<Option<String>, String> {
    let name = text(p, key)?;
    if name.as_ref().is_some_and(|n| n.trim().is_empty() || n.chars().count() > MAX_NAME) {
        return Err(format!("`{key}` must be 1-{MAX_NAME} characters"));
    }
    Ok(name)
}

/// `profile`: one `boot` takes, or [`NO_PROFILE`].
fn profile(p: &Value) -> Result<Option<String>, String> {
    let name = text(p, "profile")?;
    match name.as_deref().filter(|n| !is_profile(n)) {
        None => Ok(name),
        Some(other) => Err(format!("unknown profile `{other}` ({}, {NO_PROFILE})", IOS_PROFILES.join(", "))),
    }
}

/// Whether an open's boot can use it.
pub(super) fn is_profile(name: &str) -> bool {
    name == NO_PROFILE || IOS_PROFILES.contains(&name)
}

/// The windows this process gives the sessions it opens (#5462).
pub(super) fn windows() -> Result<Windows, String> {
    let set = std::env::var(WINDOWS_ENV).unwrap_or_default();
    Windows::parse(&set).map_err(|e| format!("{WINDOWS_ENV}: {e}"))
}

impl Asked {
    /// Refused with its code: `invalid_request_id`, or `invalid_requirement` for the rest.
    pub fn read(p: &Value) -> Result<Asked, String> {
        let request = Request::read(p)?;
        Asked::with(p, request).map_err(|e| refuse(Code::InvalidRequirement, e))
    }

    fn with(p: &Value, request: Option<Request>) -> Result<Asked, String> {
        let reissue = p.get("reissue").and_then(Value::as_bool).unwrap_or(false);
        if reissue && request.is_none() {
            return Err("`reissue` needs the `request_id` its session was opened with".into());
        }
        let one_shot = p.get("one_shot").and_then(Value::as_bool).unwrap_or(false);
        let windows = windows()?;
        let seconds = |key: &str| match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("{key} must be a whole number of seconds")),
        };
        Ok(Asked {
            heartbeat_s: windows.heartbeat_s,
            rules: windows.rules(one_shot, seconds("idle_s")?, seconds("owner_gone_s")?)?,
            owner: name(p, "owner")?.filter(|o| !o.starts_with(OWNER)),
            label: name(p, "label")?,
            artifacts: p.get("artifacts").filter(|v| !v.is_null()).map(artifacts::Config::from_json).transpose()?,
            system_alert_policy: crate::system_alert_policy::for_session(p.get("system_alert_policy"))?,
            profile: profile(p)?,
            request,
            reissue,
        })
    }
}

/// Which sessions a `sessions` call lists.
pub(super) struct Pick {
    pub session: Option<String>,
    owner: Option<String>,
    label: Option<String>,
    device: Option<String>,
    state: Option<State>,
    /// Ended ones too: asked for, or a session's id says which one.
    ended: bool,
}

impl Pick {
    pub fn read(p: &Value) -> Result<Pick, String> {
        let state = match text(p, "state")? {
            None => None,
            Some(s) => Some(serde_json::from_value(json!(s)).map_err(|_| format!("`state` must be open, closed or failed, not `{s}`"))?),
        };
        let session = text(p, "session")?;
        let ended = session.is_some() || state.is_some() || p.get("all").and_then(Value::as_bool).unwrap_or(false);
        Ok(Pick { session, owner: text(p, "owner")?, label: text(p, "label")?, device: text(p, "device")?, state, ended })
    }

    pub fn takes(&self, r: &Record) -> bool {
        let label = r.receipt.label.as_deref();
        (self.ended || r.state == State::Open)
            && self.state.is_none_or(|s| s == r.state)
            && self.session.as_ref().is_none_or(|s| *s == r.session)
            && self.owner.as_ref().is_none_or(|o| *o == r.owner || Some(o) == r.receipt.owner.as_ref())
            && self.device.as_ref().is_none_or(|d| d.eq_ignore_ascii_case(&r.device))
            && match self.label.as_deref().map(|l| (l, l.strip_suffix('*'))) {
                None => true,
                Some((_, Some(start))) => label.is_some_and(|l| l.starts_with(start)),
                Some((whole, None)) => label == Some(whole),
            }
    }
}
