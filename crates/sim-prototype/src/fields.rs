//! The bindable-field scan the capability gates locate features with, ported read-only from
//! AutoMobile's `prototypeTemplate.ts` (`mapBindableFields`, `visitPrototypeHandlerFields`) and
//! `prototypeEmitContext.ts` (`prototypeFieldsOfKind`): every field a template or binding can
//! fill, with its authored path and its kind, in AutoMobile's visiting order.
//!
//! Component definitions are not scanned: like the platform checks, the gates see the spec as
//! AutoMobile sees it after expansion, where `components` is gone.

use crate::json::key_path;
use serde_json::{Map, Value};

/// One visited field: its value, authored path and kind (AutoMobile's `FieldKind`).
pub(crate) type Visit<'v, 'a> = dyn FnMut(&'a Value, &str, &'static str) + 'v;

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn type_of(map: &Map<String, Value>) -> &str {
    map.get("type").and_then(Value::as_str).unwrap_or_default()
}

/// An object's member path, `a.b` or `a["b-c"]` (AutoMobile's `memberPath`).
pub(crate) fn member_path(path: &str, name: &str) -> String {
    key_path(path, name)
}

struct Scan<'v, 'a> {
    visit: &'v mut Visit<'v, 'a>,
    route_scan: bool,
}

