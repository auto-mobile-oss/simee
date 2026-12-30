//! The library's sensitive-sink taint check (R2): a value a `sensitive` platform call writes (a
//! `clipboard.paste` into `/data/code`) or a sensitive platform state key (`/<module>/<key>`)
//! cannot reach a request (url, headers, query, body), a channel's url or headers, or persistent
//! storage, directly or through data writes, state copies, derived values and repeat rows.
//!
//! Ported from the on-device validators' `PrototypeSensitiveSinkRules`, `PrototypeSensitiveSinkIndex`
//! and `PrototypeCopyTaint` (`ondevice/android/protocol`), which share their corpus
//! (`testdata/prototype-spec/library-sensitive`) with the host validator. The overlap budget
//! (4,000,000 trie visits and copy checks) and its message are the same.

use crate::contract::contract;
use crate::json::{cmp_utf16, key_path};
use crate::repeat::{RepeatData, Scope, applicable, key_scopes, repeat_errors};
use crate::template::{Binding, Segment, bind_text, field_references, segments};
use crate::validate::{Ctx, Located, ValidationError, fail};
use serde_json::{Map, Value};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_CHECKS: u64 = 4_000_000;
const CHECK_MESSAGE: &str = "Secure copy taint analysis exceeds 4000000 overlap checks";
const INDEX_WILDCARD: &str = "{index}";
const DATA_WRITES: [&str; 4] = ["setData", "appendData", "prependData", "upsertData"];
const SCAN_BYTES: u64 = 4_194_304;

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

/// A repeat binding for a placeholder scan: field placeholders and `{index}`.
fn alias_binding(alias: &str) -> Binding {
    Binding { alias: alias.to_owned(), index: true, outer_alias: None }
}

/// Counts trie-node visits (`PrototypeSensitiveSinkIndex.Budget`).
struct Budget {
    checks: Cell<u64>,
}

impl Budget {
    fn visit(&self) -> bool {
        let checks = self.checks.get();
        if checks > MAX_CHECKS {
            return false;
        }
        self.checks.set(checks + 1);
        checks < MAX_CHECKS
    }
}

fn pointer_segments(pointer: &str) -> Vec<&str> {
    let rest = pointer.chars().next().map_or("", |c| &pointer[c.len_utf8()..]);
    rest.split('/').collect()
}

/// Whether a taint pointer reaches a read pointer: each shared segment is equal, or the taint's is
/// `{index}`, or the read's is (when the read is a template).
fn pointers_overlap(taint: &str, pointer: &str, pointer_index_wildcard: bool) -> bool {
    pointer_segments(taint)
        .iter()
        .zip(pointer_segments(pointer))
        .all(|(left, right)| *left == right || *left == INDEX_WILDCARD || (pointer_index_wildcard && right == INDEX_WILDCARD))
}

#[derive(Default)]
struct TrieNode {
    children: HashMap<String, usize>,
    order: Vec<usize>,
    terminal: bool,
    below: bool,
}

/// Existence index for the segment-prefix and `{index}` overlap rules.
struct SinkIndex<'b> {
    nodes: Vec<TrieNode>,
    budget: &'b Budget,
}

impl<'b> SinkIndex<'b> {
    fn new(taints: &[String], budget: &'b Budget) -> Self {
        let mut index = SinkIndex { nodes: vec![TrieNode { below: !taints.is_empty(), ..TrieNode::default() }], budget };
        for taint in taints {
            let mut at = 0;
            for segment in pointer_segments(taint) {
                at = match index.nodes[at].children.get(segment) {
                    Some(next) => *next,
                    None => {
                        index.nodes.push(TrieNode::default());
                        let next = index.nodes.len() - 1;
                        index.nodes[at].children.insert(segment.to_owned(), next);
                        index.nodes[at].order.push(next);
                        next
                    }
                };
                index.nodes[at].below = true;
            }
            index.nodes[at].terminal = true;
        }
        index
    }

    fn overlaps(&self, pointer: &str, pointer_index_wildcard: bool) -> bool {
        self.walk(0, 0, &pointer_segments(pointer), pointer_index_wildcard)
    }

