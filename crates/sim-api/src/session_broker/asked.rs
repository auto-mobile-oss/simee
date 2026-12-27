//! What a `session_open` asks for besides its device (#5516): the rules that end the session, and the
//! `owner` and `label` its client names it by. And what a `sessions` call picks (#5467).
//!
//! A client's `owner` is a name to find sessions by, no right: the session's device lease stays the
//! broker's own (`lease.owner`, `session:<id>`), and that is what the calls in the session carry. An
//! `owner` that starts with `session:` is how a call says which session it belongs to, so it names
//! no client (the CLI's `--owner` sends it with every command).

use serde_json::{Value, json};
use sim_core::broker::liveness::Rules;

use super::{OWNER, Record, State};

/// The longest `owner` or `label`, in characters.
const MAX_NAME: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub rules: Rules,
    pub owner: Option<String>,
    pub label: Option<String>,
}

/// A text parameter; one of another type is refused, none and null are none.
fn text(p: &Value, key: &str) -> Result<Option<String>, String> {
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

impl Asked {
    pub fn read(p: &Value) -> Result<Asked, String> {
        let one_shot = p.get("one_shot").and_then(Value::as_bool).unwrap_or(false);
        let idle_s = match p.get("idle_s") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or("idle_s must be a whole number of seconds")?),
        };
        Ok(Asked {
            rules: Rules::new(one_shot, idle_s)?,
            owner: name(p, "owner")?.filter(|o| !o.starts_with(OWNER)),
            label: name(p, "label")?,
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
