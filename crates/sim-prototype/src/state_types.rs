//! The state type checks, the last of AutoMobile's semantic checks (`stateTypeErrors` in
//! `prototypeValidation.ts`, rules from `prototypeBindingValidation.ts`, `prototypeAdaptive.ts`,
//! `prototypeRequest.ts` and `prototypeCheckValidation.ts`): every control against the declared
//! state it binds, state actions against their keys, a `setState` against the controls its key
//! drives, request and platform status keys, and validation checks with their portable patterns.
//!
//! Inside a `repeat` template a node or action whose state keys hold placeholders is checked once
//! per item with its keys bound (`repeatKeyInstances`), and its errors name the item. Keys bound
//! from a route, or from a repeat's `derive`, are bound only on the device and are skipped, as is
//! a template over a `derived` source, whose rows the host does not compute here.

use crate::json::utf16_len;
use crate::pointer::resolve_pointer;
use crate::validate::{Ctx, Failure, Located, ValidationError, fail};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;

type Raw = Map<String, Value>;

/// A node or action as the checks see it: its keys bound for one repeat item, if any.
struct Bound<'a> {
    value: Cow<'a, Raw>,
    path: &'a str,
    item: Option<usize>,
    /// An action whose `value` holds a placeholder: its type is not known statically.
    operand_templated: bool,
}

/// The first state type error over the walked nodes and actions.
pub(crate) fn state_type_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let (nodes, actions) = rendered(ctx);
    let scopes = key_scopes(spec);
    let nodes: Vec<Bound<'_>> = key_instances(&scopes, &nodes).into_iter().filter(|b| !route_bound_keys(&b.value)).collect();
    let actions: Vec<Bound<'_>> = key_instances(&scopes, &actions).into_iter().filter(|b| !route_bound_keys(&b.value)).collect();
    let empty = Raw::new();
    let state = spec.get("state").and_then(Value::as_object).unwrap_or(&empty);
    binding_errors(&nodes, state)
        .or_else(|| list_item_binding_errors(&nodes, state))
        .or_else(|| sheet_binding_errors(&nodes, state))
        .or_else(|| state_action_errors(&nodes, &actions, state))
        .or_else(|| check_errors(&nodes, &actions, state))
}

/// The walked nodes and actions less those under an iOS `bottomAccessory`, which is validated
/// structurally but never drawn (`excludeAccessoryReferences`).
fn rendered<'c, 'a>(ctx: &'c Ctx<'a>) -> (Vec<&'c Located<'a>>, Vec<&'c Located<'a>>) {
    let ignored: Vec<String> = ctx
        .nodes
        .iter()
        .filter(|n| n.value.get("ios").and_then(|ios| ios.get("bottomAccessory")).is_some_and(Value::is_object))
        .map(|n| format!("{}.ios.bottomAccessory", n.path))
        .collect();
    let drawn = |l: &&Located<'_>| {
        !ignored.iter().any(|p| l.path == *p || l.path.starts_with(&format!("{p}.")) || l.path.starts_with(&format!("{p}[")))
    };
    (ctx.nodes.iter().filter(drawn).collect(), ctx.actions.iter().filter(drawn).collect())
}

fn for_item(mut error: ValidationError, item: Option<usize>) -> ValidationError {
    if let Some(item) = item {
        error.message = format!("{} (repeat item {item})", error.message);
    }
    error
}

fn text<'v>(value: &'v Raw, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn kind(value: &Raw) -> &str {
    text(value, "type").unwrap_or_default()
}

/// What JavaScript's `String(x)` gives a state key field (a contract-valid key is a string).
fn key_name(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(other) => render_scalar(other),
        None => "undefined".into(),
    }
}

fn is_number(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

fn number_valid(value: Option<&Value>, min: f64, max: f64) -> bool {
    value.and_then(Value::as_f64).is_some_and(|n| n.fract() == 0.0 && n >= min && n <= max)
}

/// JavaScript's SameValueZero, as a `Set` compares: objects and arrays are never equal.
fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(a @ (Value::String(_) | Value::Bool(_) | Value::Null)), Some(b)) => a == b,
        _ => false,
    }
}

fn has_duplicate<'v>(values: impl Iterator<Item = Option<&'v Value>>) -> Option<usize> {
    let mut seen: Vec<Option<&Value>> = Vec::new();
    for (index, value) in values.enumerate() {
        if seen.iter().any(|s| same_value(*s, value)) {
            return Some(index);
        }
        seen.push(value);
    }
    None
}

// ---- Adaptive (`prototypeAdaptive.ts`) ----

const ADAPTIVE_SLOTS: [&str; 5] = ["list", "detail", "content", "main", "supporting"];

fn adaptive_error(value: &Raw, path: &str, state: &Raw) -> Failure {
    if kind(value) != "adaptive" {
        return None;
    }
    let fields: &[&str] = match text(value, "kind") {
        Some("listDetail") => &["list", "detail", "selectionKey"],
        Some("navigationSuite") => &["items", "stateKey", "content"],
        Some("supporting") => &["main", "supporting", "openKey"],
        _ => &[],
    };
    if let Some(field) = fields.iter().find(|f| !value.contains_key(**f)) {
        return Some(fail(format!("{path}.{field}"), "Required field"));
    }
    let all = ADAPTIVE_SLOTS.iter().chain(&["items", "selectionKey", "stateKey", "openKey"]);
    if let Some(field) = all.into_iter().find(|f| value.contains_key(**f) && !fields.contains(f)) {
        return Some(fail(format!("{path}.{field}"), "Field is not allowed for adaptive kind"));
    }
    let adaptive = key_name(value.get("kind"));
    let field = match adaptive.as_str() {
        "supporting" => "openKey",
        "listDetail" => "selectionKey",
        _ => "stateKey",
    };
    let key = key_name(value.get(field));
    let stored = state.get(&key);
    let (wanted, fits) = if field == "openKey" {
        ("boolean", stored.is_some_and(Value::is_boolean))
    } else {
        ("string", stored.is_some_and(Value::is_string))
    };
    if !fits {
        return Some(fail(format!("{path}.{field}"), format!("Adaptive {adaptive} requires a declared {wanted} state key")));
    }
    if adaptive != "navigationSuite" {
        return None;
    }
    let items = value.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if let Some(index) = has_duplicate(items.iter().map(|item| item.as_object().and_then(|o| o.get("value")))) {
        return Some(fail(format!("{path}.items[{index}].value"), "Duplicate adaptive item value"));
    }
    let named = items.iter().any(|item| same_value(item.as_object().and_then(|o| o.get("value")), stored));
    (!named).then(|| fail(format!("{path}.stateKey"), "Adaptive navigationSuite state must name an item value"))
}

