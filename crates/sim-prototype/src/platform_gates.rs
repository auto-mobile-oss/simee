//! The capability gates for stacks, routes, requests and the platform vocabulary, ported from
//! AutoMobile's `prototypeSpec.ts` (`prototypeStackFields`), `prototypeRoutes.ts`,
//! `prototypeRequest.ts` and `prototypePlatformGates.ts`: `prototype_platform_v1`, then one gate
//! per `platformModules` module (its backends and device capability after it), then one per
//! call or event capability. The module gates are generated from the contract's table.
//!
//! `uses` is AutoMobile's `prototypePlatformUses` (requires, handlers, calls, `{platform}`
//! reads, `{event}` bindings, `{platform:/...}` placeholders, map and webView nodes). The
//! modules come in the contract's key order as `serde_json` keeps it, which is sorted.

use crate::capability::{Fields, Gate, Message, Renderer, TableGate};
use crate::gates::{device_ios_first, first, has, ios, is_type, list, more, placeholder_spans, platform, record, update_ios_first};
use crate::json::{cmp_utf16, key_path, stringify};
use crate::tree::Tree;
use serde_json::{Map, Value};

/// What a use is (AutoMobile's `PrototypePlatformUse` kinds).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Requires,
    Declared,
    Node,
    Handlers,
    Handler,
    Call,
    Read,
    Event,
}

/// One platform construct at its path; `name` is the module (declared, node), the event
/// (handler), the call (call) or the pointer (read).
pub(crate) struct Use {
    kind: Kind,
    path: String,
    name: String,
    backend: Option<Value>,
}

fn modules() -> Option<&'static Map<String, Value>> {
    crate::contract::contract().raw.get("platformModules").and_then(Value::as_object)
}

/// `<module>.<member>` split at its first dot, when both sides are non-empty.
fn qualified(name: &str) -> Option<(&str, &str)> {
    name.split_once('.').filter(|(module, member)| !module.is_empty() && !member.is_empty())
}

/// The module and definition of a call or event (`table` is `calls` or `events`).
fn member(name: &str, table: &str) -> Option<(&'static str, &'static Map<String, Value>)> {
    let (module, op) = qualified(name)?;
    let (key, owner) = modules()?.get_key_value(module)?;
    owner.get(table).and_then(Value::as_object)?.get(op).and_then(Value::as_object).map(|d| (key.as_str(), d))
}

fn pointer_module(pointer: &str) -> String {
    let rest = pointer.get(1..).unwrap_or_default();
    rest.split('/').next().unwrap_or_default().replace("~1", "/").replace("~0", "~")
}

/// `usedModule`: the module a use needs.
fn used_module(use_: &Use) -> Option<String> {
    match use_.kind {
        Kind::Declared | Kind::Node => Some(use_.name.clone()),
        Kind::Handler => member(&use_.name, "events").map(|(m, _)| m.to_owned()),
        Kind::Call => member(&use_.name, "calls").map(|(m, _)| m.to_owned()),
        Kind::Read => Some(pointer_module(&use_.name)),
        _ => None,
    }
}

fn sorted_keys(map: &Map<String, Value>) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    keys
}

fn screen_path(path: &str, name: &str) -> String {
    format!("{path}.screens[{}]", stringify(&Value::String(name.to_owned())))
}

/// `ownUses`: the constructs an object is itself.
fn own_uses(object: &Map<String, Value>, path: &str, uses: &mut Vec<Use>) {
    let kind = object.get("type");
    let call = |name: &str| Use { kind: Kind::Call, path: path.to_owned(), name: name.to_owned(), backend: None };
    if kind.and_then(Value::as_str) == Some("pasteButton") {
        uses.push(call("clipboard.paste"));
    }
    if kind.and_then(Value::as_str) == Some("platform")
        && let Some(name) = object.get("call").and_then(Value::as_str)
    {
        uses.push(call(name));
    }
    if kind.is_some() {
        return;
    }
    if let Some(pointer) = object.get("platform").and_then(Value::as_str) {
        uses.push(Use { kind: Kind::Read, path: format!("{path}.platform"), name: pointer.to_owned(), backend: None });
    }
    if object.get("event").is_some_and(Value::is_string) {
        uses.push(Use { kind: Kind::Event, path: format!("{path}.event"), name: String::new(), backend: None });
    }
}

