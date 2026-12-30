//! Stack routes: declared params, lifecycle loops, navigation params and `{route.x}` placeholder
//! scope, with AutoMobile's paths and wording (`prototypeRoutes.ts`).

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn stack(screens: Value, routes: Value) -> Value {
    json!({"id": "routes", "window": {"placement": {"type": "fullscreen"}}, "state": {"count": 0},
        "root": {"type": "stack", "id": "nav", "start": "home", "screens": screens, "routes": routes}})
}

fn open(action: Value) -> Value {
    json!({"type": "button", "label": "Open", "onTap": [action]})
}

fn detail_routes() -> Value {
    json!({"detail": {"params": {"postId": "string", "count": "number"}}})
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn pair(path: &str, message: &str) -> (String, String) {
    (path.to_owned(), message.to_owned())
}

fn push(params: Value) -> Value {
    json!({"type": "push", "stack": "nav", "screen": "detail", "params": params})
}

#[test]
fn declared_routes_name_known_screens_and_valid_params() {
    let screens = json!({"home": {"type": "text", "text": "Home"}, "detail": {"type": "text", "text": "Detail"}});
    assert_eq!(refused(&stack(screens.clone(), json!({"missing": {}}))), pair("root.routes.missing", "Unknown route screen"));
    assert_eq!(
        refused(&stack(screens.clone(), json!({"detail": {"params": {"bad-name": "string"}}}))),
        pair("root.routes.detail.params[\"bad-name\"]", "Invalid route param name")
    );
    assert_eq!(
        refused(&stack(screens, json!({"home": {"params": {"id": "string"}}}))),
        pair("root.routes.home.params", "Start screen cannot declare route params")
    );
}

#[test]
fn lifecycle_handlers_cannot_loop() {
    let screens = json!({"home": {"type": "text", "text": "Home"}, "detail": {"type": "text", "text": "Detail"}});
    let routes = json!({"detail": {"onBack": [{"type": "pop", "stack": "nav"}]}});
    assert_eq!(refused(&stack(screens.clone(), routes)), pair("root.routes.detail.onBack[0]", "Direct onBack pop requires force: true"));
    let routes = json!({"detail": {"onEnter": [{"type": "replace", "stack": "nav", "screen": "detail"}]}});
    assert_eq!(
        refused(&stack(screens.clone(), routes)),
        pair("root.routes.detail.onEnter[0]", "onEnter cannot navigate to its own screen")
    );
    let routes = json!({"detail": {"onBack": [{"type": "pop", "stack": "nav", "force": true}]}});
    assert!(validate_value(&stack(screens, routes), &ValidationOptions::default()).is_ok());
}

#[test]
fn navigation_supplies_exactly_the_declared_params() {
    let detail = json!({"type": "text", "text": "Post {route.postId}"});
    let with = |action: Value| stack(json!({"home": open(action), "detail": detail.clone()}), detail_routes());
    assert_eq!(refused(&with(push(json!({"postId": "p1"})))), pair("root.screens[\"home\"].onTap[0]", "Missing route param \"count\""));
    assert_eq!(
        refused(&with(push(json!({"postId": "p1", "count": "1"})))),
        pair("root.screens[\"home\"].onTap[0]", "Wrong type for route param \"count\"")
    );
    assert_eq!(
        refused(&with(push(json!({"postId": "p1", "count": 1, "extra": true})))),
        pair("root.screens[\"home\"].onTap[0]", "Undeclared route param \"extra\"")
    );
    assert_eq!(
        refused(&with(json!({"type": "setStack", "stack": "nav", "path": [{"screen": "nowhere"}]}))),
        pair("root.screens[\"home\"].onTap[0]", "Unknown stack screen")
    );
    assert!(validate_value(&with(push(json!({"postId": "p1", "count": 1}))), &ValidationOptions::default()).is_ok());
}

#[test]
fn route_placeholders_stay_inside_screens_and_whole_pointer_segments() {
    let go = push(json!({"postId": "p1", "count": 1}));
    let with = |detail: Value| stack(json!({"home": open(go.clone()), "detail": detail}), detail_routes());
    assert_eq!(
        refused(&with(json!({"type": "text", "text": "{route.missing}"}))),
        pair("root.screens[\"detail\"].text", "Undeclared route param \"missing\"")
    );
    assert_eq!(
        refused(&with(json!({"type": "text", "text": "x", "visibleWhen": {"data": "/posts/p_{route.postId}", "equals": 1}}))),
        pair("root.screens[\"detail\"].visibleWhen.data", "Route placeholder must occupy a whole data pointer segment")
    );
    let mut outside = with(json!({"type": "text", "text": "x"}));
    outside["platform"] = json!({"on": {"test.tick": [{"type": "emit", "name": "{route.postId}"}]}});
    assert_eq!(refused(&outside), pair("platform.on[\"test.tick\"][0].name", "Route placeholder outside a screen"));
}

#[test]
fn route_is_a_reserved_repeat_alias_when_routes_are_used() {
    let go = push(json!({"postId": "p1", "count": 1}));
    let home = json!({"type": "column", "repeat": {"items": [{"id": "a"}], "as": "route"}, "children": [open(go)]});
    let spec = stack(json!({"home": home, "detail": {"type": "text", "text": "{route.postId}"}}), detail_routes());
    assert_eq!(refused(&spec), pair("root.screens[\"home\"].repeat.as", "route is reserved for route params"));
}