// ---- Controls (`prototypeBindingValidation.ts`) ----

fn radio_group_errors(value: &Raw, path: &str, stored: Option<&Value>) -> Failure {
    let name = match kind(value) {
        "select" => "Select",
        "segmentedButton" => "Segmented button",
        _ => "Radio group",
    };
    if !stored.is_some_and(Value::is_string) {
        return Some(fail(format!("{path}.stateKey"), format!("{name} requires a string state key")));
    }
    let options = value.get("options").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let index = has_duplicate(options.iter().map(|o| o.as_object().and_then(|o| o.get("value"))))?;
    let message = if kind(value) == "select" { "Duplicate select option value" } else { "Duplicate radio option value" };
    Some(fail(format!("{path}.options[{index}].value"), message))
}

fn progress_errors(value: &Raw, path: &str, stored: Option<&Value>) -> Failure {
    if text(value, "stateKey").is_none() {
        return value.contains_key("max").then(|| fail(format!("{path}.max"), "Requires stateKey"));
    }
    let max = value.get("max").and_then(Value::as_f64).unwrap_or(1.0);
    if max <= 0.0 {
        return Some(fail(format!("{path}.max"), "Progress max must be greater than 0"));
    }
    let fits = stored.and_then(Value::as_f64).is_some_and(|n| (0.0..=max).contains(&n));
    (!fits).then(|| fail(format!("{path}.stateKey"), "Progress requires a numeric state key within 0 and max"))
}

fn time_picker_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    for (field, max, message) in [
        ("hourKey", 23.0, "Time picker hour requires an integer 0..23 state key"),
        ("minuteKey", 59.0, "Time picker minute requires an integer 0..59 state key"),
    ] {
        let stored = text(value, field).and_then(|key| state.get(key));
        if !number_valid(stored, 0.0, max) {
            return Some(fail(format!("{path}.{field}"), message));
        }
    }
    (value.get("hourKey") == value.get("minuteKey"))
        .then(|| fail(format!("{path}.minuteKey"), "Time picker hour and minute keys must differ"))
}

const DAYS_IN_MONTH: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// A `YYYY-MM-DD` calendar date in 1900..2100, the Material date picker's year range.
fn is_prototype_date(value: Option<&Value>) -> bool {
    let Some(text) = value.and_then(Value::as_str) else { return false };
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 10 && bytes.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
    if !shaped {
        return false;
    }
    let field = |range: std::ops::Range<usize>| text[range].parse::<u32>().unwrap_or_default();
    let (year, month, day) = (field(0..4), field(5..7), field(8..10));
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = if month == 2 && leap { Some(29) } else { month.checked_sub(1).and_then(|m| DAYS_IN_MONTH.get(m as usize).copied()) };
    (1900..=2100).contains(&year) && days.is_some_and(|days| (1..=days).contains(&day))
}

fn trailing_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let trailing = value.get("trailing").and_then(Value::as_object).filter(|_| kind(value) == "listItem")?;
    let key = text(trailing, "stateKey")?;
    (!state.get(key).is_some_and(Value::is_boolean))
        .then(|| fail(format!("{path}.trailing.stateKey"), "Toggle control requires a boolean state key"))
}

fn step_fits_range(step: f64, range: f64) -> bool {
    let count = range / step;
    // JavaScript's Math.round rounds halves up; `count` is positive here.
    step > 0.0 && count >= 1.0 && (count - (count + 0.5).floor()).abs() < 1e-9
}

fn slider_errors(value: &Raw, path: &str, stored: Option<&Value>) -> Failure {
    let (Some(min), Some(max)) = (value.get("min").and_then(Value::as_f64), value.get("max").and_then(Value::as_f64)) else {
        return Some(fail(format!("{path}.max"), "Slider max must be greater than min"));
    };
    if min >= max {
        return Some(fail(format!("{path}.max"), "Slider max must be greater than min"));
    }
    if let Some(step) = value.get("step").and_then(Value::as_f64)
        && !step_fits_range(step, max - min)
    {
        return Some(fail(format!("{path}.step"), "Slider step must be positive and divide the range evenly"));
    }
    let fits = stored.and_then(Value::as_f64).is_some_and(|n| n >= min && n <= max);
    (!fits).then(|| fail(format!("{path}.stateKey"), "Slider requires a numeric state key within min and max"))
}

fn chip_errors(value: &Raw, path: &str, stored: Option<&Value>) -> Failure {
    let bound = text(value, "stateKey").is_some();
    let variant = value.get("variant");
    let filter = variant.and_then(Value::as_str) == Some("filter");
    if filter && !bound {
        return Some(fail(format!("{path}.stateKey"), "Filter chip requires a boolean state key"));
    }
    if variant.is_some() && !filter && bound {
        return Some(fail(format!("{path}.stateKey"), "Only a filter chip can bind a state key"));
    }
    (bound && !stored.is_some_and(Value::is_boolean)).then(|| fail(format!("{path}.stateKey"), "Filter chip requires a boolean state key"))
}