/// `scanValue`: nodes and actions, deep; payloads, literal repeat items and `{value}` literals
/// are data.
fn scan_value(value: &Value, path: &str, uses: &mut Vec<Use>) {
    if let Value::Array(items) = value {
        for (i, child) in items.iter().enumerate() {
            scan_value(child, &format!("{path}[{i}]"), uses);
        }
        return;
    }
    let Some(object) = value.as_object().filter(|o| !(o.len() == 1 && o.contains_key("value"))) else { return };
    own_uses(object, path, uses);
    for key in sorted_keys(object) {
        let member = &object[key.as_str()];
        match member.as_object() {
            Some(screens) if key == "screens" => {
                for name in sorted_keys(screens) {
                    scan_value(&screens[name.as_str()], &screen_path(path, name), uses);
                }
            }
            _ if key == "payload" || key == "repeat" => {}
            _ => scan_value(member, &key_path(path, key), uses),
        }
    }
}

/// `prototypePlatformUses`: every platform construct, in AutoMobile's scan order.
pub(crate) fn uses(spec: &Tree<'_>) -> Vec<Use> {
    let Some(root) = spec.as_object() else { return Vec::new() };
    let mut uses = Vec::new();
    let plain = |kind: Kind, path: String, name: &str| Use { kind, path, name: name.to_owned(), backend: None };
    if let Some(requires) = record(root.get("requires")) {
        let capabilities_only = requires.contains_key("capabilities") && requires.keys().all(|k| k == "capabilities");
        if !capabilities_only {
            uses.push(plain(Kind::Requires, "requires".into(), ""));
        }
        for (i, name) in list(requires.get("platform")).iter().enumerate() {
            if let Some(name) = name.as_str() {
                uses.push(plain(Kind::Declared, format!("requires.platform[{i}]"), name));
            }
        }
    }
    if record(root.get("platform")).is_some() {
        uses.push(plain(Kind::Handlers, "platform".into(), ""));
    }
    if let Some(handlers) = record(root.get("platform")).and_then(|p| record(p.get("on"))) {
        for event in sorted_keys(handlers) {
            let at = format!("platform.on[{}]", stringify(&Value::String(event.clone())));
            uses.push(plain(Kind::Handler, at.clone(), event));
            scan_value(&handlers[event.as_str()], &at, &mut uses);
        }
    }
    for (value, path) in crate::fields::channel_handlers(spec) {
        if let Some(value) = value {
            scan_value(value, &path, &mut uses);
        }
    }
    for (i, entry) in list(root.get("links")).iter().enumerate() {
        if let Some(actions) = entry.get("actions") {
            scan_value(actions, &format!("links[{i}].actions"), &mut uses);
        }
    }
    if let Some(node) = root.get("root") {
        scan_value(node, "root", &mut uses);
    }
    // `{platform:/pointer}` placeholders in text fields, outside `{data:...}` spans.
    for (node, path) in spec.nodes() {
        crate::fields::node_fields(node, path, false, &mut |value, at, kind| {
            let Some(text) = value.as_str().filter(|_| kind == "text") else { return };
            let consumed = placeholder_spans(text, "data:");
            for (pointer, start, _) in placeholder_spans(text, "platform:") {
                if !consumed.iter().any(|(_, s, e)| *s <= start && start < *e) {
                    uses.push(Use { kind: Kind::Read, path: at.to_owned(), name: pointer, backend: None });
                }
            }
        });
    }
    // A map or webView node draws through its module, so its gate names the node.
    for (node, path) in spec.nodes() {
        if is_type(node, "map") {
            uses.push(Use { kind: Kind::Node, path: path.clone(), name: "map".into(), backend: node.get("backend").cloned() });
        } else if is_type(node, "webView") {
            uses.push(plain(Kind::Node, path.clone(), "webview"));
        }
    }
    uses
}

