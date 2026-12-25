//! The mutation journal's setters whose state is read whole (#2462): `locale`, `status_bar`,
//! `network_shape`, `privacy`, `system`, `display_profile` and `app_links`. Each is a group of
//! facets, one journal entry a facet: [`read`] answers every facet of the group from one read of the
//! device, `journal` compares a read before the setter with one after it and records the facets that
//! moved, and [`write()`] puts one back through the setter's own method. Values are text (JSON where a
//! facet holds more than a word), so the journal compares them as it does a settings row.
//!
//! - iOS `privacy {service: all}` keeps one row that stands for every service without its own:
//!   the entry is `privacy:all`, and what each service read before goes in its target (`services`).
//! - `app_links` is one facet per app and user. A verification state `pm` prints but doesn't take back
//!   (a verifier's own code) is reached by resetting the app's domains, which verifies them again.
//! - `location` isn't here: neither CoreSimulator nor the emulator's console says which fix is set.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sim_core::journal::Prior;

use crate::methods::Session;
use crate::params::{opt_bool, str_param};

/// One facet of a group: its kind and key, and what it held.
pub(crate) struct Facet {
    pub kind: String,
    pub key: String,
    pub prior: Prior,
}

fn facet(kind: impl Into<String>, key: impl Into<String>, value: Option<String>) -> Facet {
    Facet { kind: kind.into(), key: key.into(), prior: Prior::from_read(value) }
}

/// The prior of a facet that reads, though not all a setter replaces: a status bar an Android device
/// shows in demo mode already, whose icons SystemUI never tells.
pub(crate) fn lost(f: &Facet) -> Option<Prior> {
    let why = match (f.key.as_str(), &f.prior) {
        (DEMO, Prior::Value(_)) => "the status bar was in demo mode already, and SystemUI doesn't say what it showed",
        (CLOCK, Prior::Value(v)) if v != ON_HOST => "the clock was already off the host's time",
        (SCREEN_LOCK, Prior::Value(v)) if v != NO_LOCK => "a screen lock was set already, and a credential is never written down",
        _ => return None,
    };
    Some(Prior::Unobservable(why.into()))
}

/// The key of Android's status bar facet: whether SystemUI is in demo mode.
const DEMO: &str = "demo_mode";
/// The wall clock: [`ON_HOST`] within the tolerance `clock` reads back with, or not.
const CLOCK: &str = "clock";
const ON_HOST: &str = "host";
/// The screen lock: [`NO_LOCK`], or one `screen_lock` set.
const SCREEN_LOCK: &str = "screen_lock";
const NO_LOCK: &str = "none";

/// The target a setter changes: `base` (device, platform, set) with the group's name and what a
/// read of it needs. `None` for a call that changes nothing.
pub(crate) fn target(method: &str, p: &Value, base: &Value) -> Option<Value> {
    let ios = base["platform"] == "ios";
    let mut t = base.clone();
    let action = str_param(p, "action");
    let bundle = str_param(p, "bundle_id").or_else(|| str_param(p, "package"));
    let group = match method {
        "locale" if p.get("value").is_some_and(|v| !v.is_null()) || opt_bool(p, "reset").ok()? == Some(true) => {
            // Android has one list of system locales behind both names.
            t["setting"] = json!(str_param(p, "setting").map(|s| if !ios && s == "locale" { "language" } else { s })?);
            if let Some(bundle) = bundle {
                t["bundle_id"] = json!(bundle);
            }
            "locale"
        }
        "status_bar" if opt_bool(p, "read").ok()? == Some(true) => return None,
        "status_bar" | "clear_status_bar" => "status_bar",
        "network_shape" | "network_clear" => "network",
        "privacy" if matches!(action, Some("grant" | "revoke" | "deny" | "reset")) => {
            t["bundle_id"] = json!(bundle?);
            "privacy"
        }
        "system" if !ios && p.get("dnd").is_some_and(|v| !v.is_null()) => "system",
        "display_profile"
            if !ios && ["cutout", "nav_mode", "oem", "force_dark"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null())) =>
        {
            "display_profile"
        }
        "app_links" if matches!(action, Some("set" | "verify" | "reset")) => {
            t["bundle_id"] = json!(bundle?);
            if !ios {
                // `pm` prints a user's selection only for a named user, and sets user 0's by default.
                t["user"] = p.get("user").filter(|u| !u.is_null()).cloned().unwrap_or(json!(0));
            }
            "app_links"
        }
        "setprop" if !ios => {
            t["key"] = json!(str_param(p, "key")?);
            "property"
        }
        "clock" if !ios && ["time_s", "offset_s", "host"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null() && v != false)) => CLOCK,
        "screen_lock" if !ios => {
            // The caller says one is set that this process may not know of.
            t["locked"] = json!(str_param(p, "old").is_some());
            SCREEN_LOCK
        }
        _ => return None,
    };
    t["group"] = json!(group);
    Some(t)
}