fn multiline_errors(value: &Raw, path: &str) -> Failure {
    let first = |fields: [&'static str; 2]| fields.into_iter().find(|f| value.contains_key(*f));
    if value.get("multiline") != Some(&Value::Bool(true)) {
        return first(["minLines", "maxLines"]).map(|field| fail(format!("{path}.{field}"), "Requires multiline: true"));
    }
    if value.get("secure") == Some(&Value::Bool(true)) || text(value, "keyboardType") == Some("password") {
        return Some(fail(format!("{path}.multiline"), "Multiline text cannot be secure"));
    }
    first(["imeAction", "onSubmit"]).map(|field| fail(format!("{path}.{field}"), "Multiline text has no IME action"))
}

fn text_field_errors(value: &Raw, path: &str, stored: Option<&Value>) -> Failure {
    if let Some(error) = multiline_errors(value, path) {
        return Some(error);
    }
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    if let (Some(min), Some(max)) = (number("minLines"), number("maxLines"))
        && min > max
    {
        return Some(fail(format!("{path}.minLines"), "minLines cannot exceed maxLines"));
    }
    if let (Some(stored), Some(max)) = (stored.and_then(Value::as_str), number("maxLength"))
        && utf16_len(stored) as f64 > max
    {
        return Some(fail(format!("{path}.stateKey"), "Text field value exceeds maxLength"));
    }
    None
}

fn component_binding_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let stored = text(value, "stateKey").and_then(|key| state.get(key));
    let kind = kind(value);
    if matches!(kind, "textField" | "searchBar") && !stored.is_some_and(Value::is_string) {
        return Some(fail(format!("{path}.stateKey"), "Text field requires a string state key"));
    }
    if kind == "searchBar"
        && let Some(key) = text(value, "activeKey")
        && !state.get(key).is_some_and(Value::is_boolean)
    {
        return Some(fail(format!("{path}.activeKey"), "Search bar requires a boolean active key"));
    }
    if matches!(kind, "switch" | "checkbox") && !stored.is_some_and(Value::is_boolean) {
        return Some(fail(format!("{path}.stateKey"), "Toggle control requires a boolean state key"));
    }
    match kind {
        "slider" => slider_errors(value, path, stored),
        "textField" => text_field_errors(value, path, stored),
        "select" | "radioGroup" | "segmentedButton" => radio_group_errors(value, path, stored),
        "chip" => chip_errors(value, path, stored),
        "fab" => (value.get("label").is_some_and(Value::is_string) && value.contains_key("size"))
            .then(|| fail(format!("{path}.size"), "Extended FAB cannot set size")),
        "progress" => progress_errors(value, path, stored),
        "timePicker" => time_picker_errors(value, path, state),
        "datePicker" => (!is_prototype_date(stored))
            .then(|| fail(format!("{path}.stateKey"), "Date picker requires a YYYY-MM-DD state key in 1900..2100")),
        _ => None,
    }
}

/// A tab bar, bottom navigation or pager bound to a key selects a nonnegative integer index.
fn selection_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let key = text(value, "stateKey").filter(|_| matches!(kind(value), "tabBar" | "bottomNav" | "pager"))?;
    (!number_valid(state.get(key), 0.0, f64::INFINITY))
        .then(|| fail(format!("{path}.stateKey"), "Selection requires a nonnegative integer state key"))
}

fn binding_errors(nodes: &[Bound<'_>], state: &Raw) -> Failure {
    nodes.iter().find_map(|b| {
        adaptive_error(&b.value, b.path, state)
            .or_else(|| component_binding_errors(&b.value, b.path, state))
            .or_else(|| selection_errors(&b.value, b.path, state))
            .map(|e| for_item(e, b.item))
    })
}

fn list_item_binding_errors(nodes: &[Bound<'_>], state: &Raw) -> Failure {
    nodes.iter().find_map(|b| trailing_errors(&b.value, b.path, state).map(|e| for_item(e, b.item)))
}

/// Nodes opened by a boolean `openWhen` key, by the name their errors use.
fn modal_name(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "tooltip" => "Tooltip",
        "drawer" => "Drawer",
        "bottomSheet" => "Sheet",
        "dialog" => "Dialog",
        "menu" => "Menu",
        "snackbar" => "Snackbar",
        _ => return None,
    })
}

fn open_when_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let name = modal_name(kind(value))?;
    let key = value.get("openWhen").and_then(Value::as_object).and_then(|o| text(o, "key"))?;
    let stored = state.get(key)?;
    (!stored.is_boolean()).then(|| fail(format!("{path}.openWhen.key"), format!("{name} requires a boolean state key")))
}

fn refresh_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let kind = kind(value);
    let refresh = value.get("refresh").and_then(Value::as_object).filter(|_| matches!(kind, "scroll" | "list"))?;
    if text(value, "axis") == Some("horizontal") {
        return Some(fail(format!("{path}.refresh"), format!("Pull-to-refresh needs a vertical {kind}")));
    }
    let key = text(refresh, "stateKey")?;
    ((state.contains_key(key) || kind == "list") && !state.get(key).is_some_and(Value::is_boolean))
        .then(|| fail(format!("{path}.refresh.stateKey"), "Refresh requires a boolean state key"))
}

fn at_end_key_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    let key = text(value, "atEndKey").filter(|_| kind(value) == "scroll")?;
    (!state.get(key).is_some_and(Value::is_boolean))
        .then(|| fail(format!("{path}.atEndKey"), "atEndKey must name a declared boolean state key"))
}