    fn walk(&self, at: usize, depth: usize, segments: &[&str], wildcard: bool) -> bool {
        if !self.budget.visit() {
            return false;
        }
        let node = &self.nodes[at];
        if node.terminal || depth == segments.len() {
            return node.below;
        }
        let segment = segments[depth];
        if wildcard && segment == INDEX_WILDCARD {
            return node.order.iter().any(|child| self.walk(*child, depth + 1, segments, wildcard));
        }
        if node.children.get(segment).is_some_and(|child| self.walk(*child, depth + 1, segments, wildcard)) {
            return true;
        }
        segment != INDEX_WILDCARD && node.children.get(INDEX_WILDCARD).is_some_and(|child| self.walk(*child, depth + 1, segments, wildcard))
    }

    fn is_tainted_pointer(&self, pointer: Option<&str>) -> bool {
        pointer.is_some_and(|p| crate::pointer::is_data_pointer(p) && self.overlaps(p, false))
    }
}

/// The literal prefix of a state key template: the text before its first `{`.
fn state_prefix(key: &str) -> Option<&str> {
    key.find('{').map(|at| &key[..at])
}

/// State templates may name any runtime key sharing the literal prefix before their first brace.
fn state_keys_overlap(left: &str, right: &str) -> bool {
    match (state_prefix(left), state_prefix(right)) {
        (None, None) => left == right,
        (None, Some(prefix)) => left.starts_with(prefix),
        (Some(prefix), None) => right.starts_with(prefix),
        (Some(a), Some(b)) => a.starts_with(b) || b.starts_with(a),
    }
}

struct StateIndex<'b> {
    taints: Vec<String>,
    literal: HashSet<String>,
    templated: Vec<String>,
    budget: &'b Budget,
}

impl<'b> StateIndex<'b> {
    fn new(taints: &[String], budget: &'b Budget) -> Self {
        StateIndex {
            taints: taints.to_vec(),
            literal: taints.iter().filter(|t| state_prefix(t).is_none()).cloned().collect(),
            templated: taints.iter().filter(|t| state_prefix(t).is_some()).cloned().collect(),
            budget,
        }
    }

    fn key(&self, key: &str) -> bool {
        if !self.budget.visit() {
            return false;
        }
        if state_prefix(key).is_none() && self.literal.contains(key) {
            return true;
        }
        let candidates = if state_prefix(key).is_none() { &self.templated } else { &self.taints };
        candidates.iter().any(|taint| self.budget.visit() && state_keys_overlap(taint, key))
    }

    fn text(&self, text: &str) -> bool {
        text.contains('{')
            && self.taints.iter().any(|taint| {
                self.budget.visit()
                    && match state_prefix(taint) {
                        Some(prefix) => text.contains(&format!("{{{prefix}")),
                        None => text.contains(&format!("{{{taint}}}")),
                    }
            })
    }
}

/// The data pointers `{data:/p}` (or `{platform:/p}`) placeholders read in `text`, as the runtime
/// scanner finds them: a `{platform:...}` inside a data placeholder is part of that placeholder.
fn text_pointers(text: &str, namespace: &str) -> Vec<String> {
    let spans = crate::gates::placeholder_spans(text, &format!("{namespace}:"));
    if namespace != "platform" {
        return spans.into_iter().map(|(pointer, ..)| pointer).collect();
    }
    let consumed = crate::gates::placeholder_spans(text, "data:");
    spans
        .into_iter()
        .filter(|(_, start, _)| !consumed.iter().any(|(_, s, e)| s <= start && start < e))
        .map(|(pointer, ..)| pointer)
        .collect()
}

/// A `/data/<pointer>` path's pointer; `/data` alone is refused.
fn path_pointer(path: &str) -> Option<&str> {
    let pointer = path.strip_prefix("/data")?;
    (pointer.starts_with('/') && crate::pointer::is_data_pointer(pointer)).then_some(pointer)
}