/// `target` as a call: the journal's own `group`, `services` left out, `extra` put in.
fn request(target: &Value, extra: Value) -> Value {
    let mut q = target.clone();
    if let Some(o) = q.as_object_mut() {
        o.remove("group");
        o.remove("services");
        o.remove("locked");
        o.extend(extra.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())));
    }
    q
}

/// [`request`] on the path `path` names, for a method that takes `backend`.
fn on(path: Option<&str>, target: &Value, extra: Value) -> Value {
    let mut q = request(target, extra);
    if let Some(path) = path {
        q["backend"] = json!(path);
    }
    q
}

fn used(got: &Value) -> Option<String> {
    got["backend_used"].as_str().map(str::to_owned)
}

/// Runs `f` on the target's own device set, whatever set the call in hand uses.
fn in_set<T>(s: &mut Session, target: &Value, f: impl FnOnce(&mut crate::ios::Session) -> Result<T, String>) -> Result<T, String> {
    let own = s.ios.set();
    s.ios.use_set(Ok(str_param(target, "set").map(str::to_owned)));
    let done = f(&mut s.ios);
    s.ios.use_set(own);
    done
}

/// Every facet of `target`'s group as the device holds it now, and the path that answered.
pub(crate) fn read(s: &mut Session, target: &Value, path: Option<&str>) -> Result<(Vec<Facet>, Option<String>), String> {
    let call = |s: &mut Session, method: &str, q: Value| crate::methods::call(s, method, &q);
    let ios = target["platform"] == "ios";
    let bundle = target["bundle_id"].as_str().unwrap_or_default();
    Ok(match target["group"].as_str().unwrap_or_default() {
        "locale" => {
            let setting = target["setting"].as_str().unwrap_or_default();
            let got = call(s, "locale", request(target, json!({})))?;
            let value = (!got["value"].is_null()).then(|| got["value"].to_string());
            (vec![facet(format!("locale:{setting}"), if bundle.is_empty() { setting } else { bundle }, value)], None)
        }
        "status_bar" if ios => {
            (vec![facet("status_bar", "overrides", in_set(s, target, |ios| crate::ios::row_now(ios, target, "ui", "status_bar"))?)], None)
        }
        "status_bar" => {
            let demo = crate::android::demo_mode(s, target)?;
            (vec![facet("status_bar", DEMO, demo.then(|| "on".to_owned()))], None)
        }
        "network" => {
            let got = call(s, "network_state", request(target, json!({})))?;
            (vec![facet("network", "conditions", Some(network_value(&got, ios).to_string()))], None)
        }
        "privacy" => {
            let got = match call(s, "privacy", on(path, target, json!({"action": "read", "service": "all"}))) {
                // The app was uninstalled: its permissions went with it.
                Err(why) if why.contains("no package `") => return Ok((Vec::new(), None)),
                got => got?,
            };
            (privacy_facets(&got, bundle), used(&got))
        }
        "system" => {
            let got = call(s, "system", on(path, target, json!({})))?;
            (vec![facet("system:dnd", "dnd", got["dnd"].as_str().map(str::to_owned))], used(&got))
        }
        "display_profile" => {
            let got = call(s, "display_profile", on(path, target, json!({})))?;
            let one = |name: &str| {
                let mut f = facet(
                    format!("display_profile:{name}"),
                    name,
                    got[name].as_str().map(str::to_owned).or(got[name].as_bool().map(|b| b.to_string())),
                );
                if got[name] == "other" {
                    f.prior = Prior::Unobservable(format!("{name} is an overlay `display_profile` has no name for"));
                }
                f
            };
            (["cutout", "nav_mode", "force_dark"].map(one).into(), used(&got))
        }
        "app_links" => {
            // `pm`'s states: the agent's are coarser.
            let got = call(s, "app_links", on((!ios).then_some("stock"), target, json!({"action": "get"})))?;
            let key = match target["user"].as_u64() {
                None | Some(0) => bundle.to_owned(),
                Some(user) => format!("{bundle} (user {user})"),
            };
            (vec![facet("app_links", key, Some(links_value(&got["links"]).to_string()))], used(&got))
        }
        "property" => {
            let key = target["key"].as_str().unwrap_or_default();
            let mut q = on(path, target, json!({"keys": [key]}));
            q.as_object_mut().map(|o| o.remove("key"));
            let got = call(s, "getprop", q)?;
            // An empty property and none at all are the same to every reader of one, and none can be deleted.
            let value = got["properties"][key].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
            (vec![facet(format!("property:{key}"), key, value)], used(&got))
        }
        CLOCK => {
            let got = call(s, "clock", on(path, target, json!({})))?;
            let skew = got["skew_s"].as_i64().ok_or("the clock didn't read")?;
            let at = if skew.abs() <= sim_core::device_system::READ_BACK_TOLERANCE_S { ON_HOST } else { "set" };
            (vec![facet(CLOCK, CLOCK, Some(at.to_owned()))], used(&got))
        }
        SCREEN_LOCK => {
            let known = crate::android_screen_lock::remembers(target["device"].as_str().unwrap_or_default());
            let lock = if known || target["locked"] == true { "set" } else { NO_LOCK };
            (vec![facet(SCREEN_LOCK, SCREEN_LOCK, Some(lock.to_owned()))], None)
        }
        other => return Err(format!("the journal has no `{other}` group")),
    })
}