impl<'a> Scan<'_, 'a> {
    fn emit(&mut self, value: &'a Value, path: &str, kind: &'static str) {
        if kind == "routePointer" && !self.route_scan {
            return;
        }
        (self.visit)(value, path, kind);
    }

    fn field(&mut self, data: &'a Map<String, Value>, key: &str, path: &str, kind: &'static str) {
        if let Some(value) = data.get(key) {
            self.emit(value, &format!("{path}.{key}"), kind);
        }
    }

    fn list(&mut self, data: &'a Map<String, Value>, key: &str, path: &str, map: fn(&mut Self, &'a Map<String, Value>, &str)) {
        if let Some(Value::Array(items)) = data.get(key) {
            for (i, item) in items.iter().enumerate() {
                if let Some(entry) = item.as_object() {
                    map(self, entry, &format!("{path}.{key}[{i}]"));
                }
            }
        }
    }

    fn object(&mut self, data: &'a Map<String, Value>, key: &str, path: &str, map: fn(&mut Self, &'a Map<String, Value>, &str)) {
        if let Some(entry) = record(data.get(key)) {
            map(self, entry, &format!("{path}.{key}"));
        }
    }

    fn key_list(&mut self, data: &'a Map<String, Value>, key: &str, path: &str) {
        match data.get(key) {
            Some(Value::Array(values)) => {
                for (i, value) in values.iter().enumerate() {
                    self.emit(value, &format!("{path}.{key}[{i}]"), "key");
                }
            }
            _ => self.field(data, key, path, "key"),
        }
    }

    fn condition(&mut self, condition: &'a Map<String, Value>, path: &str) {
        self.field(condition, "derived", path, "derivedCondition");
        self.field(condition, "data", path, "routePointer");
        self.field(condition, "key", path, "key");
        if let Some(value) = condition.get("equalsKey") {
            self.emit(value, &format!("{path}.equalsKey"), "equalsKey");
        }
        self.field(condition, "equalsKey", path, "key");
        self.key_list(condition, "valid", path);
        for (key, kind) in [("equals", "operand"), ("notEquals", "operand"), ("contains", "substring"), ("startsWith", "substring")] {
            self.field(condition, key, path, kind);
        }
        self.object(condition, "not", path, Self::condition);
        for form in ["all", "any"] {
            self.list(condition, form, path, Self::condition);
        }
    }

    /// A `{state}` binding names a key; every other form is an emit binding.
    fn binding(&mut self, value: &'a Value, at: &str, allow_derived: bool) {
        let binding = value.as_object();
        if let Some(data) = binding.and_then(|b| b.get("data")).filter(|d| d.is_string()) {
            self.emit(data, &format!("{at}.data"), "routePointer");
        }
        if allow_derived && let Some(derived) = binding.and_then(|b| b.get("derived")).filter(|d| d.is_string()) {
            self.emit(derived, &format!("{at}.derived"), "derivedBinding");
        }
        match binding.and_then(|b| b.get("state")) {
            Some(state) => self.emit(state, &format!("{at}.state"), "key"),
            None => self.emit(value, at, "emitBinding"),
        }
    }

    fn emit_action(&mut self, action: &'a Map<String, Value>, path: &str) {
        self.field(action, "name", path, "emitName");
        self.field(action, "context", path, "emitContext");
        if let Some(context) = record(action.get("context")) {
            for (name, value) in context {
                self.binding(value, &member_path(&format!("{path}.context"), name), true);
            }
        }
        self.key_list(action, "requireValid", path);
    }

    fn data_action(&mut self, action: &'a Map<String, Value>, value: &'a Value, path: &str) {
        if type_of(action) == "prependData" {
            self.emit(value, path, "prependData");
        }
        if let Some(where_) = record(action.get("where")) {
            self.binding(where_.get("equals").unwrap_or(&Value::Null), &format!("{path}.where.equals"), true);
        }
        self.field(action, "path", path, "dataPath");
        if type_of(action) != "removeData"
            && let Some(data) = action.get("value")
        {
            let members = data.as_object().filter(|v| v.contains_key("object")).and_then(|v| record(v.get("object")));
            match members {
                None => self.binding(data, &format!("{path}.value"), true),
                Some(members) => {
                    self.emit(value, path, "objectData");
                    for (name, member) in members {
                        self.binding(member, &member_path(&format!("{path}.value.object"), name), true);
                    }
                }
            }
        }
    }

    fn route_action(&mut self, action: &'a Map<String, Value>, value: &'a Value, path: &str) {
        let kind = type_of(action);
        if matches!(kind, "push" | "replace" | "setStack") {
            if kind == "setStack" || action.contains_key("params") {
                self.emit(value, path, "routeFeature");
            }
            let entries: Vec<(&'a Value, String)> = match action.get("path") {
                Some(Value::Array(items)) if kind == "setStack" => {
                    items.iter().enumerate().map(|(i, e)| (e, format!("{path}.path[{i}].params"))).collect()
                }
                _ => vec![(value, format!("{path}.params"))],
            };
            for (entry, prefix) in entries {
                if let Some(params) = entry.as_object().and_then(|e| record(e.get("params"))) {
                    for (name, param) in params {
                        let at = member_path(&prefix, name);
                        if param.is_string() {
                            self.emit(param, &at, "operand");
                        } else {
                            self.binding(param, &at, false);
                        }
                    }
                }
            }
        }
        if kind == "pop" && action.contains_key("force") {
            self.emit(value, path, "routeFeature");
        }
    }

    fn action(&mut self, value: &'a Value, path: &str) {
        let Some(action) = value.as_object() else { return };
        if action_needs_data_v2(action) {
            self.emit(value, path, "keyedData");
        }
        self.route_action(action, value, path);
        let kind = type_of(action);
        if matches!(kind, "setData" | "appendData" | "prependData" | "upsertData" | "removeData") {
            self.data_action(action, value, path);
            return;
        }
        match kind {
            "setState" => {
                self.field(action, "key", path, "key");
                self.field(action, "value", path, "operand");
            }
            "emit" => self.emit_action(action, path),
            "toggle" | "increment" | "decrement" => self.field(action, "key", path, "key"),
            "request" => self.request_action(action, value, path),
            "platform" => self.platform_action(action, path),
            "scrollTo" => self.emit(value, path, "scrollTo"),
            "hideKeyboard" => self.emit(value, path, "hideKeyboard"),
            _ => {
                if matches!(kind, "startTimer" | "cancelTimer") {
                    self.emit(value, path, "timer");
                    if kind == "startTimer" {
                        self.actions_at(action, "actions", path);
                    }
                }
                if matches!(kind, "push" | "replace") {
                    self.field(action, "transition", path, "stackTransition");
                    self.field(action, "source", path, "stackSource");
                }
            }
        }
    }

    fn actions_at(&mut self, data: &'a Map<String, Value>, key: &str, path: &str) {
        if let Some(Value::Array(items)) = data.get(key) {
            for (i, item) in items.iter().enumerate() {
                if item.is_object() {
                    self.action(item, &format!("{path}.{key}[{i}]"));
                }
            }
        }
    }

    fn request_entries(&mut self, action: &'a Map<String, Value>, field: &str, path: &str) {
        if let Some(entries) = record(action.get(field)) {
            for (name, value) in entries {
                let at = member_path(&format!("{path}.{field}"), name);
                if value.is_string() {
                    self.emit(value, &at, "text");
                } else {
                    self.binding(value, &at, field == "query");
                }
            }
        }
    }

    fn request_action(&mut self, action: &'a Map<String, Value>, value: &'a Value, path: &str) {
        self.emit(value, path, "request");
        if let Some(where_) = record(action.get("where")) {
            self.binding(where_.get("equals").unwrap_or(&Value::Null), &format!("{path}.where.equals"), false);
        }
        if action.get("via").and_then(Value::as_str) == Some("device") {
            self.emit(value, path, "deviceRequest");
        }
        let body = record(action.get("body"));
        if action.contains_key("progressKey") || body.is_some_and(|b| ["multipart", "form", "file"].iter().any(|k| b.contains_key(*k))) {
            self.emit(value, path, "uploadRequest");
        }
        self.field(action, "url", path, "text");
        self.request_entries(action, "headers", path);
        self.request_entries(action, "query", path);
        if let Some(body_value) = action.get("body") {
            self.request_body(body_value, &format!("{path}.body"));
        }
        self.field(action, "into", path, "requestInto");
        if let Some(append) = record(action.get("append")) {
            self.field(append, "to", &format!("{path}.append"), "requestInto");
        }
        self.field(action, "statusKey", path, "key");
        for field in ["onSuccess", "onError"] {
            self.actions_at(action, field, path);
        }
    }

    fn request_body(&mut self, value: &'a Value, path: &str) {
        let body = value.as_object();
        if let Some(Value::Array(parts)) = body.and_then(|b| b.get("multipart")) {
            for (i, part) in parts.iter().enumerate() {
                if let Some(v) = part.as_object().and_then(|p| p.get("value")) {
                    self.binding(v, &format!("{path}.multipart[{i}].value"), true);
                }
            }
            return;
        }
        if let Some(form) = body.and_then(|b| record(b.get("form"))) {
            for (name, binding) in form {
                self.binding(binding, &member_path(&format!("{path}.form"), name), true);
            }
            return;
        }
        if body.is_none_or(|b| !b.contains_key("file")) {
            self.binding(value, path, true);
        }
    }

    fn platform_action(&mut self, action: &'a Map<String, Value>, path: &str) {
        if let Some(args) = record(action.get("args")) {
            for (name, value) in args {
                self.binding(value, &member_path(&format!("{path}.args"), name), false);
            }
        }
        self.field(action, "into", path, "requestInto");
        self.field(action, "statusKey", path, "key");
        for field in ["onSuccess", "onError"] {
            self.actions_at(action, field, path);
        }
    }

    fn handlers(&mut self, data: &'a Map<String, Value>, path: &str) {
        for field in ["onTap", "onLongPress", "onDoubleTap", "onEndReached", "onStartReached", "onAppear"] {
            self.actions_at(data, field, path);
        }
    }

    /// A `{label, onTap?}` part: dialog or snackbar button, app bar action.
    fn part(&mut self, part: &'a Map<String, Value>, path: &str) {
        self.field(part, "label", path, "text");
        self.handlers(part, path);
    }

    fn menu_entry(&mut self, entry: &'a Map<String, Value>, path: &str) {
        self.field(entry, "trailingText", path, "text");
        self.part(entry, path);
    }

    fn label_only(&mut self, entry: &'a Map<String, Value>, path: &str) {
        self.field(entry, "label", path, "text");
    }

    fn component(&mut self, node: &'a Map<String, Value>, path: &str) {
        match type_of(node) {
            "image" => {
                self.field(node, "asset", path, "text");
                self.field(node, "url", path, "text");
            }
            "button" => {
                self.field(node, "label", path, "text");
                self.object(node, "split", path, |s, split, at| s.list(split, "menu", at, Self::menu_entry));
            }
            "fab" => {
                self.field(node, "label", path, "text");
                self.object(node, "menu", path, |s, menu, at| s.list(menu, "items", at, Self::part));
            }
            "segmentedButton" => self.list(node, "options", path, Self::label_only),
            "topAppBar" => {
                self.field(node, "title", path, "text");
                self.object(node, "navigationIcon", path, Self::part);
                self.list(node, "actions", path, Self::part);
            }
            "textField" => {
                self.object(node, "trailingIcon", path, Self::part);
                self.actions_at(node, "onSubmit", path);
            }
            "searchBar" => {
                self.field(node, "placeholder", path, "text");
                self.list(node, "trailingActions", path, Self::part);
                self.actions_at(node, "onSubmit", path);
            }
            "tooltip" => {
                self.field(node, "text", path, "text");
                self.actions_at(node, "onDismiss", path);
            }
            "dialog" => {
                self.field(node, "title", path, "text");
                self.field(node, "text", path, "text");
                self.object(node, "confirm", path, Self::part);
                self.object(node, "dismiss", path, Self::part);
            }
            "menu" | "contextMenu" => self.list(node, "items", path, Self::menu_entry),
            "select" => {
                self.field(node, "label", path, "text");
                self.list(node, "options", path, Self::label_only);
            }
            "snackbar" => {
                self.field(node, "text", path, "text");
                self.object(node, "action", path, Self::part);
            }
            "map" => self.actions_at(node, "onMarkerTap", path),
            "webView" => {
                self.field(node, "url", path, "text");
                for field in ["navigationStateKey", "titleKey", "canGoBackKey"] {
                    self.field(node, field, path, "key");
                }
                for field in ["onNavigate", "onBlockedNavigation"] {
                    self.actions_at(node, field, path);
                }
            }
            _ => {}
        }
    }

    fn node_keys(&mut self, node: &'a Map<String, Value>, path: &str) {
        for field in ["stateKey", "activeKey", "hourKey", "minuteKey", "atEndKey"] {
            self.field(node, field, path, "key");
        }
        self.object(node, "trailing", path, |s, e, at| s.field(e, "stateKey", at, "key"));
        self.object(node, "openWhen", path, |s, e, at| s.field(e, "key", at, "key"));
        self.object(node, "refresh", path, |s, e, at| s.field(e, "stateKey", at, "key"));
    }

    /// One node's own bindable fields (not its children), in `mapBindableFields`' order.
    fn node(&mut self, node: &'a Map<String, Value>, path: &str) {
        self.object(node, "semantics", path, |s, e, at| {
            s.field(e, "label", at, "text");
            s.field(e, "hint", at, "text");
        });
        self.object(node, "shared", path, |s, e, at| s.field(e, "key", at, "operand"));
        if type_of(node) == "text" {
            self.field(node, "text", path, "text");
            self.object(node, "linkify", path, Self::handlers);
            self.list(node, "spans", path, |s, span, at| {
                s.field(span, "text", at, "text");
                s.handlers(span, at);
            });
        }
        self.component(node, path);
        if type_of(node) == "listItem" && !self.route_scan {
            self.field(node, "headline", path, "text");
            self.field(node, "supporting", path, "text");
        }
        self.field(node, "errorText", path, "text");
        self.object(node, "errorWhen", path, Self::condition);
        self.object(node, "enabledWhen", path, Self::condition);
        self.list(node, "checks", path, |s, e, at| s.field(e, "message", at, "text"));
        self.object(node, "visibleWhen", path, Self::condition);
        self.list(node, "styleWhen", path, |s, e, at| s.object(e, "when", at, Self::condition));
        self.handlers(node, path);
        self.object(node, "swipeActions", path, |s, e, at| {
            for side in ["start", "end"] {
                s.list(e, side, at, Self::part);
            }
        });
        self.object(node, "refresh", path, |s, e, at| s.actions_at(e, "onRefresh", at));
        self.node_keys(node, path);
        if type_of(node) == "stack"
            && let Some(routes) = record(node.get("routes"))
        {
            let mut names: Vec<&String> = routes.keys().collect();
            names.sort();
            for name in names {
                if let Some(route) = routes[name].as_object() {
                    let at = member_path(&format!("{path}.routes"), name);
                    for field in ["onEnter", "onBack"] {
                        self.actions_at(route, field, &at);
                    }
                }
            }
        }
    }
}