fn sheet_binding_errors(nodes: &[Bound<'_>], state: &Raw) -> Failure {
    nodes.iter().find_map(|b| {
        open_when_errors(&b.value, b.path, state)
            .or_else(|| refresh_errors(&b.value, b.path, state))
            .or_else(|| at_end_key_errors(&b.value, b.path, state))
            .map(|e| for_item(e, b.item))
    })
}

/// Every state key a node binds: `stateKey`, adaptive keys, time picker keys, a trailing control,
/// a refresh, `atEndKey` and `openWhen`.
fn bound_keys(value: &Raw) -> Vec<&str> {
    let kind = kind(value);
    let adaptive = kind == "adaptive";
    let sub = |part: &str, key: &str| value.get(part).and_then(Value::as_object).and_then(|o| text(o, key));
    [
        text(value, "stateKey"),
        text(value, "selectionKey").filter(|_| adaptive),
        text(value, "openKey").filter(|_| adaptive),
        text(value, "activeKey"),
        text(value, "hourKey"),
        text(value, "minuteKey"),
        sub("trailing", "stateKey"),
        sub("refresh", "stateKey").filter(|_| matches!(kind, "scroll" | "list")),
        text(value, "atEndKey").filter(|_| kind == "scroll"),
        sub("openWhen", "key").filter(|_| modal_name(kind).is_some()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The first binding rule a control breaks: the rules that check the declared state.
fn control_errors(value: &Raw, path: &str, state: &Raw) -> Failure {
    adaptive_error(value, path, state)
        .or_else(|| component_binding_errors(value, path, state))
        .or_else(|| selection_errors(value, path, state))
        .or_else(|| trailing_errors(value, path, state))
        .or_else(|| open_when_errors(value, path, state))
        .or_else(|| refresh_errors(value, path, state))
        .or_else(|| at_end_key_errors(value, path, state))
}

/// `{generate: "id"}`, `{now}` and `{lastGenerated: true}`: written by the runtime.
fn generated_form(value: &Value) -> bool {
    let Some(binding) = value.as_object().filter(|b| b.len() == 1) else { return false };
    binding.get("generate").and_then(Value::as_str) == Some("id")
        || matches!(binding.get("now").and_then(Value::as_str), Some("epochMs" | "iso"))
        || binding.get("lastGenerated") == Some(&Value::Bool(true))
}

fn dynamic_state_value(value: &Value) -> bool {
    value.as_object().is_some_and(|o| ["event", "platform", "link"].iter().any(|k| o.contains_key(*k)))
}

/// A `setState` must leave every control bound to its key valid. A key no control binds, a key
/// bound by controls of different types and a templated or dynamic value are not checked.
fn set_state_binding_errors(action: &Bound<'_>, nodes: &[Bound<'_>], state: &Raw) -> Failure {
    let key = text(&action.value, "key")?;
    let value = action.value.get("value")?;
    if action.operand_templated || dynamic_state_value(value) || generated_form(value) {
        return None;
    }
    let controls: Vec<&Bound<'_>> = nodes.iter().filter(|n| bound_keys(&n.value).contains(&key)).collect();
    let types: BTreeSet<String> = controls.iter().map(|n| key_name(n.value.get("type"))).collect();
    if types.len() != 1 {
        return None;
    }
    // A linkify `{match}` writes the matched text, so it is checked as a string.
    let matched = value.get("match").is_some_and(Value::is_string);
    let mut written = state.clone();
    written.insert(key.to_owned(), if matched { Value::String(String::new()) } else { value.clone() });
    controls.iter().find_map(|control| {
        let error = control_errors(&control.value, control.path, &written)?;
        Some(fail(
            format!("{}.value", action.path),
            format!("setState value does not fit the control bound to \"{key}\": {}", error.message),
        ))
    })
}

/// A request's upload progress key, then a request or platform call's status key.
fn status_key_error(action: &Raw, path: &str, state: &Raw) -> Failure {
    let kind = kind(action);
    if kind == "request"
        && let Some(key) = text(action, "progressKey")
    {
        let upload =
            action.get("body").and_then(Value::as_object).is_some_and(|b| ["multipart", "form", "file"].iter().any(|k| b.contains_key(*k)));
        if !upload {
            return Some(fail(format!("{path}.progressKey"), "progressKey requires an upload body"));
        }
        let fits = state.get(key).and_then(Value::as_f64).is_some_and(|n| (0.0..=100.0).contains(&n));
        if !fits {
            return Some(fail(format!("{path}.progressKey"), "progressKey requires a declared number state key from 0 to 100"));
        }
    }
    let key = text(action, "statusKey").filter(|_| matches!(kind, "request" | "platform"))?;
    match state.get(key) {
        None => Some(fail(format!("{path}.statusKey"), "statusKey must name a declared state key")),
        Some(stored) => (!stored.is_string()).then(|| fail(format!("{path}.statusKey"), "statusKey requires a string state key")),
    }
}

fn state_action_errors(nodes: &[Bound<'_>], actions: &[Bound<'_>], state: &Raw) -> Failure {
    for action in actions {
        let (value, path) = (&action.value, action.path);
        let rule = match kind(value) {
            "toggle" => Some((state_is_boolean as fn(Option<&Value>) -> bool, "Toggle requires a boolean state key")),
            "increment" => Some((is_number as fn(Option<&Value>) -> bool, "Increment requires a numeric state key")),
            "decrement" => Some((is_number as fn(Option<&Value>) -> bool, "Decrement requires a numeric state key")),
            _ => None,
        };
        if let (Some((check, message)), Some(key)) = (rule, text(value, "key"))
            && !check(state.get(key))
        {
            return Some(for_item(fail(format!("{path}.key"), message), action.item));
        }
        let written =
            if kind(value) == "setState" { set_state_binding_errors(action, nodes, state) } else { status_key_error(value, path, state) };
        if let Some(error) = written {
            return Some(for_item(error, action.item));
        }
    }
    None
}

fn state_is_boolean(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_boolean)
}

// ---- Checks (`prototypeCheckValidation.ts`) ----

fn fits_control(check: &str, kind: &str) -> bool {
    let controls = crate::contract::contract().raw.get("checkControls").and_then(|c| c.get(check)).and_then(Value::as_array);
    controls.is_none_or(|types| types.iter().any(|t| t.as_str() == Some(kind)))
}

fn node_check_errors(node: &Raw, path: &str) -> Failure {
    let empty = Raw::new();
    let checks: Vec<&Raw> = node
        .get("checks")
        .and_then(Value::as_array)
        .map(|c| c.iter().map(|c| c.as_object().unwrap_or(&empty)).collect())
        .unwrap_or_default();
    for (index, check) in checks.iter().enumerate() {
        let check_kind = check.keys().find(|k| *k != "message").map(String::as_str).unwrap_or_default();
        let at = format!("{path}.checks[{index}].{check_kind}");
        let node_kind = key_name(node.get("type"));
        if !fits_control(check_kind, &node_kind) {
            return Some(fail(at, format!("Check {check_kind} does not fit {node_kind}")));
        }
        if let Some(message) = text(check, "pattern").and_then(crate::check_pattern::check_pattern_error) {
            return Some(fail(at, message));
        }
    }
    for (lower, upper) in [("min", "max"), ("minLength", "maxLength")] {
        let values = |key: &str| checks.iter().filter_map(|c| c.get(key).and_then(Value::as_f64)).collect::<Vec<f64>>();
        let (lows, highs) = (values(lower), values(upper));
        let high = highs.iter().copied().fold(f64::INFINITY, f64::min);
        if !lows.is_empty() && !highs.is_empty() && lows.iter().copied().fold(f64::NEG_INFINITY, f64::max) > high {
            let index = checks.iter().position(|c| c.get(upper).and_then(Value::as_f64) == Some(high)).unwrap_or_default();
            return Some(fail(format!("{path}.checks[{index}].{upper}"), format!("{lower} exceeds {upper}")));
        }
    }
    None
}

fn validity_key_error(value: &Value, path: &str, keys: &BTreeSet<String>) -> Failure {
    let requested = match value {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    requested
        .iter()
        .any(|key| !key.as_str().is_some_and(|k| keys.contains(k)))
        .then(|| fail(path, "Validity key must be declared state with at least one check"))
}

fn condition_error(value: Option<&Value>, path: &str, keys: &BTreeSet<String>) -> Failure {
    let condition = value?.as_object()?;
    if let Some(valid) = condition.get("valid") {
        return validity_key_error(valid, path, keys);
    }
    if condition.contains_key("not") {
        return condition_error(condition.get("not"), &format!("{path}.not"), keys);
    }
    ["all", "any"].iter().find_map(|form| {
        let children = condition.get(*form)?.as_array()?;
        children.iter().enumerate().find_map(|(index, child)| condition_error(Some(child), &format!("{path}.{form}[{index}]"), keys))
    })
}

fn node_condition_error(value: &Raw, path: &str, keys: &BTreeSet<String>) -> Failure {
    let found = condition_error(value.get("errorWhen"), &format!("{path}.errorWhen"), keys)
        .or_else(|| condition_error(value.get("visibleWhen"), &format!("{path}.visibleWhen"), keys))
        .or_else(|| condition_error(value.get("enabledWhen"), &format!("{path}.enabledWhen"), keys));
    if found.is_some() {
        return found;
    }
    let styles = value.get("styleWhen").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    styles
        .iter()
        .enumerate()
        .find_map(|(index, entry)| condition_error(entry.get("when"), &format!("{path}.styleWhen[{index}].when"), keys))
}

fn check_errors(nodes: &[Bound<'_>], actions: &[Bound<'_>], state: &Raw) -> Failure {
    let mut keys = BTreeSet::new();
    for node in nodes {
        if !node.value.get("checks").and_then(Value::as_array).is_some_and(|c| !c.is_empty()) {
            continue;
        }
        for field in ["stateKey", "hourKey", "minuteKey"] {
            if let Some(key) = text(&node.value, field).filter(|k| state.contains_key(*k)) {
                keys.insert(key.to_owned());
            }
        }
    }
    let found = nodes.iter().find_map(|n| node_check_errors(&n.value, n.path).or_else(|| node_condition_error(&n.value, n.path, &keys)));
    if found.is_some() {
        return found;
    }
    actions.iter().find_map(|a| validity_key_error(a.value.get("requireValid")?, a.path, &keys))
}

// ---- Repeat key instances (`prototypeRepeat.ts`, `prototypeTemplate.ts`) ----

/// The placeholders a repeat binds: `{alias.field}`, `{index}`, and inside a nested repeat
/// `{outerAlias.field}` and `{outerIndex}`.
struct Binding {
    alias: String,
    index: bool,
    outer_alias: Option<String>,
}

enum Segment {
    Literal(char),
    Index,
    Field(String),
}

fn state_key(name: &str) -> bool {
    crate::contract::contract().pattern_matches("stateKey", name)
}

fn token(inner: &str, binding: &Binding) -> Option<Segment> {
    if binding.index && inner == "index" {
        return Some(Segment::Index);
    }
    if let Some(outer) = &binding.outer_alias {
        if inner == "outerIndex" {
            return Some(Segment::Field("$outerIndex".into()));
        }
        if let Some(name) = inner.strip_prefix(outer.as_str()).and_then(|rest| rest.strip_prefix('.')) {
            return state_key(name).then(|| Segment::Field(format!("outer.{name}")));
        }
    }
    let name = inner.strip_prefix(binding.alias.as_str())?.strip_prefix('.')?;
    let fits = if binding.alias == "route" { crate::contract::contract().pattern_matches("pathKey", name) } else { state_key(name) };
    fits.then(|| Segment::Field(name.to_owned()))
}

/// The text's placeholders by the plain scan every host uses; other characters stay literal.
fn segments(text: &str, binding: &Binding) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(c) = text[cursor..].chars().next() {
        if c == '{'
            && let Some(close) = text[cursor + 1..].find('}')
            && let Some(found) = token(&text[cursor + 1..cursor + 1 + close], binding)
        {
            out.push(found);
            cursor += close + 2;
            continue;
        }
        out.push(Segment::Literal(c));
        cursor += c.len_utf8();
    }
    out
}

fn has_placeholder(text: &str, binding: &Binding) -> bool {
    segments(text, binding).iter().any(|s| !matches!(s, Segment::Literal(_)))
}

fn field_references(text: &str, binding: &Binding) -> Vec<String> {
    segments(text, binding).into_iter().filter_map(|s| if let Segment::Field(name) = s { Some(name) } else { None }).collect()
}

fn route_binding() -> Binding {
    Binding { alias: "route".into(), index: false, outer_alias: None }
}

/// JavaScript's `String(x)`, with integers written out in full as devices render them.
fn render_scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) if f.fract() == 0.0 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Value::Array(items) => {
            items.iter().map(|v| if v.is_null() { String::new() } else { render_scalar(v) }).collect::<Vec<_>>().join(",")
        }
        Value::Object(_) => "[object Object]".into(),
    }
}

