//! Shared elements (`sharedKey`, `shared`), glass shared groups and zoom sources, with
//! AutoMobile's paths and wording (`prototypeSharedElement.ts`, `prototypeStackTransitions.ts`).

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(root: Value) -> Value {
    json!({"id": "shared", "window": {"placement": {"type": "fullscreen"}}, "state": {"open": true}, "root": root})
}

fn column(children: Value) -> Value {
    spec(json!({"type": "column", "children": children}))
}

fn hero(shared: Value, open: bool) -> Value {
    let mut node = json!({"type": "text", "text": "Hero", "visibleWhen": {"key": "open", "equals": open}});
    if shared.is_string() {
        node["sharedKey"] = shared;
    } else {
        node["shared"] = shared;
    }
    node
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn pair(path: &str, message: &str) -> (String, String) {
    (path.to_owned(), message.to_owned())
}

#[test]
fn a_shared_key_pairs_exactly_two_visible_nodes() {
    assert_eq!(
        refused(&column(json!([hero(json!("hero"), true)]))),
        pair("root.children[0].sharedKey", "sharedKey \"hero\" must be used by exactly two nodes")
    );
    assert_eq!(
        refused(&column(json!([hero(json!("hero"), true), hero(json!("hero"), false), hero(json!("hero"), true)]))),
        pair("root.children[2].sharedKey", "sharedKey \"hero\" must be used by exactly two nodes")
    );
    assert_eq!(
        refused(&column(json!([{"type": "text", "text": "Hero", "sharedKey": "hero"}]))),
        pair("root.children[0].sharedKey", "sharedKey requires visibleWhen on the same node")
    );
    assert!(validate_value(&column(json!([hero(json!("hero"), true), hero(json!("hero"), false)])), &ValidationOptions::default()).is_ok());
}

#[test]
fn shared_v2_pairs_agree_and_stay_on_one_side_of_a_sheet() {
    let a = hero(json!({"key": "hero", "as": "element"}), true);
    let b = hero(json!({"key": "hero", "as": "bounds"}), false);
    assert_eq!(refused(&column(json!([a, b]))), pair("root.children[1].shared.key", "shared pair must use the same as value"));
    let mut both = hero(json!({"key": "hero", "as": "bounds"}), true);
    both["sharedKey"] = json!("hero");
    assert_eq!(refused(&column(json!([both]))), pair("root.children[0].shared", "shared and sharedKey cannot both be set"));
    let sheet = json!({"type": "dialog", "openWhen": {"key": "open", "equals": true}, "title": "T", "confirm": {"label": "OK"}, "child": hero(json!({"key": "hero", "as": "bounds"}), true)});
    assert_eq!(
        refused(&column(json!([hero(json!({"key": "hero", "as": "bounds"}), false), sheet]))),
        pair("root.children[1].child.shared.key", "shared pair cannot cross a dialog or bottomSheet boundary")
    );
}

#[test]
fn repeat_templates_bind_shared_keys_from_repeat_key() {
    let repeat = |key: Value, item_key: &str| {
        json!({"type": "column", "repeat": {"items": [{"id": "one"}, {"id": "two"}], "as": "story", "key": item_key},
            "children": [hero(key, true)]})
    };
    assert_eq!(
        refused(&column(json!([repeat(json!("hero"), "id")]))),
        pair("root.children[0].children[0].sharedKey", "sharedKey is not allowed inside repeat templates")
    );
    assert_eq!(
        refused(&column(json!([repeat(json!({"key": "story-{index}", "as": "bounds"}), "id")]))),
        pair("root.children[0].children[0].shared.key", "shared key template must reference only repeat.key")
    );
    assert_eq!(
        refused(&column(json!([repeat(json!({"key": "hero", "as": "bounds"}), "id")]))),
        pair("root.children[0].children[0].shared.key", "shared key inside repeat requires a key template")
    );
    assert_eq!(
        refused(&column(json!([hero(json!({"key": "story-{story.id}", "as": "bounds"}), true)]))),
        pair("root.children[0].shared.key", "shared key template requires repeat.key")
    );
    let pairs = json!([
        repeat(json!({"key": "story-{story.id}", "as": "bounds"}), "id"),
        hero(json!({"key": "story-one", "as": "bounds"}), false),
        hero(json!({"key": "story-two", "as": "bounds"}), false)
    ]);
    assert!(validate_value(&column(pairs), &ValidationOptions::default()).is_ok());
}

#[test]
fn glass_shared_keys_are_unique_per_group() {
    let glass = json!({"type": "text", "text": "Glass", "style": {"surface": "glass"}, "shared": {"key": "a", "as": "bounds"}});
    let row = spec(json!({"type": "row", "ios": {"glassGroup": {"spacing": 8}}, "children": [glass.clone(), glass]}));
    assert_eq!(refused(&row), pair("root.children[1].shared.key", "shared key \"a\" must be unique within its glassGroup"));
}

#[test]
fn zoom_sources_resolve_to_one_shared_node_in_the_stack() {
    let nav = |home: Value| {
        spec(
            json!({"type": "stack", "id": "nav", "start": "home", "screens": {"home": home, "detail": {"type": "text", "text": "Detail"}}}),
        )
    };
    let zoom = |source: Value| json!({"type": "push", "stack": "nav", "screen": "detail", "transition": "zoom", "source": source});
    let missing = nav(json!({"type": "text", "text": "Home", "onTap": [zoom(json!("hero"))]}));
    assert_eq!(
        refused(&missing),
        pair("root.screens[\"home\"].onTap[0].source", "zoom requires source to resolve to exactly one sharedKey node")
    );
    let found = nav(json!({"type": "text", "text": "Home", "sharedKey": "hero", "onTap": [zoom(json!("hero"))]}));
    assert!(validate_value(&found, &ValidationOptions::default()).is_ok());
}
