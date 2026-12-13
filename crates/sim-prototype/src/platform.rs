//! Platform calls (`{type: "platform", call}` actions and `pasteButton` nodes), ported from
//! AutoMobile's `prototypePlatform.ts` (`callError`, `callGestureError` and the use scan), with
//! the per-call argument rules it applies: `prototypeShareValidation.ts`, `prototypeLinks.ts`,
//! `prototypePermissionRules.ts` and `prototypeRequest.ts`'s `into` rule. The strict policy's
//! share asset check (`shareAssetsError`) is here too, since it reruns the share rules.
//!
//! Every use of AutoMobile's platform check is ported here (`prototypePlatformUses` and
//! `useError`: handlers, calls, `{platform}` reads with their comparisons, `{event}` bindings,
//! then the commerce, camera and webView call rules of `channelUseError`, and the reserved emit
//! names), its root blocks in `platform_blocks.rs`. The realtime, auth, notifications and media
//! call rules are not yet. Component definitions are not scanned: the checks see the spec as
//! AutoMobile sees it after expansion, where `components` is gone.

use crate::contract::{Rule, contract};
use crate::json::{cmp_utf16, key_path, stringify};
use crate::pointer::is_data_pointer;
use crate::validate::{Failure, check_value, fail};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

/// One call of the contract's `platformModules` table.
struct CallDef {
    /// Argument name to (optional, the rule a literal `{value}` must satisfy).
    args: HashMap<String, (bool, Rule)>,
    permissions: Vec<String>,
    background: Vec<String>,
    user_gesture: bool,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// Module name to call name to definition.
fn modules() -> &'static HashMap<String, HashMap<String, CallDef>> {
    static MODULES: OnceLock<HashMap<String, HashMap<String, CallDef>>> = OnceLock::new();
    MODULES.get_or_init(|| {
        let table = contract().raw.get("platformModules").and_then(Value::as_object);
        table
            .into_iter()
            .flatten()
            .map(|(name, module)| {
                let calls = module.get("calls").and_then(Value::as_object).into_iter().flatten().map(|(op, call)| {
                    let args = call
                        .get("args")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flatten()
                        .map(|(arg, def)| {
                            let optional = def.get("optional").and_then(Value::as_bool).unwrap_or(false);
                            (arg.clone(), (optional, def.get("value").map(Rule::parse).unwrap_or_default()))
                        })
                        .collect();
                    let def = CallDef {
                        args,
                        permissions: strings(call.get("permissions")),
                        background: strings(call.get("background")),
                        user_gesture: call.get("userGesture").and_then(Value::as_bool).unwrap_or(false),
                    };
                    (op.clone(), def)
                });
                (name.clone(), calls.collect())
            })
            .collect()
    })
}

/// The module and call a `call` string names (`<module>.<op>`, split at the first dot).
fn lookup(call: &str) -> Option<(&'static str, &'static CallDef)> {
    let (module, op) = call.split_once('.')?;
    if module.is_empty() || op.is_empty() {
        return None;
    }
    let (name, calls) = modules().get_key_value(module)?;
    Some((name.as_str(), calls.get(op)?))
}

/// One platform construct found in the spec at its path (AutoMobile's `PrototypePlatformUse`
/// kinds the checks judge): a `platform.on` handler, a call, a `{platform}` read or an `{event}`
/// binding.
pub(crate) enum Use<'a> {
    Handler { event: &'a str },
    Call(CallUse<'a>),
    Read { pointer: Cow<'a, str>, condition: Option<&'a Map<String, Value>> },
    Event { in_handler: bool, in_timer: bool },
}

/// One platform call found in the spec, at its path, with its gesture provenance.
pub(crate) struct CallUse<'a> {
    pub path: String,
    pub action: Cow<'a, Map<String, Value>>,
    user_gesture: bool,
}

#[derive(Clone, Copy)]
struct Scan {
    in_handler: bool,
    in_timer: bool,
    in_node: bool,
    user_gesture: bool,
}

const USER_GESTURE_KEYS: [&str; 4] = ["onTap", "onLongPress", "onDoubleTap", "onSubmit"];

fn sorted_keys(map: &Map<String, Value>) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    keys
}

/// Gesture provenance for a node handler, nested UI owner or action continuation: lifecycle and
/// timer chains never regain a gesture, and request completion handlers keep the chain's.
fn member_scan(object: &Map<String, Value>, key: &str, scan: Scan) -> Scan {
    let kind = object.get("type").and_then(Value::as_str);
    let node = kind.is_some_and(|k| contract().definition("node").is_some_and(|n| n.variants.contains_key(k)));
    let gesture = USER_GESTURE_KEYS.contains(&key);
    let timer = kind == Some("startTimer");
    let deferred = timer || (key.starts_with("on") && !gesture && key != "onSuccess" && key != "onError");
    Scan {
        in_handler: scan.in_handler,
        in_timer: scan.in_timer || timer,
        in_node: !deferred && (node || scan.in_node),
        user_gesture: if node { gesture } else { !deferred && ((gesture && scan.in_node) || scan.user_gesture) },
    }
}

