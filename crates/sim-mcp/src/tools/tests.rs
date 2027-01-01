use super::*;
use crate::backend::fake::Fake;

fn ctx(era: Era, version: &'static str) -> Ctx {
    Ctx { era, version, caps: json!({}), progress_token: None }
}

fn modern() -> Ctx {
    ctx(Era::Modern, crate::rpc::MODERN)
}

/// Every tool, for the current revision.
fn all() -> Vec<Value> {
    list(&Toolsets::all(), &modern())
}

fn tool(tools: &[Value], name: &str) -> Value {
    tools.iter().find(|t| t["name"] == name).cloned().unwrap_or_else(|| panic!("no tool {name}"))
}

fn run_plain(backend: &dyn Backend, name: &str, args: &Value) -> Result<Value, String> {
    run(backend, &Pages::default(), "me", name, args)
}

/// Whether `v` fits `schema` (type, enum, properties, required, items, additionalProperties,
/// maxProperties, anyOf): the path to the first misfit.
fn misfit(schema: &Value, v: &Value, at: &str) -> Option<String> {
    if let Some(alts) = schema["anyOf"].as_array()
        && !alts.iter().any(|a| misfit(a, v, at).is_none())
    {
        return Some(format!("{at}: none of anyOf fits {v}"));
    }
    let kind = match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let types: Vec<&str> = match &schema["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    let whole = types.contains(&"integer") && (v.is_i64() || v.is_u64());
    if !types.is_empty() && !types.contains(&kind) && !whole {
        return Some(format!("{at}: {kind} isn't {types:?}"));
    }
    match v {
        Value::Array(items) => items.iter().enumerate().find_map(|(i, item)| misfit(&schema["items"], item, &format!("{at}[{i}]"))),
        Value::Object(fields) => {
            if schema["maxProperties"].as_u64().is_some_and(|n| fields.len() as u64 > n) {
                return Some(format!("{at}: more than {} keys", schema["maxProperties"]));
            }
            if schema["additionalProperties"] == false
                && let Some(k) = fields.keys().find(|k| schema["properties"].get(k.as_str()).is_none())
            {
                return Some(format!("{at}: `{k}` isn't allowed"));
            }
            if let Some(k) =
                schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).find(|k| !fields.contains_key(*k))
            {
                return Some(format!("{at}: no `{k}`"));
            }
            fields.iter().find_map(|(k, field)| {
                let sub = schema["properties"].get(k).or_else(|| schema.get("additionalProperties").filter(|a| a.is_object()))?;
                misfit(sub, field, &format!("{at}.{k}"))
            })
        }
        _ => None,
    }
}

fn admission() -> Value {
    json!({"verdict": "admit", "reasons": ["1 more iOS phone device would take memory used from 30% to 33%"],
        "predicted": {"subject": "1 more iOS phone device", "devices": 1, "admissible": 1, "costs": [{"platform": "ios", "count": 1}],
        "boot_cpu_pct": 280.0, "idle_cpu_pct": 10.0, "boot_memory_bytes": 3500000000u64, "idle_memory_bytes": 2900000000u64,
        "memory_used_pct": {"now": 30.0, "after": 33.0}, "memory_available_bytes": null, "load": {"now": 1.0, "after": 3.8, "limit": 24.0}}})
}

