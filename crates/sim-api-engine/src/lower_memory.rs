//! `lower_memory` of `boot` and `boot_many` (#4837): the host's facts for `sim_core::lower_memory`, the question instead of a start
//! when a person has to choose, and what a start took in its result.

use crate::Session;
use crate::params::opt_bool;
use serde_json::{Value, json};
use sim_core::lower_memory::{Answer, Choice, ENV, FLAG, Host, LOWER_MB, SIZE_ENV, choice, decide, question};

/// The host of a launch with `p`, whose project file may pin KVM off. What is wrong with that file is the launch's to say.
pub fn host(p: &Value) -> Result<Host, String> {
    let var = |name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
    Ok(Host {
        software: sim_android::software_mode_with(&crate::recommend::project(p).unwrap_or_default().flags),
        configured: choice(ENV, var(ENV).as_deref())?,
        size_set: var(SIZE_ENV).is_some_and(|v| !v.trim().is_empty()),
    })
}

fn asked(p: &Value) -> Result<Option<Choice>, String> {
    match p.get("lower_memory") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) => choice("lower_memory", Some(v)),
        Some(v) => Err(format!("lower_memory is {v}; use yes, no or ask")),
    }
}

/// `emu`'s flags for a launch with `p`. No question comes from here: a launch that nobody asked about takes the setting or the default.
pub fn flags(p: &Value) -> Result<&'static [&'static str], String> {
    flags_on(p, host(p)?)
}

pub fn flags_on(p: &Value, host: Host) -> Result<&'static [&'static str], String> {
    let lower = matches!(decide(asked(p)?, host, false), Answer::Start { lower: true, .. });
    Ok(if lower { &[FLAG, LOWER_MB] } else { &[] })
}

/// `start` with `p`, unless its `lower_memory` is `ask` and a person has to choose first: then the question, and nothing is started.
/// The result says what the devices took and why, where that changes anything or the call named it.
pub fn around(
    s: &mut Session,
    method: &str,
    p: &Value,
    start: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let host = host(p)?;
    around_on(s, method, p, host, start)
}

pub fn around_on(
    s: &mut Session,
    method: &str,
    p: &Value,
    host: Host,
    start: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let asked = asked(p)?;
    if asked.is_none() && !host.software {
        return start(s, p);
    }
    let (running, starting) = if host.software { devices(s, method, p)? } else { Default::default() };
    if host.software && starting.is_empty() {
        // Nothing to launch, or nothing that resolves: the method says what about it.
        return start(s, p);
    }
    let (lower, why) = match decide(asked, host, running.len() + starting.len() > 1) {
        Answer::Question => {
            let mut r = question(&running, &starting);
            if method == "boot_many" {
                // What its result always has.
                for (field, v) in [("concurrency", json!(0)), ("all_s", json!(0.0)), ("failed", json!(0)), ("unsettled", json!(0))] {
                    r[field] = v;
                }
                r["devices"] = json!([]);
            }
            return Ok(r);
        }
        Answer::Start { lower, why } => (lower, why),
    };
    // Decided once, here: the companions of a `boot` don't ask again.
    let mut p = p.clone();
    p["lower_memory"] = if host.software { json!(if lower { "yes" } else { "no" }) } else { Value::Null };
    let mut r = start(s, &p)?;
    if r.is_null() {
        r = json!({});
    }
    if let Some(fields) = r.as_object_mut() {
        fields.insert("lower_memory".into(), json!({"on": lower, "why": why}));
    }
    Ok(r)
}

/// The Android devices that run, and those the call would launch beside them.
fn devices(s: &mut Session, method: &str, p: &Value) -> Result<(Vec<String>, Vec<String>), String> {
    let asked: Vec<String> = if method == "boot_many" {
        p["devices"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_owned)).collect()
    } else {
        vec![p["device"].as_str().unwrap_or("booted").to_owned()]
    };
    let companions = method == "boot" && opt_bool(p, "companions")?.unwrap_or(false);
    let android = s.android.backend().clone();
    let running = android.listed_devices().into_iter().filter(|d| d.running.is_some()).map(|d| d.info.name).collect();
    let mut starting: Vec<String> = Vec::new();
    for d in asked.iter().filter_map(|d| android.avd_device(d).ok()) {
        let mut names = vec![(d.info.name.clone(), d.running.is_some())];
        if companions
            && let Ok((before, after)) = crate::links::companions_of(s, &(sim_core::platform::Platform::Android, d.info.udid.clone()))
        {
            let linked = before.iter().chain(&after).filter_map(|c| android.avd_device(&c.id).ok());
            names.extend(linked.map(|d| (d.info.name.clone(), d.running.is_some())));
        }
        for (name, _) in names.into_iter().filter(|(_, runs)| !runs) {
            if !starting.contains(&name) {
                starting.push(name);
            }
        }
    }
    Ok((running, starting))
}