/// `prototypeActionNeedsDataV2`: a `where`, a `member`, or a generated value in a binding.
pub(crate) fn action_needs_data_v2(action: &Map<String, Value>) -> bool {
    action.contains_key("where") || action.contains_key("member") || action_bindings(action).into_iter().any(has_generated_form)
}

fn sorted_values(value: Option<&Value>) -> Vec<Option<&Value>> {
    let Some(object) = record(value) else { return Vec::new() };
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort_by(|a, b| crate::json::cmp_utf16(a, b));
    keys.into_iter().map(|k| object.get(k)).collect()
}

/// `prototypeActionBindings`: binding destinations only, never callback lists.
fn action_bindings(action: &Map<String, Value>) -> Vec<Option<&Value>> {
    let kind = type_of(action);
    let mut values = Vec::new();
    if matches!(kind, "setData" | "appendData" | "upsertData" | "prependData" | "setState") {
        let members = if kind == "setState" { None } else { record(action.get("value")).and_then(|v| record(v.get("object"))) };
        match members {
            Some(_) => values.extend(sorted_values(record(action.get("value")).and_then(|v| v.get("object")))),
            None => values.push(action.get("value")),
        }
    }
    if kind == "request" {
        values.extend(sorted_values(action.get("headers")));
        values.extend(sorted_values(action.get("query")));
        let body = record(action.get("body"));
        if let Some(form) = body.and_then(|b| b.get("form")).filter(|f| truthy(f)) {
            values.extend(sorted_values(Some(form)));
        } else if let Some(Value::Array(parts)) = body.and_then(|b| b.get("multipart")) {
            values.extend(parts.iter().map(|p| p.as_object().and_then(|p| p.get("value"))));
        } else {
            values.push(action.get("body"));
        }
    }
    if matches!(kind, "setData" | "removeData" | "request") {
        values.push(record(action.get("where")).and_then(|w| w.get("equals")));
    }
    values
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn generated_form(value: &Value) -> bool {
    let Some(binding) = value.as_object().filter(|b| b.len() == 1) else { return false };
    binding.get("generate").and_then(Value::as_str) == Some("id")
        || matches!(binding.get("now").and_then(Value::as_str), Some("epochMs" | "iso"))
        || binding.get("lastGenerated") == Some(&Value::Bool(true))
}

fn literal_forms(value: &Value) -> bool {
    if generated_form(value) {
        return true;
    }
    match value {
        Value::Array(items) => items.iter().any(literal_forms),
        Value::Object(map) => map.values().any(literal_forms),
        _ => false,
    }
}

/// `prototypeGeneratedForms(value).length > 0`.
fn has_generated_form(value: Option<&Value>) -> bool {
    let Some(value) = value else { return false };
    if generated_form(value) {
        return true;
    }
    value.as_object().and_then(|b| b.get("value")).is_some_and(literal_forms)
}

/// `prototypeChannelHandlers`: each channel's lifecycle handlers, then its route actions.
pub(crate) fn channel_handlers(spec: &Value) -> Vec<(Option<&Value>, String)> {
    let Some(channels) = record(spec.get("channels")) else { return Vec::new() };
    let mut ids: Vec<&String> = channels.keys().collect();
    ids.sort();
    let mut handlers = Vec::new();
    for id in ids {
        let channel = channels[id].as_object();
        let at = key_path("channels", id);
        for key in ["onOpen", "onClose", "onError"] {
            if let Some(value) = channel.and_then(|c| c.get(key)) {
                handlers.push((Some(value), format!("{at}.{key}")));
            }
        }
        if let Some(Value::Array(routes)) = channel.and_then(|c| c.get("routes")) {
            for (i, route) in routes.iter().enumerate() {
                handlers.push((route.as_object().and_then(|r| r.get("actions")), format!("{at}.routes[{i}].actions")));
            }
        }
    }
    handlers
}

/// One node's bindable fields (`mapBindableFields`); `route_scan` also visits data pointers.
pub(crate) fn node_fields<'a>(node: &'a Map<String, Value>, path: &str, route_scan: bool, visit: &mut Visit<'_, 'a>) {
    let mut scan = Scan { visit, route_scan };
    scan.node(node, path);
}