/// The text with one item's placeholders bound; unknown fields stay as written.
fn bind_text(text: &str, scope: &Scope, item: &Raw, index: usize) -> String {
    segments(text, &scope.binding)
        .into_iter()
        .map(|segment| match segment {
            Segment::Literal(c) => c.to_string(),
            Segment::Index => index.to_string(),
            Segment::Field(name) => item.get(&name).map_or_else(|| format!("{{{}.{name}}}", scope.binding.alias), render_scalar),
        })
        .collect()
}

/// One step into a JSON value.
#[derive(Clone)]
enum Step {
    Key(String),
    Index(usize),
}

type Location = Vec<Step>;

fn at_location<'v>(value: &'v Raw, location: &[Step]) -> Option<&'v Value> {
    let (Step::Key(first), rest) = location.split_first()? else { return None };
    rest.iter().try_fold(value.get(first)?, |v, step| match step {
        Step::Key(k) => v.get(k),
        Step::Index(i) => v.get(i),
    })
}

fn at_location_mut<'v>(value: &'v mut Value, location: &[Step]) -> Option<&'v mut Value> {
    location.iter().try_fold(value, |v, step| match step {
        Step::Key(k) => v.get_mut(k),
        Step::Index(i) => v.get_mut(i),
    })
}

/// Collects the locations of a node's state-key fields (`mapBindableFields`' `key` kind): its own
/// keys, its conditions' keys and the keys of the actions it runs.
struct Keys {
    found: Vec<Location>,
    at: Location,
}

impl Keys {
    fn enter<R>(&mut self, step: Step, f: impl FnOnce(&mut Self) -> R) -> R {
        self.at.push(step);
        let result = f(self);
        self.at.pop();
        result
    }

    fn key(&mut self, data: &Raw, field: &str) {
        if data.contains_key(field) {
            self.enter(Step::Key(field.into()), |k| k.found.push(k.at.clone()));
        }
    }

