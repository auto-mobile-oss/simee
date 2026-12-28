//! Platform calls (`{type: "platform", call}`): the call table, declared modules, permissions,
//! arguments, share and links argument rules, `into`, user gestures and the share asset policy,
//! with AutoMobile's paths and wording.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};
use std::collections::BTreeSet;

fn spec(platform: &[&str], permissions: &[&str], root: Value) -> Value {
    let permissions: Vec<Value> = permissions.iter().map(|name| json!({"name": name, "purpose": "Testing."})).collect();
    let mut requires = json!({"platform": platform});
    if !permissions.is_empty() {
        requires["permissions"] = json!(permissions);
    }
    if platform.is_empty() {
        requires = json!({"platform": ["haptics"]});
    }
    json!({"id": "platform", "window": {"placement": {"type": "fullscreen"}}, "requires": requires, "root": root})
}

fn tap(action: Value) -> Value {
    json!({"type": "button", "label": "Go", "onTap": [action]})
}

fn call(name: &str, args: Value) -> Value {
    json!({"type": "platform", "call": name, "args": args})
}

fn check(spec: &Value) -> Result<(), (String, String)> {
    check_with(spec, &ValidationOptions::default())
}

fn check_with(spec: &Value, options: &ValidationOptions) -> Result<(), (String, String)> {
    validate_value(spec, options).map_err(|e| (e.path, e.message))
}

fn refused(spec: &Value) -> (String, String) {
    check(spec).expect_err("refused")
}

#[test]
fn an_unknown_call_is_refused_at_its_name() {
    let s = spec(&["clipboard"], &[], tap(json!({"type": "platform", "call": "clipboard.unknown"})));
    assert_eq!(refused(&s), ("root.onTap[0].call".into(), "Unknown platform call".into()));
}

#[test]
fn a_call_needs_its_module_declared() {
    let s = spec(&[], &[], tap(call("clipboard.copy", json!({"text": {"value": "hi"}}))));
    assert_eq!(refused(&s), ("root.onTap[0].call".into(), "Platform module clipboard is not declared in requires.platform".into()));
}

#[test]
fn a_call_needs_its_permissions_and_background_modes() {
    let s = spec(&["location"], &[], tap(json!({"type": "platform", "call": "location.request"})));
    assert_eq!(
        refused(&s),
        ("root.onTap[0].call".into(), "Platform call location.request requires permission location in requires.permissions".into())
    );
    let s = spec(&["test"], &["camera"], tap(json!({"type": "platform", "call": "test.protected"})));
    assert_eq!(refused(&s), ("root.onTap[0].call".into(), "Platform call test.protected requires audio in requires.background".into()));
}

#[test]
fn arguments_follow_the_call_table() {
    let s = spec(&["test"], &[], tap(call("test.echo", json!({}))));
    assert_eq!(refused(&s), ("root.onTap[0].args.message".into(), "Required argument".into()));
    let s = spec(&["test"], &[], tap(call("test.echo", json!({"message": {"value": 1}, "delayMs": {"value": -1}}))));
    assert_eq!(refused(&s), ("root.onTap[0].args.delayMs.value".into(), "Invalid number value".into()));
    let s = spec(&["share"], &[], tap(call("share.open", json!({"text": {"value": "hi"}, "title": {"value": "t"}}))));
    assert_eq!(refused(&s), ("root.onTap[0].args.title".into(), "Unknown argument: use subject".into()));
}

#[test]
fn share_arguments_follow_the_share_rules() {
    let s = spec(&["share"], &[], tap(call("share.open", json!({"url": {"value": "data:text/plain,hi"}}))));
    assert_eq!(refused(&s), ("root.onTap[0].args.url.value".into(), "Share URL must be absolute http(s) with a literal scheme".into()));
    let s = spec(&["share"], &[], tap(call("share.open", json!({"subject": {"value": "Only a subject"}}))));
    assert_eq!(refused(&s), ("root.onTap[0].args".into(), "Share requires text, url, images, files or contact".into()));
    let file = json!({"asset": "a1", "mimeType": "text/plain", "name": ".hidden"});
    let s = spec(&["share"], &[], tap(call("share.open", json!({"files": {"value": [file]}}))));
    assert_eq!(
        refused(&s),
        (
            "root.onTap[0].args.files.value[0].name".into(),
            "Share file name must be 1 to 128 UTF-8 bytes, with no leading dot, separators or controls".into()
        )
    );
    // A templated host is checked with its placeholders masked; an IPv6 literal with a port passes.
    for url in ["https://{host}.example.com/{data:/post/id}", "http://[::1]:8080/x", ""] {
        let s = spec(&["share"], &[], tap(call("share.open", json!({"text": {"value": "hi"}, "url": {"value": url}}))));
        assert_eq!(check(&s), Ok(()), "{url}");
    }
}

#[test]
fn links_in_app_needs_a_web_url_and_permission_requests_need_declared_permissions() {
    let s = spec(&["links"], &[], tap(call("links.open", json!({"url": {"value": "mailto:a@example.com"}, "mode": {"value": "inApp"}}))));
    assert_eq!(refused(&s), ("root.onTap[0].args.mode.value".into(), "links.open mode inApp requires an http or https url".into()));
    let s = spec(&["permissions"], &["camera"], tap(call("permissions.request", json!({"names": {"value": ["camera", "location"]}}))));
    assert_eq!(
        refused(&s),
        ("root.onTap[0].args.names.value[1]".into(), "Permission location is not declared in requires.permissions".into())
    );
}

#[test]
fn into_is_a_data_object_member() {
    let mut paste = call("clipboard.paste", json!({}));
    paste["into"] = json!("/platform/clipboard");
    let s = spec(&["clipboard"], &[], tap(paste.clone()));
    assert_eq!(refused(&s), ("root.onTap[0].into".into(), "/platform is read-only: write a platform call result into /data".into()));
    paste["into"] = json!("/data/items/0");
    let s = spec(&["clipboard"], &[], tap(paste));
    assert_eq!(
        refused(&s),
        (
            "root.onTap[0].into".into(),
            "platform into must name an object member, not an array element, so into__meta can be written beside it".into()
        )
    );
}

#[test]
fn a_side_effecting_call_needs_a_user_gesture() {
    let request =
        json!({"type": "request", "url": "https://example.com/", "onError": [call("share.open", json!({"text": {"value": "hi"}}))]});
    let s = spec(&["share"], &[], json!({"type": "text", "text": "Hi", "onAppear": [request.clone()]}));
    assert_eq!(
        refused(&s),
        (
            "root.onAppear[0].onError[0]".into(),
            "Side-effecting platform call share.open needs a user gesture: move it into onTap, onLongPress, onDoubleTap or onSubmit".into()
        )
    );
    // A request's completion handlers keep the tap that started it.
    let s = spec(&["share"], &[], tap(request));
    assert_eq!(check(&s), Ok(()));
}

#[test]
fn share_assets_are_checked_only_against_a_known_inventory() {
    let s = spec(&["share"], &[], tap(call("share.open", json!({"images": {"value": ["missing"]}}))));
    assert_eq!(check(&s), Ok(()));
    let options = ValidationOptions { share_asset_ids: Some(BTreeSet::new()), ..ValidationOptions::default() };
    assert_eq!(check_with(&s, &options), Err(("root.onTap[0].args.images.value[0]".into(), "Unknown share asset".into())));
    let options = ValidationOptions { share_asset_ids: Some(BTreeSet::from(["missing".to_owned()])), ..ValidationOptions::default() };
    assert_eq!(check_with(&s, &options), Ok(()));
}