/// The value of the facet `kind` and `key` name, from one read of its group.
pub(crate) fn read_one(
    s: &mut Session,
    kind: &str,
    key: &str,
    target: &Value,
    path: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let (facets, used) = read(s, target, path)?;
    let value = match facets.into_iter().find(|f| f.kind == kind && f.key == key).map(|f| f.prior) {
        Some(Prior::Value(v)) => Some(v),
        Some(Prior::Unobservable(why)) => return Err(why),
        Some(Prior::Absent) | None => None,
    };
    Ok((value, used))
}

/// Puts the facet `kind` of `target`'s group back to `back`; answers the path that did it.
pub(crate) fn write(s: &mut Session, kind: &str, target: &Value, path: Option<&str>, back: Option<&str>) -> Result<Option<String>, String> {
    let call = |s: &mut Session, method: &str, q: Value| crate::methods::call(s, method, &q);
    let ios = target["platform"] == "ios";
    let parsed = back.and_then(|b| serde_json::from_str::<Value>(b).ok()).unwrap_or(Value::Null);
    let facet_name = kind.split_once(':').map_or("", |(_, name)| name);
    match target["group"].as_str().unwrap_or_default() {
        "locale" => {
            let restore = sim_core::locale::restore_params(target["setting"].as_str().unwrap_or_default(), &parsed);
            call(s, "locale", request(target, restore)).map(|_| None)
        }
        "status_bar" if ios => in_set(s, target, |ios| crate::ios::put_row(ios, target, "ui", "status_bar", back)).map(|()| None),
        "status_bar" => call(s, "clear_status_bar", request(target, json!({}))).map(|_| None),
        "network" => {
            let now = call(s, "network_state", request(target, json!({})))?;
            let inspecting = now["inspecting"] == true;
            let calls = network_calls(&network_value(&now, ios), &parsed, inspecting, ios);
            // Another simee process's inspection is its own to end: `network_clear` would.
            let app = parsed["profile"]["bundle_id"].as_str().filter(|_| now["inspected_by"].is_null());
            put_network(calls, app, inspecting, |method, extra| call(s, method, request(target, extra)).map(|_| ())).map(|()| None)
        }
        "privacy" => {
            let mut done = None;
            let mut run = |s: &mut Session, (service, action): (&str, &str)| -> Result<(), String> {
                done = used(&call(s, "privacy", on(path, target, json!({"service": service, "action": action})))?).or(done.take());
                Ok(())
            };
            if facet_name != "all" {
                let service = facet_name.strip_prefix("op:").unwrap_or(facet_name);
                run(s, privacy_call(service, back).ok_or_else(|| format!("`{}` can't be set", back.unwrap_or("nothing")))?)?;
                return Ok(done);
            }
            run(s, ("all", if back.is_some() { "grant" } else { "reset" }))?;
            let (now, _) = read(s, target, path)?;
            let now: BTreeMap<String, Prior> = now.into_iter().map(|f| (f.kind, f.prior)).collect();
            for (service, state) in target["services"].as_object().into_iter().flatten() {
                let state = state.as_str();
                if now.get(&format!("privacy:{service}")) == Some(&Prior::from_read(state.map(str::to_owned))) {
                    continue;
                }
                if let Some(call) = privacy_call(service, state) {
                    run(s, call)?;
                }
            }
            Ok(done)
        }
        "system" => call(s, "system", on(path, target, json!({"dnd": back.unwrap_or("off")}))).map(|got| used(&got)),
        "display_profile" => {
            let set = |s: &mut Session, value: Value| call(s, "display_profile", on(path, target, json!({(facet_name): value})));
            if facet_name == "nav_mode" {
                // `default` puts back the exact overlays, a back-gesture variant included, and ends
                // simee's record of them; a mode set before the lease is then set by its name.
                let got = set(s, json!("default"))?;
                if got["nav_mode"].as_str() == back {
                    return Ok(used(&got));
                }
            }
            let value = if facet_name == "force_dark" { parsed } else { json!(back.unwrap_or("none")) };
            set(s, value).map(|got| used(&got))
        }
        "app_links" => {
            let path = (!ios).then_some("stock");
            let get =
                |s: &mut Session| call(s, "app_links", on(path, target, json!({"action": "get"}))).map(|got| links_value(&got["links"]));
            let mut now = get(s)?;
            if ios || !unsettable(&now, &parsed).is_empty() {
                call(s, "app_links", on(path, target, json!({"action": "reset"})))?;
                now = get(s)?;
            }
            for extra in links_calls(&now, &parsed, ios) {
                call(s, "app_links", on(path, target, extra))?;
            }
            Ok(None)
        }
        "property" => call(s, "setprop", on(path, target, json!({"value": back.unwrap_or_default()}))).map(|got| used(&got)),
        CLOCK => call(s, "clock", on(path, target, json!({"host": true}))).map(|got| used(&got)),
        SCREEN_LOCK => call(s, "screen_lock", on(path, target, json!({"none": true}))).map(|got| used(&got)),
        other => Err(format!("the journal has no `{other}` group")),
    }
}