/// The root handlers' actions (`visitPrototypeHandlerFields`): links, channels, then
/// `platform.on` in sorted event order.
pub(crate) fn handler_fields<'a>(spec: &'a Value, visit: &mut Visit<'_, 'a>) {
    // Only a node scan filters data pointers: handler actions report every kind.
    let mut scan = Scan { visit, route_scan: true };
    if let Some(Value::Array(links)) = spec.get("links") {
        for (i, entry) in links.iter().enumerate() {
            if let Some(Value::Array(actions)) = entry.get("actions") {
                for (at, action) in actions.iter().enumerate() {
                    scan.action(action, &format!("links[{i}].actions[{at}]"));
                }
            }
        }
    }
    for (value, path) in channel_handlers(spec) {
        if let Some(Value::Array(actions)) = value {
            for (i, action) in actions.iter().enumerate() {
                scan.action(action, &format!("{path}[{i}]"));
            }
        }
    }
    if let Some(handlers) = record(spec.get("platform")).and_then(|p| record(p.get("on"))) {
        let mut names: Vec<&String> = handlers.keys().collect();
        names.sort();
        for name in names {
            if let Value::Array(actions) = &handlers[name] {
                for (i, action) in actions.iter().enumerate() {
                    scan.action(action, &format!("platform.on[{}][{i}]", crate::json::stringify(&Value::String(name.clone()))));
                }
            }
        }
    }
}

