//! `requirement_resolve` (#5466): what `session_open` would do with a requirement now, by its own
//! code (`look`, `order`, `prepare::plan`). It only reads: nothing is booted, created, installed or
//! leased, no expired session is released, and a namespace's device set isn't made.

use std::path::Path;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::requirement;
use sim_core::platform::Platform;
use sim_host::Verdict;

use super::{Halt, Listed, Look, Store, Within, check, held, host_busy, look, order, pool_platform, prepare, refuse, requirement_of};

/// `no_set`: the iOS device set the call uses is the namespace's own, and nothing has made it yet.
pub(super) fn resolve(t: &mut dyn Methods, state: &Path, p: &Value, no_set: bool) -> Result<Value, String> {
    let wire = p.get("requirements").ok_or("missing `requirements`: requirement_resolve needs {platform, form_factor?, hardware?, os?}")?;
    let within = Within::of(p);
    let mut out = json!({"matches": []});
    let refused = if no_set { answer(&mut NoSet(t), state, wire, within, &mut out) } else { answer(t, state, wire, within, &mut out) };
    if let Err(e) = refused {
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
fn answer(t: &mut dyn Methods, state: &Path, wire: &Value, within: Within<'_>, out: &mut Value) -> Result<(), String> {
    let req = requirement_of(wire)?;
    out["requirement"] = json!(req);
    check(&req)?;
    let Look { want, matches, golden, open_devices, .. } = look(t, &Store::new(state), &req, within)?;
    out["requirement"] = json!(want);
    // A snapshot or golden brings its own runtime, and a client that may not make a device gets none
    // of these. A host that can't list them still answers about its devices.
    if want.state.is_none()
        && within.may_make().is_ok()
        && let Ok(runtimes) = prepare::runtimes_for(t, &want)
    {
        out["runtimes"] = runtimes;
    }
    let mut matches: Vec<&Listed> = matches.iter().collect();
    order(&mut matches, state, want.platform);
    let mut free = Vec::new();
    for d in &matches {
        let held = open_devices.contains(&d.id) || held(t, &d.id);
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
        within.may_make()?;
        out["create"] = match golden.and_then(|g| g.golden) {
            Some(golden) => json!({"clone_of": golden}),
            None => {
                let plan = prepare::plan(t, &want)?;
                json!({"hardware": plan.hardware, "form_factor": plan.form_factor, "api_level": requirement::api_of(&plan.runtime), "runtime": plan.runtime})
            }
        };
        drop_nulls(&mut out["create"]);
        return admitted(t, want.platform);
    }
    let Some(first) = free.first() else { return Err(refuse(Code::DeviceCap, "every matching device is held")) };
    // A running device is reused whatever the host's verdict; any other needs a boot.
    let boot = if first.booted { Ok(()) } else { admitted(t, want.platform) };
    match free.iter().find(|d| d.booted || boot.is_ok()) {
        Some(d) => out["device"] = json!(d.id),
        None => return boot,
    }
    Ok(())
}

/// Whether the host admits a boot now.
fn admitted(t: &mut dyn Methods, platform: Platform) -> Result<(), String> {
    let host = crate::pool_runner::host(t, pool_platform(platform));
    if host.verdict == Verdict::Admit {
        return Ok(());
    }
    match host_busy(host.verdict, &host.held_by.into_iter().collect::<Vec<_>>(), Vec::new()) {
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