fn unique(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for path in paths {
        if !seen.contains(&path) {
            seen.push(path);
        }
    }
    seen
}

/// iOS permissions publishes `/notifications/authorization` without notification delivery.
fn notification_authorization_only(spec: &Value, uses: &[Use]) -> bool {
    let permissions = record(spec.get("requires")).and_then(|r| r.get("permissions")).and_then(Value::as_array);
    let notifications: Vec<&Use> = uses.iter().filter(|u| used_module(u).as_deref() == Some("notifications")).collect();
    let authorization = |u: &&Use| u.kind == Kind::Read && u.name == "/notifications/authorization";
    spec.get("notifications").is_none()
        && permissions.is_some_and(|p| p.iter().any(|e| e.get("name").and_then(Value::as_str) == Some("notifications")))
        && notifications.iter().any(authorization)
        && notifications.iter().all(|u| u.kind == Kind::Declared || authorization(u))
}

/// `channelDeclarationFields` and `scanRealtimeFields`: what needs the realtime module (or, for
/// `device`, device channels).
fn realtime_fields(spec: &Value, device: bool) -> Vec<String> {
    let Some(channels) = record(spec.get("channels")) else {
        return if device { Vec::new() } else { realtime_scan_roots(spec, Vec::new()) };
    };
    if device {
        return sorted_keys(channels)
            .into_iter()
            .filter(|id| channels[id.as_str()].get("via").and_then(Value::as_str) == Some("device"))
            .map(|id| format!("{}.via", key_path("channels", id)))
            .collect();
    }
    realtime_scan_roots(spec, vec!["channels".into()])
}

fn realtime_scan_roots(spec: &Value, mut paths: Vec<String>) -> Vec<String> {
    if let Some(root) = spec.get("root") {
        realtime_scan(root, "root", &mut paths);
    }
    for key in ["platform", "channels"] {
        if let Some(value) = spec.get(key) {
            realtime_scan(value, key, &mut paths);
        }
    }
    paths
}

fn realtime_scan(value: &Value, path: &str, paths: &mut Vec<String>) {
    if let Value::Array(items) = value {
        for (i, child) in items.iter().enumerate() {
            realtime_scan(child, &format!("{path}[{i}]"), paths);
        }
        return;
    }
    let Some(object) = value.as_object().filter(|o| !(o.len() == 1 && o.contains_key("value"))) else { return };
    let kind = object.get("type").and_then(Value::as_str).unwrap_or_default();
    if kind == "upsertData" || (kind == "appendData" && object.contains_key("maxItems")) {
        paths.push(path.to_owned());
    }
    let binding = record(object.get("value"));
    if matches!(kind, "setState" | "setData" | "appendData" | "prependData" | "upsertData")
        && (has(binding, "event") || has(binding, "platform"))
    {
        paths.push(format!("{path}.value"));
    }
    if kind == "platform"
        && let Some(args) = record(object.get("args"))
    {
        for (name, arg) in args {
            if arg.get("event").and_then(Value::as_str) == Some("") {
                paths.push(format!("{}.event", key_path(&format!("{path}.args"), name)));
            }
        }
    }
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    for key in keys {
        if matches!(key.as_str(), "data" | "state" | "payload" | "repeat" | "value") {
            continue;
        }
        match object[key.as_str()].as_object() {
            Some(screens) if key == "screens" => {
                for (screen, child) in screens {
                    realtime_scan(child, &screen_path(path, screen), paths);
                }
            }
            _ => realtime_scan(&object[key.as_str()], &key_path(path, key), paths),
        }
    }
}

/// `prototypeMediaQueueFields`: each declared player's `queue`.
fn media_queue_fields(spec: &Value) -> Vec<String> {
    record(record(spec.get("media")).and_then(|m| m.get("players")))
        .into_iter()
        .flatten()
        .filter(|(_, player)| has(player.as_object(), "queue"))
        .map(|(id, _)| format!("{}.queue", key_path("media.players", id)))
        .collect()
}

