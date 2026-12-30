//! `requirement_resolve` (#5466): what `session_open` would do with a requirement now, by its own
//! code (`look`, `order`, `prepare::plan`). It only reads: nothing is booted, created, installed or
//! leased, no expired session is released, and a namespace's device set isn't made.

use std::path::Path;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::requirement;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use super::{
    Another, Halt, Listed, Look, Store, Within, another, check, first_of, held, host_busy, look, makes, may_make, no_room, order, place,
    prepare, refuse, requirement_of, undone_soon,
};

/// `no_set`: the iOS device set the call uses is the namespace's own, and nothing has made it yet.
pub(super) fn resolve(t: &mut dyn Methods, state: &Path, p: &Value, no_set: bool) -> Result<Value, String> {
    let wire = p.get("requirements").ok_or("missing `requirements`: requirement_resolve needs {platform, form_factor?, hardware?, os?}")?;
    let may = (Within::of(p), makes(p)?);
    let mut out = json!({"matches": []});
    let refused = if no_set { answer(&mut NoSet(t), state, wire, may, &mut out) } else { answer(t, state, wire, may, &mut out) };
    if let Err(e) = refused {
        let detail = sim_core::error_detail::classify(&e);
        if detail.code == "device_undoing" {
            out["refusal"] =
                json!({"code": detail.code, "message": e, "retryable": detail.retryable, "retry_after_ms": detail.retry_after_ms});
            return Ok(out);
        }
        // Anything but a refusal of `session_open`'s is this call's own failure.
        let code = Code::ALL.into_iter().find(|c| e.starts_with(&format!("{}: ", c.as_str()))).ok_or_else(|| e.clone())?;
        out["refusal"] = json!({"code": code.as_str(), "message": e, "retryable": code.retryable()});
        if let Some(ms) = code.retry_after_ms() {
            out["refusal"]["retry_after_ms"] = json!(ms);
        }
    }
    Ok(out)
}

/// Fills `out` as far as the resolution gets; the error is the refusal.
fn answer(t: &mut dyn Methods, state: &Path, wire: &Value, (within, make): (Within<'_>, bool), out: &mut Value) -> Result<(), String> {
    let req = requirement_of(wire)?;
    out["requirement"] = json!(req);
    check(&req)?;
    let look = look(t, &Store::new(state), &req, within)?;
    let want = &look.want;
    out["requirement"] = json!(want);
    // A snapshot or golden brings its own runtime, and a client that may not make a device gets none
    // of these. A host that can't list them still answers about its devices.
    if want.state.is_none()
        && within.may_make().is_ok()
        && let Ok(runtimes) = prepare::runtimes_for(t, want)
    {
        out["runtimes"] = runtimes;
    }
    let mut matches: Vec<&Listed> = look.matches.iter().collect();
    order(&mut matches, state, want.platform);
    let mut free = Vec::new();
    for d in &matches {
        let held = look.taken(d) || held(t, &d.id);
        if !held {
            free.push(*d);
        }
        let runtime = d.row["runtime_id"].as_str();
        let mut row = json!({"device": d.id, "booted": d.booted, "held": held, "hardware": d.row["device_type_id"],
            "form_factor": d.row["form_factor"], "runtime": runtime, "api_level": runtime.and_then(requirement::api_of)});
        drop_nulls(&mut row);
        out["matches"].as_array_mut().into_iter().for_each(|list| list.push(row.clone()));
    }
    if matches.is_empty() {
        may_make(within, make)?;
        let what = first_of(t, &look)?;
        out["create"] = create_json(&look, &what)?;
        return admitted(t, state, want.platform, what.form_factor(&look), None);
    }
    let Some(first) = free.first() else {
        // As an open: another is made if the host has room for it, and a match being undone is free soon.
        let undoing = matches
            .iter()
            .filter(|d| !look.taken(d))
            .find_map(|d| crate::undo::refuse(want.platform, &d.id).err())
            .map(|e| undone_soon(&e));
        let every =
            |why: String| undoing.clone().unwrap_or_else(|| refuse(Code::DeviceCap, format!("every matching device is held ({why})")));
        let what = another(t, &look, within, make).map_err(every)?;
        let kind = place::Kind { platform: want.platform, form_factor: what.form_factor(&look) };
        place::look(t, state, kind, None).map_err(|held| every(no_room(held)))?;
        out["create"] = create_json(&look, &what)?;
        return Ok(());
    };
    // A running device is reused whatever the host's verdict; any other needs a boot.
    let boot = if first.booted {
        Ok(())
    } else {
        admitted(t, state, want.platform, first.row["form_factor"].as_str().and_then(FormFactor::parse), Some(&first.id))
    };
    match free.iter().find(|d| d.booted || boot.is_ok()) {
        Some(d) => out["device"] = json!(d.id),
        None => return boot,
    }
    Ok(())
}

/// `create`; the refusal of an open without a `profile` when the golden's isn't known.
fn create_json(look: &Look, what: &Another) -> Result<Value, String> {
    look.profile(None, matches!(what, Another::Clone(_)))?;
    let mut create = match what {
        Another::Clone(golden) => json!({"clone_of": golden}),
        Another::New(plan) => {
            json!({"hardware": plan.hardware, "form_factor": plan.form_factor, "api_level": requirement::api_of(&plan.runtime), "runtime": plan.runtime})
        }
    };
    drop_nulls(&mut create);
    Ok(create)
}

/// Whether the host admits a boot now.
fn admitted(
    t: &mut dyn Methods,
    state: &Path,
    platform: Platform,
    form_factor: Option<FormFactor>,
    device: Option<&str>,
) -> Result<(), String> {
    let Err(held) = place::look(t, state, place::Kind { platform, form_factor }, device) else { return Ok(()) };
    match host_busy(held.verdict, &held.by.into_iter().collect::<Vec<_>>(), Vec::new()) {
        Halt::Busy { code, why, .. } => Err(refuse(code, why)),
        Halt::Refused(refusal) => Err(refusal),
    }
}

fn drop_nulls(v: &mut Value) {
    v.as_object_mut().into_iter().for_each(|v| v.retain(|_, v| !v.is_null()));
}

/// The table where the namespace's device set isn't made yet (#5505): it has no devices, and the
/// host's runtimes and types are read through the default set.
struct NoSet<'a>(&'a mut dyn Methods);

impl Methods for NoSet<'_> {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "devices" | "golden_list" => Ok(json!([])),
            "runtimes" | "device_types" => {
                let mut params = params.clone();
                params["set"] = json!("");
                self.0.call(method, &params)
            }
            _ => self.0.call(method, params),
        }
    }

    fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String> {
        self.0.resolve(params)
    }
}
