//! Which devices each method reaches, and how a client limited to some devices is held to them: the
//! table every method is in ([`reach`]), what is looked up before a call that names its devices
//! through something else ([`Limit::judge`]), and what is left out of an answer ([`Limit::show`]).
//!
//! A method that isn't in the table is refused for such a client, and a test fails on it.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{REFUSED, Resolved, Safety, after_code, call_platform, call_set, device_param, device_refusal, unresolved_refusal};
use crate::backend::Backend;
use crate::policy::{CREATED, ClientPolicy};
use crate::tools::VIEW_TOOL;

/// What a method's call reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    /// The devices its arguments name; without one, the booted device or none.
    Named,
    /// The device it names; without one it lists every device's or takes the booted one, so a
    /// limited client has to name it.
    MustName,
    /// Devices behind something else it names (a session, a pool, a run, a record), looked up first.
    Resolved,
    /// Every device's rows: the others' are left out of the answer.
    Filtered,
    /// A setting that holds for every device on the host: a limited client may read it, not set it.
    HostWide,
    /// A new device, judged by its name.
    Makes,
    /// The host's own inventory or log, whose text can name any device; it acts on none that isn't judged.
    Inventory,
    /// No device.
    Nothing,
}

/// What `method` reaches; `None` for one nobody has put in this table.
pub(super) fn reach(method: &str) -> Option<Reach> {
    Some(match method {
        "session_open"
        | "session_close"
        | "session_token"
        | "session_heartbeat"
        | "session_status"
        | "pool_run"
        | "pool_set"
        | "pool_drain"
        | "pool_delete"
        | "plan_status"
        | "plan_cancel"
        | "perf_record"
        | "perf_record_open"
        | "perf_record_delete"
        | "perf_record_query"
        | "perf_record_compare"
        | "mem_artifact"
        | "mem_artifact_delete"
        | "trace_stop"
        | "stream_status"
        | "stream_stop"
        | "record_status"
        | "record_stop"
        | "record_mark"
        | "record_track_append"
        | "recording"
        | "recording_events"
        | "recording_frame"
        | "recording_attach"
        | "recording_track_import"
        | "recording_export"
        | "recording_files"
        | "recording_hold"
        | "recording_release"
        | "recording_delete"
        | "audio_capture_stop"
        | "link"
        | "unlink"
        | "link_status"
        | "storage_mark"
        | "golden_ensure" => Reach::Resolved,
        "devices"
        | "devices_partial"
        | "devices_usage"
        | "memory_sample"
        | "farm_status"
        | "links"
        | "recordings"
        | "sessions"
        | "session_watch"
        | "pools"
        | "golden_list"
        | "plan_runs"
        | "device_incidents"
        | "inspect_ca"
        | "scene_get"
        | "prototype_export"
        | "requirement_resolve" => Reach::Filtered,
        "streams" | "camera_links" | "traces" | "perf_metrics" | "perf_records" | "perf_baselines" | "mem_artifacts" | "highlight"
        | "gym_check" | "host_app_push" | "scene_describe" | "scene_render" | "device_finish" | "environment" => Reach::MustName,
        "boot_many" | "android_test" | "scene_set" | "scene_play" | "scene_record" | "screenshot_compare" | "screen_compare"
        | "apk_check"
        // Only `from_device` names one (#6467).
        | "host_app" => Reach::Named,
        "farm_ceiling" | "perf_retention" | "shutdown_all" => Reach::HostWide,
        "create" | "import" => Reach::Makes,
        "storage" | "reclaim" | "tooling_cleanup" | "tooling_images" | "tooling_inventory" | "errors" | "devtools" | "doctor" | "ready" => {
            Reach::Inventory
        }
        "help" | "identity" | "host" | "form_factors" | "runtimes" | "runtimes_partial" | "device_types" | "admission_check"
        | "tooling_check" | "tooling_sdk" | "tooling_install" | "tooling_stage" | "tooling_apply" | "tooling_rollback"
        | "tooling_setup_plan" | "tooling_xcode" | "tooling_setup" | "tooling_policy" | "tooling_pin" | "plan_list" | "prototype_stamp"
        | "prototype_run" | "demo_list" | "demo_render" | "build_app" | "host_app_setup" | "host_app_runs" | "host_app_stop" | "host_test"
        | "audio_transcribe" | "audio_synthesize" | "camera_sources" => Reach::Nothing,
        VIEW_TOOL => Reach::Named,
        m if device_param(m) == Some(true) => Reach::Named,
        _ => return None,
    })
}

