//! The repeat checks (`repeatErrors` in AutoMobile's `prototypeRepeat.ts`) and the `derive`
//! checks (`prototypeDerivedValidation.ts`), with AutoMobile's paths and wording: placeholders
//! against every item, bound state keys, nesting, sources, identity keys, substituted text and
//! the expanded budgets; derived reads, fractions, derived sources and name collisions.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(extra: Value, root: Value) -> Value {
    let mut spec = json!({"id": "a", "window": {"placement": {"type": "fullscreen"}}, "root": root});
    for (key, value) in extra.as_object().expect("object") {
        spec[key] = value.clone();
    }
    spec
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

fn repeat(items: Value, children: Value) -> Value {
    json!({"type": "column", "repeat": {"items": items, "as": "item"}, "children": children})
}

#[test]
fn a_placeholder_names_a_field_every_item_has() {
    let s = spec(json!({}), repeat(json!([{"label": "a"}, {"name": "b"}]), json!([{"type": "text", "text": "{item.label}"}])));
    assert_eq!(refused(&s), at("root.children[0].text", "Unknown repeat field \"label\""));
    let s = spec(
        json!({}),
        repeat(json!([{"id": "a"}]), json!([{"type": "text", "text": "x", "onTap": [{"type": "emit", "name": "{item.zzz}"}]}])),
    );
    assert_eq!(refused(&s), at("root.children[0].onTap[0].name", "Unknown repeat field \"zzz\""));
}

#[test]
fn bindings_outside_a_template_are_refused() {
    let s = spec(
        json!({}),
        json!({"type": "text", "text": "x", "onTap": [{"type": "emit", "name": "n", "context": {"row": {"index": true}}}]}),
    );
    assert_eq!(refused(&s), at("root.onTap[0].context.row", "Emit item/index binding outside a repeat template"));
    let s = spec(json!({}), json!({"type": "column", "children": [{"type": "text", "text": "{outerIndex}"}]}));
    assert_eq!(refused(&s), at("root.children[0].text", "{outerIndex} outside an inner repeat template"));
}

#[test]
fn a_bound_state_key_must_be_a_literal_key_for_every_item() {
    let s = spec(
        json!({"state": {"liked_a": false}}),
        repeat(
            json!([{"id": "a"}, {"id": "b-c"}]),
            json!([{"type": "text", "text": "Like", "onTap": [{"type": "toggle", "key": "liked_{item.id}"}]}]),
        ),
    );
    assert_eq!(refused(&s), at("root.repeat.items[1]", "Bound state key \"liked_b-c\" is invalid"));
}

#[test]
fn nesting_is_one_level_through_a_field() {
    let inner = |items: Value| json!({"type": "column", "repeat": {"items": items, "as": "line"}, "children": []});
    let s = spec(json!({}), repeat(json!([{"id": "a"}]), json!([inner(json!([{"x": 1}]))])));
    assert_eq!(refused(&s), at("root.children[0].repeat", "Nested repeat is not supported"));
    let s = spec(json!({}), repeat(json!([{"id": "a"}]), json!([inner(json!({"field": "lines"}))])));
    assert_eq!(refused(&s), at("root.children[0].repeat.items.field", "Unknown repeat field \"lines\""));
    let s = spec(json!({}), inner(json!({"field": "lines"})));
    assert_eq!(refused(&s), at("root.repeat.items.field", "Repeat field source requires an outer repeat template"));
    let s = spec(json!({}), repeat(json!([{"id": "a"}]), json!([{"type": "pager", "id": "p", "children": [{"type": "spacer"}]}])));
    assert_eq!(refused(&s), at("root.children[0]", "Pager cannot appear inside a repeat template"));
}

#[test]
fn a_repeat_key_names_a_unique_field() {
    let keyed = |items: Value, key: &str| json!({"type": "column", "repeat": {"items": items, "as": "item", "key": key}, "children": []});
    let s = spec(json!({}), keyed(json!([{"id": 7}, {"id": 7}]), "id"));
    assert_eq!(refused(&s), at("root.repeat.key", "Duplicate repeat key \"7\" (items 0 and 1)"));
    let s = spec(json!({}), keyed(json!([{"id": 7}]), "missing"));
    assert_eq!(refused(&s), at("root.repeat.key", "Unknown repeat field \"missing\""));
}