/// The uses an object is itself (`ownUses`): a call, or, for a non-typed object, a `{platform}`
/// read and an `{event}` binding.
fn own_uses<'a>(object: &'a Map<String, Value>, path: &str, scan: Scan, uses: &mut Vec<(String, Use<'a>)>) {
    let kind = object.get("type");
    let call = |action, uses: &mut Vec<(String, Use<'a>)>| {
        uses.push((path.to_owned(), Use::Call(CallUse { path: path.to_owned(), action, user_gesture: scan.user_gesture })));
    };
    if kind.and_then(Value::as_str) == Some("pasteButton") {
        let mut action = Map::new();
        action.insert("type".into(), "platform".into());
        action.insert("call".into(), "clipboard.paste".into());
        if let Some(into) = object.get("into") {
            action.insert("into".into(), into.clone());
        }
        call(Cow::Owned(action), uses);
    }
    if kind.and_then(Value::as_str) == Some("platform") && object.get("call").is_some_and(Value::is_string) {
        call(Cow::Borrowed(object), uses);
    }
    if kind.is_some() {
        return;
    }
    if let Some(pointer) = object.get("platform").and_then(Value::as_str) {
        uses.push((format!("{path}.platform"), Use::Read { pointer: Cow::Borrowed(pointer), condition: Some(object) }));
    }
    if object.get("event").is_some_and(Value::is_string) {
        uses.push((format!("{path}.event"), Use::Event { in_handler: scan.in_handler, in_timer: scan.in_timer }));
    }
}

/// Deep scan of nodes and actions. Emit payloads, literal repeat items and `{value}` literals are
/// data. Recursion follows the spec's nesting, which the contract walk has bounded already.
fn scan_value<'a>(value: &'a Value, path: &str, scan: Scan, uses: &mut Vec<(String, Use<'a>)>) {
    if let Value::Array(items) = value {
        for (index, child) in items.iter().enumerate() {
            scan_value(child, &format!("{path}[{index}]"), scan, uses);
        }
        return;
    }
    // A `{value}` binding's literal is opaque data.
    let Some(object) = value.as_object().filter(|o| !(o.len() == 1 && o.contains_key("value"))) else { return };
    own_uses(object, path, scan, uses);
    // A component use is replaced by its expansion before AutoMobile scans.
    if object.get("type").and_then(Value::as_str) == Some("use") {
        return;
    }
    for key in sorted_keys(object) {
        let next = member_scan(object, key, scan);
        let member = &object[key.as_str()];
        if let (true, Some(screens)) = (key == "screens", member.as_object()) {
            for name in sorted_keys(screens) {
                scan_value(&screens[name.as_str()], &format!("{path}.screens[{}]", stringify(&Value::String(name.clone()))), next, uses);
            }
        } else if key != "payload" && key != "repeat" {
            scan_value(member, &key_path(path, key), next, uses);
        }
    }
}

/// Every platform use in AutoMobile's scan order (`prototypePlatformUses`): `platform.on`
/// handlers, channel handlers, `links` actions, the node tree, then `{platform:/...}`
/// placeholders in text fields. Each comes with the path its error is reported at.
pub(crate) fn platform_uses(spec: &Value) -> Vec<(String, Use<'_>)> {
    let mut uses = Vec::new();
    let Some(root) = spec.as_object() else { return uses };
    let none = Scan { in_handler: false, in_timer: false, in_node: false, user_gesture: false };
    if let Some(handlers) = root.get("platform").and_then(|p| p.get("on")).and_then(Value::as_object) {
        for event in sorted_keys(handlers) {
            let user_gesture = event_user_initiated(event);
            let at = format!("platform.on[{}]", stringify(&Value::String(event.clone())));
            uses.push((at.clone(), Use::Handler { event }));
            scan_value(&handlers[event.as_str()], &at, Scan { in_handler: true, user_gesture, ..none }, &mut uses);
        }
    }
    for (handler, path) in crate::fields::channel_handlers(spec) {
        if let Some(handler) = handler {
            scan_value(handler, &path, Scan { in_handler: true, ..none }, &mut uses);
        }
    }
    for (index, entry) in root.get("links").and_then(Value::as_array).into_iter().flatten().enumerate() {
        if let Some(actions) = entry.get("actions") {
            scan_value(actions, &format!("links[{index}].actions"), none, &mut uses);
        }
    }
    if let Some(node) = root.get("root") {
        scan_value(node, "root", none, &mut uses);
    }
    // `{platform:/pointer}` placeholders in text fields, outside `{data:...}` spans.
    for (node, path) in crate::semantic::walk_nodes(spec) {
        crate::fields::node_fields(node, &path, false, &mut |value, at, kind| {
            let Some(text) = value.as_str().filter(|_| kind == "text") else { return };
            let consumed = crate::gates::placeholder_spans(text, "data:");
            for (pointer, start, _) in crate::gates::placeholder_spans(text, "platform:") {
                if !consumed.iter().any(|(_, s, e)| *s <= start && start < *e) {
                    uses.push((at.to_owned(), Use::Read { pointer: Cow::Owned(pointer), condition: None }));
                }
            }
        });
    }
    uses
}

/// Every platform call in scan order.
pub(crate) fn call_uses(spec: &Value) -> Vec<CallUse<'_>> {
    platform_uses(spec)
        .into_iter()
        .filter_map(|(_, use_)| match use_ {
            Use::Call(call) => Some(call),
            _ => None,
        })
        .collect()
}