/// Each `videoPlayer` that asks for the button `field` adds.
fn video_button_fields(spec: &Tree<'_>, field: &str) -> Vec<String> {
    spec.nodes()
        .iter()
        .filter(|(node, _)| is_type(node, "videoPlayer") && node.get(field) == Some(&Value::Bool(true)))
        .map(|(_, path)| format!("{path}.{field}"))
        .collect()
}

/// `prototypeRuntimeRefusalGuidance` with no runtime named: the platform's default.
fn device(r: Option<Renderer>) -> &'static str {
    if r == Some(Renderer::Android) { "connected CtrlProxy" } else { "connected iOS prototype agent" }
}

fn advice(r: Option<Renderer>) -> &'static str {
    if r == Some(Renderer::Android) {
        "Update the connected CtrlProxy"
    } else {
        "Relaunch the app with launchApp prototype: true to load the agent built for this AutoMobile version"
    }
}

/// The platform gates' refusal (`prototypePlatformGates.ts`'s `unsupported`).
fn unsupported(fields: &[String], r: Option<Renderer>, capability: &str, what: &str) -> String {
    format!(
        "The {} does not advertise {capability}, so it cannot run {what} at {}{}. Nothing was shown. {}, or use a spec without it.",
        device(r),
        first(fields),
        more(fields),
        advice(r)
    )
}

/// The request gates' refusal (`prototypeRequest.ts`'s `unsupported`).
fn network_unsupported(fields: &[String], r: Option<Renderer>, capability: &str, what: &str, fallback: &str) -> String {
    format!(
        "The {} does not advertise {capability}, so it cannot run {what} at {}{}. Nothing was shown. {}, {fallback}.",
        device(r),
        first(fields),
        more(fields),
        advice(r)
    )
}

fn gate(capability: &str, fields: Fields, message: Message) -> TableGate {
    TableGate { capability: capability.to_owned(), fields, message }
}

/// `prototypeStackFields`: the root, when its tree holds a stack.
pub(crate) const STACK: Gate = Gate {
    capability: "prototype_stack_v1",
    fields: |spec, _| if spec.nodes().iter().any(|(n, _)| is_type(n, "stack")) { vec!["root".into()] } else { Vec::new() },
    message: |_, r| {
        format!(
            "The {} does not advertise prototype_stack_v1, so it cannot draw stack navigation. Nothing was shown. {}, or use a spec without stacks.",
            device_ios_first(r),
            update_ios_first(r)
        )
    },
};

/// `{route.<name>}` placeholders in `text` (`templateFieldReferences` with the route alias).
fn has_route_field(text: &str) -> bool {
    let contract = crate::contract::contract();
    text.match_indices('{').any(|(open, _)| {
        text[open + 1..].find('}').is_some_and(|close| {
            let inner = &text[open + 1..open + 1 + close];
            inner.strip_prefix("route.").is_some_and(|name| contract.pattern_matches("pathKey", name))
        })
    })
}

/// `prototypeRouteFields`: stack routes, route features, `{route.x}` text outside route
/// repeats, and `stack:` storage keys.
pub(crate) const ROUTES: Gate = Gate {
    capability: "prototype_routes_v1",
    fields: |spec, _| {
        let aliases: Vec<String> = spec
            .nodes()
            .iter()
            .filter(|(node, _)| record(node.get("repeat")).and_then(|r| r.get("as")).and_then(Value::as_str) == Some("route"))
            .map(|(_, path)| format!("{path}.children["))
            .collect();
        let mut fields = Vec::new();
        let mut visit = |value: &Value, at: &str, kind: &'static str| {
            let text = value.as_str().is_some_and(|t| has_route_field(t) && !aliases.iter().any(|a| at.starts_with(a.as_str())));
            if kind == "routeFeature" || text {
                fields.push(at.to_owned());
            }
        };
        let mut stacks = Vec::new();
        for (node, path) in spec.nodes() {
            if is_type(node, "stack") && node.contains_key("routes") {
                stacks.push(format!("{path}.routes"));
            }
            crate::fields::node_fields(node, path, true, &mut visit);
        }
        crate::fields::handler_fields(spec, &mut visit);
        stacks.extend(fields);
        for (i, key) in list(record(spec.get("storage")).and_then(|s| s.get("keys"))).iter().enumerate() {
            if key.as_str().is_some_and(|k| k.starts_with("stack:")) {
                stacks.push(format!("storage.keys[{i}]"));
            }
        }
        stacks
    },
    message: |fields, _| format!("The device does not advertise prototype_routes_v1, required by {}. Nothing was shown.", first(fields)),
};

