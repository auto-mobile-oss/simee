//! json-server style REST over named collections: `GET /<name>` with filters, `q` search, `_sort`,
//! `_page`/`_limit` and cursor paging (`after` + `size`), `GET /<name>/:id`, `POST`, `PATCH`,
//! `PUT` and `DELETE`, ported from AutoMobile's `prototypeMockCollections.ts` (`answerCollection`).

use super::schema::is_item_id;
use super::{Ids, MockResponse};
use crate::contract::contract;
use crate::json::{cmp_utf16, js_stringify};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::BTreeMap;

const DEFAULT_PAGE_SIZE: usize = 10;
const MAX_PAGE_SIZE: usize = 100;
const RESERVED_QUERY: [&str; 6] = ["q", "_sort", "_page", "_limit", "after", "size"];

/// One request against a collection.
pub(super) struct CollectionRequest<'a> {
    pub method: &'a str,
    /// Path segments after the collection name, e.g. `["3"]` for `/posts/3`.
    pub rest: &'a [String],
    pub query: &'a BTreeMap<String, String>,
    pub body: Option<&'a Value>,
}

/// What a write needs from the backend: ids, and whether the backend, with this collection
/// replaced by the given items, stays within its size budget.
pub(super) struct CollectionDeps<'a> {
    pub ids: &'a mut dyn Ids,
    pub fits: &'a dyn Fn(&[Value]) -> bool,
}

fn json_response(status: u16, body: Value) -> MockResponse {
    MockResponse { status, headers: BTreeMap::new(), body }
}

fn error(status: u16, message: &str) -> MockResponse {
    json_response(status, json!({ "error": message }))
}

/// `String(value)` for the JSON values an item holds; `None` is `undefined`.
pub(super) fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Array(items)) => {
            items.iter().map(|item| if item.is_null() { String::new() } else { js_string(Some(item)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".to_owned(),
        Some(other) => js_stringify(other),
    }
}

fn field<'a>(item: &'a Value, name: &str) -> Option<&'a Value> {
    item.get(name)
}

/// `String(a ?? "")`: `null` and a missing field sort as the empty string.
fn sort_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        other => js_string(other),
    }
}

fn compare(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    if let (Some(Value::Number(left)), Some(Value::Number(right))) = (a, b) {
        return left.as_f64().partial_cmp(&right.as_f64()).unwrap_or(Ordering::Equal);
    }
    // JavaScript's `<` on strings: UTF-16 code units.
    cmp_utf16(&sort_text(a), &sort_text(b))
}

fn sorted(mut items: Vec<Value>, sort: Option<&String>) -> Vec<Value> {
    let Some(sort) = sort.filter(|sort| !sort.is_empty()) else { return items };
    let (descending, name) = sort.strip_prefix('-').map_or((false, sort.as_str()), |name| (true, name));
    // A stable sort, so equal keys keep insertion order in both directions.
    items.sort_by(|a, b| {
        let order = compare(field(a, name), field(b, name));
        if descending { order.reverse() } else { order }
    });
    items
}

fn filtered(items: &[Value], query: &BTreeMap<String, String>) -> Vec<Value> {
    let equals: Vec<(&String, &String)> = query.iter().filter(|(key, _)| !RESERVED_QUERY.contains(&key.as_str())).collect();
    let needle = query.get("q").map(|q| q.to_lowercase());
    items
        .iter()
        .filter(|item| {
            equals.iter().all(|(key, value)| js_string(field(item, key)) == **value)
                && needle.as_ref().is_none_or(|needle| {
                    item.as_object().is_some_and(|map| {
                        map.values().any(|value| match value {
                            Value::String(_) | Value::Number(_) => js_string(Some(value)).to_lowercase().contains(needle.as_str()),
                            _ => false,
                        })
                    })
                })
        })
        .cloned()
        .collect()
}

/// A positive integer written in plain digits and at most `max`; `fallback` when absent.
fn positive_int(raw: Option<&String>, fallback: usize, max: usize) -> Option<usize> {
    let Some(raw) = raw else { return Some(fallback) };
    let plain = !raw.starts_with('0') && !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
    raw.parse::<usize>().ok().filter(|n| plain && *n <= max)
}