/// Whether the contract marks a `<module>.<call>` as `sensitive` (R1).
pub(crate) fn is_sensitive_call(call: Option<&str>) -> bool {
    let def = call.and_then(|name| name.split_once('.')).and_then(|(module, op)| module_def(module)?.get("calls")?.get(op));
    def.and_then(|d| d.get("sensitive")).and_then(Value::as_bool) == Some(true)
}

/// The library module rule (R1, `PrototypeLibraryModuleRule` and the host's
/// `sensitiveModuleLibraryError`): the first platform call or `platform.on` handler, in scan
/// order, whose contract definition is marked `sensitive`.
pub(crate) fn sensitive_module_error(spec: &Value) -> Failure {
    for (path, use_) in platform_uses(spec) {
        match use_ {
            Use::Call(call) => {
                let name = call.action.get("call").and_then(Value::as_str);
                if is_sensitive_call(name) {
                    return Some(fail(
                        call.path,
                        format!("Sensitive platform call {} is unavailable in a library", name.unwrap_or_default()),
                    ));
                }
            }
            Use::Handler { event }
                if event_module(event).is_some_and(|(_, def)| def.get("sensitive").and_then(Value::as_bool) == Some(true)) =>
            {
                return Some(fail(path, format!("Sensitive platform event {event} is unavailable in a library")));
            }
            _ => {}
        }
    }
    None
}

fn event_user_initiated(event: &str) -> bool {
    event_module(event).is_some_and(|(_, def)| def.get("userInitiated").and_then(Value::as_bool) == Some(true))
}

fn module_def(name: &str) -> Option<&'static Map<String, Value>> {
    contract().raw.get("platformModules").and_then(|m| m.get(name)).and_then(Value::as_object)
}

/// The module and definition of a `<module>.<event>` handler name, when both exist.
fn event_module(event: &str) -> Option<(&str, &'static Map<String, Value>)> {
    let (module, name) = event.split_once('.').filter(|(m, n)| !m.is_empty() && !n.is_empty())?;
    let def = module_def(module)?.get("events")?.get(name)?.as_object()?;
    Some((module, def))
}

/// What the spec declares that platform uses are checked against (`platformContext`).
struct Declared<'a> {
    platform: BTreeSet<String>,
    permissions: BTreeSet<String>,
    background: BTreeSet<String>,
    root: &'a Value,
    players: BTreeSet<&'a str>,
    previews: BTreeSet<&'a str>,
    web_views: BTreeSet<&'a str>,
}

impl<'a> Declared<'a> {
    fn of(spec: &'a Value) -> Self {
        let requires = spec.get("requires").filter(|r| r.is_object());
        let field = |name: &str| strings(requires.and_then(|r| r.get(name))).into_iter().collect();
        let permissions = requires
            .and_then(|r| r.get("permissions"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let nodes = crate::semantic::walk_nodes(spec);
        let ids = |kind: &str| -> BTreeSet<&'a str> {
            nodes
                .iter()
                .filter(|(node, _)| node.get("type").and_then(Value::as_str) == Some(kind))
                .filter_map(|(node, _)| node.get("id").and_then(Value::as_str))
                .collect()
        };
        // `prototypeMediaPlayers`: the root players, then each videoPlayer with an inline source.
        let mut players: BTreeSet<&str> = spec
            .get("media")
            .and_then(|m| m.get("players"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, _)| k.as_str())
            .collect();
        players.extend(
            nodes
                .iter()
                .filter(|(node, _)| node.get("type").and_then(Value::as_str) == Some("videoPlayer") && node.contains_key("source"))
                .filter_map(|(node, _)| node.get("id").and_then(Value::as_str)),
        );
        Declared {
            platform: field("platform"),
            permissions,
            background: field("background"),
            root: spec,
            players,
            previews: ids("cameraPreview"),
            web_views: ids("webView"),
        }
    }
}

/// The first platform vocabulary error after the root blocks (`prototypePlatformError`): each use
/// in scan order (`useError`, then a call's per-module rules). The per-action rules (reserved
/// emit names) run after it, with the secure storage rules (`emit_name_error`).
pub(crate) fn platform_errors(spec: &Value) -> Failure {
    let declared = Declared::of(spec);
    platform_uses(spec).iter().find_map(|(path, use_)| match use_ {
        Use::Handler { event } => handler_error(event, path, &declared),
        Use::Call(call) => call_error(call, &declared).or_else(|| gesture_error(call)).or_else(|| module_call_error(call, &declared)),
        Use::Read { pointer, condition } => read_error(pointer, path, &declared).or_else(|| comparison_error(pointer, *condition, path)),
        Use::Event { in_handler, in_timer } => event_error(*in_handler, *in_timer, path),
    })
}

fn not_declared(path: &str, module: &str) -> Failure {
    Some(fail(path, format!("Platform module {module} is not declared in requires.platform")))
}

/// A `platform.on` handler names a known event of a declared module; a sensor event needs its
/// sensor in the `sensors` block.
fn handler_error(event: &str, path: &str, declared: &Declared<'_>) -> Failure {
    let Some((module, _)) = event_module(event) else {
        return Some(fail(path, "Unknown platform event"));
    };
    if !declared.platform.contains(module) {
        return not_declared(path, module);
    }
    if module == "sensors" { sensor_use_error(&event["sensors.".len()..], path, declared.root) } else { None }
}

/// The sensor behind each `/platform/sensors` key and event (`SENSOR_OF`).
fn sensor_of(member: &str) -> Option<&'static str> {
    Some(match member {
        "pitchDeg" | "rollDeg" | "headingDeg" => "orientation",
        "steps" => "steps",
        "proximityNear" => "proximity",
        "lightLux" => "light",
        "shake" => "shake",
        _ => return None,
    })
}