/// What `network_state` says a `network_shape` can put back. Android has no proxy or injection of
/// its own (its `proxy_port` is an inspection's).
fn network_value(state: &Value, ios: bool) -> Value {
    // What fails (#4769), without how far it has got.
    let mut fail = state["fail"].clone();
    if let Some(f) = fail.as_object_mut() {
        f.retain(|k, _| k != "hits" && k != "ended");
    }
    if ios {
        json!({"profile": state["profile"], "proxy": !state["proxy_port"].is_null(), "injected": state["injected"] == true, "fail": fail})
    } else {
        json!({"profile": state["profile"], "fail": fail})
    }
}

/// The calls that take the network from `now` to `back`. An inspection in progress keeps its proxy:
/// `network_clear`, which would end it, is then left out.
fn network_calls(now: &Value, back: &Value, inspecting: bool, ios: bool) -> Vec<(&'static str, Value)> {
    let on = |v: &Value, key: &str| v[key] == true;
    let mut calls = Vec::new();
    let none = serde_json::to_value(sim_netshape::Profile::default()).unwrap_or_default();
    // Whether `network_shape` starts from an empty profile, which has no `fail` to keep: after a
    // clear, or when the one in force is for another app (#4969).
    let mut emptied = now["profile"]["bundle_id"] != back["profile"]["bundle_id"];
    if ios && !inspecting {
        let leaves = |key: &str| on(now, key) && !on(back, key);
        if leaves("proxy") || leaves("injected") {
            emptied = true;
            calls.push(("network_clear", json!({})));
            if !on(back, "proxy") && !on(back, "injected") && back["profile"] == none {
                return calls;
            }
        }
    }
    let mut shape = Map::new();
    let keys = ["offline", "latency_ms", "down_kbps", "up_kbps", "loss_pct", "port_base", "port_count", "rules", "bundle_id"];
    for key in &keys[..if ios { keys.len() } else { 5 }] {
        shape.insert((*key).into(), back["profile"][*key].clone());
    }
    if ios {
        shape.insert("proxy".into(), json!(inspecting || on(back, "proxy")));
        shape.insert("inject".into(), json!(on(back, "injected")));
    }
    if now["fail"] != back["fail"] || (emptied && !back["fail"].is_null()) {
        shape.insert("fail".into(), if back["fail"].is_null() { json!({"kind": "none"}) } else { back["fail"].clone() });
    }
    calls.push(("network_shape", Value::Object(shape)));
    calls
}