    fn key_list(&mut self, data: &Raw, field: &str) {
        match data.get(field) {
            Some(Value::Array(items)) => {
                for index in 0..items.len() {
                    self.enter(Step::Key(field.into()), |k| k.enter(Step::Index(index), |k| k.found.push(k.at.clone())));
                }
            }
            Some(_) => self.key(data, field),
            None => {}
        }
    }

    fn object(&mut self, data: &Raw, field: &str, f: impl FnOnce(&mut Self, &Raw)) {
        if let Some(entry) = data.get(field).and_then(Value::as_object) {
            self.enter(Step::Key(field.into()), |k| f(k, entry));
        }
    }

    fn list(&mut self, data: &Raw, field: &str, mut f: impl FnMut(&mut Self, &Raw)) {
        let Some(items) = data.get(field).and_then(Value::as_array) else { return };
        for (index, entry) in items.iter().enumerate() {
            if let Some(entry) = entry.as_object() {
                self.enter(Step::Key(field.into()), |k| k.enter(Step::Index(index), |k| f(k, entry)));
            }
        }
    }

    /// A `{state}` binding names a key; every other form is an emit binding.
    fn binding(&mut self, value: &Value, step: Step) {
        if let Some(binding) = value.as_object().filter(|b| b.contains_key("state")) {
            self.enter(step, |k| k.key(binding, "state"));
        }
    }

    fn bindings(&mut self, data: &Raw, field: &str, skip_text: bool) {
        let Some(entries) = data.get(field).and_then(Value::as_object) else { return };
        for (name, value) in entries {
            if !(skip_text && value.is_string()) {
                self.enter(Step::Key(field.into()), |k| k.binding(value, Step::Key(name.clone())));
            }
        }
    }

    fn actions(&mut self, data: &Raw) {
        for field in ["onTap", "onLongPress", "onDoubleTap", "onEndReached", "onStartReached", "onAppear"] {
            self.list(data, field, Self::action);
        }
    }

    fn part(&mut self, part: &Raw) {
        self.actions(part);
    }

    fn condition(&mut self, condition: &Raw) {
        self.key(condition, "key");
        self.key(condition, "equalsKey");
        self.key_list(condition, "valid");
        self.object(condition, "not", Self::condition);
        for form in ["all", "any"] {
            self.list(condition, form, Self::condition);
        }
    }

    fn route_params(&mut self, action: &Raw) {
        let kind = kind(action);
        if !matches!(kind, "push" | "replace" | "setStack") {
            return;
        }
        let params = |k: &mut Self, entry: &Raw| k.bindings(entry, "params", true);
        if kind == "setStack"
            && let Some(Value::Array(_)) = action.get("path")
        {
            self.list(action, "path", params);
        } else {
            params(self, action);
        }
    }

    fn action(&mut self, action: &Raw) {
        self.route_params(action);
        let kind = kind(action);
        let where_equals = |k: &mut Self| {
            if let Some(equals) = action.get("where").and_then(Value::as_object).and_then(|w| w.get("equals")) {
                k.enter(Step::Key("where".into()), |k| k.binding(equals, Step::Key("equals".into())));
            }
        };
        match kind {
            "setData" | "appendData" | "prependData" | "upsertData" | "removeData" => {
                where_equals(self);
                if kind != "removeData"
                    && let Some(value) = action.get("value")
                {
                    match value.as_object().and_then(|v| v.get("object")).and_then(Value::as_object) {
                        Some(_) => {
                            self.enter(Step::Key("value".into()), |k| k.bindings(value.as_object().unwrap_or(&Raw::new()), "object", false))
                        }
                        None => self.binding(value, Step::Key("value".into())),
                    }
                }
            }
            "setState" | "toggle" | "increment" | "decrement" => self.key(action, "key"),
            "emit" => {
                self.bindings(action, "context", false);
                self.key_list(action, "requireValid");
            }
            "request" => {
                where_equals(self);
                self.bindings(action, "headers", true);
                self.bindings(action, "query", true);
                self.request_body(action);
                self.key(action, "statusKey");
                self.list(action, "onSuccess", Self::action);
                self.list(action, "onError", Self::action);
            }
            "platform" => {
                self.bindings(action, "args", false);
                self.key(action, "statusKey");
                self.list(action, "onSuccess", Self::action);
                self.list(action, "onError", Self::action);
            }
            "startTimer" => self.list(action, "actions", Self::action),
            _ => {}
        }
    }

    fn request_body(&mut self, action: &Raw) {
        let Some(body) = action.get("body") else { return };
        let fields = body.as_object();
        if let Some(Value::Array(parts)) = fields.and_then(|b| b.get("multipart")) {
            for (index, part) in parts.iter().enumerate() {
                if let Some(value) = part.as_object().and_then(|p| p.get("value")) {
                    self.enter(Step::Key("body".into()), |k| {
                        k.enter(Step::Key("multipart".into()), |k| {
                            k.enter(Step::Index(index), |k| k.binding(value, Step::Key("value".into())))
                        })
                    });
                }
            }
        } else if let Some(form) = fields.filter(|b| b.get("form").is_some_and(Value::is_object)) {
            self.enter(Step::Key("body".into()), |k| k.bindings(form, "form", false));
        } else if !fields.is_some_and(|b| b.contains_key("file")) {
            self.binding(body, Step::Key("body".into()));
        }
    }