/// `prototypeSensorUseError`: the device listens only to the sensors the block declares.
fn sensor_use_error(member: &str, path: &str, root: &Value) -> Failure {
    let sensor = sensor_of(member)?;
    let declared = root.get("sensors").and_then(Value::as_object).is_some_and(|s| s.contains_key(sensor));
    (!declared).then(|| fail(path, format!("Sensor {sensor} is not declared in the sensors block")))
}

/// `/platform` pointer tokens, unescaped.
fn pointer_tokens(pointer: &str) -> Vec<String> {
    pointer.get(1..).unwrap_or_default().split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect()
}

/// The state key a pointer reads when it is exactly `/<module>/<key>` (`prototypePlatformPointerKey`).
fn pointer_key(tokens: &[String]) -> Option<&str> {
    match tokens {
        [_, key] if !key.is_empty() => Some(key),
        _ => None,
    }
}

/// `readError`: a known, declared module and one of its state keys.
fn read_error(pointer: &str, path: &str, declared: &Declared<'_>) -> Failure {
    let tokens = pointer_tokens(pointer);
    let name = tokens.first().map_or("", String::as_str);
    let Some(module) = module_def(name) else {
        return Some(fail(path, format!("Unknown platform module {name}")));
    };
    if !declared.platform.contains(name) {
        return not_declared(path, name);
    }
    if !state_known(name, module, &tokens, declared) {
        return Some(fail(path, format!("Unknown platform state {pointer}")));
    }
    match pointer_key(&tokens) {
        Some(key) if name == "sensors" => sensor_use_error(key, path, declared.root),
        _ => None,
    }
}

/// `stateKnown`: realtime keys sit under a declared channel, media keys under a declared player,
/// notification channel keys under a declared channel; a module without a state table reads
/// anything.
fn state_known(name: &str, module: &Map<String, Value>, tokens: &[String], declared: &Declared<'_>) -> bool {
    let state = module.get("state").and_then(Value::as_object);
    let has = |key: &str| state.is_some_and(|s| s.contains_key(key));
    match name {
        "media" => tokens.len() == 4 && tokens[1] == "players" && declared.players.contains(tokens[2].as_str()) && has(&tokens[3]),
        "notifications" if tokens.get(1).is_some_and(|t| t == "channels") => {
            let channels = declared.root.get("notifications").and_then(|n| n.get("channels")).and_then(Value::as_array);
            tokens.len() == 4
                && channels.into_iter().flatten().any(|c| c.get("id").and_then(Value::as_str) == Some(tokens[2].as_str()))
                && tokens[3] == "blocked"
        }
        "notifications" => tokens.len() == 2 && has(&tokens[1]) && tokens[1] != "blocked",
        "realtime" => {
            let channels = declared.root.get("channels").and_then(Value::as_object);
            tokens.len() == 3 && channels.is_some_and(|c| c.contains_key(&tokens[1])) && (state.is_none() || has(&tokens[2]))
        }
        _ => state.is_none() || pointer_key(tokens).is_some_and(has),
    }
}

/// `comparisonError`: a portable `equals`/`notEquals` against a key whose value differs by
/// platform accepts the union of every platform's rule.
fn comparison_error(pointer: &str, condition: Option<&Map<String, Value>>, path: &str) -> Failure {
    let condition = condition?;
    let tokens = pointer_tokens(pointer);
    let module = module_def(tokens.first()?)?;
    let entry = module.get("state")?.get(pointer_key(&tokens).unwrap_or_default())?;
    let by_platform = entry.get("valueByPlatform")?.as_object()?;
    let rule = Rule {
        kind: "choice".into(),
        options: std::iter::once(entry.get("value")).flatten().chain(by_platform.values()).map(Rule::parse).collect(),
        ..Rule::default()
    };
    let base = path.strip_suffix(".platform").unwrap_or(path);
    ["equals", "notEquals"].iter().find_map(|op| check_value(condition.get(*op)?, &rule, &format!("{base}.{op}")))
}

/// `{event}` is bound only inside a `platform.on` handler, and never in a timer it starts.
fn event_error(in_handler: bool, in_timer: bool, path: &str) -> Failure {
    if !in_handler {
        return Some(fail(path, "{event} is only available inside a platform.on handler"));
    }
    in_timer.then(|| {
        fail(
            path,
            "{event} is unavailable in startTimer actions: copy the needed event fields into data or state before starting the timer",
        )
    })
}

