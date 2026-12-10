//! Contract limits and strict decoding, at and one past each bound.

use serde_json::{Value, json};
use simee_prototype::capability::{Renderer, required_capabilities};
use simee_prototype::{ValidationOptions, validate_spec, validate_spec_bytes, validate_value};
use std::collections::BTreeSet;

fn spec_with(root: Value) -> Value {
    json!({"id": "limits", "window": {"placement": {"type": "fullscreen"}}, "root": root})
}

fn column(children: Vec<Value>) -> Value {
    json!({"type": "column", "children": children})
}

fn text() -> Value {
    json!({"type": "text", "text": "x"})
}

fn check(spec: &Value) -> Result<(), (String, String)> {
    validate_value(spec, &ValidationOptions::default()).map_err(|e| (e.path, e.message))
}

#[test]
fn a_tree_of_exactly_the_node_limit_is_accepted_and_one_more_is_not() {
    let at_limit = spec_with(column(vec![text(); 1999]));
    assert_eq!(check(&at_limit), Ok(()));
    let over = spec_with(column(vec![text(); 2000]));
    let (path, message) = check(&over).expect_err("2001 nodes");
    assert_eq!((path.as_str(), message.as_str()), ("root.children[1999]", "Node limit exceeded"));
}

fn nested(depth: usize) -> Value {
    let mut node = text();
    for _ in 1..depth {
        node = column(vec![node]);
    }
    node
}

#[test]
fn depth_24_is_accepted_and_depth_25_names_the_node_that_crossed_it() {
    assert_eq!(check(&spec_with(nested(24))), Ok(()));
    let (path, message) = check(&spec_with(nested(25))).expect_err("depth 25");
    assert_eq!(message, "Tree depth limit exceeded");
    assert_eq!(path.matches(".children[0]").count(), 24);
}

#[test]
fn the_byte_limit_is_one_mebibyte_of_utf8() {
    let spec = |len: usize| {
        format!(
            r#"{{"id":"{}","window":{{"placement":{{"type":"fullscreen"}}}},"root":{{"type":"column","children":[]}}}}"#,
            "a".repeat(len)
        )
    };
    let base = spec(0).len();
    let at_limit = spec(1024 * 1024 - base);
    assert_eq!(at_limit.len(), 1024 * 1024);
    assert_eq!(validate_spec(&at_limit, &ValidationOptions::default()), Ok(()));
    let over = spec(1024 * 1024 - base + 1);
    let error = validate_spec(&over, &ValidationOptions::default()).expect_err("over");
    assert_eq!((error.path.as_str(), error.message.as_str()), ("$", "Spec byte limit exceeded"));
    let error = validate_spec_bytes(over.as_bytes(), &ValidationOptions::default()).expect_err("over");
    assert_eq!(error.message, "Spec byte limit exceeded");
}

