//! The capability gates beyond the first four (AutoMobile's `PROTOTYPE_SPEC_CAPABILITY_GATES` and
//! the generated platform module gates): what each finds, the refusal's order, and their wording.

use serde_json::{Value, json};
use simee_prototype::capability::{Renderer, gate_capabilities, required_capabilities, table};
use simee_prototype::{ValidationOptions, validate_value};
use std::collections::BTreeSet;

fn spec_with(root: Value) -> Value {
    json!({"id": "gates", "window": {"placement": {"type": "fullscreen"}}, "root": root})
}

fn supported(names: &[&str]) -> ValidationOptions {
    ValidationOptions { supported_capabilities: Some(names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<_>>()), ..Default::default() }
}

fn tap(action: Value) -> Value {
    spec_with(json!({"type": "button", "label": "Go", "onTap": [action]}))
}

#[test]
fn the_refusal_names_gate_capabilities_sorted_then_declared_ones() {
    let mut spec = spec_with(json!({"type": "column", "children": [
        {"type": "text", "text": "a", "semantics": {"label": "A"}},
        {"type": "searchBar", "stateKey": "query"}
    ]}));
    spec["state"] = json!({"query": ""});
    spec["requires"] = json!(["prototype_made_up_v9"]);
    // The table checks semantics before the search bar; the refusal sorts them.
    let error = validate_value(&spec, &supported(&[])).expect_err("searchBar and semantics are gated");
    assert_eq!(error.path, "$");
    assert_eq!(error.message, "Unsupported capabilities: prototype_search_bar_v1, prototype_semantics_v1, prototype_made_up_v9");
}

#[test]
fn node_gates_name_their_fields() {
    let spec = spec_with(json!({"type": "column", "children": [
        {"type": "text", "text": "x", "attentionLoop": {"kind": "pulse"}},
        {"type": "drawer", "child": {"type": "text", "text": "menu"}},
        {"type": "scroll", "reverse": true, "child": {"type": "text", "text": "y"}}
    ]}));
    let gates = gate_capabilities(&spec, None);
    for capability in ["prototype_loops_v1", "prototype_drawer_v1", "prototype_chat_scroll_v1"] {
        assert!(gates.contains(&capability.to_owned()), "{capability} in {gates:?}");
    }
    let required = required_capabilities(&spec, Some(Renderer::Android));
    let drawer = required.iter().find(|r| r.capability == "prototype_drawer_v1").expect("drawer");
    assert_eq!(drawer.fields, ["root.children[1]"]);
    assert_eq!(
        drawer.message,
        "The connected CtrlProxy does not advertise prototype_drawer_v1, so it cannot draw the drawer node at root.children[1]. Nothing was shown. Update the connected CtrlProxy, or remove drawer nodes."
    );
}

#[test]
fn actions_need_their_data_request_and_timer_gates() {
    let requests = tap(json!({"type": "request", "url": "https://example.com/a", "via": "device", "body": {"form": {}}}));
    let gates = gate_capabilities(&requests, None);
    for capability in ["prototype_network_v1", "prototype_network_device_v1", "prototype_network_upload_v1"] {
        assert!(gates.contains(&capability.to_owned()), "{capability} in {gates:?}");
    }
    let keyed = tap(json!({"type": "setData", "path": "/a", "value": {"generate": "id"}}));
    assert!(gate_capabilities(&keyed, None).contains(&"prototype_data_actions_v2".to_owned()));
    let timer = tap(json!({"type": "startTimer", "id": "t", "afterMs": 10, "actions": []}));
    let required = required_capabilities(&timer, Some(Renderer::Ios));
    let timers = required.iter().find(|r| r.capability == "prototype_timers_v1").expect("timers");
    assert_eq!(timers.fields, ["root.onTap[0]"]);
}

#[test]
fn platform_calls_need_the_vocabulary_and_their_module() {
    let spec = tap(json!({"type": "platform", "call": "haptics.perform", "args": {}}));
    let required = required_capabilities(&spec, Some(Renderer::Android));
    let names: Vec<&str> = required.iter().map(|r| r.capability.as_str()).collect();
    assert_eq!(names, ["prototype_platform_v1", "prototype_platform_haptics_v1"]);
    assert_eq!(required[1].fields, ["root.onTap[0]"]);
    assert_eq!(
        required[1].message,
        "The connected CtrlProxy does not advertise prototype_platform_haptics_v1, so it cannot run the haptics platform module at root.onTap[0]. Nothing was shown. Update the connected CtrlProxy, or use a spec without it."
    );
}

#[test]
fn per_call_capabilities_follow_the_module_gates() {
    let spec = tap(json!({"type": "platform", "call": "camera.capture", "args": {}}));
    let gates = gate_capabilities(&spec, None);
    assert_eq!(gates, ["prototype_platform_camera_capture_v1", "prototype_platform_camera_v1", "prototype_platform_v1"]);
    let required = required_capabilities(&spec, Some(Renderer::Ios));
    let capture = required.last().expect("the call gate comes last");
    assert_eq!(capture.capability, "prototype_platform_camera_capture_v1");
    assert!(capture.message.contains("so it cannot run `camera.capture` at root.onTap[0]"), "{}", capture.message);
}

#[test]
fn a_spec_without_gated_features_needs_no_capability() {
    let spec = spec_with(json!({"type": "column", "children": [{"type": "text", "text": "plain"}]}));
    assert!(gate_capabilities(&spec, None).is_empty());
    assert_eq!(validate_value(&spec, &supported(&[])), Ok(()));
}

/// The renderers' lists are written from this file, so a gate on a name it lacks could never pass.
#[test]
fn every_gate_is_in_the_capability_list() {
    let list: Value = serde_json::from_str(include_str!("../../contract/prototype-capabilities.json")).expect("JSON");
    let needed: BTreeSet<&str> =
        list["capabilities"].as_array().expect("rows").iter().filter(|r| r["spec"] == true).filter_map(|r| r["name"].as_str()).collect();
    let missing: Vec<&str> = table().iter().map(|g| g.capability.as_str()).filter(|c| !needed.contains(c)).collect();
    assert!(missing.is_empty(), "add them to prototype-capabilities.json with `spec: true`: {missing:?}");
}

/// `designCoverage` says how each node is drawn under `design: platform`: by the system's control
/// (`native`), by what the platform does where it has none (`convention`, with its reason), by the
/// Material drawing still (`material`), or alike under every design (`neutral`).
#[test]
fn the_design_coverage_table_lists_every_node_and_says_why_one_is_not_native() {
    let contract: Value = serde_json::from_str(include_str!("../../contract/prototype-spec-contract.json")).expect("JSON");
    let coverage = contract["designCoverage"].as_object().expect("a table");
    let types = contract["definitions"]["node"]["variants"].as_object().expect("node types");
    assert_eq!(coverage.keys().collect::<BTreeSet<_>>(), types.keys().collect::<BTreeSet<_>>());
    for (node, row) in coverage {
        let looks: Vec<&str> = ["ios", "android"].iter().filter_map(|p| row[*p].as_str()).collect();
        assert!(looks.len() == 2 && looks.iter().all(|l| ["native", "convention", "material", "neutral"].contains(l)), "{node}: {row}");
        assert_eq!(looks.contains(&"convention"), row["why"].is_string(), "{node}: {row}");
    }
}