/// The per-module call rules (`channelUseError`): the realtime channels, the root `auth` block, commerce catalog,
/// notification channels, media players, camera previews and webView nodes a call names.
fn module_call_error(use_: &CallUse<'_>, declared: &Declared<'_>) -> Failure {
    let path = &use_.path;
    let call = use_.action.get("call").and_then(Value::as_str).unwrap_or_default();
    let literal = |name: &str| use_.action.get("args")?.get(name)?.as_object()?.get("value")?.as_str();
    // AutoMobile's order: realtime, auth, commerce, notifications, media, camera, webView.
    if let Some(error) = crate::realtime::call_error(&use_.action, path, declared.root) {
        return Some(error);
    }
    if call.starts_with("auth.") && !declared.root.get("auth").is_some_and(Value::is_object) {
        return Some(fail(format!("{path}.call"), format!("{call} requires a root auth block")));
    }
    if call.starts_with("commerce.") {
        let Some(commerce) = declared.root.get("commerce").and_then(Value::as_object) else {
            return Some(fail(format!("{path}.call"), format!("{call} requires a root commerce block")));
        };
        let products = commerce.get("products").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let id = literal("productId")?;
        return (!products.iter().any(|p| p.get("id").and_then(Value::as_str) == Some(id)))
            .then(|| fail(format!("{path}.args.productId.value"), "Unknown product"));
    }
    if let Some(error) = crate::notify::call_error(&use_.action, path, declared.root) {
        return Some(error);
    }
    if let Some(error) = crate::media::call_error(&use_.action, path, &declared.players) {
        return Some(error);
    }
    if matches!(call, "camera.takePhoto" | "camera.startRecording" | "camera.stopRecording") {
        let preview = literal("preview")?;
        return (!declared.previews.contains(preview)).then(|| fail(format!("{path}.args.preview.value"), "Unknown camera preview"));
    }
    if matches!(call, "webview.back" | "webview.reload") {
        let node = literal("node")?;
        return (!declared.web_views.contains(node)).then(|| fail(format!("{path}.args.node.value"), "Unknown webView"));
    }
    None
}

/// A reserved emit name (`emitNameError`): `prototype_request` keeps its own message.
pub(crate) fn emit_name_error(action: &Map<String, Value>, path: &str) -> Failure {
    let name = action.get("name").and_then(Value::as_str).filter(|_| action.get("type").and_then(Value::as_str) == Some("emit"))?;
    (name != "prototype_request" && name.starts_with("prototype_"))
        .then(|| fail(format!("{path}.name"), "Emit names starting with prototype_ are reserved for runtime events"))
}

fn call_error(use_: &CallUse<'_>, declared: &Declared<'_>) -> Failure {
    let path = &use_.path;
    let action = use_.action.as_ref();
    let name = action.get("call").and_then(Value::as_str).unwrap_or_default();
    let Some((module, def)) = lookup(name) else {
        return Some(fail(format!("{path}.call"), "Unknown platform call"));
    };
    if !declared.platform.contains(module) {
        return Some(fail(format!("{path}.call"), format!("Platform module {module} is not declared in requires.platform")));
    }
    if let Some(permission) = def.permissions.iter().find(|p| !declared.permissions.contains(*p)) {
        return Some(fail(
            format!("{path}.call"),
            format!("Platform call {name} requires permission {permission} in requires.permissions"),
        ));
    }
    if let Some(mode) = def.background.iter().find(|b| !declared.background.contains(*b)) {
        return Some(fail(format!("{path}.call"), format!("Platform call {name} requires {mode} in requires.background")));
    }
    let empty = Map::new();
    let args = action.get("args").and_then(Value::as_object).unwrap_or(&empty);
    if let Some(error) = arguments_error(name, args, path, def) {
        return Some(error);
    }
    let at = format!("{path}.args");
    let cross = match name {
        "share.open" => share_arguments_error(args, &at, None),
        "links.open" => links_arguments_error(args, &at),
        "permissions.request" => permission_request_error(args, &at, &declared.permissions),
        _ => None,
    };
    if cross.is_some() {
        return cross;
    }
    let into = action.get("into").and_then(Value::as_str)?;
    into_error(into, "platform").map(|message| fail(format!("{path}.into"), message))
}

fn arguments_error(call: &str, args: &Map<String, Value>, path: &str, def: &CallDef) -> Failure {
    let mut names: Vec<&str> = def.args.keys().map(String::as_str).chain(args.keys().map(String::as_str)).collect();
    names.sort_by(|a, b| cmp_utf16(a, b));
    names.dedup();
    let base = format!("{path}.args");
    for name in names {
        let at = key_path(&base, name);
        let Some((optional, rule)) = def.args.get(name) else {
            let message = if call == "share.open" && name == "title" { "Unknown argument: use subject" } else { "Unknown argument" };
            return Some(fail(at, message));
        };
        let Some(value) = args.get(name) else {
            if *optional {
                continue;
            }
            return Some(fail(at, "Required argument"));
        };
        if let Some(error) = argument_value_error(call, name, value, &at, rule) {
            return Some(error);
        }
    }
    None
}

fn argument_value_error(call: &str, name: &str, value: &Value, at: &str, rule: &Rule) -> Failure {
    if value.is_string() {
        if call.starts_with("realtime.") && name == "channel" {
            return None;
        }
        return Some(fail(at, "Invalid union value"));
    }
    let literal = value.as_object().and_then(|binding| binding.get("value"))?;
    // Share keeps its portable string diagnostics; JSON envelopes still use the contract walk.
    if call == "share.open" && rule.kind == "string" {
        return None;
    }
    check_value(literal, rule, &format!("{at}.value"))
}

