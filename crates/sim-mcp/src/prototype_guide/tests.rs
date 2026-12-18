use std::collections::HashSet;

use serde_json::{Value, json};
use sim_prototype::{ValidationOptions, contract::contract, validate_spec};

use super::*;

fn raw() -> &'static Value {
    &contract().raw
}

fn names(v: &Value) -> Vec<&str> {
    v.as_object().into_iter().flat_map(|m| m.keys().map(String::as_str)).collect()
}

#[test]
fn the_guide_names_everything_the_contract_defines() {
    let guide = guide();
    let defs = &raw()["definitions"];
    let mut want: Vec<(String, &str)> = Vec::new();
    for kind in names(&defs["node"]["variants"]) {
        want.push((format!("- `{kind}`:"), "node"));
    }
    for kind in names(&defs["action"]["variants"]) {
        want.push((format!("- `{kind}`:"), "action"));
    }
    for field in names(&defs["spec"]["fields"]) {
        want.push((format!("`{field}`"), "spec field"));
    }
    for kind in raw()["eventKinds"].as_array().expect("event kinds") {
        want.push((format!("`{}`", kind.as_str().expect("kind")), "event kind"));
    }
    for (module, m) in raw()["platformModules"].as_object().expect("modules") {
        want.push((format!("### `{module}` (capability `{}`)", m["capability"].as_str().expect("capability")), "module"));
        for call in names(&m["calls"]) {
            want.push((format!("- call `{call}`"), "call"));
        }
        for event in names(&m["events"]) {
            want.push((format!("`{event}`"), "module event"));
        }
        for (key, s) in m["state"].as_object().into_iter().flatten() {
            let platforms = s["platforms"].as_array().expect("platforms").iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            want.push((format!("- state `{key}`"), "state key"));
            want.push((platforms, "runtimes"));
        }
    }
    for limit in names(&raw()["limits"]) {
        want.push((format!("`{limit}` = "), "limit"));
    }
    for control in names(&raw()["checkControls"]) {
        want.push((format!("- `{control}`:"), "check control"));
    }
    assert!(want.len() > 200, "the walk should reach the whole contract, reached {}", want.len());
    for (text, what) in want {
        assert!(guide.contains(&text), "the guide lacks the {what} {text:?}");
    }
}

#[test]
fn the_guide_changes_with_the_contract() {
    let before = render(raw());
    assert_eq!(before, guide(), "the guide is the embedded contract's rendering");
    let mut changed = raw().clone();
    changed["definitions"]["node"]["variants"]["hologram"] = json!({"kind": "object", "fields": {"type": {"rule": {"kind": "enum", "values": ["hologram"]}, "optional": false}, "depth": {"rule": {"kind": "number"}, "optional": false}}});
    changed["platformModules"]["teleport"] = json!({"capability": "prototype_platform_teleport_v1", "calls": {"jump": {"args": {}, "permissions": ["camera"]}}, "events": {}, "state": {"where": {"platforms": ["ios"], "value": {"kind": "string"}}}});
    changed["limits"]["MAX_PROTOTYPE_WIDGETS"] = json!(7);
    changed["eventKinds"] = json!(["emit", "blink"]);
    let after = render(&changed);
    for text in [
        "- `hologram`: `depth`*",
        "### `teleport` (capability `prototype_platform_teleport_v1`)",
        "- call `jump`",
        "- state `where` (string; ios)",
        "`MAX_PROTOTYPE_WIDGETS` = 7",
        "`blink`",
    ] {
        assert!(after.contains(text), "{text}");
        assert!(!before.contains(text), "{text}");
    }
    let mut removed = raw().clone();
    removed["definitions"]["node"]["variants"].as_object_mut().expect("variants").remove("button");
    assert!(!render(&removed).contains("- `button`:"));
}

#[test]
fn every_starter_passes_the_validator() {
    let mut seen = HashSet::new();
    for s in STARTERS {
        assert!(seen.insert(s.name), "{} twice", s.name);
        validate_spec(s.spec, &ValidationOptions::default())
            .unwrap_or_else(|e| panic!("starter {} is invalid: {} {}", s.name, e.path, e.message));
        assert_eq!(starter(&starter_uri(s)).map(|s| s.name), Some(s.name));
        assert!(guide().contains(&starter_uri(s)), "the guide names {}", s.name);
    }
    assert!(STARTERS.iter().any(|s| s.name == "chat"), "the chat starter comes first");
}

#[test]
fn starters_equal_the_reference_concepts_they_copy() {
    // Read at run time, not included: under Bazel `crates/` may be a link on the build machine,
    // where `crates/..` at compile time leaves the input tree (docs/bazel.md).
    let concepts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-concepts");
    let originals = [("chat", "ping"), ("ride", "hop"), ("band", "pulse")];
    assert_eq!(originals.len(), STARTERS.len());
    for (name, dir) in originals {
        let text = std::fs::read_to_string(concepts.join(dir).join("today.json")).expect("today.json");
        let s = STARTERS.iter().find(|s| s.name == name).expect("starter");
        assert_eq!(s.spec, text, "starter {name} drifted from its concept");
    }
}
