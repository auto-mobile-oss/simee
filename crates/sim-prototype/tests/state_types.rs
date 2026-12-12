//! The state type checks AutoMobile runs last (`stateTypeErrors`): controls against the state
//! they bind, state actions, `setState` writes against the controls a key drives, request status
//! keys, validation checks and their portable patterns, per repeat item, with AutoMobile's paths
//! and wording.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(state: Value, root: Value) -> Value {
    json!({"id": "a", "window": {"placement": {"type": "fullscreen"}}, "state": state, "root": root})
}

fn column(children: Value) -> Value {
    json!({"type": "column", "children": children})
}

fn check(spec: &Value) -> Result<(), (String, String)> {
    validate_value(spec, &ValidationOptions::default()).map_err(|e| (e.path, e.message))
}

fn refused(spec: &Value) -> (String, String) {
    check(spec).expect_err("refused")
}

fn at(path: &str, message: &str) -> (String, String) {
    (path.into(), message.into())
}

#[test]
fn a_slider_needs_a_number_in_its_range() {
    let s = spec(json!({"v": 11}), json!({"type": "slider", "stateKey": "v", "min": 0, "max": 10}));
    assert_eq!(refused(&s), at("root.stateKey", "Slider requires a numeric state key within min and max"));
    let s = spec(json!({"v": 1}), json!({"type": "slider", "stateKey": "v", "min": 0, "max": 10, "step": 3}));
    assert_eq!(refused(&s), at("root.step", "Slider step must be positive and divide the range evenly"));
}

#[test]
fn selection_controls_need_their_state_types() {
    let s = spec(
        json!({"tab": -1}),
        json!({"type": "tabBar", "stateKey": "tab", "items": [{"label": "A", "icon": "home"}, {"label": "B", "icon": "home"}]}),
    );
    assert_eq!(refused(&s), at("root.stateKey", "Selection requires a nonnegative integer state key"));
    let s = spec(json!({"d": "2023-02-29"}), json!({"type": "datePicker", "stateKey": "d"}));
    assert_eq!(refused(&s), at("root.stateKey", "Date picker requires a YYYY-MM-DD state key in 1900..2100"));
    let options = json!([{"value": "a", "label": "A"}, {"value": "a", "label": "B"}]);
    let s = spec(json!({"r": "a"}), json!({"type": "radioGroup", "stateKey": "r", "options": options}));
    assert_eq!(refused(&s), at("root.options[1].value", "Duplicate radio option value"));
}

#[test]
fn a_modal_open_key_must_hold_a_boolean() {
    let s = spec(
        json!({"open": "yes"}),
        json!({"type": "dialog", "title": "T", "openWhen": {"key": "open", "equals": true}, "confirm": {"label": "OK"}}),
    );
    assert_eq!(refused(&s), at("root.openWhen.key", "Dialog requires a boolean state key"));
}

#[test]
fn state_actions_need_their_types() {
    let button = |action: Value| json!({"type": "button", "label": "Go", "onTap": [action]});
    let s = spec(json!({"n": "x"}), button(json!({"type": "increment", "key": "n"})));
    assert_eq!(refused(&s), at("root.onTap[0].key", "Increment requires a numeric state key"));
    let s = spec(
        json!({"on": true}),
        column(json!([{"type": "switch", "stateKey": "on"}, button(json!({"type": "setState", "key": "on", "value": 1}))])),
    );
    assert_eq!(
        refused(&s),
        at(
            "root.children[1].onTap[0].value",
            "setState value does not fit the control bound to \"on\": Toggle control requires a boolean state key"
        )
    );
}

#[test]
fn a_repeat_binds_keys_per_item() {
    let template = json!([
        {"type": "slider", "stateKey": "v_{item.id}", "min": 0, "max": 10},
        {"type": "button", "label": "Go", "onTap": [{"type": "setState", "key": "v_{item.id}", "value": 99}]}
    ]);
    let repeat = json!({"type": "column", "repeat": {"items": [{"id": 0}, {"id": 1}], "as": "item"}, "children": template});
    let s = spec(json!({"v_0": 1, "v_1": 2}), column(json!([repeat])));
    assert_eq!(
        refused(&s),
        at(
            "root.children[0].children[1].onTap[0].value",
            "setState value does not fit the control bound to \"v_0\": Slider requires a numeric state key within min and max (repeat item 0)"
        )
    );
}

#[test]
fn checks_fit_their_control_and_patterns_stay_portable() {
    let s = spec(json!({"on": false}), json!({"type": "switch", "stateKey": "on", "checks": [{"min": 1, "message": "m"}]}));
    assert_eq!(refused(&s), at("root.checks[0].min", "Check min does not fit switch"));
    let field = |pattern: &str| json!({"type": "textField", "stateKey": "t", "checks": [{"pattern": pattern, "message": "m"}]});
    for (pattern, message) in [
        ("(?=a)b", "Lookahead is not supported"),
        ("(a+)+", "Repeated group contains repetition or alternation"),
        ("a+b+c+", "pattern has too many variable quantifiers (max 2)"),
        ("a{2,1}", "Quantifier minimum exceeds maximum"),
        ("[z-a]", "Character class range is reversed"),
        ("\\bword", "Word boundaries are not supported"),
    ] {
        assert_eq!(refused(&spec(json!({"t": ""}), field(pattern))), at("root.checks[0].pattern", message), "{pattern}");
    }
    let s =
        spec(json!({"t": ""}), json!({"type": "button", "label": "Go", "onTap": [{"type": "emit", "name": "go", "requireValid": ["t"]}]}));
    assert_eq!(refused(&s), at("root.onTap[0]", "Validity key must be declared state with at least one check"));
}

#[test]
fn well_typed_bindings_and_portable_patterns_pass() {
    let s = spec(
        json!({"v": 5, "on": true, "t": "ab", "d": "2024-02-29", "open": false}),
        column(json!([
            {"type": "slider", "stateKey": "v", "min": 0, "max": 10, "step": 1},
            {"type": "switch", "stateKey": "on"},
            {"type": "textField", "stateKey": "t", "checks": [{"pattern": "[a-z]{1,8}(?:-[0-9]{2})?", "message": "m"}, {"minLength": 1, "message": "m"}]},
            {"type": "datePicker", "stateKey": "d"},
            {"type": "dialog", "title": "T", "openWhen": {"key": "open", "equals": true}, "confirm": {"label": "OK"}},
            {"type": "button", "label": "Go", "onTap": [{"type": "setState", "key": "v", "value": 7}, {"type": "emit", "name": "go", "requireValid": ["t"]}]}
        ])),
    );
    assert_eq!(check(&s), Ok(()));
}
