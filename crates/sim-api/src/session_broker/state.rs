//! `requirements.state` (#5455): the named baseline a session's device starts from.
//!
//! - A `device_snapshot` of that name on a matching device: that device, restored to it.
//! - On iOS, the golden `golden_ensure` recorded under that name (or UDID): a clone of it, made for the
//!   session as a device is when none matches. The clone's `reset` baseline is the golden's state, so
//!   the next session on the golden gets the clone back through `reset`.
//!
//! What can't be restored is refused (`state_unavailable`), never recorded and passed over.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::receipt::{Baseline, BaselineKind, BootProfile, NO_PROFILE, ProfileFrom};
use sim_core::broker::requirement::Requirement;
use sim_core::platform::Platform;

use super::asked::is_profile;
use super::prepare::{CREATED_BY, Deadline, Fail};
use super::{Listed, Record, refuse};

/// `device_snapshot`'s longest `timeout_s`.
const SNAPSHOT_MAX_S: u64 = 1800;

/// The goldens recorded on this host, as `golden_list` has them. A session never gets one: its
/// clones are only as good as it is.
pub(crate) fn goldens(t: &mut dyn Methods, platform: Platform, set: Option<&Value>) -> Result<Vec<Value>, String> {
    if platform != Platform::Ios {
        return Ok(Vec::new());
    }
    let p = set.map_or_else(|| json!({}), |set| json!({"set": set}));
    match t.call("golden_list", &p) {
        Ok(Value::Array(list)) => Ok(list),
        Ok(other) => Err(format!("golden_list: not a list: {other}")),
        Err(e) => Err(format!("golden_list: {e}")),
    }
}

/// The golden `name` names, as a baseline; refused when it is stale.
pub(super) fn golden(goldens: &[Value], name: &str) -> Result<Option<Baseline>, String> {
    let Some(g) = goldens.iter().find(|g| g["name"] == name || g["udid"] == name) else { return Ok(None) };
    if g["valid"] == false {
        let why = g["stale_reason"].as_str().unwrap_or("stale");
        return Err(refuse(Code::StateUnavailable, format!("the golden `{name}` is stale ({why}): `golden_ensure` rebuilds it")));
    }
    Ok(Some(Baseline { name: name.to_owned(), kind: BaselineKind::Golden, golden: g["udid"].as_str().map(str::to_owned) }))
}

/// The profile the golden `b` was built with, which its clones boot with (#6186); a record without one is of a
/// golden built with none. The refusal when this simee doesn't have it: a newer one made the golden, and a
/// clone booted with a guess may run what the golden never did.
pub(super) fn golden_profile(goldens: &[Value], b: &Baseline) -> Result<BootProfile, String> {
    let name = goldens.iter().find(|g| g["udid"].as_str() == b.golden.as_deref()).and_then(|g| g["profile"].as_str());
    let name = name.unwrap_or(NO_PROFILE);
    if is_profile(name) {
        return Ok(from_golden(name));
    }
    let or =
        "name the `profile` to boot its clone with in `session_open` (`none` for a plain boot), or build it again with `golden_ensure`";
    let why = format!("the golden `{}` was built with the profile `{name}`, which this simee doesn't have: {or}", b.name);
    Err(refuse(Code::StateUnavailable, why))
}

fn from_golden(name: &str) -> BootProfile {
    BootProfile { name: name.to_owned(), from: ProfileFrom::Golden, error: None }
}

/// The devices sessions made: no profile on them is anybody's but a session's.
pub(super) fn made(records: &[Record]) -> BTreeSet<String> {
    let clone = |r: &Record| r.receipt.acquisition.as_ref().and_then(|a| a.baseline.as_ref()).is_some_and(|b| b.golden.is_some());
    records.iter().filter(|r| r.created || clone(r)).map(|r| r.device.clone()).collect()
}

/// How `device` can be put at `name`: its snapshot, or the golden it is a session's clone of.
pub(super) fn on_device(
    t: &mut dyn Methods,
    device: &str,
    name: &str,
    golden: Option<&Baseline>,
    records: &[Record],
) -> Result<Option<Baseline>, String> {
    let list = t.call("device_snapshot", &json!({"device": device, "action": "list"})).map_err(|e| format!("device_snapshot: {e}"))?;
    if list["snapshots"].as_array().into_iter().flatten().any(|s| s["name"] == name) {
        return Ok(Some(Baseline { name: name.to_owned(), kind: BaselineKind::Snapshot, golden: None }));
    }
    let clone_of = |r: &Record| r.receipt.acquisition.as_ref().and_then(|a| a.baseline.as_ref()).and_then(|b| b.golden.clone());
    Ok(golden.filter(|g| records.iter().any(|r| r.device == device && clone_of(r) == g.golden)).cloned())
}

/// The refusal when nothing here has the state the requirement names.
pub(super) fn unavailable(req: &Requirement, name: &str, notes: &str) -> String {
    let or = if req.platform == Platform::Ios { ", and no matching golden (`golden_list`) has that name" } else { "" };
    refuse(Code::StateUnavailable, format!("no matching device has a snapshot `{name}` (`device_snapshot` captures one){or}{notes}"))
}

/// Clones the golden for the session: a new device, shut down.
pub(super) fn clone(t: &mut dyn Methods, golden: &str, session: &str) -> Result<Listed, String> {
    let made = t
        .call("clone", &json!({"device": golden, "name": session, "created_by": CREATED_BY}))
        .map_err(|e| refuse(Code::StateUnavailable, format!("clone of the golden {golden}: {e}")))?;
    let id = made["udid"].as_str().ok_or_else(|| format!("clone returned no device: {made}"))?.to_owned();
    Ok(Listed { id, booted: false, row: made })
}

/// Puts a booted device at `b`; anything it couldn't put back fails the open.
pub(super) fn restore(t: &mut dyn Methods, device: &str, owner: &str, b: &Baseline, deadline: &Deadline<'_>) -> Result<(), Fail> {
    let (method, p) = match b.kind {
        BaselineKind::Snapshot => {
            let timeout_s = deadline.left_s("restoring its state")?.min(SNAPSHOT_MAX_S);
            ("device_snapshot", json!({"device": device, "action": "restore", "name": b.name, "timeout_s": timeout_s, "owner": owner}))
        }
        BaselineKind::Golden => ("reset", json!({"device": device, "action": "apply", "owner": owner})),
    };
    let done = t.call(method, &p);
    deadline.check("restoring its state")?;
    let done = done.map_err(|e| Fail::State(format!("{device}: {method}: {e}")))?;
    // A snapshot of some of the apps can't bring back one that is gone since.
    if done["clean"] != true || done["missing"].as_array().is_some_and(|m| !m.is_empty()) {
        let left = json!({"failed": done["failed"], "missing": done["missing"]});
        return Err(Fail::State(format!("{device}: {method} couldn't put all of `{}` back: {left}", b.name)));
    }
    Ok(())
}
