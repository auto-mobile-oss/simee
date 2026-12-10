//! Motion and choreography checks with AutoMobile's paths and wording: a zoomable image cannot
//! have `onDoubleTap`, `press` needs a pressable node, and stagger plus transition delays stay
//! within 600 ms (`prototypeMotionV2.ts`, `prototypeMotionV3.ts`, `prototypeChoreography.ts`).

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(root: Value) -> Value {
    json!({"id": "motion", "window": {"placement": {"type": "fullscreen"}}, "state": {"show": true}, "root": root})
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn accepted(spec: &Value) {
    if let Err(e) = validate_value(spec, &ValidationOptions::default()) {
        panic!("refused at {}: {}", e.path, e.message);
    }
}

fn pair(path: &str, message: &str) -> (String, String) {
    (path.to_owned(), message.to_owned())
}

fn row(delay: Option<u32>) -> Value {
    let mut row = json!({"type": "text", "text": "Row", "visibleWhen": {"key": "show", "equals": true}});
    if let Some(delay) = delay {
        row["transition"] = json!({"type": "fade", "delayMs": delay});
    }
    row
}

fn staggered(stagger: Value, children: Vec<Value>) -> Value {
    spec(json!({"type": "column", "stagger": stagger, "children": children}))
}

#[test]
fn a_zoomable_image_cannot_have_a_double_tap() {
    let image = |extra: Value| {
        let mut image = json!({"type": "image", "asset": "photo", "zoomable": {"maxScale": 2}});
        image.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        spec(image)
    };
    let double_tap = json!({"onDoubleTap": [{"type": "emit", "name": "like"}]});
    assert_eq!(refused(&image(double_tap)), pair("root.zoomable", "A zoomable image cannot also have onDoubleTap"));
    accepted(&image(json!({})));
    // Neighbor: a plain image keeps its double tap.
    accepted(&spec(json!({"type": "image", "asset": "photo", "onDoubleTap": [{"type": "emit", "name": "like"}]})));
}

#[test]
fn press_needs_a_pressable_node() {
    let refusal = pair("root.press", "press requires a pressable node");
    assert_eq!(refused(&spec(json!({"type": "text", "text": "Hi", "press": {"alpha": 0.7}}))), refusal);
    // Any of the three gestures makes a node pressable.
    for gesture in ["onTap", "onLongPress", "onDoubleTap"] {
        accepted(&spec(json!({"type": "text", "text": "Hi", "press": {"alpha": 0.7}, gesture: [{"type": "emit", "name": "go"}]})));
    }
    accepted(&spec(json!({"type": "button", "label": "Go", "press": {"alpha": 0.7}})));
    accepted(&spec(json!({"type": "text", "text": "Hi", "press": {"alpha": 0.7}, "onTap": [{"type": "emit", "name": "go"}]})));
}

#[test]
fn motion_checks_run_in_automobile_order() {
    // Press comes before the double tap rule, which comes before the choreography limit.
    let root = json!({
        "type": "image", "asset": "photo", "press": {"alpha": 0.7}, "zoomable": {"maxScale": 2},
        "onDoubleTap": [{"type": "emit", "name": "like"}]
    });
    assert_eq!(refused(&spec(root)), pair("root.zoomable", "A zoomable image cannot also have onDoubleTap"));
}

#[test]
fn stagger_and_transition_delays_stay_within_600_ms() {
    let message = "Stagger and transition delays add up to more than 600 ms";
    let rows = |delays: &[Option<u32>]| delays.iter().map(|d| row(*d)).collect::<Vec<_>>();
    // Seven rows at 100 ms: the last waits exactly 600 ms.
    accepted(&staggered(json!({"ms": 100}), rows(&[None; 7])));
    assert_eq!(refused(&staggered(json!({"ms": 100}), rows(&[None; 8]))), pair("root.stagger", message));
    // The child's own delay adds to its rank.
    accepted(&staggered(json!({"ms": 100}), rows(&[Some(100), None, None, None, None, None, None][..])));
    assert_eq!(
        refused(&staggered(json!({"ms": 100}), rows(&[None, None, None, None, None, None, Some(1)]))),
        pair("root.stagger", message)
    );
    // Reverse order starts the wait at the first row, centered order at both ends.
    assert_eq!(refused(&staggered(json!({"ms": 100, "order": "reverse"}), rows(&[None; 8]))), pair("root.stagger", message));
    accepted(&staggered(json!({"ms": 100, "order": "center"}), rows(&[None; 13])));
    assert_eq!(refused(&staggered(json!({"ms": 100, "order": "center"}), rows(&[None; 15]))), pair("root.stagger", message));
    // Only children with `visibleWhen` take part.
    let mut plain = rows(&[None; 7]);
    plain.extend((0..20).map(|_| json!({"type": "text", "text": "Static"})));
    accepted(&staggered(json!({"ms": 100}), plain));
}

#[test]
fn a_literal_repeat_multiplies_the_staggered_children() {
    let message = "Stagger and transition delays add up to more than 600 ms";
    let repeated = |items: usize| {
        spec(json!({
            "type": "column", "stagger": {"ms": 100},
            "repeat": {"as": "item", "items": (0..items).map(|n| json!({"n": n})).collect::<Vec<_>>()},
            "children": [row(None)]
        }))
    };
    accepted(&repeated(7));
    assert_eq!(refused(&repeated(8)), pair("root.stagger", message));
}

#[test]
fn a_huge_literal_repeat_is_refused_once() {
    // Hostile input: a literal repeat at the item limit with a long stagger is one refusal.
    let items: Vec<Value> = (0..1000).map(|n| json!({"n": n})).collect();
    let root = spec(json!({
        "type": "column", "stagger": {"ms": 600},
        "repeat": {"as": "item", "items": items},
        "children": [row(None), row(Some(600))]
    }));
    let (path, _) = refused(&root);
    assert!(path == "root.stagger" || path.starts_with("root.repeat"), "{path}");
}
