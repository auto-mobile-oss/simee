//! The contract walk's object and table rules: style polish, motion tokens, keyframe tracks, the
//! `strings` tables and unique arrays, with AutoMobile's paths and wording.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(root: Value) -> Value {
    json!({"id": "walk", "window": {"placement": {"type": "fullscreen"}}, "state": {"liked": false}, "root": root})
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn accepted(spec: &Value) {
    if let Err(e) = validate_value(spec, &ValidationOptions::default()) {
        panic!("accepted: {} {}", e.path, e.message);
    }
}

fn keyframes(tracks: Value) -> Value {
    spec(json!({"type": "icon", "name": "favorite", "keyframes": {"trigger": {"key": "liked"}, "durationMs": 600, "tracks": tracks}}))
}

#[test]
fn keyframe_tracks_check_fractions_rest_values_and_ranges_in_name_order() {
    let (path, message) = refused(&keyframes(json!({"scale": [[0, 1.1], [1, 1]]})));
    assert_eq!((path.as_str(), message.as_str()), ("root.keyframes.tracks.scale", "First and last values must equal rest value 1"));
    let (path, message) = refused(&keyframes(json!({"offsetX": {"points": [[0, 0], [0.5, 2], [0.5, 1], [1, 0]]}})));
    assert_eq!((path.as_str(), message.as_str()), ("root.keyframes.tracks.offsetX", "Fractions must increase strictly from 0 to 1"));
    let (path, message) = refused(&keyframes(json!({"alpha": [[0, 1], [0.5, 1.1], [1, 1]]})));
    assert_eq!(
        (path.as_str(), message.as_str()),
        ("root.keyframes.tracks.alpha", "alpha must be in 0..1 and scale values must be positive")
    );
    // Sorted by name: alpha is reported before scale.
    let (path, _) = refused(&keyframes(json!({"scale": [[0, 2], [1, 1]], "alpha": [[0, 0], [1, 1]]})));
    assert_eq!(path, "root.keyframes.tracks.alpha");
    accepted(&keyframes(json!({"scale": [[0, 1], [0.5, 1.3], [1, 1]], "rotation": [[0, 0], [1, 0]]})));
}

#[test]
fn tempo_cannot_be_combined_with_duration_or_easing() {
    let (path, message) = refused(&spec(json!({"type": "text", "text": "Hi", "animate": {"tempo": "fast", "easing": "linear"}})));
    assert_eq!((path.as_str(), message.as_str()), ("root.animate.tempo", "tempo cannot be combined with durationMs or easing"));
    accepted(&spec(json!({"type": "text", "text": "Hi", "animate": {"tempo": "fast"}})));
}

#[test]
fn style_polish_object_rules() {
    let box_with = |style: Value| spec(json!({"type": "box", "children": [], "style": style}));
    let (path, message) = refused(&box_with(json!({"shadows": [{"color": "#000000", "radius": 20}], "shadowColor": "#000000"})));
    assert_eq!((path.as_str(), message.as_str()), ("root.style.shadows", "shadows cannot be combined with elevation or shadowColor"));
    let (path, message) = refused(&spec(json!({"type": "scroll", "fadeEdges": {}, "child": {"type": "text", "text": "x"}})));
    assert_eq!((path.as_str(), message.as_str()), ("root.fadeEdges", "At least one fade edge is required"));
    accepted(&box_with(json!({"shadows": [{"color": "#000000", "radius": 20}]})));
}

fn strings(tables: Value) -> Value {
    let mut s = spec(json!({"type": "text", "text": "{t:title|1}"}));
    s["strings"] = tables;
    s
}

#[test]
fn string_tables_are_checked_in_the_walk() {
    let cases = [
        (json!([]), "strings", "Expected string tables"),
        (json!({"en": {}}), "strings", "Missing default string table"),
        (json!({"default": {"title": "a"}, "en_US": {}}), "strings.en_US", "Invalid locale tag"),
        (json!({"default": {"title": "a"}, "EN": {}, "en": {}}), "strings.en", "Duplicate locale tag"),
        (json!({"default": 1}), "strings.default", "Expected string table"),
        (json!({"default": {"1bad": "a"}}), "strings.default.1bad", "Invalid string key"),
        (json!({"default": {"title": ""}}), "strings.default.title", "Invalid translation string"),
        (json!({"default": {"title": "{data:/x}"}}), "strings.default.title", "Forbidden translation placeholder"),
        (json!({"default": {"title": "{#} items"}}), "strings.default.title", "Forbidden translation placeholder"),
        (json!({"default": {"title": {"one": "a"}}}), "strings.default.title", "Invalid plural object"),
    ];
    for (tables, path, message) in cases {
        assert_eq!(refused(&strings(tables.clone())), (path.to_owned(), message.to_owned()), "{tables}");
    }
    accepted(&strings(json!({"default": {"title": {"one": "{#} item", "other": "{#} items"}}, "en-US": {"title": "Title"}})));
}

#[test]
fn unique_arrays_compare_numbers_by_value() {
    let sheet = |detents: Value| {
        let mut s = spec(
            json!({"type": "bottomSheet", "child": {"type": "spacer"}, "openWhen": {"key": "open", "equals": true}, "detents": detents}),
        );
        s["state"] = json!({"open": true});
        s
    };
    let text = r#"{"id":"walk","window":{"placement":{"type":"fullscreen"}},"state":{"open":true},"root":{"type":"bottomSheet","child":{"type":"spacer"},"openWhen":{"key":"open","equals":true},"detents":[{"dp":240},{"dp":240.0}]}}"#;
    let e = simee_prototype::validate_spec(text, &ValidationOptions::default()).expect_err("refused");
    assert_eq!((e.path.as_str(), e.message.as_str()), ("root.detents[1]", "Duplicate array value"));
    accepted(&sheet(json!([{"dp": 240}, {"dp": 320}])));
}