/// The data pointers and state keys a derived value reads (`PrototypeDerivedRules.inputs`).
fn derived_inputs(spec: &Value, name: &str) -> Vec<(&'static str, String)> {
    let Some(entry) = spec.get("derive").and_then(|d| d.get(name)).and_then(Value::as_object) else { return Vec::new() };
    let collection = entry.get("collection").and_then(Value::as_object);
    let mut sources: Vec<&Map<String, Value>> = collection.unwrap_or(entry).get("of").and_then(Value::as_object).into_iter().collect();
    if let Some(clauses) = collection.and_then(|c| c.get("where")).and_then(Value::as_array) {
        sources.extend(clauses.iter().filter_map(|clause| clause.get("value").and_then(Value::as_object)));
    }
    sources
        .into_iter()
        .flat_map(|binding| {
            ["data", "state"].into_iter().filter_map(move |source| text(binding, source).map(|read| (source, read.to_owned())))
        })
        .collect()
}

fn first_segment(pointer: &str) -> &str {
    let rest = pointer.chars().next().map_or("", |c| &pointer[c.len_utf8()..]);
    rest.split('/').next().unwrap_or_default()
}

struct Copy {
    into: String,
    source: &'static str,
    from: String,
    into_state: bool,
}

/// The pointers a repeat container in scope of `path` reads, when it names a data array (and, for
/// state text, the text reads one of that container's fields).
fn repeat_reads(path: &str, ctx: &Ctx<'_>, text_read: Option<&str>) -> Vec<(&'static str, String)> {
    ctx.nodes
        .iter()
        .filter_map(|Located { value, path: node }| {
            let repeat = value.get("repeat")?.as_object()?;
            let pointer = text(repeat.get("items")?.as_object()?, "path")?;
            let alias = text(repeat, "as")?;
            if !crate::pointer::is_data_pointer(pointer) || !path.starts_with(&format!("{node}.children[")) {
                return None;
            }
            if text_read.is_some_and(|t| field_references(t, &alias_binding(alias)).is_empty()) {
                return None;
            }
            Some(("data", pointer.to_owned()))
        })
        .collect()
}

/// A data write's value reads; an `{object}` value reads every member.
fn data_reads(spec: &Value, raw: Option<&Map<String, Value>>, path: &str, ctx: &Ctx<'_>) -> Vec<(&'static str, String)> {
    let Some(raw) = raw else { return Vec::new() };
    if let Some(members) = raw.get("object").and_then(Value::as_object) {
        return members.values().flat_map(|member| data_reads(spec, member.as_object(), path, ctx)).collect();
    }
    if let Some(name) = text(raw, "derived") {
        return derived_inputs(spec, name);
    }
    if text(raw, "item").is_some() {
        return repeat_reads(path, ctx, None);
    }
    ["data", "platform", "state"].into_iter().filter_map(|source| text(raw, source).map(|read| (source, read.to_owned()))).collect()
}