#[test]
fn the_expanded_tree_fits_the_effect_budget() {
    let items: Vec<Value> = (0..17).map(|i| json!({"id": i})).collect();
    let effects = json!({"effects": [{"type": "noise"}, {"type": "noise"}, {"type": "noise"}, {"type": "noise"}]});
    let s = spec(json!({}), repeat(json!(items), json!([{"type": "text", "text": "t", "style": effects}])));
    assert_eq!(refused(&s), at("root.repeat", "Expanded effect limit exceeded"));
}

#[test]
fn derived_reads_name_a_declared_value() {
    let s = spec(
        json!({"derive": {"n": {"of": {"value": 1}, "format": {"number": {}}}}}),
        json!({"type": "text", "text": "{derived:missing}"}),
    );
    assert_eq!(refused(&s), at("root.text", "Unknown derived value \"missing\""));
    let s = spec(
        json!({"derive": {"n": {"of": {"value": 1}, "format": {"number": {"minFraction": 3, "maxFraction": 2}}}}}),
        json!({"type": "text", "text": "x"}),
    );
    assert_eq!(refused(&s), at("derive.n.format.number.minFraction", "minFraction cannot exceed maxFraction"));
}

#[test]
fn a_repeat_derive_name_may_not_shadow_an_item_field() {
    let s = spec(
        json!({}),
        json!({"type": "column", "repeat": {"items": [{"createdAt": "2026-01-05"}], "as": "item",
            "derive": {"createdAt": {"of": {"item": "createdAt"}, "format": {"date": {}}}}}, "children": []}),
    );
    assert_eq!(refused(&s), at("root.repeat.derive.createdAt", "Derived name collides with an item field"));
}

#[test]
fn a_derived_source_repeats_its_computed_rows() {
    let derived = |text: &str| {
        spec(
            json!({"data": {"rows": [{"id": "a", "name": {"nested": 2}}, {"id": "b", "name": "B"}]},
                "derive": {"rows": {"collection": {"of": {"data": "/rows"}, "where": [{"field": "id", "op": "neq", "value": {"value": "z"}}]}}}}),
            json!({"type": "column", "repeat": {"items": {"derived": "rows"}, "as": "row"}, "children": [{"type": "text", "text": text}]}),
        )
    };
    // Rows are projected: an object member is not a field.
    assert_eq!(refused(&derived("{row.name}")), at("root.children[0].text", "Unknown repeat field \"name\""));
    assert_eq!(check(&derived("{row.id}")), Ok(()));
}

#[test]
fn keys_bound_from_derived_rows_are_type_checked_per_row() {
    let s = spec(
        json!({"data": {"rows": [{"id": "a"}, {"id": "b"}]}, "state": {"on_a": false, "on_b": 3},
            "derive": {"rows": {"collection": {"of": {"data": "/rows"}}}}}),
        json!({"type": "column", "repeat": {"items": {"derived": "rows"}, "as": "row"},
            "children": [{"type": "switch", "label": "x", "stateKey": "on_{row.id}"}]}),
    );
    let literal = spec(
        json!({"state": {"on_a": false, "on_b": 3}}),
        json!({"type": "column", "repeat": {"items": [{"id": "a"}, {"id": "b"}], "as": "row"},
            "children": [{"type": "switch", "label": "x", "stateKey": "on_{row.id}"}]}),
    );
    // The derived source fails exactly as the literal rows do.
    assert_eq!(check(&s), Err(refused(&literal)));
}

#[test]
fn a_sound_repeat_is_accepted() {
    let s = spec(
        json!({"state": {"liked_a": false, "liked_b": true}}),
        json!({"type": "column", "repeat": {"items": [{"id": "a"}, {"id": "b"}], "as": "item", "key": "id"},
            "children": [{"type": "text", "text": "{item.id} {index}", "onTap": [{"type": "toggle", "key": "liked_{item.id}"}]}]}),
    );
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn a_two_thousand_row_list_validates_quickly() {
    // Each instance scope holds only its own row: a whole-scope copy per instance made this
    // quadratic (about 2000^2 row copies).
    let rows: Vec<Value> = (0..2000).map(|i| json!({"id": i, "title": format!("Row {i}"), "detail": "x".repeat(32)})).collect();
    let s = spec(
        json!({"data": {"rows": rows}}),
        json!({
            "type": "list",
            "repeat": {"items": {"path": "/rows"}, "as": "row", "key": "id"},
            "children": [{"type": "column", "children": [
                {"type": "text", "text": "{row.title}"},
                {"type": "text", "text": "{row.detail}"}
            ]}]
        }),
    );
    let started = std::time::Instant::now();
    assert_eq!(check(&s), Ok(()));
    let elapsed = started.elapsed();
    eprintln!("2000-row list validated in {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(2), "2000-row list took {elapsed:?}");
}