/// `platform` and `request` share this rule: a `/data` object member, never an array element.
pub(crate) fn into_error(into: &str, action: &str) -> Option<String> {
    if action == "platform" && (into == "/platform" || into.starts_with("/platform/")) {
        return Some("/platform is read-only: write a platform call result into /data".into());
    }
    let bound = into.split('/').map(|segment| if segment == "{index}" { "0" } else { segment }).collect::<Vec<_>>().join("/");
    let pointer = bound.strip_prefix("/data").filter(|p| bound.starts_with("/data/") && is_data_pointer(p));
    let Some(pointer) = pointer else {
        return Some(format!("{action} into is /data/<RFC 6901 pointer> and addresses a member of data"));
    };
    let last = &pointer[pointer.rfind('/').map_or(0, |i| i + 1)..];
    let element = last == "-" || (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()));
    element.then(|| format!("{action} into must name an object member, not an array element, so into__meta can be written beside it"))
}

fn gesture_error(use_: &CallUse<'_>) -> Failure {
    let name = use_.action.get("call").and_then(Value::as_str).unwrap_or_default();
    let needs = lookup(name).is_some_and(|(_, def)| def.user_gesture);
    (needs && !use_.user_gesture).then(|| {
        fail(
            &use_.path,
            format!("Side-effecting platform call {name} needs a user gesture: move it into onTap, onLongPress, onDoubleTap or onSubmit"),
        )
    })
}

/// Custom Tabs and SFSafariViewController load only web pages, so `inApp` needs an http(s) URL.
fn links_arguments_error(args: &Map<String, Value>, path: &str) -> Failure {
    let literal = |name: &str| args.get(name).and_then(Value::as_object).and_then(|b| b.get("value"));
    let url = literal("url").and_then(Value::as_str)?;
    let in_app = literal("mode").is_some_and(|m| m == "inApp");
    (in_app && !(url.starts_with("http:") || url.starts_with("https:")))
        .then(|| fail(format!("{path}.mode.value"), "links.open mode inApp requires an http or https url"))
}

/// `permissions.request` may only name permissions declared in `requires.permissions`.
fn permission_request_error(args: &Map<String, Value>, path: &str, declared: &BTreeSet<String>) -> Failure {
    let names = args.get("names").and_then(Value::as_object).and_then(|b| b.get("value")).and_then(Value::as_array)?;
    names.iter().enumerate().find_map(|(index, name)| {
        let name = name.as_str().filter(|n| !declared.contains(*n))?;
        Some(fail(format!("{path}.names.value[{index}]"), format!("Permission {name} is not declared in requires.permissions")))
    })
}

/// The strict policy's share asset check: with a complete uploaded-asset inventory, every share
/// asset must be in it (`shareAssetsError`), then every map marker icon.
pub(crate) fn share_assets_error(spec: &Value, ids: &BTreeSet<String>) -> Failure {
    for use_ in call_uses(spec) {
        if use_.action.get("call").and_then(Value::as_str) != Some("share.open") {
            continue;
        }
        let empty = Map::new();
        let args = use_.action.get("args").and_then(Value::as_object).unwrap_or(&empty);
        if let Some(error) = share_arguments_error(args, &format!("{}.args", use_.path), Some(ids)) {
            return Some(error);
        }
    }
    crate::semantic::walk_nodes(spec).into_iter().find_map(|(node, path)| {
        let asset = node.get("markers")?.get("icon")?.get("asset")?.as_str()?;
        // AutoMobile's `/\{[^{}]+\}/`: a placeholder is resolved at run time.
        let placeholder = asset.match_indices('{').any(|(open, _)| {
            let after = &asset[open + 1..];
            after.find(['{', '}']).is_some_and(|end| end > 0 && after.as_bytes()[end] == b'}')
        });
        (node.get("type").and_then(Value::as_str) == Some("map") && !placeholder && !ids.contains(asset))
            .then(|| fail(format!("{path}.markers.icon.asset"), "Unknown marker asset"))
    })
}

// Share (`prototypeShareValidation.ts`).

const SHARE_NAMES: [&str; 6] = ["contact", "files", "images", "subject", "text", "url"];
const CONTACT_NAMES: [&str; 6] = ["email", "name", "note", "org", "phone", "url"];
const SHARE_URL: &str = "Share URL must be absolute http(s) with a literal scheme";

fn limit(name: &str) -> usize {
    contract().limits.count(name)
}