fn state_reads(raw: Option<&Value>, path: &str, ctx: &Ctx<'_>) -> Vec<(&'static str, String)> {
    if let Some(read) = raw.and_then(Value::as_object).and_then(|o| text(o, "platform")) {
        return vec![("platform", read.to_owned())];
    }
    let Some(read) = raw.and_then(Value::as_str) else { return Vec::new() };
    let mut reads: Vec<(&'static str, String)> =
        ["data", "platform"].into_iter().flat_map(|source| text_pointers(read, source).into_iter().map(move |p| (source, p))).collect();
    reads.extend(repeat_reads(path, ctx, Some(read)));
    reads
}

/// The copies one action makes, state copies after data copies.
fn copies(spec: &Value, ctx: &Ctx<'_>) -> Vec<Copy> {
    let mut found = Vec::new();
    for Located { value: action, path } in &ctx.actions {
        let kind = text(action, "type");
        let state = kind == Some("setState");
        let into = if state {
            text(action, "key")
        } else if kind.is_some_and(|k| DATA_WRITES.contains(&k)) {
            text(action, "path").and_then(path_pointer)
        } else {
            None
        };
        let Some(into) = into else { continue };
        let raw = action.get("value");
        let sources = if state { state_reads(raw, path, ctx) } else { data_reads(spec, raw.and_then(Value::as_object), path, ctx) };
        found.extend(sources.into_iter().map(|(source, from)| Copy { into: into.to_owned(), source, from, into_state: state }));
    }
    found.sort_by_key(|copy| copy.into_state);
    found
}

struct Taints {
    data: Vec<String>,
    state: Vec<String>,
}

#[derive(Default)]
struct Marks {
    data: Vec<String>,
    state: Vec<String>,
    known_data: HashSet<String>,
    known_state: HashSet<String>,
    queue: VecDeque<(String, bool)>,
}

impl Marks {
    fn mark(&mut self, copy: &Copy) {
        let (known, taints) =
            if copy.into_state { (&mut self.known_state, &mut self.state) } else { (&mut self.known_data, &mut self.data) };
        if known.insert(copy.into.clone()) {
            taints.push(copy.into.clone());
            self.queue.push_back((copy.into.clone(), copy.into_state));
        }
    }
}

/// Moves the copies of `bucket` that `hit` reaches into the marks; the rest stay.
fn drain_bucket(bucket: &mut Vec<Copy>, checks: &mut u64, marks: &mut Marks, hit: impl Fn(&Copy) -> bool) {
    *checks += bucket.len() as u64;
    bucket.retain(|copy| {
        let reached = hit(copy);
        if reached {
            marks.mark(copy);
        }
        !reached
    });
}

/// Copy propagation through data pointers and state keys; `None` means the check cap was spent
/// (`PrototypeCopyTaint.propagate`).
fn propagate(seeds: &[String], platform: &[String], spec: &Value, ctx: &Ctx<'_>) -> Option<Taints> {
    let mut marks = Marks::default();
    for seed in seeds {
        if marks.known_data.insert(seed.clone()) {
            marks.data.push(seed.clone());
            marks.queue.push_back((seed.clone(), false));
        }
    }
    let mut checks = 0u64;
    let mut data: HashMap<String, Vec<Copy>> = HashMap::new();
    let mut state: HashMap<String, Vec<Copy>> = HashMap::new();
    let mut templated: Vec<Copy> = Vec::new();
    for copy in copies(spec, ctx) {
        match copy.source {
            "data" => data.entry(first_segment(&copy.from).to_owned()).or_default().push(copy),
            "state" if copy.from.contains('{') => templated.push(copy),
            "state" => state.entry(copy.from.clone()).or_default().push(copy),
            _ => {
                checks += platform.len() as u64;
                if platform.iter().any(|taint| pointers_overlap(taint, &copy.from, false)) {
                    marks.mark(&copy);
                }
            }
        }
    }
    while checks <= MAX_CHECKS
        && let Some((taint, is_state)) = marks.queue.pop_front()
    {
        if is_state {
            let names: Vec<String> = if taint.contains('{') { state.keys().cloned().collect() } else { vec![taint.clone()] };
            for name in names {
                if let Some(bucket) = state.get_mut(&name) {
                    drain_bucket(bucket, &mut checks, &mut marks, |copy| state_keys_overlap(&taint, &copy.from));
                }
            }
            drain_bucket(&mut templated, &mut checks, &mut marks, |copy| state_keys_overlap(&taint, &copy.from));
        } else {
            let key = first_segment(&taint).to_owned();
            // A leading {index} taint segment matches any source segment.
            let names: Vec<String> = if key == INDEX_WILDCARD { data.keys().cloned().collect() } else { vec![key] };
            for name in names {
                if let Some(bucket) = data.get_mut(&name) {
                    drain_bucket(bucket, &mut checks, &mut marks, |copy| pointers_overlap(&taint, &copy.from, false));
                }
            }
        }
    }
    (checks <= MAX_CHECKS).then_some(Taints { data: marks.data, state: marks.state })
}

/// One field a sink reads, as authored.
#[derive(Clone, PartialEq, Eq)]
struct Field {
    text: String,
    path: String,
    pointer_source: Option<&'static str>,
    item_binding: bool,
    state_key: bool,
}

impl Field {
    fn new(text: &str, path: &str) -> Self {
        Field { text: text.to_owned(), path: path.to_owned(), pointer_source: None, item_binding: false, state_key: false }
    }

    fn reached(&self, texts: &[String], rows: &[(String, String)], indexes: &Indexes<'_>) -> bool {
        let state_read = if self.state_key {
            texts.iter().any(|t| indexes.state.key(t))
        } else {
            self.pointer_source.is_none() && texts.iter().any(|t| indexes.state.text(t))
        };
        if self.state_key {
            return state_read;
        }
        let row_read = rows.iter().any(|(path, alias)| {
            self.path.starts_with(&format!("{path}.children["))
                && (self.item_binding || (self.pointer_source.is_none() && !field_references(&self.text, &alias_binding(alias)).is_empty()))
        });
        row_read || state_read || self.reaches(texts, "data", &indexes.data) || self.reaches(texts, "platform", &indexes.platform)
    }

    fn reaches(&self, texts: &[String], source: &str, index: &SinkIndex<'_>) -> bool {
        let pointers: Vec<String> = match self.pointer_source {
            None => texts.iter().flat_map(|t| text_pointers(t, source)).collect(),
            Some(own) if own == source => vec![self.text.clone()],
            Some(_) => Vec::new(),
        };
        pointers.iter().any(|pointer| index.overlaps(pointer, self.pointer_source.is_none()))
    }
}

struct Indexes<'b> {
    data: SinkIndex<'b>,
    platform: SinkIndex<'b>,
    state: StateIndex<'b>,
}