    /// `mapBindableFields`: one node's (or action's) own fields, not its children.
    fn node(&mut self, node: &Raw) {
        let kind = kind(node);
        if kind == "text" {
            self.object(node, "linkify", Self::actions);
            self.list(node, "spans", Self::actions);
        }
        match kind {
            "button" => self.object(node, "split", |k, split| k.list(split, "menu", Self::part)),
            "fab" => self.object(node, "menu", |k, menu| k.list(menu, "items", Self::part)),
            "topAppBar" => {
                self.object(node, "navigationIcon", Self::part);
                self.list(node, "actions", Self::part);
            }
            "textField" => {
                self.object(node, "trailingIcon", Self::part);
                self.list(node, "onSubmit", Self::action);
            }
            "searchBar" => {
                self.list(node, "trailingActions", Self::part);
                self.list(node, "onSubmit", Self::action);
            }
            "tooltip" => self.list(node, "onDismiss", Self::action),
            "dialog" => {
                self.object(node, "confirm", Self::part);
                self.object(node, "dismiss", Self::part);
            }
            "menu" => self.list(node, "items", Self::part),
            "snackbar" => self.object(node, "action", Self::part),
            "map" => self.list(node, "onMarkerTap", Self::action),
            "webView" => {
                for field in ["navigationStateKey", "titleKey", "canGoBackKey"] {
                    self.key(node, field);
                }
                self.list(node, "onNavigate", Self::action);
                self.list(node, "onBlockedNavigation", Self::action);
            }
            _ => {}
        }
        self.object(node, "errorWhen", Self::condition);
        self.object(node, "enabledWhen", Self::condition);
        self.object(node, "visibleWhen", Self::condition);
        self.list(node, "styleWhen", |k, entry| k.object(entry, "when", Self::condition));
        self.actions(node);
        self.object(node, "swipeActions", |k, swipe| {
            k.list(swipe, "start", Self::part);
            k.list(swipe, "end", Self::part);
        });
        self.object(node, "refresh", |k, refresh| k.list(refresh, "onRefresh", Self::action));
        for field in ["stateKey", "activeKey", "hourKey", "minuteKey", "atEndKey"] {
            self.key(node, field);
        }
        for part in ["trailing", "openWhen", "refresh"] {
            self.object(node, part, |k, entry| k.key(entry, if part == "openWhen" { "key" } else { "stateKey" }));
        }
        if kind == "stack"
            && let Some(routes) = node.get("routes").and_then(Value::as_object)
        {
            for (name, route) in routes {
                if let Some(route) = route.as_object() {
                    self.enter(Step::Key("routes".into()), |k| {
                        k.enter(Step::Key(name.clone()), |k| {
                            k.list(route, "onEnter", Self::action);
                            k.list(route, "onBack", Self::action);
                        })
                    });
                }
            }
        }
    }
}

fn key_locations(value: &Raw) -> Vec<Location> {
    let mut keys = Keys { found: Vec::new(), at: Vec::new() };
    keys.node(value);
    keys.found
}

/// The top-level key fields `checkedKeyValues` and `bindCheckedKeys` add to the bindable ones.
const TOP_KEYS: [&str; 6] = ["key", "stateKey", "statusKey", "activeKey", "hourKey", "minuteKey"];
const NESTED_KEYS: [(&str, &str); 3] = [("trailing", "stateKey"), ("openWhen", "key"), ("refresh", "stateKey")];

/// The state-key values the checks type: bindable key fields, `requireValid` and the node or
/// action's own key fields.
fn checked_key_values(value: &Raw) -> Vec<&Value> {
    let mut values: Vec<&Value> = key_locations(value).iter().filter_map(|location| at_location(value, location)).collect();
    values.extend(value.get("requireValid").and_then(Value::as_array).into_iter().flatten());
    values.extend(TOP_KEYS.iter().filter_map(|k| value.get(*k)));
    values.extend(NESTED_KEYS.iter().filter_map(|(part, key)| value.get(*part).and_then(Value::as_object).and_then(|o| o.get(*key))));
    values
}

/// Binds only the state-key fields the checks type, as `bindCheckedKeys` does.
fn bind_checked_keys(value: &Raw, scope: &Scope, item: &Raw, index: usize) -> Raw {
    let mut copy = Value::Object(value.clone());
    let bind = |v: &mut Value| {
        if let Value::String(s) = v {
            *s = bind_text(s, scope, item, index);
        }
    };
    for location in key_locations(value) {
        if let Some(v) = at_location_mut(&mut copy, &location) {
            bind(v);
        }
    }
    if let Some(Value::Array(keys)) = copy.get_mut("requireValid") {
        keys.iter_mut().for_each(bind);
    }
    for field in TOP_KEYS.iter().chain(&["atEndKey"]) {
        if let Some(v) = copy.get_mut(*field) {
            bind(v);
        }
    }
    for (part, key) in NESTED_KEYS {
        if let Some(v) = copy.get_mut(part).filter(|p| p.is_object()).and_then(|p| p.get_mut(key)) {
            bind(v);
        }
    }
    match copy {
        Value::Object(map) => map,
        _ => Raw::new(),
    }
}

/// State keys holding a `{route.*}` value are checked once the route binds them.
fn route_bound_keys(value: &Raw) -> bool {
    let route = route_binding();
    let top = ["key", "stateKey", "statusKey", "activeKey", "hourKey", "minuteKey", "atEndKey"].iter().filter_map(|k| value.get(*k));
    let nested = [("trailing", "stateKey"), ("openWhen", "key"), ("refresh", "stateKey")]
        .into_iter()
        .filter_map(|(part, key)| value.get(part).and_then(Value::as_object).and_then(|o| o.get(key)));
    top.chain(nested).any(|key| key.as_str().is_some_and(|k| !field_references(k, &route).is_empty()))
}

/// One repeat template's binding and rows. `rows` is `None` over a `derived` source.
struct Scope {
    path: String,
    binding: Binding,
    rows: Option<Vec<Raw>>,
    source_rows: Option<Vec<Value>>,
    derived_fields: BTreeSet<String>,
}