#[test]
fn the_large_budget_raises_the_byte_limit_only_for_a_runtime_that_advertises_it() {
    let padding = "a".repeat(2 * 1024 * 1024);
    let spec = format!(r#"{{"id":"{padding}","window":{{"placement":{{"type":"fullscreen"}}}},"root":{{"type":"column","children":[]}}}}"#);
    assert!(validate_spec(&spec, &ValidationOptions::default()).is_err());
    let large = ValidationOptions { large_budget: true, ..ValidationOptions::default() };
    assert_eq!(validate_spec(&spec, &large), Ok(()));
}

#[test]
fn bytes_that_are_not_utf8_are_refused_not_repaired() {
    let error = validate_spec_bytes(&[0x7b, 0xff, 0x7d], &ValidationOptions::default()).expect_err("bad UTF-8");
    assert_eq!((error.path.as_str(), error.message.as_str()), ("$", "Invalid UTF-8"));
}

#[test]
fn strict_decoding_refuses_what_a_lenient_parser_would_keep() {
    let options = ValidationOptions::default();
    let duplicate = r#"{"id":"a","id":"b","window":{"placement":{"type":"fullscreen"}},"root":{"type":"column","children":[]}}"#;
    assert_eq!(validate_spec(duplicate, &options).expect_err("duplicate member").message, "Invalid JSON");
    let lone_surrogate = r#"{"id":"\ud800","window":{"placement":{"type":"fullscreen"}},"root":{"type":"column","children":[]}}"#;
    assert_eq!(validate_spec(lone_surrogate, &options).expect_err("lone surrogate").message, "Invalid JSON");
    let infinite = r#"{"id":"a","window":{"placement":{"type":"fullscreen"},"opacity":1e999},"root":{"type":"column","children":[]}}"#;
    assert_eq!(validate_spec(infinite, &options).expect_err("infinite number").message, "Invalid JSON");
    let deep = format!("{}{}", "[".repeat(129), "]".repeat(129));
    assert_eq!(validate_spec(&deep, &options).expect_err("nesting").message, "Invalid JSON");
    let bom = "\u{feff}{\"id\":\"a\",\"window\":{\"placement\":{\"type\":\"fullscreen\"}},\"root\":{\"type\":\"column\",\"children\":[]}}";
    assert_eq!(validate_spec(bom, &options), Ok(()));
}

#[test]
fn errors_name_the_json_path_of_the_first_problem_in_report_order() {
    let unknown = spec_with(json!({"type": "column", "children": [], "bogus": 1}));
    assert_eq!(check(&unknown), Err(("root.bogus".into(), "Unknown property".into())));
    let missing = json!({"id": "a", "window": {"placement": {"type": "fullscreen"}}});
    assert_eq!(check(&missing), Err(("root".into(), "Required property".into())));
    let tagged = spec_with(json!({"type": "nope"}));
    assert_eq!(check(&tagged), Err(("root.type".into(), "Unknown or missing discriminator".into())));
    let odd_key = spec_with(json!({"type": "column", "children": [], "a-b": 1}));
    assert_eq!(check(&odd_key), Err(("root[\"a-b\"]".into(), "Unknown property".into())));
    let nested = spec_with(column(vec![text(), json!({"type": "text", "text": 5})]));
    assert_eq!(check(&nested), Err(("root.children[1].text".into(), "Invalid string value".into())));
}

#[test]
fn a_renderer_without_a_capability_the_spec_needs_refuses_it_by_name() {
    let mut spec = spec_with(column(vec![text()]));
    spec["links"] = json!([]);
    spec["requires"] = json!(["prototype_links_v1"]);
    let supported = |names: &[&str]| ValidationOptions {
        supported_capabilities: Some(names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<_>>()),
        ..ValidationOptions::default()
    };
    let error = validate_value(&spec, &supported(&[])).expect_err("links need prototype_links_v1");
    assert_eq!((error.path.as_str(), error.message.as_str()), ("$", "Unsupported capabilities: prototype_links_v1"));
    assert_eq!(validate_value(&spec, &supported(&["prototype_links_v1"])), Ok(()));
    // Without a capability list the gates are not consulted.
    assert_eq!(validate_value(&spec, &ValidationOptions::default()), Ok(()));
    // A declared capability is required whatever the table says.
    spec["requires"] = json!(["prototype_links_v1", "prototype_made_up_v9"]);
    let error = validate_value(&spec, &supported(&["prototype_links_v1"])).expect_err("declared");
    assert_eq!(error.message, "Unsupported capabilities: prototype_made_up_v9");
}

#[test]
fn glass_gate_text_names_the_field_and_the_android_hint() {
    let mut spec = spec_with(column(vec![text()]));
    spec["root"]["style"] = json!({"surface": "glass"});
    let android = required_capabilities(&spec, Some(Renderer::Android));
    assert_eq!(android.len(), 1);
    assert_eq!(android[0].fields, vec!["root.style.surface".to_owned()]);
    assert!(android[0].message.ends_with("Glass needs an Android renderer with real backdrop blur."));
    assert!(!required_capabilities(&spec, Some(Renderer::Ios))[0].message.contains("Android"));
}