/// The fields of a binding value: its `{state}` key, `{derived}` inputs, `{data}` and
/// `{platform}` pointers and `{item}` read; a string is a field itself when `as_text`.
fn binding_fields(raw: Option<&Value>, path: &str, as_text: bool, spec: Option<&Value>) -> Vec<Field> {
    let mut fields = Vec::new();
    if let (true, Some(Value::String(literal))) = (as_text, raw) {
        fields.push(Field::new(literal, path));
    }
    let Some(form) = raw.and_then(Value::as_object) else { return fields };
    if let Some(key) = text(form, "state") {
        fields.push(Field { state_key: true, ..Field::new(key, &format!("{path}.state")) });
        return fields;
    }
    if let Some(name) = text(form, "derived") {
        let at = format!("{path}.derived");
        return spec
            .map(|spec| derived_inputs(spec, name))
            .unwrap_or_default()
            .into_iter()
            .map(|(source, read)| {
                if source == "state" {
                    Field { state_key: true, ..Field::new(&read, &at) }
                } else {
                    Field { pointer_source: Some(source), ..Field::new(&read, &at) }
                }
            })
            .collect();
    }
    for source in ["data", "platform"] {
        if let Some(read) = text(form, source) {
            fields.push(Field { pointer_source: Some(source), ..Field::new(read, path) });
        }
    }
    if text(form, "item").is_some() {
        fields.push(Field { item_binding: true, ..Field::new("", path) });
    }
    fields
}

/// A request action's url, headers, query and body fields (`mapRequestAction` under `inRequest`).
fn request_fields(spec: &Value, action: &Map<String, Value>, path: &str) -> Vec<Field> {
    let mut fields = Vec::new();
    if let Some(url) = action.get("url") {
        fields.extend(binding_fields(Some(url), &format!("{path}.url"), true, None));
    }
    for name in ["headers", "query"] {
        for (key, value) in action.get(name).and_then(Value::as_object).into_iter().flatten() {
            let at = key_path(&format!("{path}.{name}"), key);
            fields.extend(if value.is_object() {
                binding_fields(Some(value), &at, false, Some(spec))
            } else {
                binding_fields(Some(value), &at, true, None)
            });
        }
    }
    let body_path = format!("{path}.body");
    if let Some(body) = action.get("body").and_then(Value::as_object) {
        if let Some(parts) = body.get("multipart").and_then(Value::as_array) {
            for (index, part) in parts.iter().enumerate() {
                fields.extend(binding_fields(part.get("value"), &format!("{body_path}.multipart[{index}].value"), false, Some(spec)));
            }
        } else if let Some(form) = body.get("form").and_then(Value::as_object) {
            for (name, entry) in form {
                fields.extend(binding_fields(Some(entry), &key_path(&format!("{body_path}.form"), name), false, Some(spec)));
            }
        } else if !body.contains_key("file") {
            fields.extend(binding_fields(action.get("body"), &body_path, false, Some(spec)));
        }
    }
    fields
}