/// The characters a share URL or file name may not hold (controls, spaces, bidi controls).
fn forbidden(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{20}' | '\u{7f}'..='\u{a0}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn state_key(text: &str) -> bool {
    contract().pattern_matches("stateKey", text)
}

/// Replaces each `{state}`, `{a.b}` and `{data:/pointer}` placeholder (JavaScript's
/// `/\{([^{}]*)\}/g`); other braces stay literal.
fn mask_template(text: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find(['{', '}']) {
            Some(end) if after.as_bytes()[end] == b'}' => {
                let token = &after[..end];
                let parts: Vec<&str> = token.split('.').collect();
                let known = state_key(token)
                    || (parts.len() == 2 && parts.iter().all(|p| state_key(p)))
                    || token.strip_prefix("data:").is_some_and(is_data_pointer);
                if known {
                    out.push_str(replacement);
                } else {
                    out.push_str(&rest[open..open + end + 2]);
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A literal http(s) scheme and a conservative portable authority grammar.
fn valid_url(text: &str, dynamic: bool) -> bool {
    let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    let start = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else {
        return false;
    };
    if text.chars().any(|c| forbidden(c) || c == '\\') {
        return false;
    }
    let candidate = if dynamic { mask_template(text, "1") } else { text.to_owned() };
    let tail = &candidate[start..];
    let authority = &tail[..tail.find(['/', '?', '#']).unwrap_or(tail.len())];
    if authority.is_empty() || authority.contains(['{', '}', '<', '>', '^', '|', '%', '@']) {
        return false;
    }
    let (valid, port) = if authority.starts_with('[') { ipv6_port(authority) } else { host_port(authority) };
    valid && valid_port(port)
}

fn valid_port(port: Option<&str>) -> bool {
    port.is_none_or(|p| {
        p.is_empty() || (p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u32>().is_ok_and(|n| n <= 65535))
    })
}

fn host_port(authority: &str) -> (bool, Option<&str>) {
    let parts: Vec<&str> = authority.split(':').collect();
    (parts.len() <= 2 && !parts[0].is_empty() && !parts[0].contains(['[', ']']), parts.get(1).copied())
}

fn ipv6_port(authority: &str) -> (bool, Option<&str>) {
    let Some(end) = authority.find(']') else { return (false, None) };
    let halves: Vec<&str> = authority[1..end].split("::").collect();
    let groups: Vec<&str> = halves.iter().filter(|h| !h.is_empty()).flat_map(|h| h.split(':')).collect();
    let hex = |g: &&str| (1..=4).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_hexdigit());
    let address = halves.len() <= 2 && groups.iter().all(hex) && if halves.len() == 1 { groups.len() == 8 } else { groups.len() < 8 };
    let tail = &authority[end + 1..];
    (address && (tail.is_empty() || tail.starts_with(':')), tail.strip_prefix(':'))
}

fn text_error(value: &Value, path: &str) -> Failure {
    let Some(text) = value.as_str() else { return Some(fail(path, "Expected share string")) };
    (text.len() > limit("MAX_PROTOTYPE_SHARE_TEXT_BYTES")).then(|| fail(path, "Share string exceeds 65536 UTF-8 bytes"))
}

/// The text of a scalar as JavaScript's `String(value)` spells it, for the URL rules.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => stringify(other),
    }
}

fn asset_error(value: &Value, path: &str, dynamic: bool, assets: Option<&BTreeSet<String>>) -> Failure {
    let form = value.as_object().filter(|f| f.len() == 1);
    if dynamic && form.and_then(|f| f.get("data")).and_then(Value::as_str).is_some_and(is_data_pointer) {
        return None;
    }
    let id = match value {
        Value::String(id) => Some(id.as_str()),
        _ => form.and_then(|f| f.get("asset")).and_then(Value::as_str),
    };
    let Some(id) = id.filter(|id| !id.is_empty() && !id.contains(['{', '}'])) else {
        return Some(fail(path, "Expected uploaded asset id or data binding"));
    };
    assets.is_some_and(|a| !a.contains(id)).then(|| fail(path, "Unknown share asset"))
}

fn string_error(name: &str, value: &Value, path: &str, dynamic: bool) -> Failure {
    text_error(value, path).or_else(|| {
        let text = value.as_str().unwrap_or_default();
        (name == "url" && !text.is_empty() && !valid_url(text, dynamic)).then(|| fail(path, SHARE_URL))
    })
}

/// The sorted union of an object's keys and the keys it must have.
fn keys_with<'a>(form: &'a Map<String, Value>, required: &[&'a str]) -> Vec<&'a str> {
    let mut keys: Vec<&str> = form.keys().map(String::as_str).chain(required.iter().copied()).collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    keys.dedup();
    keys
}

fn contact_error(value: &Value, path: &str, dynamic: bool) -> Failure {
    let Some(form) = value.as_object() else { return Some(fail(path, "Expected share contact object")) };
    for key in keys_with(form, &["name"]) {
        let at = key_path(path, key);
        if !CONTACT_NAMES.contains(&key) {
            return Some(fail(at, "Unknown contact field"));
        }
        let Some(field) = form.get(key) else { return Some(fail(at, "Required contact name")) };
        if let Some(error) = text_error(field, &at) {
            return Some(error);
        }
        if key == "name" && contract().pattern_matches("blankText", &js_string(field)) {
            return Some(fail(at, "Required contact name"));
        }
        if key == "url" && !valid_url(&js_string(field), dynamic) {
            return Some(fail(at, SHARE_URL));
        }
    }
    None
}

fn file_name_error(value: &Value, path: &str, dynamic: bool) -> Failure {
    let name = value.as_str().map(|text| if dynamic { mask_template(text, "x") } else { text.to_owned() });
    let bad = name.is_none_or(|name| {
        name.is_empty()
            || name.starts_with('.')
            || name.chars().any(|c| c == '/' || c == '\\' || (c != ' ' && forbidden(c)))
            || name.len() > 128
    });
    bad.then(|| fail(path, "Share file name must be 1 to 128 UTF-8 bytes, with no leading dot, separators or controls"))
}

fn mime_token(text: &str) -> bool {
    let token = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c));
    text.split_once('/').is_some_and(|(kind, sub)| token(kind) && token(sub))
}

fn mime_error(value: &Value, path: &str, dynamic: bool) -> Failure {
    if dynamic && value.as_str().is_some_and(|text| mask_template(text, "x") != text) {
        return None;
    }
    (!value.as_str().is_some_and(mime_token)).then(|| fail(path, "Share mimeType must be a type/subtype token"))
}

fn file_error(value: &Value, path: &str, dynamic: bool, assets: Option<&BTreeSet<String>>) -> Failure {
    let Some(file) = value.as_object() else { return Some(fail(path, "Expected share file object")) };
    for key in keys_with(file, &["asset", "mimeType", "name"]) {
        let at = key_path(path, key);
        let field = file.get(key).unwrap_or(&Value::Null);
        let error = match key {
            "asset" => asset_error(field, &at, false, assets),
            "mimeType" => mime_error(field, &at, dynamic),
            "name" => file_name_error(field, &at, dynamic),
            _ => Some(fail(at, "Unknown file field")),
        };
        if error.is_some() {
            return error;
        }
    }
    None
}

fn array_error(name: &str, value: &Value, path: &str, dynamic: bool, assets: Option<&BTreeSet<String>>) -> Failure {
    let Some(items) = value.as_array() else { return Some(fail(path, "Expected share array")) };
    let max = limit(if name == "images" { "MAX_PROTOTYPE_SHARE_IMAGES" } else { "MAX_PROTOTYPE_SHARE_FILES" });
    if items.is_empty() || items.len() > max {
        return Some(fail(path, format!("Share {name} must contain 1 to {max} items")));
    }
    items.iter().enumerate().find_map(|(index, entry)| {
        let at = format!("{path}[{index}]");
        if name == "images" { asset_error(entry, &at, dynamic, assets) } else { file_error(entry, &at, dynamic, assets) }
    })
}

/// Share semantics after the call table has checked argument names and bindings: literal
/// `{value}` arguments only (bound ones are checked once they resolve on the device).
fn share_arguments_error(args: &Map<String, Value>, path: &str, assets: Option<&BTreeSet<String>>) -> Failure {
    for name in sorted_keys(args) {
        let at = key_path(path, name);
        if !SHARE_NAMES.contains(&name.as_str()) {
            return Some(fail(at, if name == "title" { "Unknown argument: use subject" } else { "Unknown argument" }));
        }
        let Some(literal) = args[name.as_str()].as_object().and_then(|b| b.get("value")) else { continue };
        let at = format!("{at}.value");
        let error = match name.as_str() {
            "text" | "subject" | "url" => string_error(name, literal, &at, true),
            "contact" => contact_error(literal, &at, true),
            _ => array_error(name, literal, &at, true, assets),
        };
        if error.is_some() {
            return error;
        }
    }
    let content = ["text", "url", "images", "files", "contact"].iter().any(|name| {
        let Some(binding) = args.get(*name) else { return false };
        match binding.as_object().and_then(|b| b.get("value")) {
            None => true,
            Some(Value::String(text)) => !contract().pattern_matches("blankText", text),
            Some(_) => true,
        }
    });
    (!content).then(|| fail(path, "Share requires text, url, images, files or contact"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_mask_only_known_placeholders() {
        assert_eq!(mask_template("a{name}b{x.y}c{data:/p}d{not ok}e{", "1"), "a1b1c1d{not ok}e{");
        assert_eq!(mask_template("{{name}}", "x"), "{x}");
    }

    #[test]
    fn urls_follow_the_portable_grammar() {
        for good in ["https://example.com", "HTTP://a.b:80/x?y#z", "http://[::1]:8080/", "http://[1:2:3:4:5:6:7:8]"] {
            assert!(valid_url(good, false), "{good}");
        }
        for bad in [
            "data:x",
            "https://",
            "https://a b",
            "https://u@h",
            "https://h:99999",
            "https://[::1",
            "http://a:b:c",
            "https://\\h",
            "https://[::1]é/",
            "https://[::1]x",
        ] {
            assert!(!valid_url(bad, false), "{bad}");
        }
        assert!(valid_url("https://{host}/x", true));
        assert!(!valid_url("https://{host}/x", false));
    }

    #[test]
    fn into_names_a_data_object_member() {
        assert_eq!(into_error("/data/result", "platform"), None);
        assert_eq!(into_error("/data/rows/{index}/x", "platform"), None);
        assert!(into_error("/data/rows/{index}", "platform").is_some_and(|m| m.contains("array element")));
        assert!(into_error("/state/x", "platform").is_some_and(|m| m.contains("RFC 6901")));
        assert!(into_error("/data", "platform").is_some_and(|m| m.contains("RFC 6901")));
    }

    #[test]
    fn mime_tokens_are_type_and_subtype() {
        assert!(mime_token("text/plain"));
        assert!(!mime_token("text"));
        assert!(!mime_token("text/plain/x"));
        assert!(!mime_token("text/"));
    }
}