#[test]
fn a_lifecycle_result_carries_its_admission_in_structured_content_and_one_line_of_text() {
    let text = |name: &str, value: Value| result(name, Ok(value), Era::Modern)["content"][0]["text"].as_str().expect("text").to_owned();
    // The verdict once as data, a few words as text: not the whole JSON twice (#292).
    let out = result("boot", Ok(json!({"admission": admission()})), Era::Modern);
    assert_eq!(out["content"][0]["text"], "ok (admit)");
    assert_eq!(out["structuredContent"]["admission"]["verdict"], "admit");
    // Timings stay in the text, without the admission and pacing.
    let timed = json!({"device": "d", "boot_s": 1.5, "was_booted": false, "admission": admission(), "pacing": {"steps": []}});
    let t = text("boot", timed.clone());
    assert_eq!(t, r#"{"boot_s":1.5,"device":"d","was_booted":false} (admit)"#);
    assert_eq!(result("boot", Ok(timed.clone()), Era::Modern)["structuredContent"], timed);
    let held = admission().as_object().cloned().map(|mut a| {
        a.insert("verdict".into(), json!("hold"));
        Value::Object(a)
    });
    assert_eq!(text("create", json!({"udid": "u", "admission": held})), r#"{"udid":"u"} (hold)"#);
    // What isn't a lifecycle result is as it was; admission_check's text is its answer.
    assert_eq!(text("boot", Value::Null), "ok");
    assert_eq!(text("devices", json!([])), "[]");
    assert!(text("admission_check", admission()).contains("\"reasons\""));
}

/// #6214: an agent can tell a device that a canceled call's undo has from one somebody owns.
#[test]
fn a_device_being_undone_is_a_tool_error_that_says_when_to_ask_again() {
    let refused = sim_core::device_lease::Refusal::Undoing { by: "simee-undo-7".into() }.message("d1");
    let out = result("session_open", Err(refused.clone()), Era::Modern);
    let detail = json!({"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000, "same_device": true});
    assert_eq!((&out["isError"], &out["structuredContent"]), (&json!(true), &json!({"error": refused, "error_detail": detail})));
}

#[test]
fn there_is_a_tool_for_every_method_in_the_table() {
    let tools = all();
    for (method, params, doc) in METHODS {
        let t = tool(&tools, method);
        let description = t["description"].as_str().expect("description");
        if withheld(method).is_none() {
            assert!(description.starts_with(doc), "{method}: the table's own text comes first");
            assert!(params.is_empty() || description.contains(params), "{method} lists its parameters");
        }
        assert!(description.contains("Platforms: "), "{method} says where it works");
        assert!(description.contains("Toolset: ") || description.contains("Toolsets: core, "), "{method} says its toolset");
        assert_eq!(t["inputSchema"]["type"], "object", "{method}");
        assert!(t["outputSchema"].is_object(), "{method} has an output schema");
        assert!(t["annotations"]["readOnlyHint"].is_boolean(), "{method} has annotations");
    }
    assert_eq!(tools.len(), METHODS.len() + 2, "the table, `set_tool_enabled` and the view");
    assert_eq!(tools.last().map(|t| t["name"].clone()), Some(json!(VIEW_TOOL)));
    // Tool names are what the spec allows, and unique.
    let mut names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.iter().all(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));
    names.sort();
    names.dedup();
    assert_eq!(names.len(), tools.len());
}

#[test]
fn descriptions_say_what_a_method_does_where_and_in_what_units() {
    let tools = all();
    let find = |m: &str| tool(&tools, m)["description"].as_str().expect(m).to_owned();
    assert!(find("scene_render").contains("source {recording: <id>, at_ms}"), "a picture of a recording");
    assert!(find("tap").contains("Platforms: Android, iOS."));
    assert!(find("xr").contains("Platforms: Android."));
    assert!(!find("xr").contains("iOS."));
    assert!(find("fold").contains("Platforms: Android, iOS."), "the iPhone Duo folds too");
    assert!(find("appearance").contains("Platforms: Android, iOS."));
    assert!(find("dynamic_island").contains("Platforms: iOS."));
    assert!(find("boot").contains("task") && find("boot").contains("Long-running"));
    assert!(!find("tap").contains("task"));
    // Coordinates in device pixels where the method takes them; not for the touchpad's own units.
    for m in ["tap", "swipe", "touch", "stylus", "pointer"] {
        assert!(find(m).contains("device pixels"), "{m}");
        let schema = tool(&tools, m)["inputSchema"].clone();
        let x = if m == "swipe" { "x1" } else { "x" };
        assert!(schema["properties"][x]["description"].as_str().is_some_and(|d| d.contains("device pixels")), "{m}");
    }
    assert!(!find("touchpad").contains("device pixels") && !find("xr").contains("device pixels"));
    // What it does to the device, from the catalog.
    assert!(find("devices").contains("Read-only"));
    assert!(find("erase").contains("Destructive"));
    // Retention deletes what a shorter one drops, and every record at `records_gb: 0`: not "a value set".
    for m in ["perf_retention", "perf_record_delete", "mem_artifact_delete"] {
        assert!(find(m).contains("Destructive") && find(m).contains("Needs the user's confirmation"), "{m}");
    }
    assert!(!find("perf_retention").contains("Sets a value"));
    assert!(find("exec").contains("Caution"));
    assert!(find("logs").contains("next_cursor") && !find("tap").contains("cursor"));
    assert!(find(VIEW_TOOL).contains("Platforms: Android, iOS.") && find(VIEW_TOOL).contains("Toolsets: core, observe."));
    // Units from parameter names.
    let boot = tool(&tools, "boot")["inputSchema"].clone();
    assert!(boot["properties"]["timeout_s"]["description"].as_str().is_some_and(|d| d.contains("seconds")));
    assert!(boot["properties"]["settle_cpu_pct"]["description"].as_str().is_some_and(|d| d.contains("percent of one core")));
    assert!(tool(&tools, "tap")["inputSchema"]["properties"]["hold_ms"]["description"] == "milliseconds");
}

#[test]
fn annotations_follow_what_a_method_does() {
    let tools = all();
    let ann = |m: &str| tool(&tools, m)["annotations"].clone();
    assert_eq!(ann("devices")["readOnlyHint"], true);
    assert_eq!(ann("devices").get("destructiveHint"), None);
    assert_eq!((ann("delete")["destructiveHint"].clone(), ann("delete")["idempotentHint"].clone()), (json!(true), json!(true)));
    assert_eq!((ann("tap")["readOnlyHint"].clone(), ann("tap")["destructiveHint"].clone()), (json!(false), json!(false)));
    assert_eq!(ann("tap")["idempotentHint"], false);
    assert_eq!(ann("appearance")["idempotentHint"], true);
    assert_eq!(ann("tap")["openWorldHint"], false);
    assert_eq!(ann("open_url")["openWorldHint"], true, "a URL the device opens may be anywhere");
    // Read-only means it changes nothing: not a capture that stops and writes a recording.
    assert_eq!(ann("audio_capture_stop")["readOnlyHint"], false);
    assert_eq!(ann("screenshot")["readOnlyHint"], true);
    assert_eq!(ann(VIEW_TOOL)["readOnlyHint"], true);
    // A method nobody classified gets the specification's defaults, not a claim of safety.
    let unknown = annotations("a_new_method", false);
    assert_eq!(unknown["readOnlyHint"], false);
    assert_eq!((unknown.get("destructiveHint"), unknown.get("idempotentHint")), (None, None));
}

/// The title is said once: on the tool for revisions that have it there, in the annotations for
/// 2025-03-26, which has none on the tool. It is in every tool of the core list, so twice is bytes.
#[test]
fn a_tools_title_is_said_once_by_the_revision() {
    let modern = all();
    for t in &modern {
        assert!(t["title"].is_string(), "{}", t["name"]);
        assert!(t["annotations"].get("title").is_none(), "{}: {}", t["name"], t["annotations"]);
    }
    assert_eq!(tool(&modern, "tap")["title"], "tap");
    let old = list(&Toolsets::all(), &ctx(Era::Legacy, "2025-03-26"));
    assert_eq!(tool(&old, "tap")["annotations"]["title"], "tap");
    assert_eq!(tool(&old, VIEW_TOOL)["annotations"]["title"], "Device view");
}

#[test]
fn every_destructive_method_is_annotated_destructive() {
    let tools = all();
    let mut destructive = Vec::new();
    for (method, ..) in METHODS {
        let e = catalog::effect(method).unwrap_or_else(|| panic!("{method} is classified in sim-api's catalog"));
        let a = tool(&tools, method)["annotations"].clone();
        assert_eq!(a["readOnlyHint"], e.read_only(), "{method}");
        if e.read_only() {
            assert_eq!((a.get("destructiveHint"), a.get("idempotentHint")), (None, None), "{method}");
        } else {
            assert_eq!(a["destructiveHint"], e.destructive(), "{method}");
            assert_eq!(a["idempotentHint"], e.idempotent(), "{method}");
        }
        if e.destructive() {
            destructive.push(*method);
        }
    }
    // What deletes, erases, kills, clears data, resets the keychain, shuts down, uninstalls or
    // removes a preference, and what runs code or overwrites files.
    for m in [
        "delete",
        "erase",
        "kill",
        "clear_container",
        "reset_keychain",
        "keychain_items",
        "keystore",
        "shutdown",
        "uninstall",
        "terminate",
        "prefs_delete",
        "prefs_write",
        "prefs_batch",
        "rm",
        "write",
        "defaults_write",
        "exec",
        "launch",
        "push",
        "notify",
        "network_shape",
        "network_mock",
        "network_breakpoints",
        "network_release",
        "console",
        "audio_capture_start",
        "export",
    ] {
        assert!(destructive.contains(&m), "{m} is marked destructive");
    }
}

#[test]
fn boot_manys_schema_declares_a_canceled_result_for_every_era() {
    for era in [Era::Modern, Era::Legacy] {
        let schema = output_schema("boot_many", era);
        assert_eq!(schema["properties"]["canceled"]["type"], "boolean", "{era:?}: {schema}");
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(!required.contains(&json!("canceled")), "only a canceled call has it ({era:?})");
    }
}

#[test]
fn every_tool_has_an_output_schema_its_results_fit() {
    for (era, version) in [(Era::Modern, crate::rpc::MODERN), (Era::Legacy, "2025-11-25"), (Era::Legacy, "2025-06-18")] {
        let tools = list(&Toolsets::all(), &ctx(era, version));
        for t in &tools {
            let schema = &t["outputSchema"];
            assert!(schema.is_object(), "{} for {version}", t["name"]);
            // A schema keyword is never null (a misspelt key read mutably would leave one).
            fn has_null(v: &Value) -> bool {
                match v {
                    Value::Null => true,
                    Value::Array(a) => a.iter().any(has_null),
                    Value::Object(o) => o.iter().any(|(k, v)| k != "enum" && has_null(v)),
                    _ => false,
                }
            }
            assert!(!has_null(schema) && !has_null(&t["inputSchema"]), "{} has a null in a schema: {t}", t["name"]);
            if era == Era::Legacy {
                assert_eq!(schema["type"], "object", "{}: an older revision's output schema is an object", t["name"]);
            }
        }
    }
    // 2025-03-26 has no output schemas.
    let old = list(&Toolsets::all(), &ctx(Era::Legacy, "2025-03-26"));
    assert!(old.iter().all(|t| t.get("outputSchema").is_none()));
    // The structured content of a result fits its tool's schema, in both shapes.
    let cases = [
        ("tap", Value::Null),
        (
            "devices",
            json!([{"udid": "a", "name": "n", "state": "Booted", "runtime_id": "r", "device_type_id": "t", "available": true,
            "platform": "ios", "form_factor": "phone", "sub_platform": null, "runner": null}]),
        ),
        ("logs", json!(["a line"])),
        ("defaults_read", json!("{ key = 1; }")),
        ("rotate", json!({"rotation": 90})),
        ("rotate", json!({"rotation": 0, "note": "the guest stayed upright: the app in front (`com.example`) doesn't rotate"})),
        ("rotate", json!({"rotation": null})),
        ("rotate", json!({"orientation": "portrait"})),
        ("carplay", Value::Null),
        ("vehicle", Value::Null),
        ("vehicle", json!([{"property": "GEAR_SELECTION", "id": "0x11400400", "area_id": 0, "status": "available", "value": 4}])),
        ("boot", Value::Null),
        ("boot", json!({"device": "d", "boot_s": 1.0, "was_booted": false})),
        ("boot", json!({"admission": admission(), "pacing": {"waited_s": 5.0, "timed_out": false, "canceled": false, "steps": []}})),
        ("boot", json!({"device": "d", "boot_s": 1.0, "was_booted": false, "admission": admission()})),
        (
            "create",
            json!({"udid": "u", "name": "n", "state": "Shutdown", "runtime_id": "r", "device_type_id": "t", "available": true,
            "platform": "ios", "form_factor": "phone", "sub_platform": null, "runner": null, "admission": admission()}),
        ),
        ("admission_check", admission()),
        ("screen", json!({"width": 2, "height": 1})),
        ("screenshot", json!({"width": 2, "height": 1, "png": "iVBOR"})),
        (
            "contrast_check",
            json!({"png": "CCC", "findings": [], "failing": 0, "checked": 0, "width": 2, "height": 1, "scale": 1.0,
            "scale_source": "assumed"}),
        ),
        ("network_env", json!({"DYLD_INSERT_LIBRARIES": "/x"})),
        (VIEW_TOOL, json!({"device": "booted", "screen": {"width": 1, "height": 2}})),
        ("processes", json!({"items": [], "next_cursor": null, "total": 0})),
    ];
    for era in [Era::Modern, Era::Legacy] {
        for (name, value) in &cases {
            let out = result(name, Ok(value.clone()), era);
            let schema = output_schema(name, era);
            let content = &out["structuredContent"];
            assert!(!content.is_null(), "{name}: every result has structured content");
            assert_eq!(misfit(&schema, content, name), None, "{name} {era:?}: {content} against {schema}");
        }
    }
    // The schemas say something: a wrong shape doesn't fit.
    assert!(misfit(&output_schema("touch", Era::Modern), &json!({"x": 1}), "touch").is_some());
    assert!(misfit(&output_schema("logs", Era::Modern), &json!({"x": 1}), "logs").is_some());
    assert!(misfit(&output_schema("logs", Era::Legacy), &json!({"result": "x"}), "logs").is_some());
}

#[test]
fn a_result_carrying_the_unpark_warning_fits_its_output_schema() {
    // Auto-unpark on Android adds `unparked` and a `warning` (#2717), joined with a method's own.
    let warning = json!({"unparked": true, "warning": "would type twice; unparked, but the clock wasn't stepped"});
    for name in ["open_url", "type", "tap"] {
        for era in [Era::Modern, Era::Legacy] {
            let out = result(name, Ok(warning.clone()), era);
            let schema = output_schema(name, era);
            let content = &out["structuredContent"];
            assert_eq!(misfit(&schema, content, name), None, "{name} {era:?}: {content} against {schema}");
        }
    }
}

#[test]
fn screenshot_does_not_take_a_host_path() {
    let tools = all();
    let shot = tool(&tools, "screenshot");
    assert_eq!(shot["inputSchema"]["properties"].get("path"), None);
    assert!(!shot["description"].as_str().expect("description").contains("path"));
    assert!(shot["inputSchema"]["properties"]["device"].is_object());
    assert_eq!(shot["outputSchema"]["properties"].get("png"), None, "the PNG is an image block");
    // Agent-sized screenshots (#200): the parameters are typed, and the description recommends them.
    let props = &shot["inputSchema"]["properties"];
    assert_eq!(
        (
            props["scale"]["type"].clone(),
            props["max_size"]["type"].clone(),
            props["format"]["type"].clone(),
            props["quality"]["type"].clone()
        ),
        (json!("number"), json!("integer"), json!("string"), json!("integer"))
    );
    assert!(shot["description"].as_str().expect("description").contains("max_size 1024 and format jpeg"));
    let fake = Fake::default();
    let err = run_plain(&fake, "screenshot", &json!({"device": "d", "path": "/home/me/.zshrc"})).expect_err("refused");
    assert!(err.contains("`path` isn't available through MCP"), "{err}");
    assert!(fake.called("screenshot").is_empty(), "never reaches the API");
    assert!(run_plain(&fake, "screenshot", &json!({"device": "d", "path": null})).is_ok());
    // Other methods keep their parameters.
    assert!(tool(&tools, "audio_capture_start")["inputSchema"]["properties"].get("path").is_some());
    assert_eq!(tool(&tools, "contrast_check")["outputSchema"]["properties"].get("path"), None);
}

#[test]
fn recording_frame_returns_its_frame_as_an_image_and_takes_no_host_path() {
    let tools = all();
    let frame = tool(&tools, "recording_frame");
    assert_eq!(frame["inputSchema"]["properties"].get("path"), None);
    assert_eq!(frame["outputSchema"]["properties"].get("path"), None);
    assert_eq!(frame["outputSchema"]["properties"].get("png"), None, "the PNG is an image block");
    assert!(!frame["description"].as_str().expect("description").contains("path"));
    assert!(frame["inputSchema"]["properties"].get("t_ns").is_some());
    let fake = Fake::default();
    let err = run_plain(&fake, "recording_frame", &json!({"id": "r", "t_ns": 0, "path": "/home/me/.zshrc"})).expect_err("refused");
    assert!(err.contains("`path` isn't available through MCP"), "{err}");
    assert!(fake.called("recording_frame").is_empty(), "never reaches the API");
    let shown = json!({"width": 2, "height": 1, "png": "iVBOR", "t_ns": 5, "requested_t_ns": 7, "source": "webm", "display": "inner"});
    let out = result("recording_frame", Ok(shown), Era::Modern);
    assert_eq!(out["content"][0], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
    assert_eq!(
        out["structuredContent"],
        json!({"width": 2, "height": 1, "t_ns": 5, "requested_t_ns": 7, "source": "webm", "display": "inner"})
    );
    assert_eq!(frame["outputSchema"]["properties"]["display"]["type"], "string");
}

#[test]
fn recording_attach_takes_a_perf_record_and_no_host_path() {
    let tools = all();
    let attach = tool(&tools, "recording_attach");
    assert_eq!(attach["inputSchema"]["properties"].get("path"), None);
    assert!(attach["inputSchema"]["properties"].get("record_id").is_some());
    assert!(!attach["description"].as_str().expect("description").contains("path?"));
    let fake = Fake::default();
    let err =
        run_plain(&fake, "recording_attach", &json!({"id": "r", "kind": "x", "path": "/home/me/.ssh/id_ed25519"})).expect_err("refused");
    assert!(err.contains("`path` isn't available through MCP"), "{err}");
    assert!(fake.called("recording_attach").is_empty(), "never reaches the API");
}

#[test]
fn an_import_of_rows_takes_them_in_the_call_and_no_host_path() {
    let tools = all();
    let import = tool(&tools, "recording_track_import");
    assert_eq!(import["inputSchema"]["properties"].get("path"), None);
    assert!(import["inputSchema"]["properties"].get("rows").is_some());
    assert_eq!(import["annotations"]["destructiveHint"], true);
    assert!(import["description"].as_str().is_some_and(|d| d.contains("confirmation with `replace: true`")), "{import}");
    assert!(!import.to_string().contains("`path`") && !import.to_string().contains("path?"), "{import}");
    let fake = Fake::default();
    let args = json!({"id": "r", "track": "t", "path": "/home/me/.ssh/id_ed25519"});
    let err = run_plain(&fake, "recording_track_import", &args).expect_err("refused");
    assert!(err.contains("read a file from the host") && err.contains("give the `rows` instead"), "{err}");
    assert!(!err.contains("ed25519") && !err.contains("record_id"), "{err}");
    assert!(fake.called("recording_track_import").is_empty(), "never reaches the API");
}

#[test]
fn wait_idle_returns_its_still_screen_as_an_image_and_takes_no_host_path() {
    let tools = all();
    let wait = tool(&tools, "wait_idle");
    assert_eq!(wait["inputSchema"]["properties"].get("path"), None);
    assert!(!wait["description"].as_str().expect("description").contains("path"));
    // The default is each platform's own, so the schema can't name one: the description does.
    assert_eq!(wait["inputSchema"]["properties"]["quiet_ms"].get("default"), None);
    assert!(wait["description"].as_str().expect("description").contains("200 on Android, 300 through its stock backend"));
    assert_eq!(wait["outputSchema"]["properties"].get("png"), None, "the PNG is an image block");
    let fake = Fake::default();
    let err = run_plain(&fake, "wait_idle", &json!({"device": "d", "screenshot": true, "path": "/home/me/.zshrc"})).expect_err("refused");
    assert!(err.contains("`path` isn't available through MCP"), "{err}");
    assert!(fake.called("wait_idle").is_empty(), "never reaches the API");
    let still = json!({"waited_ms": 300, "frames": 0, "width": 2, "height": 1, "png": "iVBOR"});
    let out = result("wait_idle", Ok(still), Era::Modern);
    assert_eq!(out["content"][0], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
    assert_eq!(out["structuredContent"], json!({"waited_ms": 300, "frames": 0, "width": 2, "height": 1}));
    let plain = result("wait_idle", Ok(json!({"waited_ms": 300, "frames": 4})), Era::Modern);
    assert_eq!(plain["structuredContent"], json!({"waited_ms": 300, "frames": 4}), "without screenshot, just the wait");
    assert_eq!(misfit(&output_schema("wait_idle", Era::Modern), &out["structuredContent"], "wait_idle"), None);
}

/// #1351: a thumbnail is an image block, and a client can't make it write a file on the host.
#[test]
fn thumbnail_returns_an_image_and_takes_no_host_path() {
    let tools = all();
    let thumb = tool(&tools, "thumbnail");
    assert_eq!(thumb["inputSchema"]["properties"].get("path"), None);
    assert_eq!(thumb["inputSchema"]["properties"]["max_size"]["default"], 240);
    assert_eq!(thumb["outputSchema"]["properties"].get("png"), None, "the PNG is an image block");
    let fake = Fake::default();
    let err = run_plain(&fake, "thumbnail", &json!({"device": "d", "path": "/home/me/.zshrc"})).expect_err("refused");
    assert!(err.contains("`path` isn't available through MCP"), "{err}");
    assert!(fake.called("thumbnail").is_empty(), "never reaches the API");
    let kept = json!({"device": "d", "platform": "android", "refreshed": false, "running": true, "captured_ms": 5, "age_ms": 1, "label": "just now",
        "width": 2, "height": 1, "png": "iVBOR"});
    let out = result("thumbnail", Ok(kept), Era::Modern);
    assert_eq!(out["content"][0], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
    assert_eq!(out["structuredContent"]["label"], "just now");
    assert_eq!(out["structuredContent"].get("png"), None);
    assert_eq!(misfit(&output_schema("thumbnail", Era::Modern), &out["structuredContent"], "thumbnail"), None);
    let none = result(
        "thumbnail",
        Ok(json!({"device": "d", "platform": "ios", "refreshed": false, "running": false, "captured_ms": null, "label": "no frame yet"})),
        Era::Modern,
    );
    assert_eq!(none["structuredContent"]["label"], "no frame yet", "no frame: just the structure");
}

/// #156: the scene's picture is an image block, and a host path isn't offered.
#[test]
fn a_scene_render_is_an_image_and_offers_no_path() {
    let tools = all();
    let render = tool(&tools, "scene_render");
    assert_eq!(render["inputSchema"]["properties"].get("path"), None);
    assert_eq!(render["inputSchema"]["properties"]["width"]["default"], 1280);
    assert_eq!(render["outputSchema"]["properties"].get("png"), None, "the PNG is an image block");
    let picture = json!({"width": 2, "height": 1, "png": "iVBOR", "device": "d", "body": "pixel_9", "frame": false,
        "frame_error": "d isn't running", "renderer": "software", "scene_revision": 3});
    let out = result("scene_render", Ok(picture), Era::Modern);
    assert_eq!(out["content"][0], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
    assert_eq!(out["structuredContent"]["body"], "pixel_9");
    assert_eq!(out["structuredContent"].get("png"), None);
    assert_eq!(misfit(&output_schema("scene_render", Era::Modern), &out["structuredContent"], "scene_render"), None);
}

#[test]
fn the_docs_list_every_destructive_tool() {
    let root = crate::docs_gen::repo_root();
    if !root.join("crates/sim-mcp/Cargo.toml").is_file() {
        eprintln!("skipped: not in the simee workspace, so docs/mcp.md isn't here");
        return;
    }
    let docs = std::fs::read_to_string(root.join("docs/mcp.md")).expect("docs/mcp.md");
    // The annotations bullet, up to where it turns to what a call's arguments change.
    let start = docs.find("- Annotations follow").expect("docs/mcp.md's annotations bullet");
    let end = start + docs[start..].find("A call's arguments").expect("the bullet's sentence on arguments");
    let listed = &docs[start..end];
    let tools = all();
    let missing: Vec<&str> = tools
        .iter()
        .filter(|t| t["annotations"]["destructiveHint"] == json!(true))
        .filter_map(|t| t["name"].as_str())
        .filter(|name| !listed.contains(&format!("`{name}`")))
        .collect();
    assert!(missing.is_empty(), "docs/mcp.md's destructive list doesn't name {missing:?} (destructiveHint is true): add them");
    // And the other way: a tool the list names must still be destructive.
    let stale: Vec<&str> = tools
        .iter()
        .filter(|t| t["annotations"]["destructiveHint"] != json!(true))
        .filter_map(|t| t["name"].as_str())
        .filter(|name| listed.contains(&format!("`{name}`")))
        .collect();
    assert!(stale.is_empty(), "docs/mcp.md's destructive list names {stale:?}, whose destructiveHint isn't true: drop them");
}

#[test]
fn the_docs_name_every_tool_and_resource() {
    // docs/mcp.md lives at the repository root, outside the published crate: in the
    // workspace a missing doc fails, from an unpacked .crate the test has nothing to check.
    let root = crate::docs_gen::repo_root();
    if !root.join("crates/sim-mcp/Cargo.toml").is_file() {
        eprintln!("skipped: not in the simee workspace, so docs/mcp.md isn't here");
        return;
    }
    let docs = std::fs::read_to_string(root.join("docs/mcp.md")).expect("docs/mcp.md");
    for tool in all() {
        let name = tool["name"].as_str().expect("name");
        // A method's page (docs/api/methods/, generated) names its tool; the view is no method.
        let paged = root.join("docs/api/methods").join(format!("{name}.md")).is_file();
        assert!(
            paged || docs.contains(&format!("`{name}`")),
            "docs/mcp.md doesn't name the tool `{name}` and it has no page: run `cargo xtask docs`, or name it in the tool table"
        );
    }
    for uri in
        [crate::resources::DEVICES, crate::resources::RUNTIMES, crate::resources::DEVICE_TYPES, crate::resources::FORM_FACTORS, app::URI]
            .into_iter()
            .map(str::to_owned)
            .chain(
                crate::resources::templates(&Toolsets::all())
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t["uriTemplate"].as_str().map(str::to_owned)),
            )
    {
        assert!(docs.contains(&format!("`{uri}`")), "docs/mcp.md doesn't name the resource `{uri}`");
    }
    // The tools that run as tasks say so on their pages.
    for method in LONG_RUNNING {
        let page = std::fs::read_to_string(root.join("docs/api/methods").join(format!("{method}.md"))).unwrap_or_default();
        assert!(page.contains("**MCP task:** yes"), "docs/api/methods/{method}.md doesn't say it runs as a task: run `cargo xtask docs`");
    }
    // Each toolset, and the default one's tools.
    for name in Toolsets::names().split(", ") {
        assert!(docs.contains(&format!("`{name}`")), "docs/mcp.md doesn't name the toolset `{name}`");
    }
    assert!(docs.contains(TOOLSETS_ENV));
}

#[test]
fn the_view_tool_points_at_the_app() {
    let tools = all();
    let view = tools.last().expect("view");
    assert_eq!(view["_meta"]["ui"]["resourceUri"], app::URI);
    assert!(tools.iter().filter(|t| t.get("_meta").is_some()).count() == 1);
}

#[test]
fn arguments_are_objects() {
    let every = Toolsets::all();
    assert_eq!(arguments(&json!({"name": "tap"})), Ok(json!({})));
    assert_eq!(arguments(&json!({"arguments": null})), Ok(json!({})));
    assert_eq!(arguments(&json!({"arguments": {"x": 1}})), Ok(json!({"x": 1})));
    assert_eq!(arguments(&json!({"arguments": [1]})).expect_err("array").code, crate::rpc::INVALID_PARAMS);
    assert_eq!(parse_call(&json!({"name": "nope"}), &every).expect_err("unknown").message, "Unknown tool: nope");
    assert!(parse_call(&json!({}), &every).is_err());
    assert_eq!(parse_call(&json!({"name": "tap", "arguments": {"x": 1}}), &every), Ok(("tap".to_owned(), json!({"x": 1}))));
}

#[test]
fn toolsets_pick_the_tools_and_a_hidden_one_says_where_it_is() {
    let core = list(&Toolsets::default(), &modern());
    let names: Vec<&str> = core.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.len() <= 25, "the default toolset is small: {} tools", names.len());
    for m in ["devices", "boot", "screenshot", "tap", "swipe", "type", "button", "launch", "logs", VIEW_TOOL] {
        assert!(names.contains(&m), "{m} is in core");
    }
    assert!(!names.contains(&"exec") && !names.contains(&"xr"));
    // Picking adds groups; `all` is everything; order and spelling are forgiving, unknown names aren't.
    let picked = Toolsets::parse("core, debug").expect("core,debug");
    let with_debug = list(&picked, &modern());
    assert_eq!(with_debug.len(), core.len() + METHODS.iter().filter(|(m, ..)| catalog::group(m) == Some(Group::Debug)).count());
    assert!(with_debug.iter().any(|t| t["name"] == "exec"));
    assert_eq!(picked.label(), "core,debug");
    let prefs = list(&Toolsets::parse("prefs").expect("prefs"), &modern());
    // Its own tools, and the way to turn on others.
    assert!(prefs.iter().filter(|t| t["name"].as_str().is_some_and(|n| n.starts_with("prefs_"))).count() == 6 && prefs.len() == 7);
    assert!(prefs.iter().any(|t| t["name"] == SET_TOOL));
    assert_eq!(Toolsets::parse("all").expect("all"), Toolsets::all());
    assert_eq!(Toolsets::parse("").expect("empty"), Toolsets::default());
    assert_eq!(Toolsets::all().label(), "all");
    assert_eq!(list(&Toolsets::all(), &modern()).len(), METHODS.len() + 2);
    for bad in ["all,bogus", "bogus,all"] {
        assert!(Toolsets::parse(bad).expect_err(bad).contains("unknown toolset `bogus`"), "{bad}");
    }
    let err = Toolsets::parse("core,streaming").expect_err("unknown");
    assert!(err.contains("unknown toolset `streaming`") && err.contains("debug") && err.contains(TOOLSETS_ENV), "{err}");
    // Every tool is in one group, so `all` is every group.
    for (method, ..) in METHODS {
        assert_eq!(Group::ALL.iter().filter(|g| catalog::group(method) == Some(**g)).count(), 1, "{method}");
    }
    // A call to a tool the server doesn't serve is refused with the toolset that has it.
    let err = parse_call(&json!({"name": "exec", "arguments": {}}), &Toolsets::default()).expect_err("hidden");
    assert_eq!(err.code, crate::rpc::INVALID_PARAMS);
    assert!(err.message.contains("`exec` isn't enabled") && err.message.contains("`debug` toolset"), "{}", err.message);
    assert!(err.message.contains("SIMEE_MCP_TOOLSETS=core,debug"), "{}", err.message);
    assert_eq!(err.data, Some(json!({"tool": "exec", "toolset": "debug", "enabled": "core"})));
    assert!(parse_call(&json!({"name": "exec"}), &picked).is_ok());
    // `stream_start` with `input: true` lets viewers touch the device: it needs the input tools.
    let streaming = Toolsets::parse("stream").expect("stream");
    let input = json!({"name": "stream_start", "arguments": {"whip_url": "http://127.0.0.1:1/w", "input": true}});
    let err = parse_call(&input, &streaming).expect_err("input needs the input toolset");
    assert!(err.message.contains("`input` toolset") && err.message.contains("SIMEE_MCP_TOOLSETS=stream,input"), "{}", err.message);
    assert!(parse_call(&input, &Toolsets::parse("stream,input").expect("both")).is_ok());
    assert!(parse_call(&json!({"name": "stream_start", "arguments": {"whip_url": "http://127.0.0.1:1/w"}}), &streaming).is_ok());
    assert_eq!(parse_call(&json!({"name": "teleport"}), &Toolsets::default()).expect_err("unknown").message, "Unknown tool: teleport");
}

#[test]
fn the_record_toolset_is_not_in_core_and_a_call_to_it_names_the_toolset() {
    let core = list(&Toolsets::default(), &modern());
    let record = [
        "record_start",
        "record_stop",
        "record_status",
        "record_mark",
        "record_track_append",
        "record_ring",
        "record_save",
        "recordings",
        "recording",
        "recording_events",
        "recording_frame",
        "recording_motion",
        "recording_attach",
        "recording_track_import",
        "recording_export",
        "recording_files",
        "recording_hold",
        "recording_release",
        "recording_delete",
    ];
    for method in record {
        assert_eq!(catalog::group(method), Some(Group::Record), "{method}");
        assert!(!catalog::CORE.contains(&method), "{method} stays out of core");
        assert!(core.iter().all(|t| t["name"] != method), "{method} isn't in the default list");
    }
    let both = list(&Toolsets::parse("core,record").expect("core,record"), &modern());
    assert_eq!(both.len(), core.len() + record.len());
    let names: Vec<&str> = both.iter().filter_map(|t| t["name"].as_str()).collect();
    for method in record {
        assert!(names.contains(&method), "{method}");
    }
    let err = parse_call(&json!({"name": "record_start", "arguments": {}}), &Toolsets::default()).expect_err("hidden");
    assert_eq!(err.code, crate::rpc::INVALID_PARAMS);
    assert!(err.message.contains("`record_start` isn't enabled") && err.message.contains("`record` toolset"), "{}", err.message);
    assert!(err.message.contains("SIMEE_MCP_TOOLSETS=core,record"), "{}", err.message);
    assert_eq!(err.data, Some(json!({"tool": "record_start", "toolset": "record", "enabled": "core"})));
    assert!(parse_call(&json!({"name": "record_start"}), &Toolsets::parse("core,record").expect("both")).is_ok());
    // The tools' annotations follow the catalog: a recording is deleted for good, a status only reads.
    let by = |n: &str| both.iter().find(|t| t["name"] == n).expect(n)["annotations"].clone();
    assert_eq!(by("recording_delete")["destructiveHint"], true);
    assert_eq!(by("record_status")["readOnlyHint"], true);
    assert_eq!(by("recording_files")["readOnlyHint"], true);
    assert_eq!((&by("recording_hold")["readOnlyHint"], &by("recording_hold")["destructiveHint"]), (&json!(false), &json!(false)));
    assert_eq!(by("record_start")["readOnlyHint"], false);
    assert_eq!(by("record_start")["destructiveHint"], false);
}

/// An "iOS only" / "Android only" note, bare or as the last part of a description, is dropped when
/// the `Parameters:` line lists the parameter under that platform, and kept when it doesn't (or
/// the note leads and more follows).
#[test]
fn a_platform_note_the_parameters_line_repeats_is_dropped() {
    let install = input("install");
    let props = &install["properties"];
    assert!(props["set"].get("description").is_none() && props["downgrade"].get("description").is_none(), "{props}");
    // `existing` and `path` keep what only the schema says.
    assert!(props["path"]["description"].as_str().is_some_and(|d| d.contains("give one of")), "{props}");
    // A note that adds to the platform stays.
    let create = input("create");
    assert!(create["properties"]["system_image"]["description"].as_str().is_some_and(|d| d.starts_with("Android only")), "{create}");
    // `launch`'s backend is listed under Android: its shared note stays, the platform goes (#2439).
    // What its choices mean is in the server's instructions, once.
    assert_eq!(input("launch")["properties"]["backend"], json!({"type": "string", "enum": ["auto", "native", "stock"]}));
}

/// The default toolset's `tools/list`, pinned: a change to a description, schema or annotation of
/// the tools most agents see shows up here. `SIMEE_MCP_UPDATE_SNAPSHOT=1` rewrites it.
#[test]
fn the_default_tools_list_is_pinned() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/snapshots/tools-list-core.json");
    let now = serde_json::to_string_pretty(&json!({"tools": list(&Toolsets::default(), &modern())})).expect("json") + "\n";
    if std::env::var_os("SIMEE_MCP_UPDATE_SNAPSHOT").is_some() {
        std::fs::write(&path, &now).expect("write the snapshot");
        return;
    }
    let pinned = std::fs::read_to_string(&path).expect("src/snapshots/tools-list-core.json (SIMEE_MCP_UPDATE_SNAPSHOT=1 writes it)");
    assert!(pinned == now, "the default tools/list changed: rerun with SIMEE_MCP_UPDATE_SNAPSHOT=1 and review the diff");
}

#[test]
fn results_are_content_and_structure() {
    let ok = result("devices", Ok(json!([{"udid": "a"}])), Era::Modern);
    assert_eq!(ok["content"][0]["text"], r#"[{"udid":"a"}]"#);
    assert_eq!(ok["structuredContent"], json!([{"udid": "a"}]));
    // An older revision's structuredContent is an object.
    let old = result("devices", Ok(json!([1])), Era::Legacy);
    assert_eq!(old["structuredContent"], json!({"result": [1]}));
    assert_eq!(result("info", Ok(json!({"a": 1})), Era::Legacy)["structuredContent"], json!({"a": 1}));
    // Nothing to report is `ok`, and an empty object.
    let none = result("tap", Ok(Value::Null), Era::Modern);
    assert_eq!((none["content"][0]["text"].clone(), none["structuredContent"].clone()), (json!("ok"), json!({})));
    let failed = result("tap", Err("no device matches `x`".into()), Era::Modern);
    assert_eq!((failed["isError"].clone(), failed["content"][0]["text"].clone()), (json!(true), json!("no device matches `x`")));
    assert_eq!(failed["structuredContent"]["error_detail"]["code"], "device_not_found");
    assert_eq!(failed["structuredContent"]["error"], "no device matches `x`");
    let shot = result("screenshot", Ok(json!({"width": 2, "height": 1, "png": "iVBOR"})), Era::Modern);
    assert_eq!(shot["content"][0], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
    assert_eq!(shot["structuredContent"], json!({"width": 2, "height": 1}));
    // A scaled JPEG (#200) is an image/jpeg block; the structure keeps the screen's size and adds
    // the image's, which fits the output schema.
    let jpeg = json!({"width": 1206, "height": 2622, "jpeg": "/9j/", "format": "jpeg", "image_width": 471, "image_height": 1024});
    let shot = result("screenshot", Ok(jpeg), Era::Modern);
    assert_eq!(shot["content"][0], json!({"type": "image", "data": "/9j/", "mimeType": "image/jpeg"}));
    let meta = json!({"width": 1206, "height": 2622, "format": "jpeg", "image_width": 471, "image_height": 1024});
    assert_eq!(shot["structuredContent"], meta);
    assert_eq!(misfit(&output_schema("screenshot", Era::Modern), &meta, "screenshot"), None);
    // A contrast check's PNGs become image blocks and leave the text a few lines of findings.
    let check = result(
        "contrast_check",
        Ok(json!({"failing": 1, "appearances": {"light": {"png": "AAA", "findings": []}, "dark": {"png": "BBB", "findings": []}}})),
        Era::Modern,
    );
    // `image` is a result's place among the image blocks (JSON objects have no order to lean on).
    let at = |mode: &str| check["structuredContent"]["appearances"][mode]["image"].as_u64().expect("image") as usize + 1;
    assert_eq!(check["content"][at("light")], json!({"type": "image", "data": "AAA", "mimeType": "image/png"}));
    assert_eq!(check["content"][at("dark")]["data"], "BBB");
    assert_ne!(at("light"), at("dark"));
    assert!(!check["content"][0]["text"].as_str().expect("text").contains("AAA"));
    let single = result("contrast_check", Ok(json!({"png": "CCC", "findings": []})), Era::Modern);
    assert_eq!((single["content"][1]["data"].clone(), single["structuredContent"]["image_of"].clone()), (json!("CCC"), json!("screen")));
    // Written to a path, a screenshot is plain data.
    let path = result("screenshot", Ok(json!({"path": "/tmp/x.png", "width": 2, "height": 1})), Era::Modern);
    assert_eq!(path["structuredContent"]["path"], "/tmp/x.png");
}

#[test]
fn running_a_tool_calls_the_method_or_reads_the_screen_for_the_view() {
    let fake = Fake::default();
    fake.answer("screen", Ok(json!({"width": 1080, "height": 2400})));
    assert_eq!(run_plain(&fake, "tap", &json!({"device": "d", "x": 1, "y": 2})), Ok(Value::Null));
    assert_eq!(fake.called("tap"), [json!({"device": "d", "x": 1, "y": 2})]);
    let view = run_plain(&fake, VIEW_TOOL, &json!({})).expect("view");
    assert_eq!(view, json!({"device": "booted", "screen": {"width": 1080, "height": 2400}}));
    assert_eq!(fake.called("screen"), [json!({"device": "booted"})]);
    let shown = result(VIEW_TOOL, Ok(view), Era::Modern);
    assert!(shown["content"][0]["text"].as_str().is_some_and(|t| t.contains("1080")));
    assert_eq!(shown["structuredContent"]["device"], "booted");
    fake.answer("screen", Err("booted: no such device".into()));
    assert!(run_plain(&fake, VIEW_TOOL, &json!({"device": "x"})).is_err());
}

#[test]
fn long_lists_page_through_one_snapshot() {
    let fake = Fake::default();
    let procs: Vec<Value> = (1..=5).map(|pid| json!({"pid": pid, "name": format!("p{pid}")})).collect();
    fake.answer("processes", Ok(Value::Array(procs.clone())));
    let pages = Pages::default();
    // Without `limit` or `cursor`: the whole list, as the API returns it.
    assert_eq!(run(&fake, &pages, "me", "processes", &json!({"device": "d"})), Ok(Value::Array(procs.clone())));
    let first = run(&fake, &pages, "me", "processes", &json!({"device": "d", "limit": 2})).expect("page 1");
    assert_eq!((first["items"].clone(), first["total"].clone()), (json!(procs[..2]), json!(5)));
    assert_eq!(fake.called("processes").last(), Some(&json!({"device": "d"})), "paging isn't the API's");
    // The next pages come from the snapshot, even after the list changed.
    fake.answer("processes", Ok(json!([])));
    let cursor = first["next_cursor"].clone();
    let second = run(&fake, &pages, "me", "processes", &json!({"device": "d", "cursor": cursor})).expect("page 2");
    assert_eq!(second["items"], json!(procs[2..4]));
    let third = run(&fake, &pages, "me", "processes", &json!({"cursor": second["next_cursor"], "limit": 10})).expect("page 3");
    assert_eq!((third["items"].clone(), third["next_cursor"].clone()), (json!(procs[4..]), Value::Null));
    assert_eq!(fake.called("processes").len(), 2, "one call for the three pages");
    // A cursor this server didn't hand out, or for another tool, is refused.
    for (tool, cursor) in [("processes", json!("99.0.2")), ("processes", json!("junk")), ("logs", cursor.clone())] {
        let err = run(&fake, &pages, "me", tool, &json!({"cursor": cursor})).expect_err("expired");
        assert!(err.contains("`cursor` has expired"), "{err}");
    }
    for limit in [json!(0), json!(MAX_LIMIT + 1), json!("2")] {
        assert!(run(&fake, &pages, "me", "processes", &json!({"limit": limit})).expect_err("limit").contains("`limit`"));
    }
    // A list inside an object pages in place.
    fake.answer("devices_usage", Ok(json!({"available": true, "devices": [{"id": "a"}, {"id": "b"}, {"id": "c"}], "simee": {}})));
    let usage = run(&fake, &pages, "me", "devices_usage", &json!({"limit": 2})).expect("usage");
    assert_eq!(
        (usage["devices"].clone(), usage["total"].clone(), usage["available"].clone()),
        (json!([{"id": "a"}, {"id": "b"}]), json!(3), json!(true))
    );
    let rest = run(&fake, &pages, "me", "devices_usage", &json!({"cursor": usage["next_cursor"]})).expect("rest");
    assert_eq!((rest["devices"].clone(), rest["next_cursor"].clone()), (json!([{"id": "c"}]), Value::Null));
    // A short list is one page, and keeps nothing.
    fake.answer("logs", Ok(json!(["one"])));
    assert_eq!(run(&fake, &pages, "me", "logs", &json!({"limit": 5})), Ok(json!({"items": ["one"], "next_cursor": null, "total": 1})));
    // Tools that don't page pass `limit` through to the method, as before.
    assert!(run(&fake, &pages, "me", "apps", &json!({"limit": 1})).is_ok());
    assert_eq!(fake.called("apps"), [json!({"limit": 1})]);
    let listed = all();
    assert_eq!(tool(&listed, "logs")["inputSchema"]["properties"]["limit"]["maximum"], MAX_LIMIT);
    assert!(tool(&listed, "apps")["inputSchema"]["properties"].get("cursor").is_none());
}

#[test]
fn only_long_methods_for_task_clients_become_tasks() {
    let caps = json!({"extensions": {crate::rpc::EXT_TASKS: {}}});
    let tasks = Ctx { era: Era::Modern, version: crate::rpc::MODERN, caps, progress_token: None };
    let plain = ctx(Era::Modern, crate::rpc::MODERN);
    let legacy = Ctx { era: Era::Legacy, version: "2025-11-25", caps: tasks.caps.clone(), progress_token: None };
    assert!(as_task("boot", &tasks) && as_task("install", &tasks) && as_task("add_media", &tasks));
    assert!(!as_task("tap", &tasks) && !as_task("boot", &plain) && !as_task("boot", &legacy));
    for name in LONG_RUNNING {
        assert!(METHODS.iter().any(|(m, ..)| m == name), "{name} is not a method");
    }
}

#[test]
fn snapshots_are_bounded_and_a_crafted_cursor_is_refused() {
    let pages = Pages::default();
    let v = json!([1, 2, 3]);
    let none = json!({});
    let ids: Vec<String> = (0..6).map(|_| pages.keep_within("me", "processes", &none, &v, 3, usize::MAX)).collect();
    assert!(pages.find("me", "processes", &ids[0]).is_none() && pages.find("me", "processes", &ids[2]).is_none());
    assert!(pages.find("me", "processes", &ids[3]).is_some() && pages.find("me", "processes", &ids[5]).is_some());
    // By bytes: each is 7 bytes of JSON, so 15 holds two.
    let by_bytes = Pages::default();
    let ids: Vec<String> = (0..4).map(|_| by_bytes.keep_within("me", "processes", &none, &v, 16, 15)).collect();
    assert!(by_bytes.find("me", "processes", &ids[1]).is_none() && by_bytes.find("me", "processes", &ids[2]).is_some());
    assert!(by_bytes.find("me", "processes", &ids[3]).is_some());
    // One alone over the cap is still kept.
    let alone = by_bytes.keep_within("me", "processes", &none, &v, 16, 1);
    assert!(by_bytes.find("me", "processes", &alone).is_some());
    // A hand-made cursor with a page size out of range is refused, not looped on.
    let fake = Fake::default();
    let id = pages.keep_within("me", "processes", &none, &json!([1, 2, 3]), 3, usize::MAX);
    for size in [0, MAX_LIMIT + 1] {
        let err = run(&fake, &pages, "me", "processes", &json!({"cursor": format!("{id}.0.{size}")})).expect_err("range");
        assert!(err.contains("`cursor`"), "{err}");
    }
}

#[test]
fn a_cursor_works_for_the_client_it_was_given_to_and_nobody_else() {
    let fake = Fake::default();
    let procs: Vec<Value> = (1..=5).map(|pid| json!({"pid": pid})).collect();
    fake.answer("processes", Ok(Value::Array(procs.clone())));
    let pages = Pages::default();
    let first = run(&fake, &pages, "alice", "processes", &json!({"device": "d", "limit": 2})).expect("page 1");
    let cursor = first["next_cursor"].as_str().expect("cursor").to_owned();
    // Not a counter a neighbor can step through: 32 hex digits, different every time.
    let id = cursor.split('.').next().expect("id");
    assert!(id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()), "{cursor}");
    let again = run(&fake, &pages, "alice", "processes", &json!({"device": "d", "limit": 2})).expect("again");
    assert_ne!(again["next_cursor"], first["next_cursor"]);
    // Another client, holding alice's cursor (an HTTP server's stateless sessions share the snapshots):
    // the cursor is no cursor of theirs.
    let err = run(&fake, &pages, "mallory", "processes", &json!({"cursor": cursor})).expect_err("not theirs");
    assert!(err.contains("`cursor` has expired"), "{err}");
    assert!(run(&fake, &pages, "alice", "processes", &json!({"cursor": cursor})).is_ok());
}

/// A backend that allows a call only while `allowed` is true: the policy's, as paging sees it.
struct Revocable {
    inner: Fake,
    allowed: std::sync::atomic::AtomicBool,
    asked: Mutex<Vec<(String, Value)>>,
}

impl Backend for Revocable {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.inner.call(method, params)
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.asked.lock().expect("asked").push((method.to_owned(), params.clone()));
        if self.allowed.load(std::sync::atomic::Ordering::SeqCst) { Ok(()) } else { Err("refused: not any more".into()) }
    }
}

#[test]
fn the_next_page_asks_the_policy_again_about_the_call_that_made_the_list() {
    let backend = Revocable { inner: Fake::default(), allowed: true.into(), asked: Mutex::default() };
    backend.inner.answer("processes", Ok(json!([1, 2, 3, 4, 5])));
    let pages = Pages::default();
    let first = run(&backend, &pages, "me", "processes", &json!({"device": "ci-1", "limit": 2})).expect("page 1");
    assert!(backend.asked.lock().expect("asked").is_empty(), "the first page is the call itself, which was judged as it ran");
    let cursor = first["next_cursor"].clone();
    // The page after it is judged by the call that made the list, not by what the cursor request says.
    run(&backend, &pages, "me", "processes", &json!({"device": "ci-2", "cursor": cursor})).expect("page 2");
    assert_eq!(*backend.asked.lock().expect("asked"), [("processes".to_owned(), json!({"device": "ci-1"}))]);
    backend.allowed.store(false, std::sync::atomic::Ordering::SeqCst);
    let err = run(&backend, &pages, "me", "processes", &json!({"cursor": cursor})).expect_err("revoked");
    assert!(err.starts_with("refused: "), "{err}");
}

#[test]
fn a_stop_stream_answer_pages_its_lines() {
    let fake = Fake::default();
    fake.answer("logs", Ok(json!({"stream_stopped": true, "lines": ["a", "b", "c"]})));
    let pages = Pages::default();
    let first = run(&fake, &pages, "me", "logs", &json!({"device": "d", "stop_stream": true, "limit": 2})).expect("page 1");
    assert_eq!(
        (first["lines"].clone(), first["total"].clone(), first["stream_stopped"].clone()),
        (json!(["a", "b"]), json!(3), json!(true))
    );
    let rest = run(&fake, &pages, "me", "logs", &json!({"cursor": first["next_cursor"]})).expect("page 2");
    assert_eq!((rest["lines"].clone(), rest["next_cursor"].clone()), (json!(["c"]), Value::Null));
}

/// The protocol eras a list is cached for: the modern one, then each legacy version.
fn eras() -> Vec<Ctx> {
    let mut eras = vec![ctx(Era::Modern, crate::rpc::MODERN)];
    eras.extend(crate::rpc::LEGACY.iter().map(|v| ctx(Era::Legacy, v)));
    eras
}

/// A cached list equals a built one in each of `eras`, on the first read (the fill) and the second.
fn assert_cached_list_matches_built(sets: &Toolsets, eras: &[Ctx]) {
    for ctx in eras {
        let built = serde_json::to_string(&build(sets, ctx)).expect("json");
        for read in ["fill", "cached"] {
            assert_eq!(
                serde_json::to_string(&list(sets, ctx)).expect("json"),
                built,
                "{read} {} {:?} {}",
                sets.label(),
                ctx.era,
                ctx.version
            );
        }
    }
}

#[test]
fn a_cached_core_list_is_byte_identical_to_a_built_one() {
    assert_cached_list_matches_built(&Toolsets::default(), &eras());
}

// `all` and the intersection build the most tools, so each era is its own test.
macro_rules! cached_era_list_tests {
    ($($name:ident: $sets:expr, $era:expr),* $(,)?) => {$(
        #[test]
        fn $name() {
            assert_cached_list_matches_built(&$sets, &eras()[$era..=$era]);
        }
    )*};
}

cached_era_list_tests!(
    a_cached_all_list_is_byte_identical_to_a_built_one_modern: Toolsets::all(), 0,
    a_cached_all_list_is_byte_identical_to_a_built_one_legacy_0: Toolsets::all(), 1,
    a_cached_all_list_is_byte_identical_to_a_built_one_legacy_1: Toolsets::all(), 2,
    a_cached_all_list_is_byte_identical_to_a_built_one_legacy_2: Toolsets::all(), 3,
    a_cached_intersection_list_is_byte_identical_to_a_built_one_modern: intersection(), 0,
    a_cached_intersection_list_is_byte_identical_to_a_built_one_legacy_0: intersection(), 1,
    a_cached_intersection_list_is_byte_identical_to_a_built_one_legacy_1: intersection(), 2,
    a_cached_intersection_list_is_byte_identical_to_a_built_one_legacy_2: intersection(), 3,
);

fn intersection() -> Toolsets {
    Toolsets::all().intersect(&Toolsets::parse("core,debug").expect("sets"))
}

macro_rules! cached_group_list_tests {
    ($($name:ident: $i:expr),* $(,)?) => {$(
        #[test]
        fn $name() {
            assert_cached_list_matches_built(&Toolsets::parse(Group::ALL[$i].name()).expect("group"), &eras());
        }
    )*};
}

cached_group_list_tests!(
    a_cached_group_0_list_is_byte_identical_to_a_built_one: 0,
    a_cached_group_1_list_is_byte_identical_to_a_built_one: 1,
    a_cached_group_2_list_is_byte_identical_to_a_built_one: 2,
    a_cached_group_3_list_is_byte_identical_to_a_built_one: 3,
    a_cached_group_4_list_is_byte_identical_to_a_built_one: 4,
    a_cached_group_5_list_is_byte_identical_to_a_built_one: 5,
    a_cached_group_6_list_is_byte_identical_to_a_built_one: 6,
    a_cached_group_7_list_is_byte_identical_to_a_built_one: 7,
    a_cached_group_8_list_is_byte_identical_to_a_built_one: 8,
    a_cached_group_9_list_is_byte_identical_to_a_built_one: 9,
    a_cached_group_10_list_is_byte_identical_to_a_built_one: 10,
    a_cached_group_11_list_is_byte_identical_to_a_built_one: 11,
    a_cached_group_12_list_is_byte_identical_to_a_built_one: 12,
    a_cached_group_13_list_is_byte_identical_to_a_built_one: 13,
    a_cached_group_14_list_is_byte_identical_to_a_built_one: 14,
);

#[test]
fn every_group_and_era_has_a_cached_list_test() {
    assert_eq!(Group::ALL.len(), 15, "add a cached_group_list_tests! case for each new group");
    assert_eq!(eras().len(), 4, "add a cached_era_list_tests! case for each new era");
}

#[test]
fn is_tool_knows_every_method_and_the_view() {
    assert!(METHODS.iter().all(|(m, ..)| is_tool(m)));
    assert!(is_tool(VIEW_TOOL));
    assert!(!is_tool("no_such_tool"));
}

#[test]
fn a_withheld_input_file_is_not_called_an_image() {
    let fake = Fake::default();
    let err = run_plain(&fake, "recording_attach", &json!({"recording": "r", "path": "/tmp/trace.pb"})).expect_err("refused");
    assert!(
        err.contains("`path` isn't available through MCP") && err.contains("read a file from the host") && err.contains("`record_id`"),
        "{err}"
    );
    assert!(!err.contains("image"), "{err}");
    assert!(fake.called("recording_attach").is_empty(), "never reaches the API");
    // A neighbor: an output path still says the image comes back in the result.
    let err = run_plain(&fake, "screenshot", &json!({"device": "d", "path": "/tmp/x.png"})).expect_err("refused");
    assert!(err.contains("returns the image in its result"), "{err}");
}