fn sink_fields(spec: &Value, ctx: &Ctx<'_>) -> Vec<Field> {
    let mut fields = Vec::new();
    for Located { value, path } in ctx.actions.iter().filter(|a| text(a.value, "type") == Some("request")) {
        fields.extend(request_fields(spec, value, path));
    }
    for (id, channel) in spec.get("channels").and_then(Value::as_object).into_iter().flatten() {
        let at = key_path("channels", id);
        fields.extend(binding_fields(channel.get("url"), &format!("{at}.url"), true, None));
        for (name, value) in channel.get("headers").and_then(Value::as_object).into_iter().flatten() {
            fields.extend(binding_fields(Some(value), &key_path(&format!("{at}.headers"), name), true, None));
        }
    }
    for (index, raw) in spec.get("storage").and_then(|s| s.get("keys")).and_then(Value::as_array).into_iter().flatten().enumerate() {
        let key = raw.as_str().unwrap_or_default();
        let at = format!("storage.keys[{index}]");
        if let Some(name) = key.strip_prefix("state:") {
            if crate::template::state_key(name) {
                fields.push(Field { state_key: true, ..Field::new(name, &at) });
            }
        } else if let Some(pointer) = key.strip_prefix("data:")
            && path_pointer(&format!("/data{pointer}")) == Some(pointer)
        {
            fields.push(Field { pointer_source: Some("data"), ..Field::new(pointer, &at) });
        }
    }
    let mut unique: Vec<Field> = Vec::new();
    for field in fields {
        if !unique.contains(&field) {
            unique.push(field);
        }
    }
    unique
}

/// The calls the contract marks `sensitive` that write their result `into` a data path.
fn sensitive_data_pointers(spec: &Value) -> Vec<String> {
    crate::platform::call_uses(spec)
        .into_iter()
        .filter(|call| crate::platform::is_sensitive_call(text(&call.action, "call")))
        .filter_map(|call| text(&call.action, "into").and_then(path_pointer).map(str::to_owned))
        .collect()
}