// prototypeRequest.ts
pub(crate) const NETWORK: Gate = Gate {
    capability: "prototype_network_v1",
    fields: |spec, _| spec.fields_of_kind("request"),
    message: |f, r| network_unsupported(f, r, "prototype_network_v1", "the request action", "or load data with a /data patch instead"),
};

pub(crate) const NETWORK_DEVICE: Gate = Gate {
    capability: "prototype_network_device_v1",
    fields: |spec, _| spec.fields_of_kind("deviceRequest"),
    message: |f, r| {
        network_unsupported(
            f,
            r,
            "prototype_network_device_v1",
            "a request with via \"device\"",
            "or use via \"host\", which the host executes",
        )
    },
};

// prototypePlatformGates.ts: every platform construct.
pub(crate) const PLATFORM: Gate = Gate {
    capability: "prototype_platform_v1",
    fields: |spec, _| unique(spec.uses().iter().map(|u| u.path.clone())),
    message: |f, r| unsupported(f, r, "prototype_platform_v1", "the platform vocabulary"),
};

pub(crate) const NETWORK_UPLOAD: Gate = Gate {
    capability: "prototype_network_upload_v1",
    fields: |spec, _| spec.fields_of_kind("uploadRequest"),
    message: |fields, r| {
        format!(
            "The connected {} runtime does not advertise prototype_network_upload_v1, required for upload requests at {}. Update the runtime or use a JSON body without progressKey. Nothing was shown.",
            platform(r),
            fields.join(", ")
        )
    },
};