/// Whether this call sets something that holds for every device on the host.
pub(super) fn sets_host_wide(method: &str, params: &Value) -> bool {
    match method {
        "shutdown_all" => true,
        "farm_ceiling" => sim_api::sets_farm_limits(params),
        "perf_retention" => ["raw_h", "mid_d", "long_d", "records_gb"].iter().any(|k| !params[*k].is_null()),
        _ => false,
    }
}

/// The devices a scene script plays on: every `device` and `devices` in it.
fn scripted(value: &Value, out: &mut Vec<String>) {
    match value {
        // Scene scripts are taken as JSON text too.
        Value::String(text) => {
            if let Ok(script @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
                scripted(&script, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| scripted(v, out)),
        Value::Object(fields) => {
            for (key, value) in fields {
                match (key.as_str(), value) {
                    ("device", Value::String(query)) => out.push(query.clone()),
                    ("devices", Value::Array(list)) => out.extend(list.iter().filter_map(|v| v.as_str().map(str::to_owned))),
                    _ => scripted(value, out),
                }
            }
        }
        _ => {}
    }
}

/// The devices a call names in an argument besides `device`, where the method takes some; `None`
/// where `device` says it all.
pub(super) fn also_named(tool: &str, args: &Value) -> Option<Vec<String>> {
    let own = || args["device"].as_str().unwrap_or("booted").to_owned();
    let mut named: Vec<String> = args["device"].as_str().map(str::to_owned).into_iter().collect();
    match tool {
        "scene_play" | "scene_record" => {
            scripted(&json!({"devices": args["devices"], "script": args["script"]}), &mut named);
            if named.is_empty() && args["status"] != true && args["stop"] != true {
                named.push(own());
            }
        }
        // A side is a file, or a fresh capture: of the call's device, or of the one it names.
        "screenshot_compare" | "screen_compare" => {
            for side in ["a", "b", "frame"].iter().filter_map(|k| args[*k].as_str()) {
                match side.strip_prefix("device:") {
                    Some(query) => named.push(query.to_owned()),
                    None if side == "device" => named.push(own()),
                    None => {}
                }
            }
            if !args["baseline"].is_null() {
                named.push(own());
            }
        }
        _ => return None,
    }
    Some(named)
}

/// One client's device limit, over the host's answers.
pub(super) struct Limit<'a> {
    pub safety: &'a Safety,
    pub backend: &'a dyn Backend,
    pub client: &'a str,
    pub policy: &'a ClientPolicy,
}

impl Limit<'_> {
    fn allows(&self) -> String {
        self.policy.devices.as_deref().map(|d| d.join(", ")).filter(|d| !d.is_empty()).unwrap_or_else(|| "no device".into())
    }

    /// The refusal of a call that reaches past the client's devices through `what`.
    fn beyond(&self, method: &str, what: &str) -> String {
        format!(
            "{REFUSED}`{method}`: {what} has a device this client may not touch (its policy allows {}). The operator widens it with \
             `--allow-device` or the policy file (docs/mcp-safety.md)",
            self.allows()
        )
    }

    fn touches(&self, udid: &str, name: &str) -> bool {
        self.safety.may_touch(self.client, self.policy, &Resolved { udid: udid.to_owned(), name: name.to_owned(), running: false })
    }

    /// Whether the client may touch the device whose id a record on the host gives. An id nothing on
    /// the host has any more is judged by itself; one that answers for another device is refused.
    fn has(&self, method: &str, id: &str) -> Result<bool, String> {
        match self.safety.resolve_for_policy(self.backend, id, None, None) {
            Ok(device) => Ok(device.udid == id && self.safety.may_touch(self.client, self.policy, &device)),
            Err(e) if after_code(&e).starts_with("no device matches") => Ok(!id.eq_ignore_ascii_case("booted") && self.touches(id, "")),
            Err(e) => Err(unresolved_refusal(method, &e)),
        }
    }

    /// Lets a call through when the client may touch the device `id` that `what` is for.
    fn permit(&self, method: &str, what: &str, id: &Value) -> Result<(), String> {
        let id = id.as_str().ok_or_else(|| unresolved_refusal(method, &format!("{what} names no device")))?;
        if self.has(method, id)? { Ok(()) } else { Err(self.beyond(method, what)) }
    }

    /// The same for a session, by its id.
    fn permit_session(&self, method: &str, session: &str) -> Result<(), String> {
        let what = format!("session `{session}`");
        // A session's device never changes.
        if let Some(device) = self.safety.sessions().get(session).cloned() {
            return self.permit(method, &what, &json!(device));
        }
        let listed = self.backend.call("sessions", &json!({"all": true})).map_err(|e| unresolved_refusal(method, &e))?;
        let row = listed["sessions"].as_array().into_iter().flatten().find(|s| s["session"] == session);
        let device = &row.ok_or_else(|| unresolved_refusal(method, &format!("no session `{session}`")))?["device"];
        if let Some(id) = device.as_str() {
            let mut kept = self.safety.sessions();
            if kept.len() >= super::RESOLUTION_CAP {
                kept.clear();
            }
            kept.insert(session.to_owned(), id.to_owned());
        }
        self.permit(method, &what, device)
    }

    /// The same for a pool as `pools` lists it, or as `pool_set` would write it: each candidate and
    /// member, and the name of a device it may make.
    fn permit_pool(&self, method: &str, name: &str, pool: &Value) -> Result<(), String> {
        let what = format!("pool `{name}`");
        if let Some(e) = pool["error"].as_str() {
            return Err(unresolved_refusal(method, e));
        }
        for id in pool["candidates"].as_array().into_iter().flatten() {
            self.permit(method, &what, id)?;
        }
        for member in pool["members"].as_array().into_iter().flatten() {
            self.permit(method, &what, &member["id"])?;
        }
        if !pool["requirements"].is_null() && !self.policy.allows_new_name(&format!("pool-{name}-0-0-0")) {
            return Err(format!(
                "{REFUSED}`{method}`: pool `{name}` makes devices named `pool-{name}-...`, which this client may not touch (its policy allows {})",
                self.allows()
            ));
        }
        Ok(())
    }

    fn permit_pools(&self, method: &str, params: &Value) -> Result<(), String> {
        let name = params["name"].as_str();
        if method != "pool_run" && name.is_none() {
            return Ok(()); // The method says what is missing.
        }
        let listed = self.backend.call("pools", &json!({})).map_err(|e| unresolved_refusal(method, &e))?;
        let pools: Vec<&Value> = listed["pools"].as_array().into_iter().flatten().filter(|p| name.is_none_or(|n| p["name"] == n)).collect();
        for pool in &pools {
            self.permit_pool(method, pool["name"].as_str().unwrap_or(""), pool)?;
        }
        match name {
            Some(name) if method == "pool_set" => {
                if pools.is_empty() {
                    // Not listed: new, unless the members of one deleted halfway are left.
                    match self.backend.call("pools", &json!({"name": name})) {
                        Err(e) if after_code(&e).starts_with(sim_api::NO_POOL) => {}
                        Err(e) => return Err(unresolved_refusal(method, &e)),
                        Ok(_) => return Err(unresolved_refusal(method, "the pools changed")),
                    }
                }
                self.permit_pool(method, name, params)
            }
            Some(name) if pools.is_empty() => Err(unresolved_refusal(method, &format!("no pool `{name}`"))),
            _ => Ok(()),
        }
    }

    /// The same for the device a kept record or artifact was taken on, read through `reader`.
    fn permit_kept(&self, method: &str, reader: &str, id: &Value) -> Result<(), String> {
        let Some(name) = id.as_str() else { return Ok(()) };
        let mut query = json!({"id": name});
        if reader == "mem_artifact" {
            query["content"] = json!(false);
        }
        let kept = self.backend.call(reader, &query).map_err(|e| unresolved_refusal(method, &e))?;
        self.permit(method, &format!("`{name}`"), &kept["device"])
    }

    /// What a call reaches beyond the devices it names, before it runs.
    pub fn judge(&self, method: &str, params: &Value) -> Result<(), String> {
        let class = reach(method).ok_or_else(|| unresolved_refusal(method, "nothing says which devices it reaches"))?;
        if class == Reach::HostWide && sets_host_wide(method, params) {
            return Err(format!(
                "{REFUSED}`{method}` sets what holds for every device on this host, and this client may touch only some (its policy allows {}). \
                 Reading it is allowed; the operator sets it",
                self.allows()
            ));
        }
        let of_a_body = matches!(method, "scene_describe" | "scene_render" | "device_finish")
            && (!params["body"].is_null() || (method == "device_finish" && params["bodies"] == true));
        if class == Reach::MustName && params["device"].is_null() && !of_a_body {
            return Err(format!(
                "{REFUSED}`{method}` without `device` reaches any device, and this client may touch only some: name a device"
            ));
        }
        // A call in a session keeps it alive, whatever device the call names.
        if let Some(owner) = params["owner"].as_str().filter(|o| self.policy.owner.as_deref() != Some(*o))
            && let Some(session) = owner.strip_prefix(sim_api::SESSION_OWNER)
        {
            self.permit_session(method, session)?;
        }
        match method {
            "session_open" if !params["provider"].is_null() => Err(unresolved_refusal(method, "a provider picks the device")),
            // By `request_id` its device is in the answer alone ([`Limit::show`]).
            "session_close" | "session_heartbeat" | "session_token" | "session_status" | "session_watch" => {
                params["session"].as_str().map_or(Ok(()), |s| self.permit_session(method, s))
            }
            "pool_run" | "pool_set" | "pool_drain" | "pool_delete" => self.permit_pools(method, params),
            "plan_status" | "plan_cancel" => {
                let Some(run) = params["run"].as_str() else { return Ok(()) };
                let record = self.backend.call("plan_status", &json!({"run": run})).map_err(|e| unresolved_refusal(method, &e))?;
                self.permit(method, &format!("run `{run}`"), &record["device"])
            }
            "perf_record" | "perf_record_open" | "perf_record_delete" | "perf_record_query" => {
                self.permit_kept(method, "perf_record", &params["id"])
            }
            "perf_record_compare" => ["id", "other"].iter().try_for_each(|k| self.permit_kept(method, "perf_record", &params[*k])),
            "recording_attach" => self.permit_kept(method, "perf_record", &params["record_id"]),
            "mem_artifact" | "mem_artifact_delete" => self.permit_kept(method, "mem_artifact", &params["id"]),
            "storage_mark" => {
                params["items"].as_array().into_iter().flatten().try_for_each(|id| self.permit(method, &format!("item {id}"), id))
            }
            "boot_many" if !params["clone_from"].is_null() => {
                // Its clones are named after it.
                let query = params["clone_from"].as_str().unwrap_or("");
                let golden = self.safety.resolve_for_policy(self.backend, query, call_set(params), call_platform(params));
                let golden = golden.map_err(|e| unresolved_refusal(method, &e))?;
                if !self.safety.may_touch(self.client, self.policy, &golden) {
                    return Err(device_refusal(self.policy, method, query, Some(&golden)));
                }
                self.permit_new(method, &format!("{} clone 1", golden.name))
            }
            "golden_ensure" => {
                // It may hand out a recorded golden or replace it, and which one isn't in the call.
                self.permit_new(method, params["name"].as_str().unwrap_or(""))?;
                let mut query = json!({});
                if let Some(set) = call_set(params) {
                    query["set"] = set.clone();
                }
                let goldens = self.backend.call("golden_list", &query).map_err(|e| unresolved_refusal(method, &e))?;
                let theirs = |g: &&Value| !self.touches(g["udid"].as_str().unwrap_or(""), g["name"].as_str().unwrap_or(""));
                match goldens.as_array().into_iter().flatten().find(theirs) {
                    Some(_) => Err(self.beyond(method, "the set of goldens")),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    fn permit_new(&self, method: &str, name: &str) -> Result<(), String> {
        if self.policy.allows_new_name(name) {
            return Ok(());
        }
        Err(format!(
            "{REFUSED}`{method}` would make `{name}`, which this client couldn't touch afterwards (its policy allows {})",
            self.allows()
        ))
    }

    /// Whether `device`, which `session_open` just answered with, is the client's: the last check
    /// before a token is made for it.
    pub fn opened(&self, device: &str, created: bool) -> Result<bool, String> {
        let makes = created && self.policy.devices.as_ref().is_some_and(|d| d.iter().any(|p| p == CREATED));
        Ok(makes || self.has("session_open", device)?)
    }

    /// The name of each device on the host, by id: what a listing's rows are judged with.
    fn names(&self, set: Option<&Value>) -> Result<HashMap<String, String>, String> {
        let mut query = json!({"brief": true});
        if let Some(set) = set {
            query["set"] = set.clone();
        }
        let listed = self.backend.call("devices", &query)?;
        let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
        Ok(listed.as_array().into_iter().flatten().map(|d| (text(&d["udid"]), text(&d["name"]))).collect())
    }

    /// The call as it is made for this client: a method that picks its device or counts over all
    /// of them itself is told which ones it may ([`sim_api::WITHIN`]).
    pub fn narrowed(&self, method: &str, params: &Value) -> Result<Option<Value>, String> {
        let mut params = params.clone();
        match method {
            // A spec given in the call is nobody's.
            "prototype_export" if params["id"].is_null() => return Ok(None),
            "session_open" | "requirement_resolve" | "plan_runs" | "farm_status" | "prototype_export" => {
                let mine: Vec<String> =
                    self.names(call_set(&params))?.into_iter().filter(|(id, name)| self.touches(id, name)).map(|(id, _)| id).collect();
                params[sim_api::WITHIN] = json!({"devices": mine});
                if matches!(method, "session_open" | "requirement_resolve") {
                    // It names the devices it makes after the session, so only `@created` (or `*`) covers them.
                    params[sim_api::WITHIN]["create"] = json!(self.policy.allows_new_name(""));
                }
            }
            // Cut after the others' rows are out ([`Limit::show`]).
            "device_incidents" => {
                params.as_object_mut().map(|p| p.remove("limit"));
            }
            _ => return Ok(None),
        }
        Ok(Some(params))
    }

    /// Leaves the others' rows out of an answer, and refuses one that is about another's session.
    pub fn show(&self, method: &str, params: &Value, result: &mut Value) -> Result<(), String> {
        // A `request_id` finds a session whose device the call doesn't say.
        let found = match method {
            "session_open" => result["replayed"] == true,
            "session_status" => !result["session"].is_null(),
            _ => false,
        };
        if found && !self.opened(result["device"].as_str().unwrap_or(""), result["created"] == true)? {
            return Err(self.beyond(method, "the session of this `request_id`"));
        }
        if !matches!(
            method,
            "sessions"
                | "session_watch"
                | "pools"
                | "device_incidents"
                | "golden_list"
                | "inspect_ca"
                | "scene_get"
                | "scene_set"
                | "plan_runs"
        ) {
            return Ok(());
        }
        let names = self.names(call_set(params))?;
        let mine = |id: &Value| id.as_str().is_some_and(|id| self.touches(id, names.get(id).map_or("", String::as_str)));
        let keep = |rows: &mut Value, mine: &dyn Fn(&Value) -> bool| {
            if let Some(rows) = rows.as_array_mut() {
                rows.retain(|r| mine(r));
            }
        };
        match method {
            "sessions" => keep(&mut result["sessions"], &|r| mine(&r["device"])),
            // The cursor still moves past what is left out.
            "session_watch" => keep(&mut result["events"], &|r| mine(&r["device"])),
            // Its counts are about all its devices, so a pool with another's is left out whole.
            "pools" => keep(&mut result["pools"], &|p| {
                p["error"].is_null()
                    && p["candidates"].as_array().into_iter().flatten().all(&mine)
                    && p["members"].as_array().into_iter().flatten().all(|m| mine(&m["id"]))
            }),
            "device_incidents" => {
                keep(&mut result["incidents"], &|r| {
                    mine(&r["device"]) || self.touches(r["device"].as_str().unwrap_or(""), r["avd_name"].as_str().unwrap_or(""))
                });
                if let (Some(limit), Some(rows)) = (params["limit"].as_u64(), result["incidents"].as_array_mut()) {
                    rows.truncate(limit as usize);
                }
            }
            "golden_list" => keep(result, &|g| self.touches(g["udid"].as_str().unwrap_or(""), g["name"].as_str().unwrap_or(""))),
            "inspect_ca" => keep(&mut result["devices"], &|r| mine(&r["device"])),
            "scene_get" | "scene_set" => {
                for key in ["devices", "positions"] {
                    if let Some(map) = result.get_mut(key).and_then(Value::as_object_mut) {
                        *map = std::mem::take(map).into_iter().filter(|(id, _)| mine(&json!(id))).collect::<Map<_, _>>();
                    }
                }
                if let Some(members) = result.get_mut("members") {
                    keep(members, &mine);
                }
                if let Some(arranged) = result.get_mut("arranged") {
                    keep(arranged, &|r| mine(&r["device"]));
                }
            }
            // `narrowed` left the others' out; a device deleted since is out as well.
            _ => {}
        }
        Ok(())
    }
}
