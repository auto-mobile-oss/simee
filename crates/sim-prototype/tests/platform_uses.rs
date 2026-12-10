//! Platform uses beyond calls (AutoMobile's `prototypePlatformError` after the root blocks):
//! `platform.on` handlers, `{platform}` reads and comparisons, `{event}` scope, the per-module
//! call rules (commerce catalog, camera previews, webView nodes) and reserved emit names, with
//! AutoMobile's paths and wording.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(platform: &[&str], extra: Value, root: Value) -> Value {
    let mut spec = json!({
        "id": "uses",
        "window": {"placement": {"type": "fullscreen"}},
        "requires": {"platform": platform},
        "root": root,
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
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

fn err(path: &str, message: &str) -> (String, String) {
    (path.into(), message.into())
}

fn shown_when(pointer: &str) -> Value {
    json!({"type": "text", "text": "Hi", "visibleWhen": {"platform": pointer, "equals": true}})
}

fn handler(event: &str) -> Value {
    json!({"platform": {"on": {event: [{"type": "emit", "name": "seen"}]}}})
}

fn tap(action: Value) -> Value {
    json!({"type": "button", "label": "Go", "onTap": [action]})
}

#[test]
fn a_handler_names_a_known_event_of_a_declared_module() {
    let s = spec(&["test"], handler("test.bogus"), json!({"type": "spacer"}));
    assert_eq!(refused(&s), err("platform.on[\"test.bogus\"]", "Unknown platform event"));
    let s = spec(&["test"], handler("nodot"), json!({"type": "spacer"}));
    assert_eq!(refused(&s), err("platform.on[\"nodot\"]", "Unknown platform event"));
    let s = spec(&["haptics"], handler("test.tick"), json!({"type": "spacer"}));
    assert_eq!(refused(&s), err("platform.on[\"test.tick\"]", "Platform module test is not declared in requires.platform"));
    let s = spec(&["test"], handler("test.tick"), json!({"type": "spacer"}));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn a_sensor_handler_and_read_need_the_sensor_in_the_block() {
    let block = json!({"sensors": {"orientation": {"rateHz": 10}}});
    let mut extra = handler("sensors.shake");
    extra["sensors"] = block["sensors"].clone();
    let s = spec(&["sensors"], extra, json!({"type": "spacer"}));
    assert_eq!(refused(&s), err("platform.on[\"sensors.shake\"]", "Sensor shake is not declared in the sensors block"));
    let s = spec(&["sensors"], block.clone(), shown_when("/sensors/proximityNear"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Sensor proximity is not declared in the sensors block"));
    let s = spec(&["sensors"], block, json!({"type": "text", "text": "Heading {platform:/sensors/headingDeg}"}));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn a_read_names_a_known_declared_module_and_one_of_its_keys() {
    let s = spec(&["device"], json!({}), shown_when("/nothing/os"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Unknown platform module nothing"));
    let s = spec(&["haptics"], json!({}), shown_when("/device/os"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Platform module device is not declared in requires.platform"));
    for pointer in ["/device/sizeClass", "/device/os/major", "/device"] {
        let s = spec(&["device"], json!({}), shown_when(pointer));
        assert_eq!(refused(&s), err("root.visibleWhen.platform", &format!("Unknown platform state {pointer}")));
    }
    // A placeholder read is reported at its text field.
    let s = spec(&["device"], json!({}), json!({"type": "text", "text": "On {platform:/device/nope}"}));
    assert_eq!(refused(&s), err("root.text", "Unknown platform state /device/nope"));
    // A module without a state table (the placeholder `test`) reads anything.
    let s = spec(&["test"], json!({}), shown_when("/test/any/depth"));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn realtime_media_and_notification_reads_name_their_declared_owner() {
    let channels = json!({"channels": {"chat": {"kind": "websocket", "url": "wss://chat.example.com/"}}});
    let s = spec(&["realtime"], channels.clone(), shown_when("/realtime/other/status"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Unknown platform state /realtime/other/status"));
    let s = spec(&["realtime"], channels, shown_when("/realtime/chat/status"));
    assert_eq!(check(&s), Ok(()));
    let s = spec(&["media"], json!({}), shown_when("/media/players/none/playing"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Unknown platform state /media/players/none/playing"));
    let s = spec(&["notifications"], json!({}), shown_when("/notifications/blocked"));
    assert_eq!(refused(&s), err("root.visibleWhen.platform", "Unknown platform state /notifications/blocked"));
}

#[test]
fn a_comparison_accepts_any_platform_value_of_its_key() {
    let compare = |value: &str| {
        let root = json!({"type": "spacer", "visibleWhen": {"platform": "/device/widthClass", "equals": value}});
        check(&spec(&["device"], json!({}), root))
    };
    assert_eq!(compare("expanded"), Ok(()));
    assert_eq!(compare("regular"), Ok(()));
    assert_eq!(compare("wide").map_err(|(p, _)| p), Err("root.visibleWhen.equals".into()));
    let root = json!({"type": "spacer", "visibleWhen": {"platform": "/device/widthClass", "notEquals": "wide"}});
    assert_eq!(check(&spec(&["device"], json!({}), root)).map_err(|(p, _)| p), Err("root.visibleWhen.notEquals".into()));
}

#[test]
fn the_event_binding_lives_only_in_a_handler_and_outside_its_timers() {
    let set = json!({"type": "setState", "key": "said", "value": {"event": "/text"}});
    let state = json!({"said": ""});
    let s = spec(&["haptics"], json!({"state": state}), tap(set.clone()));
    assert_eq!(refused(&s), err("root.onTap[0].value.event", "{event} is only available inside a platform.on handler"));
    let timer = json!({"type": "startTimer", "id": "later", "afterMs": 100, "actions": [set.clone()]});
    let s = spec(&["test"], json!({"state": state, "platform": {"on": {"test.tick": [timer]}}}), json!({"type": "spacer"}));
    assert_eq!(
        refused(&s),
        err(
            "platform.on[\"test.tick\"][0].actions[0].value.event",
            "{event} is unavailable in startTimer actions: copy the needed event fields into data or state before starting the timer"
        )
    );
    let s = spec(&["test"], json!({"state": state, "platform": {"on": {"test.tick": [set]}}}), json!({"type": "spacer"}));
    assert_eq!(check(&s), Ok(()));
}

fn catalog() -> Value {
    json!({"commerce": {"backend": "fake", "products": [
        {"id": "coins_100", "title": "100 coins", "kind": "consumable", "price": {"amount": "0.99", "currency": "USD"}}
    ]}})
}

#[test]
fn a_commerce_call_needs_the_catalog_and_a_listed_product() {
    let buy = |id: &str| tap(json!({"type": "platform", "call": "commerce.purchase", "args": {"productId": {"value": id}}}));
    let s = spec(&["commerce"], json!({}), buy("coins_100"));
    assert_eq!(refused(&s), err("root.onTap[0].call", "commerce.purchase requires a root commerce block"));
    let s = spec(&["commerce"], catalog(), buy("gems_500"));
    assert_eq!(refused(&s), err("root.onTap[0].args.productId.value", "Unknown product"));
    assert_eq!(check(&spec(&["commerce"], catalog(), buy("coins_100"))), Ok(()));
    // A bound product id is resolved at run time.
    let bound = tap(json!({"type": "platform", "call": "commerce.purchase", "args": {"productId": {"state": "pick"}}}));
    assert_eq!(check(&spec(&["commerce"], json!({"state": {"pick": ""}, "commerce": catalog()["commerce"]}), bound)), Ok(()));
}

#[test]
fn camera_and_webview_calls_name_a_node_in_the_spec() {
    let requires = json!({"platform": ["camera"], "permissions": [{"name": "camera", "purpose": "Photos"}]});
    let preview = json!({"type": "cameraPreview", "id": "vf"});
    let shoot = |id: &str| tap(json!({"type": "platform", "call": "camera.takePhoto", "args": {"preview": {"value": id}}}));
    let mut s = spec(&[], json!({}), json!({"type": "column", "children": [preview, shoot("other")]}));
    s["requires"] = requires.clone();
    assert_eq!(refused(&s), err("root.children[1].onTap[0].args.preview.value", "Unknown camera preview"));
    s["root"]["children"][1] = shoot("vf");
    assert_eq!(check(&s), Ok(()));

    let web = json!({"type": "webView", "id": "article", "url": "https://example.com/", "allowedOrigins": ["https://example.com"]});
    let back = |id: &str| tap(json!({"type": "platform", "call": "webview.back", "args": {"node": {"value": id}}}));
    let s = spec(&["webview"], json!({}), json!({"type": "column", "children": [back("other"), web.clone()]}));
    assert_eq!(refused(&s), err("root.children[0].onTap[0].args.node.value", "Unknown webView"));
    let s = spec(&["webview"], json!({}), json!({"type": "column", "children": [back("article"), web]}));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn emit_names_with_the_runtime_prefix_are_reserved() {
    let s = spec(&["haptics"], json!({}), tap(json!({"type": "emit", "name": "prototype_mine"})));
    assert_eq!(refused(&s), err("root.onTap[0].name", "Emit names starting with prototype_ are reserved for runtime events"));
    let s = spec(&["haptics"], json!({}), tap(json!({"type": "emit", "name": "mine_prototype_"})));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn uses_report_in_scan_order_handlers_before_the_tree() {
    // Both a handler and a read are wrong: the handler comes first in the scan.
    let s = spec(&["test"], handler("test.bogus"), shown_when("/nothing/x"));
    assert_eq!(refused(&s).0, "platform.on[\"test.bogus\"]");
    // In the tree, members are scanned in sorted order: `onTap` before `visibleWhen`.
    let root = json!({"type": "button", "label": "Go", "visibleWhen": {"platform": "/nothing/x", "equals": true},
        "onTap": [{"type": "setState", "key": "k", "value": {"event": "/a"}}]});
    assert_eq!(
        refused(&spec(&["test"], json!({"state": {"k": ""}}), root)),
        err("root.onTap[0].value.event", "{event} is only available inside a platform.on handler")
    );
}

/// Hostile input: odd pointers and handler names, and many uses, never panic and stay linear.
#[test]
fn hostile_platform_uses_are_refused_without_panicking() {
    for pointer in ["", "/", "//", "~", "/~", "/é/x", "/device/~1~0", "/\u{1F600}"] {
        let s = spec(&["device"], json!({}), shown_when(pointer));
        assert!(check(&s).is_err(), "{pointer:?}");
    }
    for event in [".", "test.", ".tick", "sensors.", "\u{1F600}.x", "sensors.\u{1F600}"] {
        let s = spec(&["test", "sensors"], handler(event), json!({"type": "spacer"}));
        assert!(check(&s).is_err(), "{event:?}");
    }
    let text = "{platform:/test/a}".repeat(200);
    let children: Vec<Value> = (0..400).map(|_| json!({"type": "text", "text": text})).collect();
    let s = spec(&["test"], json!({}), json!({"type": "column", "children": children}));
    let started = std::time::Instant::now();
    let _ = check(&s);
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
}