/// `/<module>/<key>` for each sensitive state key of a module the spec declares it requires.
fn sensitive_platform_pointers(spec: &Value) -> Vec<String> {
    let declared: HashSet<&str> = spec
        .get("requires")
        .and_then(|r| r.get("platform"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let modules = contract().raw.get("platformModules").and_then(Value::as_object);
    modules
        .into_iter()
        .flatten()
        .filter(|(module, _)| declared.contains(module.as_str()))
        .flat_map(|(module, definition)| {
            definition.get("state").and_then(Value::as_object).into_iter().flatten().filter_map(move |(key, entry)| {
                if entry.get("sensitive").and_then(Value::as_bool) == Some(true) { Some(format!("/{module}/{key}")) } else { None }
            })
        })
        .collect()
}

/// Bounds the scan before it expands per-row strings.
fn budget_error(fields: &[Field], scopes: &[Scope], valid_repeats: bool) -> Option<ValidationError> {
    if !valid_repeats {
        return None;
    }
    let mut bytes = 0u64;
    for field in fields {
        let scope = scopes.iter().find(|s| field.path.starts_with(&format!("{}.children[", s.path)));
        bytes += field.text.len() as u64 * scope.map_or(1, |s| s.items.len().max(1)) as u64;
        if bytes > SCAN_BYTES {
            return Some(fail(field.path.as_str(), "Secure binding scan exceeds 4194304 expanded UTF-8 bytes"));
        }
    }
    None
}

/// The repeat containers whose `items` path a taint reaches: (container path, alias).
fn tainted_rows(ctx: &Ctx<'_>, index: &SinkIndex<'_>) -> Vec<(String, String)> {
    ctx.nodes
        .iter()
        .filter_map(|Located { value, path }| {
            let repeat = value.get("repeat")?.as_object()?;
            let pointer = repeat.get("items").and_then(Value::as_object).and_then(|items| text(items, "path"));
            let alias = text(repeat, "as")?;
            index.is_tainted_pointer(pointer).then(|| (path.clone(), alias.to_owned()))
        })
        .collect()
}

/// A state key's texts once each repeat row binds it; typed pointers stay literal and a key that
/// reads a derived field keeps its authored text.
fn bound_texts(field: &Field, scopes: &[Scope], valid_repeats: bool) -> Vec<String> {
    if field.pointer_source.is_some() || !valid_repeats {
        return vec![field.text.clone()];
    }
    let mut texts = Vec::new();
    let scopes = applicable(scopes, &field.path);
    if scopes.is_empty() {
        return vec![field.text.clone()];
    }
    for scope in scopes {
        if field_references(&field.text, &scope.binding).iter().any(|name| scope.derived_fields.contains(name)) {
            continue;
        }
        if segments(&field.text, &scope.binding).iter().all(|s| matches!(s, Segment::Literal(_))) {
            texts.push(field.text.clone());
        } else {
            texts.extend(scope.items.iter().enumerate().map(|(index, item)| bind_text(&field.text, &scope.binding, item, index)));
        }
    }
    if texts.is_empty() { vec![field.text.clone()] } else { texts }
}

/// The sink errors of a library spec, at most one per path (`PrototypeSensitiveSinkRules.errors`).
pub(crate) fn sink_errors(spec: &Value, ctx: &Ctx<'_>) -> Vec<ValidationError> {
    let budget = Budget { checks: Cell::new(0) };
    let platform_taints = sensitive_platform_pointers(spec);
    let seeds = sensitive_data_pointers(spec);
    if seeds.is_empty() && platform_taints.is_empty() {
        return Vec::new();
    }
    let Some(taints) = propagate(&seeds, &platform_taints, spec, ctx) else { return vec![fail("$", CHECK_MESSAGE)] };
    let indexes = Indexes {
        data: SinkIndex::new(&taints.data, &budget),
        platform: SinkIndex::new(&platform_taints, &budget),
        state: StateIndex::new(&taints.state, &budget),
    };
    let mut fields: Vec<Field> = sink_fields(spec, ctx).into_iter().filter(|f| !f.state_key || !taints.state.is_empty()).collect();
    fields.sort_by(|a, b| cmp_utf16(&a.path, &b.path));
    let data = RepeatData::new(spec, contract().limits.count("MAX_PROTOTYPE_LIST_ITEMS"));
    let valid_repeats = repeat_errors(spec, &data).is_none();
    let scopes = if valid_repeats { key_scopes(spec, &data) } else { Vec::new() };
    if let Some(error) = budget_error(&fields, &scopes, valid_repeats) {
        return vec![error];
    }
    let rows = tainted_rows(ctx, &indexes.data);
    let mut errors: Vec<ValidationError> = Vec::new();
    for field in &fields {
        if budget.checks.get() > MAX_CHECKS || !field.reached(&bound_texts(field, &scopes, valid_repeats), &rows, &indexes) {
            continue;
        }
        if errors.iter().any(|e| e.path == field.path) {
            continue;
        }
        let message = if field.path.starts_with("storage.keys[") {
            "Sensitive value cannot be persisted"
        } else {
            "Sensitive value cannot be bound into a request"
        };
        errors.push(fail(field.path.as_str(), message));
    }
    if budget.checks.get() > MAX_CHECKS { vec![fail("$", CHECK_MESSAGE)] } else { errors }
}

#[cfg(test)]
mod tests;