/// Every bindable field of the spec: each node's in tree order, then the root handlers'.
pub(crate) fn spec_fields<'a>(spec: &'a Value, visit: &mut Visit<'_, 'a>) {
    for (node, path) in crate::semantic::walk_nodes(spec) {
        node_fields(node, &path, false, visit);
    }
    handler_fields(spec, visit);
}

/// `prototypeFieldsOfKind`: the authored paths of every bindable field of `kind`.
pub(crate) fn fields_of_kind(spec: &Value, kind: &str) -> Vec<String> {
    let mut fields = Vec::new();
    spec_fields(spec, &mut |_, path, k| {
        if k == kind {
            fields.push(path.to_owned());
        }
    });
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fields_of_kind_finds_actions_on_nodes_parts_and_handlers() {
        let spec = json!({
            "root": {"type": "column", "children": [
                {"type": "button", "label": "a", "onTap": [{"type": "request", "url": "https://x", "body": {"form": {}}}]},
                {"type": "dialog", "confirm": {"label": "ok", "onTap": [{"type": "emit", "name": "n", "context": {"a": {"state": "k"}}}]}}
            ]},
            "platform": {"on": {"b": [{"type": "scrollTo"}], "a": [{"type": "hideKeyboard"}]}}
        });
        assert_eq!(fields_of_kind(&spec, "uploadRequest"), ["root.children[0].onTap[0]"]);
        assert_eq!(fields_of_kind(&spec, "emitContext"), ["root.children[1].confirm.onTap[0].context"]);
        assert_eq!(fields_of_kind(&spec, "key"), ["root.children[1].confirm.onTap[0].context.a.state"]);
        assert_eq!(fields_of_kind(&spec, "scrollTo"), ["platform.on[\"b\"][0]"]);
        assert_eq!(fields_of_kind(&spec, "hideKeyboard"), ["platform.on[\"a\"][0]"]);
    }

    #[test]
    fn generated_values_need_keyed_data() {
        let spec = json!({"root": {"type": "text", "text": "x", "onTap": [
            {"type": "setData", "path": "/a", "value": {"generate": "id"}},
            {"type": "setData", "path": "/b", "value": {"value": 1}}
        ]}});
        assert_eq!(fields_of_kind(&spec, "keyedData"), ["root.onTap[0]"]);
    }
}