fn project(item: &Raw) -> Raw {
    item.iter()
        .filter(|(key, member)| state_key(key) && (member.is_string() || member.is_boolean() || member.is_number()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Validation sees a repeat's derived fields as empty strings: only the device formats them.
fn with_derived(items: Vec<Raw>, derive: Option<&Value>) -> Vec<Raw> {
    let Some(names) = derive.and_then(Value::as_object).filter(|d| !d.is_empty()) else { return items };
    items
        .into_iter()
        .map(|mut item| {
            for name in names.keys() {
                item.insert(name.clone(), Value::String(String::new()));
            }
            item
        })
        .collect()
}

fn derive_names(repeat: &Raw) -> BTreeSet<String> {
    repeat.get("derive").and_then(Value::as_object).map(|d| d.keys().cloned().collect()).unwrap_or_default()
}

fn scope_of(node: &Raw, path: &str, data: Option<&Value>) -> Option<Scope> {
    let repeat = node.get("repeat").and_then(Value::as_object)?;
    let alias = text(repeat, "as")?;
    let source = repeat.get("items").and_then(Value::as_object);
    let (rows, source_rows) = if let Some(pointer) = source.and_then(|s| text(s, "path")) {
        let raw = data.and_then(|d| resolve_pointer(d, pointer)).and_then(Value::as_array);
        let rows = raw.map(|items| items.iter().filter_map(Value::as_object).map(project).collect()).unwrap_or_default();
        (Some(rows), raw.cloned())
    } else if source.is_some_and(|s| s.get("derived").is_some_and(Value::is_string)) {
        (None, None)
    } else {
        let items = repeat.get("items").and_then(Value::as_array);
        (Some(items.map(|items| items.iter().filter_map(Value::as_object).cloned().collect()).unwrap_or_default()), None)
    };
    Some(Scope {
        path: path.to_owned(),
        binding: Binding { alias: alias.to_owned(), index: true, outer_alias: None },
        rows: rows.map(|rows| with_derived(rows, repeat.get("derive"))),
        source_rows,
        derived_fields: derive_names(repeat),
    })
}

/// A nested repeat's rows for one outer item: its field's rows plus the outer item's fields.
fn inner_scope(node: &Raw, path: &str, outer: &Scope, index: usize) -> Scope {
    let empty = Raw::new();
    let repeat = node.get("repeat").and_then(Value::as_object).unwrap_or(&empty);
    let field = key_name(repeat.get("items").and_then(|i| i.get("field")));
    let alias = key_name(repeat.get("as"));
    let mut derived_fields = derive_names(repeat);
    derived_fields.extend(outer.derived_fields.iter().map(|name| format!("outer.{name}")));
    let binding = Binding { alias, index: true, outer_alias: Some(outer.binding.alias.clone()) };
    let Some(outer_rows) = &outer.rows else {
        return Scope { path: path.to_owned(), binding, rows: None, source_rows: None, derived_fields };
    };
    let outer_item = outer_rows.get(index);
    let source = match &outer.source_rows {
        Some(raw) => raw.get(index).and_then(|row| row.get(&field)),
        None => outer_item.and_then(|row| row.get(&field)),
    };
    let raw: Vec<Value> =
        source.and_then(Value::as_array).map(|rows| rows.iter().filter(|r| r.is_object()).cloned().collect()).unwrap_or_default();
    let projected = raw.iter().filter_map(Value::as_object).map(project).collect();
    let rows = with_derived(projected, repeat.get("derive"))
        .into_iter()
        .map(|mut row| {
            for (key, value) in outer_item.into_iter().flatten() {
                row.insert(format!("outer.{key}"), value.clone());
            }
            row.insert("$outerIndex".into(), Value::from(index));
            row
        })
        .collect();
    Scope { path: path.to_owned(), binding, rows: Some(rows), source_rows: Some(raw), derived_fields }
}

/// A node's children in field order, as `prototypeNodeChildren` lists them.
fn children(node: &Raw, path: &str) -> Vec<(String, Raw)> {
    let mut out = Vec::new();
    let adaptive = kind(node) == "adaptive";
    let list = kind(node) == "list";
    for (key, value) in node {
        if (adaptive && ADAPTIVE_SLOTS.contains(&key.as_str())) || key == "child" || (list && matches!(key.as_str(), "header" | "footer")) {
            out.extend(value.as_object().map(|child| (format!("{path}.{key}"), child.clone())));
        }
        if key == "children"
            && let Value::Array(items) = value
        {
            out.extend(items.iter().enumerate().filter_map(|(i, c)| c.as_object().map(|c| (format!("{path}.children[{i}]"), c.clone()))));
        }
        if key == "screens"
            && let Value::Object(screens) = value
        {
            out.extend(screens.iter().filter_map(|(name, c)| {
                c.as_object().map(|c| (format!("{path}.screens[{}]", crate::json::stringify(&Value::String(name.clone()))), c.clone()))
            }));
        }
    }
    out
}

fn collect_scopes(node: &Raw, path: &str, scopes: &mut Vec<Scope>, data: Option<&Value>, outer: Option<usize>) {
    let nested = node.get("repeat").and_then(|r| r.get("items")).and_then(|i| i.get("field")).is_some_and(Value::is_string);
    let own: Vec<Option<Scope>> = match outer {
        Some(outer) if nested => {
            let count = scopes[outer].rows.as_ref().map_or(1, |rows| rows.len().max(1));
            (0..count).map(|index| Some(inner_scope(node, path, &scopes[outer], index))).collect()
        }
        _ => vec![scope_of(node, path, data)],
    };
    for scope in own {
        let inner = scope.map(|scope| {
            scopes.push(scope);
            scopes.len() - 1
        });
        for (child_path, child) in children(node, path) {
            collect_scopes(&child, &child_path, scopes, data, inner.or(outer));
        }
    }
}

fn key_scopes(spec: &Value) -> Vec<Scope> {
    let mut scopes = Vec::new();
    if let Some(root) = spec.get("root").and_then(Value::as_object) {
        collect_scopes(root, "root", &mut scopes, spec.get("data"), None);
    }
    scopes
}

/// The innermost repeat scopes whose template holds `path`.
fn applicable<'s>(scopes: &'s [Scope], path: &str) -> Vec<&'s Scope> {
    let matches: Vec<&Scope> = scopes.iter().filter(|s| path.starts_with(&format!("{}.children[", s.path))).collect();
    let deepest = matches.iter().map(|s| s.path.len()).max().unwrap_or(0);
    matches.into_iter().filter(|s| s.path.len() == deepest).collect()
}

/// The per-item views of each node or action (`repeatKeyInstances`).
fn key_instances<'a>(scopes: &[Scope], located: &[&'a Located<'_>]) -> Vec<Bound<'a>> {
    let route = route_binding();
    let mut out = Vec::new();
    for entry in located {
        let value: &'a Raw = entry.value;
        let path: &'a str = &entry.path;
        let operand = value.get("value").and_then(Value::as_str);
        let route_operand = operand.is_some_and(|o| !field_references(o, &route).is_empty());
        let keys = checked_key_values(value);
        let scopes = applicable(scopes, path);
        if scopes.is_empty() {
            out.push(Bound { value: Cow::Borrowed(value), path, item: None, operand_templated: route_operand });
            continue;
        }
        for scope in scopes {
            let strings = || keys.iter().filter_map(|k| k.as_str());
            // A derived key cannot be bound to its device-local string during host validation.
            if strings().any(|k| field_references(k, &scope.binding).iter().any(|name| scope.derived_fields.contains(name))) {
                continue;
            }
            let operand_templated = route_operand || operand.is_some_and(|o| has_placeholder(o, &scope.binding));
            if !strings().any(|k| has_placeholder(k, &scope.binding)) {
                out.push(Bound { value: Cow::Borrowed(value), path, item: None, operand_templated });
                continue;
            }
            for (index, item) in scope.rows.iter().flatten().enumerate() {
                let bound = bind_checked_keys(value, scope, item, index);
                out.push(Bound { value: Cow::Owned(bound), path, item: Some(index), operand_templated });
            }
        }
    }
    out
}