/// One gate per module (then its backends and device capability), then one per call or event
/// capability (`PROTOTYPE_PLATFORM_MODULE_GATES`).
pub(crate) fn module_gates() -> Vec<TableGate> {
    let Some(table) = modules() else { return Vec::new() };
    let mut gates = Vec::new();
    let mut calls: Vec<(String, Vec<String>)> = Vec::new();
    for (name, definition) in table {
        let capability = definition.get("capability").and_then(Value::as_str).unwrap_or_default();
        let module = name.clone();
        let viewer_only = name == "notifications";
        let (module_name, module_capability) = (name.clone(), capability.to_owned());
        gates.push(gate(
            capability,
            Box::new(move |spec, renderer| {
                let found = spec.uses();
                let authorization_only = renderer == Some(Renderer::Ios) && notification_authorization_only(spec, found);
                let mut paths: Vec<String> = Vec::new();
                if module == "realtime" {
                    paths.extend(realtime_fields(spec, false));
                }
                for use_ in found {
                    let used = used_module(use_).map(|m| if authorization_only && m == "notifications" { "permissions".to_owned() } else { m });
                    if used.as_deref() == Some(module.as_str()) {
                        paths.push(use_.path.clone());
                    }
                }
                unique(paths)
            }),
            Box::new(move |fields, r| {
                if ios(r) && viewer_only {
                    format!(
                        "The {module_name} platform module at {} needs {module_capability}, which only the standalone iOS Prototype Viewer advertises. Use prototype save with an icon to install the per-prototype Viewer app.",
                        first(fields)
                    )
                } else {
                    unsupported(fields, r, &module_capability, &format!("the {module_name} platform module"))
                }
            }),
        ));
        for (backend, def) in record(definition.get("backends")).into_iter().flatten() {
            let capability = def.get("capability").and_then(Value::as_str).unwrap_or_default().to_owned();
            let (module, backend) = (name.clone(), backend.clone());
            let what = format!("the {name} `{backend}` backend");
            gates.push(gate(
                &capability.clone(),
                Box::new(move |spec, _| {
                    unique(
                        spec.uses()
                            .iter()
                            .filter(|u| {
                                u.kind == Kind::Node
                                    && u.name == module
                                    && u.backend.as_ref().and_then(Value::as_str) == Some(backend.as_str())
                            })
                            .map(|u| format!("{}.backend", u.path)),
                    )
                }),
                Box::new(move |fields, r| unsupported(fields, r, &capability, &what)),
            ));
        }
        if let Some(device_capability) = definition.get("deviceCapability").and_then(Value::as_str) {
            let capability = device_capability.to_owned();
            gates.push(gate(
                device_capability,
                Box::new(|spec, _| realtime_fields(spec, true)),
                Box::new(move |fields, r| unsupported(fields, r, &capability, "device realtime channels")),
            ));
        }
        let members = record(definition.get("calls"))
            .into_iter()
            .flatten()
            .map(|(op, call)| (format!("`{name}.{op}`"), call))
            .chain(record(definition.get("events")).into_iter().flatten().map(|(e, event)| (format!("a `{name}.{e}` handler"), event)));
        for (label, member) in members {
            if let Some(capability) = member.get("capability").and_then(Value::as_str) {
                match calls.iter_mut().find(|(c, _)| c == capability) {
                    Some((_, labels)) => labels.push(label),
                    None => calls.push((capability.to_owned(), vec![label])),
                }
            }
        }
    }
    for (capability, labels) in calls {
        let queue = capability == "prototype_platform_media_queue_v1";
        let mut what = labels.join(" or ");
        if queue {
            what.push_str(" or a media player `queue`");
        }
        let button = match capability.as_str() {
            "prototype_platform_media_fullscreen_v1" => Some("fullscreen"),
            "prototype_platform_media_pip_v1" => Some("pictureInPicture"),
            _ => None,
        };
        if let Some(field) = button {
            what.push_str(&format!(" or a video player's `{field}` button"));
        }
        let (name, message_capability) = (capability.clone(), capability.clone());
        gates.push(gate(
            &capability,
            Box::new(move |spec, _| {
                let mut paths = if queue { media_queue_fields(spec) } else { Vec::new() };
                if let Some(field) = button {
                    paths.extend(video_button_fields(spec, field));
                }
                paths.extend(unique(
                    spec.uses()
                        .iter()
                        .filter(|u| {
                            let named = |table: &str| {
                                member(&u.name, table).and_then(|(_, d)| d.get("capability")).and_then(Value::as_str) == Some(name.as_str())
                            };
                            (u.kind == Kind::Call && named("calls")) || (u.kind == Kind::Handler && named("events"))
                        })
                        .map(|u| u.path.clone()),
                ));
                paths
            }),
            Box::new(move |fields, r| unsupported(fields, r, &message_capability, &what)),
        ));
    }
    gates
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_find_calls_reads_handlers_and_nodes() {
        let spec = json!({
            "requires": {"platform": ["haptics"]},
            "platform": {"on": {"notifications.opened": [{"type": "platform", "call": "haptics.perform"}]}},
            "root": {"type": "column", "children": [
                {"type": "text", "text": "{platform:/battery/level}", "visibleWhen": {"platform": "/device/locale", "equals": "x"}},
                {"type": "map", "backend": "google"}
            ]}
        });
        let found: Vec<(String, Option<String>)> = uses(&Tree::new(&spec)).iter().map(|u| (u.path.clone(), used_module(u))).collect();
        assert_eq!(
            found,
            [
                ("requires".to_owned(), None),
                ("requires.platform[0]".to_owned(), Some("haptics".to_owned())),
                ("platform".to_owned(), None),
                ("platform.on[\"notifications.opened\"]".to_owned(), Some("notifications".to_owned())),
                ("platform.on[\"notifications.opened\"][0]".to_owned(), Some("haptics".to_owned())),
                ("root.children[0].visibleWhen.platform".to_owned(), Some("device".to_owned())),
                ("root.children[0].text".to_owned(), Some("battery".to_owned())),
                ("root.children[1]".to_owned(), Some("map".to_owned())),
            ]
        );
    }

    #[test]
    fn route_placeholders_need_a_path_key() {
        assert!(has_route_field("a {route.id} b"));
        assert!(!has_route_field("a {route.} {routes.id} {route.a-b}"));
    }
}
