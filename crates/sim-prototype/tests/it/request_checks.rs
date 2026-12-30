//! The action checks: generated values, data actions, requests, reserved test tags, storage keys,
//! auth calls and scroll targets, with AutoMobile's paths and wording (`prototypeRequest.ts`,
//! `prototypeDataActions.ts`, `prototypeGeneratedBindings.ts`, `prototypeStorage.ts`).

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(mut on_tap: Value) -> Value {
    // An empty handler list is itself invalid; tests that need none get a harmless action.
    if on_tap.as_array().is_some_and(Vec::is_empty) {
        on_tap = json!([{"type": "emit", "name": "noop"}]);
    }
    json!({"id": "t", "window": {"placement": {"type": "fullscreen"}}, "data": {"feed": [], "note": "x"},
        "state": {"s": ""}, "root": {"type": "button", "label": "Go", "onTap": on_tap}})
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn pair(path: &str, message: &str) -> (String, String) {
    (path.to_owned(), message.to_owned())
}

fn request(fields: Value) -> Value {
    let mut action = json!({"type": "request", "url": "https://example.com/"});
    action.as_object_mut().expect("object").extend(fields.as_object().expect("object").clone());
    spec(json!([action]))
}

#[test]
fn request_urls_are_absolute_http_or_a_templated_http_prefix() {
    assert_eq!(
        refused(&request(json!({"url": "javascript:alert(1)"}))),
        pair("root.onTap[0].url", "A request url must be an absolute http or https URL")
    );
    assert_eq!(
        refused(&request(json!({"url": "https:///"}))),
        pair("root.onTap[0].url", "A request url must be an absolute http or https URL")
    );
    assert_eq!(
        refused(&request(json!({"url": "{base}/x"}))),
        pair("root.onTap[0].url", "A templated request url must start with a literal http:// or https://")
    );
    for ok in ["https://example.com/{state}", "HTTP://[::1]:8080/x", "https://user:pw@example.com"] {
        validate_value(&request(json!({"url": ok})), &ValidationOptions::default())
            .unwrap_or_else(|e| panic!("{ok}: {} {}", e.path, e.message));
    }
}

#[test]
fn request_bodies_belong_to_methods_that_carry_them() {
    let body = json!({"value": {"a": 1}});
    let message = "A GET or HEAD request cannot have a body";
    assert_eq!(refused(&request(json!({"body": body}))), pair("root.onTap[0].body", message));
    assert_eq!(refused(&request(json!({"method": "HEAD", "body": body}))), pair("root.onTap[0].body", message));
    assert!(validate_value(&request(json!({"method": "POST", "body": body})), &ValidationOptions::default()).is_ok());
}

#[test]
fn request_headers_refuse_forbidden_names_line_breaks_and_non_literals() {
    let header = |name: &str, value: Value| refused(&request(json!({"headers": {name: value}})));
    assert_eq!(header("Host", json!("x")), pair("root.onTap[0].headers.Host", "Forbidden request header"));
    assert_eq!(header("proxy-x", json!("x")), pair("root.onTap[0].headers[\"proxy-x\"]", "Forbidden request header"));
    assert_eq!(header("Bad Name", json!("x")), pair("root.onTap[0].headers[\"Bad Name\"]", "Invalid header name"));
    assert_eq!(header("X-A", json!("a\nb")), pair("root.onTap[0].headers[\"X-A\"]", "CR/LF in header value"));
    assert_eq!(header("X-A", json!({"value": "a\rb"})), pair("root.onTap[0].headers[\"X-A\"]", "CR/LF in header value"));
    assert_eq!(
        header("X-A", json!({"value": ["a"]})),
        pair("root.onTap[0].headers[\"X-A\"].value", "A header or query literal must be a string, number or boolean")
    );
    assert_eq!(
        refused(&request(json!({"headers": {"X-A": "1", "x-a": "2"}}))),
        pair("root.onTap[0].headers[\"x-a\"]", "Duplicate header name (names are case-insensitive)")
    );
    // A query value may hold a line break: only headers are lines on the wire.
    assert!(validate_value(&request(json!({"query": {"q": "a\nb"}})), &ValidationOptions::default()).is_ok());
}

#[test]
fn request_into_and_append_name_data_members() {
    let into = |into: &str| refused(&request(json!({"into": into})));
    let wording = "request into is /data/<RFC 6901 pointer> and addresses a member of data";
    assert_eq!(into("/state/x"), pair("root.onTap[0].into", wording));
    assert_eq!(
        into("/data/feed/0"),
        pair("root.onTap[0].into", "request into must name an object member, not an array element, so into__meta can be written beside it")
    );
    let append = |into: &str, to: &str| refused(&request(json!({"into": into, "append": {"from": "/items", "to": to}})));
    assert_eq!(append("/data/page", "/data/page/items"), pair("root.onTap[0].append.to", "append.to must not overlap into"));
    assert_eq!(append("/data/page", "/data/note"), pair("root.onTap[0].append.to", "append.to must name an array"));
    assert_eq!(append("/data/page", "/elsewhere"), pair("root.onTap[0].append.to", wording));
    assert!(
        validate_value(
            &request(json!({"into": "/data/page", "append": {"from": "/items", "to": "/data/feed"}})),
            &ValidationOptions::default()
        )
        .is_ok()
    );
}

#[test]
fn keyed_requests_need_into_and_an_array_target() {
    assert_eq!(
        refused(&request(json!({"into": "/data/note", "where": {"field": "id", "equals": {"value": 1}}, "member": "id"}))),
        pair("root.onTap[0].into", "Keyed request into target is not an array")
    );
}

#[test]
fn the_request_event_name_is_reserved_for_requests() {
    assert_eq!(
        refused(&spec(json!([{"type": "emit", "name": "prototype_request"}]))),
        pair("root.onTap[0].name", "The emit name prototype_request is reserved for request events")
    );
}

#[test]
fn data_actions_address_data_members_and_arrays() {
    let action = |action: Value| refused(&spec(json!([action])));
    assert_eq!(
        action(json!({"type": "setData", "path": "/datax/a", "value": {"value": 1}})),
        pair("root.onTap[0].path", "Data action paths are /data/<RFC 6901 pointer> and address a member of data")
    );
    assert_eq!(
        action(json!({"type": "prependData", "path": "/data/note", "value": {"value": 1}})),
        pair("root.onTap[0].path", "prependData target is not an array")
    );
    assert_eq!(
        action(json!({"type": "upsertData", "path": "/data/feed", "key": "/id", "value": {"value": {"id": null}}})),
        pair("root.onTap[0].value.value", "upsertData key pointer must be present and non-null in the literal value")
    );
    assert_eq!(
        action(json!({"type": "upsertData", "path": "/data/feed", "key": "/other", "value": {"object": {"id": {"value": 1}}}})),
        pair("root.onTap[0].key", "upsertData key pointer must start with an object value member, non-null when that member is a literal")
    );
    // A target the spec's data does not define is the device's to create.
    assert!(
        validate_value(&spec(json!([{"type": "appendData", "path": "/data/later", "value": {"value": 1}}])), &ValidationOptions::default())
            .is_ok()
    );
    assert!(
        validate_value(&spec(json!([{"type": "appendData", "path": "/data/feed", "value": {"value": 1}}])), &ValidationOptions::default())
            .is_ok()
    );
}

#[test]
fn last_generated_needs_an_earlier_generate_in_its_list() {
    let set = |value: Value| json!({"type": "setData", "path": "/data/note", "value": value});
    let unset = spec(json!([set(json!({"lastGenerated": true}))]));
    assert_eq!(refused(&unset), pair("root.onTap[0]", "lastGenerated_unset: no preceding generate in this action list"));
    let ordered = spec(json!([set(json!({"generate": "id"})), set(json!({"lastGenerated": true}))]));
    assert!(validate_value(&ordered, &ValidationOptions::default()).is_ok());
    let reversed = spec(json!([set(json!({"lastGenerated": true})), set(json!({"generate": "id"}))]));
    assert_eq!(refused(&reversed).0, "root.onTap[0]");
    // A follow-up inherits the scope of the request that dispatched it.
    let follow_up = json!({"type": "request", "url": "https://example.com/", "onSuccess": [set(json!({"lastGenerated": true}))]});
    assert!(validate_value(&spec(json!([set(json!({"generate": "id"})), follow_up.clone()])), &ValidationOptions::default()).is_ok());
    assert_eq!(
        refused(&spec(json!([follow_up]))),
        pair("root.onTap[0].onSuccess[0]", "lastGenerated_unset: no preceding generate in this action list")
    );
}

#[test]
fn a_platform_callback_does_not_inherit_last_generated() {
    let set = |value: Value| json!({"type": "setData", "path": "/data/note", "value": value});
    let copy = |field: &str, actions: Value| {
        let mut call = json!({"type": "platform", "call": "clipboard.copy", "args": {"text": {"value": "x"}}});
        call[field] = actions;
        let mut spec = spec(json!([set(json!({"generate": "id"})), call]));
        spec["requires"] = json!({"platform": ["clipboard"]});
        spec
    };
    for field in ["onSuccess", "onError"] {
        assert_eq!(
            refused(&copy(field, json!([set(json!({"lastGenerated": true}))]))),
            pair(&format!("root.onTap[1].{field}[0]"), "lastGenerated_unset: no preceding generate in this action list")
        );
        // The callback's own generate sets it.
        let own = copy(field, json!([set(json!({"generate": "id"})), set(json!({"lastGenerated": true}))]));
        assert!(validate_value(&own, &ValidationOptions::default()).is_ok());
    }
}

#[test]
fn the_automobile_test_tag_namespace_is_reserved() {
    let mut spec = spec(json!([]));
    spec["root"]["testTag"] = json!("automobile-x");
    assert_eq!(refused(&spec), pair("root.testTag", "testTag values starting with automobile- are reserved for host controls"));
}

#[test]
fn storage_keys_are_declared_unique_and_within_the_byte_limit() {
    let with = |keys: Value, extra: Value| {
        let mut spec = spec(json!([]));
        spec["storage"] = json!({"version": 1, "keys": keys});
        spec.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        spec
    };
    assert_eq!(
        refused(&with(json!(["state:missing"]), json!({}))),
        pair("storage.keys[0]", "Storage key state:missing is not declared in state")
    );
    assert_eq!(
        refused(&with(json!(["data:/feed", "data:/feed/x"]), json!({}))),
        pair("storage.keys[1]", "Storage key data:/feed/x overlaps storage.keys[0]; list a data pointer once, or list its parent only")
    );
    assert_eq!(refused(&with(json!(["stack:nav"]), json!({}))), pair("storage.keys[0]", "Unknown storage stack"));
    assert_eq!(
        refused(&with(json!(["state:s"]), json!({"state": {"s": "x".repeat(262_144)}}))),
        pair("storage.keys", "Storage byte limit exceeded")
    );
    assert!(validate_value(&with(json!(["state:s", "data:/feed"]), json!({})), &ValidationOptions::default()).is_ok());
}

#[test]
fn auth_calls_need_the_root_auth_block() {
    let mut spec =
        spec(json!([{"type": "platform", "call": "auth.signIn", "args": {"style": {"value": "chooser"}}, "into": "/data/session"}]));
    spec["requires"] = json!({"platform": ["auth"]});
    assert_eq!(refused(&spec), pair("root.onTap[0].call", "auth.signIn requires a root auth block"));
}

#[test]
fn hostile_actions_stay_linear_and_never_panic() {
    // Many actions, long header names and values, and deeply nested literals and follow-ups.
    let mut nested = json!(1);
    for _ in 0..100 {
        nested = json!([nested]);
    }
    let mut actions = vec![json!({"type": "setData", "path": "/data/note", "value": {"value": nested}})];
    let headers: serde_json::Map<String, Value> =
        (0..200).map(|i| (format!("X-{i}-{}", "n".repeat(500)), json!("v".repeat(1000)))).collect();
    for _ in 0..60 {
        actions.push(json!({"type": "request", "url": "https://example.com/", "headers": headers.clone()}));
    }
    let mut follow_up = json!({"type": "setData", "path": "/data/note", "value": {"value": 1}});
    for _ in 0..8 {
        follow_up = json!({"type": "request", "url": "https://example.com/", "onSuccess": [follow_up.clone()], "onError": [follow_up]});
    }
    actions.push(follow_up);
    let started = std::time::Instant::now();
    let _ = validate_value(&spec(Value::Array(actions)), &ValidationOptions::default());
    // 30 s for the original 300 actions: the bound scales with the 60 kept.
    assert!(started.elapsed().as_secs() < 6, "validation took {:?}", started.elapsed());
}