/// How `network_shape` refuses a `bundle_id` the device doesn't have.
pub(crate) const NOT_INSTALLED: &str = "isn't installed on this device";

/// Makes `calls`. When a profile for `app` alone can't go back however often it is tried (the app
/// was uninstalled, or an inspection is on, whose proxy can't tell apps apart), what is in force now
/// ends all the same. Any other failure leaves it, for the journal's next try.
fn put_network(
    calls: Vec<(&'static str, Value)>,
    app: Option<&str>,
    inspecting: bool,
    mut call: impl FnMut(&str, Value) -> Result<(), String>,
) -> Result<(), String> {
    let done = calls.into_iter().try_for_each(|(method, extra)| call(method, extra));
    let (Some(app), Err(why)) = (app, &done) else { return done };
    if !inspecting && !why.contains(NOT_INSTALLED) {
        return done;
    }
    let ended = if inspecting {
        call("network_shape", json!({"preset": "none", "rules": [], "fail": {"kind": "none"}, "proxy": true}))
    } else {
        call("network_clear", json!({}))
    };
    Err(match ended {
        Ok(()) => format!("the network is no longer shaped, but `{app}`'s own shaping could not be put back: {why}"),
        Err(e) => format!("`{app}`'s own shaping could not be put back: {why}; nor could the shaping in force be ended: {e}"),
    })
}

/// One facet per service or permission `privacy {action: read, service: all}` lists; for an app
/// below API 23 the app-ops that stand for its permissions; and iOS's row for every service.
fn privacy_facets(got: &Value, bundle: &str) -> Vec<Facet> {
    let mut out = Vec::new();
    let text = |v: &Value| v.as_str().map(str::to_owned);
    if got["target_sdk"].as_u64().is_some_and(|sdk| sdk < 23) {
        for permission in got["permissions"].as_object().into_iter().flat_map(|o| o.keys()) {
            if let Some(op) = sim_core::android_settings::app_op(permission) {
                out.push(facet(format!("privacy:op:{permission}"), bundle, text(&got["app_ops"][op])));
            }
        }
        return out;
    }
    let states = got["states"].as_object();
    for (name, state) in states.into_iter().flatten() {
        out.push(facet(format!("privacy:{name}"), bundle, text(&state["state"])));
    }
    let all = states.into_iter().flatten().any(|(_, s)| s["via"].is_string());
    out.push(facet(ALL, bundle, all.then(|| "granted".to_owned())));
    out
}

/// iOS's row for every service without its own.
pub(crate) const ALL: &str = "privacy:all";

/// The `privacy` service and action that leave `service` in `state`; `None` when none does.
fn privacy_call<'a>(service: &'a str, state: Option<&str>) -> Option<(&'a str, &'static str)> {
    Some(match state? {
        "granted" | "allow" => (service, "grant"),
        "denied" | "ignore" => (service, "deny"),
        "not_determined" | "default" => (service, "reset"),
        // What `location` granted alone leaves the always permission reading.
        "limited" if service == "location-always" => ("location", "grant"),
        "limited" if service == "contacts" => ("contacts-limited", "grant"),
        _ => return None,
    })
}