fn list(items: &[Value], query: &BTreeMap<String, String>) -> MockResponse {
    let matches = sorted(filtered(items, query), query.get("_sort"));
    if query.contains_key("after") || query.contains_key("size") {
        return cursor_page(&matches, query);
    }
    if !query.contains_key("_page") && !query.contains_key("_limit") {
        return json_response(200, Value::Array(matches));
    }
    let max_items = contract().limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS");
    let (Some(limit), Some(page)) =
        (positive_int(query.get("_limit"), DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE), positive_int(query.get("_page"), 1, max_items))
    else {
        return error(400, "_page and _limit must be positive integers (_limit at most 100)");
    };
    let start = ((page - 1) * limit).min(matches.len());
    let end = (page * limit).min(matches.len());
    let mut response = json_response(200, Value::Array(matches[start..end].to_vec()));
    response.headers.insert("x-total-count".to_owned(), matches.len().to_string());
    response
}

fn cursor_page(matches: &[Value], query: &BTreeMap<String, String>) -> MockResponse {
    let Some(size) = positive_int(query.get("size"), DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE) else {
        return error(400, "size must be a positive integer of at most 100");
    };
    let mut start = 0;
    if let Some(after) = query.get("after").filter(|after| !after.is_empty()) {
        let Some(at) = matches.iter().position(|item| js_string(field(item, "id")) == *after) else {
            return error(400, "after names no item in this result");
        };
        start = at + 1;
    }
    let items = &matches[start.min(matches.len())..(start + size).min(matches.len())];
    let next = if start + size < matches.len() {
        items.last().and_then(|item| field(item, "id")).cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    json_response(200, json!({ "items": items, "next": next }))
}

fn body_item(body: Option<&Value>) -> Option<&Map<String, Value>> {
    body.and_then(Value::as_object)
}

fn within_budget(next: &[Value], deps: &CollectionDeps) -> bool {
    next.len() <= contract().limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS") && (deps.fits)(next)
}

/// Applies one request to a collection, mutating `items` in place for writes.
pub(super) fn answer_collection(items: &mut Vec<Value>, request: &CollectionRequest, deps: &mut CollectionDeps) -> MockResponse {
    let Some((id, extra)) = request.rest.split_first() else {
        return answer_whole_collection(items, request, deps);
    };
    if !extra.is_empty() {
        return error(404, "No such route");
    }
    let index = items.iter().position(|item| js_string(field(item, "id")) == *id);
    match request.method {
        "GET" => index.map_or_else(|| error(404, "Not found"), |at| json_response(200, items[at].clone())),
        "PATCH" | "PUT" => replace_item(items, index, request, deps),
        "DELETE" => match index {
            None => error(404, "Not found"),
            Some(at) => {
                items.remove(at);
                json_response(200, json!({}))
            }
        },
        method => error(405, &format!("{method} is not allowed here")),
    }
}

fn answer_whole_collection(items: &mut Vec<Value>, request: &CollectionRequest, deps: &mut CollectionDeps) -> MockResponse {
    match request.method {
        "GET" => return list(items, request.query),
        "POST" => {}
        method => return error(405, &format!("{method} is not allowed here")),
    }
    let Some(created) = body_item(request.body) else {
        return error(400, "Expected a JSON object body");
    };
    if created.get("id").is_some_and(|id| !is_item_id(id)) {
        return error(400, "id must be a number or a non-empty string other than . and ..");
    }
    let mut item = created.clone();
    if !item.contains_key("id") {
        item.insert("id".to_owned(), Value::String(deps.ids.next()));
    }
    let item = Value::Object(item);
    if items.iter().any(|existing| js_string(field(existing, "id")) == js_string(field(&item, "id"))) {
        return error(409, "An item with that id already exists");
    }
    let mut next = items.clone();
    next.push(item.clone());
    if !within_budget(&next, deps) {
        return error(413, "The collection is full");
    }
    *items = next;
    json_response(201, item)
}

fn replace_item(items: &mut [Value], index: Option<usize>, request: &CollectionRequest, deps: &CollectionDeps) -> MockResponse {
    let Some(patch) = body_item(request.body) else {
        return error(400, "Expected a JSON object body");
    };
    let Some(index) = index else { return error(404, "Not found") };
    let current = &items[index];
    let current_id = field(current, "id").cloned().unwrap_or(Value::Null);
    if patch.get("id").is_some_and(|id| js_string(Some(id)) != js_string(Some(&current_id))) {
        return error(400, "The id of an item cannot change");
    }
    let mut updated = if request.method == "PATCH" { current.as_object().cloned().unwrap_or_default() } else { Map::new() };
    updated.extend(patch.iter().map(|(key, value)| (key.clone(), value.clone())));
    updated.insert("id".to_owned(), current_id);
    let updated = Value::Object(updated);
    let mut next = items.to_vec();
    next[index] = updated.clone();
    if !within_budget(&next, deps) {
        return error(413, "The collection is full");
    }
    items[index] = updated.clone();
    json_response(200, updated)
}
