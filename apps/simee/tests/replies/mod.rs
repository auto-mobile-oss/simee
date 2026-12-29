//! Real replies against the method table's output schemas (#5971), for `e2e` and `e2e_android`: a schema that
//! says `integer` where a device answers 1.5 would break a generated client's decoding.
use serde_json::{Map, Value, json};

/// Read-only methods this leaves out, and why.
const SKIPPED: &[(&str, &str)] = &[
    ("ui_updates", "attaches a debugger or an inspector to the app"),
    ("method_trace", "attaches a profiler to the app"),
    ("profile_vm", "samples every vCPU for its whole duration"),
];

/// Calls every method that changes nothing (the catalog says which) and needs no more than a device and an app, and
/// checks each answer against its output schema. A method the device doesn't have is passed over; `must` have to answer.
pub fn fit_their_schemas(device: &str, app: &str, must: &[&str]) {
    let mut session = sim_api::Session::default();
    let (mut answered, mut refused, mut wrong) = (Vec::new(), Vec::new(), Vec::new());
    for (method, ..) in sim_api::METHODS {
        let schema = sim_api::input_schema(method).unwrap_or_default();
        let has = |param: &str| schema["properties"].get(param).is_some();
        let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !sim_mcp::tools::read_only(method)
            || sim_mcp::tools::LONG_RUNNING.contains(method)
            || SKIPPED.iter().any(|(m, _)| m == method)
            || required.iter().any(|p| !["device", "bundle_id"].contains(p))
        {
            continue;
        }
        let mut params = Map::new();
        if has("device") {
            params.insert("device".into(), json!(device));
        }
        if required.contains(&"bundle_id") {
            params.insert("bundle_id".into(), json!(app));
        }
        // A feed says where it stands and doesn't wait for news.
        if has("wait_ms") {
            params.insert("wait_ms".into(), json!(0));
        }
        let output = sim_api::output_schema(method).unwrap_or_else(|| panic!("`{method}` has no output schema"));
        match sim_api::call_method(&mut session, method, &Value::Object(params)) {
            Ok(reply) => {
                answered.push(*method);
                if let Some(why) = sim_api::mismatch(&output, &reply) {
                    wrong.push(format!("`{method}`: {why}"));
                }
            }
            Err(e) => refused.push(format!("`{method}`: {}", e.lines().next().unwrap_or_default())),
        }
    }
    println!("{} methods answered: {}", answered.len(), answered.join(", "));
    println!("{} refused:\n{}", refused.len(), refused.join("\n"));
    assert!(wrong.is_empty(), "these answers don't fit their line in crates/sim-api/src/outputs.rs:\n{}", wrong.join("\n"));
    let silent: Vec<&&str> = must.iter().filter(|m| !answered.contains(m)).collect();
    assert!(silent.is_empty(), "{silent:?} didn't answer:\n{}", refused.join("\n"));
}