/// What an app's links report says that a set can put back.
fn links_value(links: &Value) -> Value {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut domains = Map::new();
    let mut kept = Vec::new();
    for d in list(&links["domains"]) {
        let Some(name) = d["domain"].as_str() else { continue };
        // iOS lists a domain the app claims and `swcd` hasn't registered: nothing is set for it.
        if d["registered"] == false {
            continue;
        }
        domains.insert(name.into(), d["state"].clone());
        // A system app's entry has a state no check gave it, and isn't listed as an override.
        let built_in = d["last_checked"].is_null() && d["state"] != "none" && d.get("last_checked").is_some();
        if d["override"] == true || built_in {
            kept.push(json!(name));
        }
    }
    let mut users = Map::new();
    for u in list(&links["users"]) {
        let sorted = |v: &Value| list(v).iter().filter_map(Value::as_str).map(str::to_owned).collect::<BTreeSet<_>>();
        users.insert(u["user"].to_string(), json!({"enabled": sorted(&u["enabled"]), "disabled": sorted(&u["disabled"])}));
    }
    json!({"domains": domains, "override": kept, "users": users})
}

/// The state `pm set-app-links` takes for one `pm get-app-links` printed.
fn settable(state: &str) -> Option<&'static str> {
    match state {
        "none" => Some("no_response"),
        "verified" => Some("verified"),
        "approved" => Some("approved"),
        "denied" => Some("denied"),
        _ => None,
    }
}

/// The domains whose state differs and can't be set by name.
fn unsettable(now: &Value, back: &Value) -> Vec<String> {
    back["domains"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(d, state)| now["domains"][d.as_str()] != **state && settable(state.as_str().unwrap_or_default()).is_none())
        .map(|(d, _)| d.clone())
        .collect()
}

/// The `app_links` calls (their `action`, `domains`, `state` and `user`) that take `now` to `back`:
/// one per state, then each user's selection. On iOS only simee's overrides, a system app's
/// built-in states and the user's approvals are set; every other state is `swcd`'s to check again.
fn links_calls(now: &Value, back: &Value, ios: bool) -> Vec<Value> {
    let mut by_state: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let overridden = |d: &str| back["override"].as_array().is_some_and(|o| o.iter().any(|v| v == d));
    for (domain, state) in back["domains"].as_object().into_iter().flatten() {
        let Some(name) = settable(state.as_str().unwrap_or_default()) else { continue };
        if now["domains"][domain.as_str()] != *state && (!ios || overridden(domain)) {
            by_state.entry(name).or_default().push(domain);
        }
    }
    let mut calls: Vec<Value> =
        by_state.into_iter().map(|(state, domains)| json!({"action": "set", "domains": domains, "state": state})).collect();
    let has = |v: &Value, user: &str, list: &str, d: &str| v["users"][user][list].as_array().is_some_and(|l| l.iter().any(|x| x == d));
    for (user, _) in back["users"].as_object().into_iter().flatten() {
        let domains: BTreeSet<&str> = [now, back]
            .into_iter()
            .flat_map(|v| ["enabled", "disabled"].map(|l| v["users"][user.as_str()][l].as_array()))
            .flatten()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for (state, list) in [("selected", "enabled"), ("unselected", "disabled")] {
            let set: Vec<&str> = domains.iter().copied().filter(|d| has(back, user, list, d) && !has(now, user, list, d)).collect();
            if !set.is_empty() {
                let mut call = json!({"action": "set", "domains": set, "state": state});
                if !ios {
                    call["user"] = json!(user.parse::<u32>().unwrap_or(0));
                }
                calls.push(call);
            }
        }
    }
    calls
}

#[cfg(test)]
#[path = "journal_facets_tests.rs"]
mod tests;
