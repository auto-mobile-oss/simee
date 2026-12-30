//! The Preferences pane (#180, #662): an app's preference stores on both platforms, live, through
//! the API's prefs methods on the debug panel's worker ([`crate::debug`]).
//!
//! - **Apps, stores, keys:** pick an app (`apps`); its stores are listed (`prefs_stores`) and read
//!   (`prefs_read`), every key with its type and value. The store chips narrow the list to one.
//! - **Order and fade:** the store chips and the store list put a store with keys first, a readable
//!   empty one next and one that couldn't be read last ([`Store::rank`]), the last two faded. A
//!   store's reason (`prefs_read`'s `error`) is the chip's tooltip and shows under the store once
//!   it is the one chosen; the list itself carries none.
//! - **Live:** while the pane shows, it asks `prefs_watch` for what changed every
//!   [`crate::requests::INTERVAL`] and reads again when something did; the keys the last changes
//!   named are highlighted and listed with their old and new values. A failing watch backs off
//!   ([`Prefs::backoff`]) until Reload; the feed is released (`prefs_watch {stop: true}`) when the
//!   pane hides or its app or device changes.
//! - **Editing in place:** each type gets its editor ([`typed`]): a field for strings, numbers,
//!   dates (ISO 8601), data (base64) and string sets (a JSON array, or commas), a switch for a
//!   bool. Arrays and dictionaries open as trees whose leaves edit the same way; a leaf's edit
//!   writes its top-level key again with that leaf replaced ([`set_at`]).
//! - **Add and delete:** a store's + Key opens a form (key, a type the store holds, value);
//!   a key's Delete asks first through the confirmation sheet ([`delete_tool`]).
//! - **Android writes:** a running app writes its old values back over the file, so the API stops
//!   it first; the answer's `visible`/`app`/`note` become a line under the app ([`Change::line`]),
//!   with Launch to start the app again when the write stopped it.

use std::collections::BTreeSet;

use rune::tok::{self, Theme, radius, type_};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use serde_json::{Map, Value, json};

use crate::State;
use crate::debug::{Debug, DebugAction, act};
use crate::rank::{FADED, Rank, sort_by_rank};
use crate::tools::Tool;

// ----- model ------------------------------------------------------------------------------------

/// One key of a store, as `prefs_read` types it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    /// `string`, `int`, `long`, `float`, `double`, `bool`, `string_set`, `date`, `data`, `array`,
    /// `dictionary` or `unsupported`.
    pub ty: String,
    /// The bare value; an array's elements and a dictionary's values are typed (`{type, value}`).
    pub value: Value,
}

impl Entry {
    /// Whether a field edits it ([`editable_type`]); a bool has its switch, a container its tree.
    pub fn editable(&self) -> bool {
        editable_type(&self.ty)
    }

    /// Its value as the pane shows it.
    pub fn shown(&self) -> String {
        shown(&self.ty, &self.value)
    }
}

/// Whether a value of `ty` is edited in a field.
pub fn editable_type(ty: &str) -> bool {
    matches!(ty, "string" | "int" | "long" | "float" | "double" | "date" | "data" | "string_set")
}

/// Whether `ty` holds other typed values (and shows as a tree).
pub fn container(ty: &str) -> bool {
    matches!(ty, "array" | "dictionary")
}

/// A value of `ty` as one line: a container says how much it holds.
pub fn shown(ty: &str, value: &Value) -> String {
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    match (ty, value) {
        ("array", Value::Array(a)) => count(a.len(), "item", "items"),
        ("dictionary", Value::Object(o)) => count(o.len(), "key", "keys"),
        ("string_set", Value::Array(a)) => {
            let items: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            format!("{{{}}}", items.join(", "))
        }
        ("unsupported", v) => format!("{} (read-only)", v["native"].as_str().unwrap_or("unsupported")),
        (_, Value::String(s)) => s.clone(),
        (_, Value::Null) => "null".into(),
        (_, v) => v.to_string(),
    }
}

/// The text a field starts from when `ty`'s `value` is edited.
pub fn edit_text(ty: &str, value: &Value) -> String {
    match (ty, value) {
        (_, Value::String(s)) => s.clone(),
        ("string_set", v) => v.to_string(),
        (_, Value::Null) => String::new(),
        (_, v) => v.to_string(),
    }
}

/// One store and its keys (or why it couldn't be read).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Store {
    pub id: String,
    pub name: String,
    /// `shared_preferences`, `datastore`, `app_domain`, `app_group` or `domain`.
    pub kind: String,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    /// `prefs_read` answered for it (one `prefs_stores` lists but nothing has read isn't known).
    pub read: bool,
}

impl Store {
    /// Where the store lists (#4178): one with keys (or not read yet) first, then a readable one
    /// with none, then one that couldn't be read.
    pub fn rank(&self) -> Rank {
        if self.error.is_some() {
            Rank::Unreadable
        } else if self.read && self.entries.is_empty() {
            Rank::Empty
        } else {
            Rank::Usable
        }
    }
}

/// A `prefs_read` answer: each store with its keys, sorted by key.
pub fn stores(v: &Value) -> Vec<Store> {
    let Some(list) = v.as_array() else { return Vec::new() };
    list.iter()
        .map(|s| {
            let mut store = store_info(&s["store"]);
            let mut entries: Vec<Entry> = s["values"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| Entry {
                            key: k.clone(),
                            ty: v["type"].as_str().unwrap_or("unsupported").to_owned(),
                            value: v.get("value").cloned().unwrap_or(Value::Null),
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort_by(|a, b| a.key.cmp(&b.key));
            store.entries = entries;
            store.error = s["error"].as_str().map(str::to_owned);
            store.read = true;
            store
        })
        .collect()
}

/// A store as `prefs_stores` (and `prefs_read`'s `store`) describes it, with no keys.
fn store_info(store: &Value) -> Store {
    // `prefs_read` of one store has named it by its id alone in older answers.
    let id = store["id"].as_str().or(store.as_str()).unwrap_or_default().to_owned();
    Store {
        name: store["name"].as_str().map_or_else(|| id.clone(), str::to_owned),
        kind: store["kind"].as_str().unwrap_or_default().to_owned(),
        id,
        ..Store::default()
    }
}

/// What a store's kind is called beside a name another store shares.
fn kind_word(kind: &str) -> &str {
    match kind {
        "shared_preferences" => "SharedPreferences",
        "datastore" => "DataStore",
        "app_domain" => "app domain",
        "app_group" => "app group",
        k => k,
    }
}

/// Each store's chip label: its name, and its kind after it where another store has the same
/// name (Android's `shared_prefs/settings.xml` and `datastore/settings.preferences_pb` are both
/// "settings"; #1870).
pub fn chip_labels(stores: &[&Store]) -> Vec<String> {
    stores
        .iter()
        .map(|s| {
            let shared = stores.iter().filter(|o| o.name == s.name).count() > 1;
            if shared && !s.kind.is_empty() { format!("{} · {}", s.name, kind_word(&s.kind)) } else { s.name.clone() }
        })
        .collect()
}

/// A `prefs_stores` answer.
pub fn store_list(v: &Value) -> Vec<Store> {
    v.as_array().into_iter().flatten().map(store_info).filter(|s| !s.id.is_empty()).collect()
}

/// The types a store of `kind` holds, for the add form: Android's shared preferences and
/// DataStore as their files hold them, iOS's plists (whose integers and reals read back as
/// `long` and `double`, so the form offers those).
pub fn types_for(kind: &str) -> &'static [&'static str] {
    match kind {
        "shared_preferences" => &["string", "int", "long", "float", "bool", "string_set"],
        "datastore" => &["string", "int", "long", "float", "double", "bool", "string_set", "data"],
        _ => &["string", "long", "double", "bool", "date", "data", "array", "dictionary"],
    }
}

/// `text` as a `ty` value for `prefs_write`, or why it isn't one.
pub fn typed(ty: &str, text: &str) -> Result<Value, String> {
    let t = text.trim();
    match ty {
        "string" => Ok(json!(text)),
        "int" => t.parse::<i32>().map(|n| json!(n)).map_err(|_| format!("{t:?} isn't a whole number from {} to {}", i32::MIN, i32::MAX)),
        "long" => t.parse::<i64>().map(|n| json!(n)).map_err(|_| format!("{t:?} isn't a whole number")),
        "float" | "double" => {
            t.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| json!(f)).ok_or_else(|| format!("{t:?} isn't a number"))
        }
        "bool" => match t {
            "true" => Ok(json!(true)),
            "false" => Ok(json!(false)),
            _ => Err(format!("{t:?} isn't true or false")),
        },
        "date" => {
            let b = t.as_bytes();
            let ok = b.len() >= 10 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-' && b[7] == b'-';
            if ok { Ok(json!(t)) } else { Err(format!("{t:?} isn't an ISO 8601 date (2026-12-03T10:00:00Z)")) }
        }
        "data" => {
            let ok = t.len().is_multiple_of(4)
                && t.trim_end_matches('=').bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
                && t.len() - t.trim_end_matches('=').len() <= 2;
            if ok { Ok(json!(t)) } else { Err(format!("{t:?} isn't base64")) }
        }
        "string_set" => string_set(t),
        "array" | "dictionary" => nested(ty, t),
        other => Err(format!("{other} values are read-only")),
    }
}

/// A string set from a JSON array of strings or a comma-separated list, each string once.
fn string_set(t: &str) -> Result<Value, String> {
    let items: Vec<String> = if t.starts_with('[') {
        let v: Value = serde_json::from_str(t).map_err(|e| format!("not a JSON array: {e}"))?;
        v.as_array()
            .into_iter()
            .flatten()
            .map(|i| i.as_str().map(str::to_owned).ok_or_else(|| format!("{i} isn't a string")))
            .collect::<Result<_, _>>()?
    } else {
        t.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()
    };
    let mut seen = BTreeSet::new();
    if let Some(dup) = items.iter().find(|i| !seen.insert(i.as_str())) {
        return Err(format!("{dup:?} is listed twice; a string set holds each string once"));
    }
    Ok(json!(items))
}

/// An array or dictionary from JSON: elements already typed (`{type, value}`) are kept, plain
/// ones typed by what they are ([`infer`]). Empty text is an empty one.
fn nested(ty: &str, t: &str) -> Result<Value, String> {
    if t.is_empty() {
        return Ok(if ty == "array" { json!([]) } else { json!({}) });
    }
    let v: Value = serde_json::from_str(t).map_err(|e| format!("not JSON: {e}"))?;
    match (ty, v) {
        ("array", Value::Array(a)) => Ok(Value::Array(a.iter().map(infer).collect::<Result<_, _>>()?)),
        ("dictionary", Value::Object(o)) => {
            Ok(Value::Object(o.iter().map(|(k, v)| Ok((k.clone(), infer(v)?))).collect::<Result<Map<_, _>, String>>()?))
        }
        (_, v) => Err(format!("{v} isn't a JSON {}", if ty == "array" { "array" } else { "object" })),
    }
}

/// A plain JSON value as a typed one: strings, bools, whole numbers (`long`), reals (`double`),
/// arrays and objects; an object that is already `{type, value}` is kept.
pub fn infer(v: &Value) -> Result<Value, String> {
    Ok(match v {
        Value::Object(o) if o.len() == 2 && o.get("type").is_some_and(Value::is_string) && o.contains_key("value") => v.clone(),
        Value::String(s) => json!({"type": "string", "value": s}),
        Value::Bool(b) => json!({"type": "bool", "value": b}),
        Value::Number(n) if n.is_i64() => json!({"type": "long", "value": n}),
        Value::Number(n) => json!({"type": "double", "value": n}),
        Value::Array(a) => json!({"type": "array", "value": a.iter().map(infer).collect::<Result<Vec<_>, _>>()?}),
        Value::Object(o) => {
            json!({"type": "dictionary", "value": o.iter().map(|(k, v)| Ok((k.clone(), infer(v)?))).collect::<Result<Map<_, _>, String>>()?})
        }
        Value::Null => return Err("null has no type: give a string, number, bool, array or object".into()),
    })
}

/// One step into a container: an array's index or a dictionary's key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Seg {
    Index(usize),
    Key(String),
}

/// A container's children in the order the tree lists them (a dictionary's sorted by key).
pub fn children(value: &Value) -> Vec<(Seg, &Value)> {
    match value {
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (Seg::Index(i), v)).collect(),
        Value::Object(o) => {
            let mut c: Vec<_> = o.iter().map(|(k, v)| (Seg::Key(k.clone()), v)).collect();
            c.sort_by(|a, b| a.0.cmp(&b.0));
            c
        }
        _ => Vec::new(),
    }
}

/// The typed value at `path` in a container's bare `value`.
pub fn child_at<'a>(value: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let child = match first {
        Seg::Index(i) => value.as_array()?.get(*i)?,
        Seg::Key(k) => value.as_object()?.get(k)?,
    };
    if rest.is_empty() { Some(child) } else { child_at(&child["value"], rest) }
}

/// A container's bare `value` with the typed value at `path` replaced by `leaf`; `None` when
/// the path isn't there (the value changed under the edit).
pub fn set_at(value: &Value, path: &[Seg], leaf: Value) -> Option<Value> {
    let (first, rest) = path.split_first()?;
    let mut out = value.clone();
    let slot = match first {
        Seg::Index(i) => out.as_array_mut()?.get_mut(*i)?,
        Seg::Key(k) => out.as_object_mut()?.get_mut(k)?,
    };
    *slot = if rest.is_empty() {
        leaf
    } else {
        let ty = slot["type"].clone();
        json!({"type": ty, "value": set_at(&slot["value"], rest, leaf)?})
    };
    Some(out)
}

/// The tree node's id in [`Prefs::open`].
pub fn node_id(store: &str, key: &str, path: &[Seg]) -> String {
    let mut id = format!("{store}\u{1f}{key}");
    for seg in path {
        match seg {
            Seg::Index(i) => id.push_str(&format!("\u{1f}#{i}")),
            Seg::Key(k) => id.push_str(&format!("\u{1f}.{k}")),
        }
    }
    id
}

/// The key or leaf being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct Editing {
    pub store: String,
    pub key: String,
    /// Into the key's value; empty for the key itself.
    pub path: Vec<Seg>,
    /// The type of what is edited (the leaf's, in a tree).
    pub ty: String,
}

/// A write the pane asks for: one top-level key.
#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub store: String,
    pub key: String,
    pub ty: String,
    pub value: Value,
}

impl Write {
    pub fn action(self) -> DebugAction {
        DebugAction::PrefsWrite { store: self.store, key: self.key, ty: self.ty, value: self.value }
    }
}

/// The add form: which store and type; the key and value are [`Prefs::add_key`] and
/// [`Prefs::add_value`].
#[derive(Clone, Debug, PartialEq)]
pub struct Adding {
    pub store: String,
    pub ty: String,
}

/// A change the feed reported.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub store: String,
    pub key: String,
    pub old: Value,
    pub new: Value,
}

impl Seen {
    /// `old → new`, each typed value as one line (`removed`/`added` for a missing side).
    pub fn line(&self) -> String {
        let side = |v: &Value| v.get("type").and_then(Value::as_str).map(|ty| shown(ty, &v["value"]));
        match (side(&self.old), side(&self.new)) {
            (None, Some(n)) => format!("{}: added {n}", self.key),
            (Some(o), None) => format!("{}: removed (was {o})", self.key),
            (Some(o), Some(n)) => format!("{}: {o} → {n}", self.key),
            (None, None) => format!("{}: changed", self.key),
        }
    }
}

/// What a write or delete did, from its answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// The app the write was for: Launch starts this one, whichever app the pane shows now.
    pub bundle: String,
    pub key: String,
    pub deleted: bool,
    /// `now` or `after_relaunch` (iOS only; Android always answers `now`, since it stops a
    /// running app for the write instead).
    pub visible: String,
    /// `untouched`, `stopped` or `relaunched`.
    pub app: String,
    pub note: Option<String>,
}

impl Change {
    /// A `prefs_write`/`prefs_delete` answer for `bundle`'s stores.
    pub fn of(v: &Value, deleted: bool, bundle: &str) -> Change {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Change {
            bundle: bundle.to_owned(),
            key: s("key"),
            deleted,
            visible: s("visible"),
            app: s("app"),
            note: v["note"].as_str().map(str::to_owned),
        }
    }

    /// Whether the app has to start again to see it: the write stopped it (Android, whose answer
    /// says `visible: now` with `app: stopped`).
    pub fn needs_launch(&self) -> bool {
        self.app == "stopped"
    }

    /// The line the pane shows. What was done to the app comes first: Android's stopped app
    /// answers `visible: now` too.
    pub fn line(&self) -> String {
        let verb = if self.deleted { "Deleted" } else { "Wrote" };
        let what = match (self.app.as_str(), self.visible.as_str()) {
            ("stopped", _) => "the app was stopped first (it would have written its old values back) and reads it when it launches again",
            ("relaunched", _) => "the app was stopped first, then launched again, and sees it now",
            (_, "after_relaunch") => "the app sees it after it relaunches",
            _ => "the app sees it now",
        };
        // The API's note is a clause ("it was running, …"): shown after a sentence, it starts
        // with a capital and ends with a period. An Android note already says the app was stopped
        // (and launched again, or when it reads the values), so the line doesn't say it twice.
        match self.note.as_deref().map(str::trim) {
            Some(n) if !n.is_empty() => {
                let mut chars = n.chars();
                let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
                let end = if n.ends_with(['.', '!', '?']) { "" } else { "." };
                let note = format!("{first}{}{end}", chars.as_str());
                match self.app.as_str() {
                    "stopped" => format!("{verb} {}. {note}", self.key),
                    "relaunched" => format!("{verb} {}: the app sees it now. {note}", self.key),
                    _ => format!("{verb} {}: {what}. {note}", self.key),
                }
            }
            _ => format!("{verb} {}: {what}.", self.key),
        }
    }
}

/// The most feed changes the pane lists.
pub const RECENT: usize = 6;

/// The Preferences pane's state, for the device the window shows.
#[derive(Default)]
pub struct Prefs {
    /// The device's apps (`apps`), the pane's picker.
    pub apps: Vec<String>,
    /// The app whose stores show.
    pub app: Option<String>,
    /// The app's stores as `prefs_stores` lists them, read or not.
    pub known: Vec<Store>,
    /// Each store `prefs_read` answered, with its keys.
    pub stores: Vec<Store>,
    /// The one store shown; none: every store.
    pub store: Option<String>,
    /// `prefs_watch`'s cursor while a feed runs.
    pub cursor: Option<String>,
    /// Changes the feed has reported since the app was picked.
    pub changes: usize,
    /// The last changes the feed reported, newest first: their keys are highlighted.
    pub recent: Vec<Seen>,
    /// The watch call out, by its submission number (its generation): the next waits for it, and
    /// only its answer applies. Releasing the feed (the pane hid, the window did, the app or device
    /// changed) clears it, so a late answer from before (hide and show, or app A, B, then A again
    /// while a watch is out) is dropped instead of seeding the new feed with an old cursor.
    pub watch: Option<u64>,
    /// When the last watch was asked for, in the window's clock; none: the next is due now.
    pub last_watch: Option<f64>,
    /// Watches that failed in a row: the next waits longer ([`Prefs::backoff`]).
    pub failures: u32,
    /// The open tree nodes ([`node_id`]).
    pub open: BTreeSet<String>,
    pub editing: Option<Editing>,
    pub edit: TextEdit,
    pub adding: Option<Adding>,
    pub add_key: TextEdit,
    pub add_value: TextEdit,
    /// What the last write or delete did.
    pub change: Option<Change>,
    pub error: Option<String>,
}

impl Prefs {
    pub fn clear(&mut self) {
        *self = Prefs::default();
    }

    /// Picks `app`: its stores read afresh, its feed started anew.
    pub fn pick(&mut self, app: String) {
        let apps = std::mem::take(&mut self.apps);
        *self = Prefs { apps, app: Some(app), ..Prefs::default() };
    }

    /// The seconds from one watch to the next: [`crate::requests::INTERVAL`] while the feed
    /// answers, doubling with each failure in a row up to [`MAX_BACKOFF`].
    pub fn backoff(&self) -> f64 {
        (crate::requests::INTERVAL * f64::from(1u32 << self.failures.min(6))).min(MAX_BACKOFF)
    }

    /// Applies a `prefs_watch` answer; returns whether the stores should be read again.
    pub fn watched(&mut self, v: &Value) -> bool {
        self.watch = None;
        self.failures = 0;
        let events = v["events"].as_array().map(Vec::as_slice).unwrap_or_default();
        self.changes += events.len();
        if !events.is_empty() {
            // Oldest first on the wire; the newest change of a key is the one kept.
            let mut recent: Vec<Seen> = Vec::new();
            for e in events.iter().rev() {
                let seen = Seen {
                    store: e["store"].as_str().unwrap_or_default().to_owned(),
                    key: e["key"].as_str().unwrap_or_default().to_owned(),
                    old: e["old"].clone(),
                    new: e["new"].clone(),
                };
                if !recent.iter().any(|r| r.store == seen.store && r.key == seen.key) {
                    recent.push(seen);
                }
            }
            recent.truncate(RECENT);
            self.recent = recent;
        }
        if v["ended"] == true {
            self.cursor = None;
        } else if let Some(c) = v["cursor"].as_str() {
            self.cursor = Some(c.to_owned());
        }
        !events.is_empty() || v["reset"] == true
    }

    /// Whether the feed's last changes named `key` of `store`.
    pub fn is_recent(&self, store: &str, key: &str) -> bool {
        self.recent.iter().any(|r| r.store == store && r.key == key)
    }

    /// Every store, listed or read, as it reads where it was: `prefs_stores`' order, then any only
    /// the read named, then by [`Store::rank`] (the order within a rank is kept, so a store that
    /// changes rank on a refresh moves and the selection, held by id, stays).
    pub fn all_stores(&self) -> Vec<&Store> {
        let read = |s: &'_ Store| self.stores.iter().find(|r| r.id == s.id);
        let mut out: Vec<&Store> = self.known.iter().map(|k| read(k).unwrap_or(k)).collect();
        out.extend(self.stores.iter().filter(|s| !self.known.iter().any(|k| k.id == s.id)));
        sort_by_rank(&mut out, |s| s.rank());
        out
    }

    /// The stores shown: the one chosen, or all, each with its keys where it was read.
    pub fn shown_stores(&self) -> Vec<Store> {
        self.all_stores().into_iter().filter(|s| self.store.as_ref().is_none_or(|id| *id == s.id)).cloned().collect()
    }

    pub fn entry(&self, store: &str, key: &str) -> Option<&Entry> {
        self.stores.iter().find(|s| s.id == store)?.entries.iter().find(|e| e.key == key)
    }

    fn kind_of(&self, store: &str) -> String {
        self.all_stores().into_iter().find(|s| s.id == store).map(|s| s.kind.clone()).unwrap_or_default()
    }

    /// Starts editing a key or a leaf in its tree, its field holding the value now.
    pub fn begin_edit(&mut self, ed: Editing) {
        let current = match self.entry(&ed.store, &ed.key) {
            Some(e) if ed.path.is_empty() => Some(e.value.clone()),
            Some(e) => child_at(&e.value, &ed.path).map(|c| c["value"].clone()),
            None => None,
        };
        self.edit = TextEdit::new(current.map(|v| edit_text(&ed.ty, &v)).unwrap_or_default());
        self.editing = Some(ed);
        self.adding = None;
    }

    /// The write a leaf's new `value` (of type `ty`) at `path` makes: the key itself, or its
    /// top-level value with the leaf replaced.
    pub fn write_at(&self, store: &str, key: &str, path: &[Seg], ty: &str, value: Value) -> Result<Write, String> {
        if path.is_empty() {
            return Ok(Write { store: store.into(), key: key.into(), ty: ty.into(), value });
        }
        let entry = self.entry(store, key).ok_or_else(|| format!("{key} is no longer in {store}: Reload"))?;
        let top = set_at(&entry.value, path, json!({"type": ty, "value": value}))
            .ok_or_else(|| format!("{key} changed while it was edited: Reload"))?;
        Ok(Write { store: store.into(), key: key.into(), ty: entry.ty.clone(), value: top })
    }

    /// The write the field being edited asks for, or why it can't be one.
    pub fn commit(&self) -> Result<Write, String> {
        let ed = self.editing.as_ref().ok_or("nothing is being edited")?;
        let value = typed(&ed.ty, &self.edit.text)?;
        self.write_at(&ed.store, &ed.key, &ed.path, &ed.ty, value)
    }

    /// Opens the add form on `store`, with the first type it holds.
    pub fn begin_add(&mut self, store: &str) {
        let ty = types_for(&self.kind_of(store))[0].to_owned();
        self.adding = Some(Adding { store: store.into(), ty });
        self.add_key = TextEdit::default();
        self.add_value = TextEdit::default();
        self.editing = None;
    }

    /// The write the add form asks for, or why it can't be one.
    pub fn add(&self) -> Result<Write, String> {
        let a = self.adding.as_ref().ok_or("no key is being added")?;
        let key = self.add_key.text.trim();
        if key.is_empty() {
            return Err("give the new key a name".into());
        }
        if self.entry(&a.store, key).is_some() {
            return Err(format!("{key} is already in this store: edit it in place"));
        }
        let value = typed(&a.ty, &self.add_value.text)?;
        Ok(Write { store: a.store.clone(), key: key.to_owned(), ty: a.ty.clone(), value })
    }
}

/// The longest a failing feed waits before it tries again on its own.
pub const MAX_BACKOFF: f64 = 60.0;

/// The apps the picker lists: the device's own first (not `com.apple.*`, `com.android.*` or
/// `com.google.android.*`), then the system's, each alphabetically.
pub fn picker_order(apps: &[String]) -> Vec<String> {
    let system = |a: &str| a.starts_with("com.apple.") || a.starts_with("com.android.") || a.starts_with("com.google.android.");
    let mut out = apps.to_vec();
    out.sort_by(|a, b| (system(a), a).cmp(&(system(b), b)));
    out.dedup();
    out
}

/// What the delete question adds on Android: the app is stopped first.
pub const DELETE_STOPS: &str = "A running app is stopped first, so it can't write the key back; it reads the change when it launches \
                                again. This can't be undone.";

/// Delete `key` from `store`, asking first ([`crate::palette::confirm`]).
pub fn delete_tool(store: &str, key: &str, android: bool) -> Tool {
    let mut tool = Tool::new("prefs_delete", format!("prefs-delete-{}", slug(key)), format!("Delete {key}"))
        .about(format!("Remove {key} from {store}"))
        .acts(DebugAction::PrefsDelete { store: store.into(), key: key.into() });
    (tool.destructive, tool.consequence) = (true, if android { DELETE_STOPS } else { crate::tools::UNDONE });
    tool
}

// ----- view -------------------------------------------------------------------------------------

fn slug(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn section(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

fn chip(key: String, label: &str, on: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    faded_chip(key, label, on, false, t, press)
}

/// A chip whose text is drawn at [`FADED`] when `faded`.
fn faded_chip(key: String, label: &str, on: bool, faded: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .checked(on)
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::MONO_CAPTION).color(if faded { t.text.alpha(FADED) } else { t.text }))
}

fn button(key: &str, label: &str, help: &str, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(help.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

fn commit(s: &mut State) {
    s.actions.push(crate::Action::Debug(DebugAction::PrefsCommit));
}

fn add(s: &mut State) {
    s.actions.push(crate::Action::Debug(DebugAction::PrefsAdd));
}

fn edit_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => commit(s),
        Key::Escape => s.debug.prefs.editing = None,
        _ => return false,
    }
    true
}

fn add_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => add(s),
        Key::Escape => s.debug.prefs.adding = None,
        _ => return false,
    }
    true
}

fn field(edit: &TextEdit, key: &str, label: String, t: Theme) -> El {
    rune::text_input(edit, type_::MONO_CAPTION)
        .key(key.to_owned())
        .label(label)
        .single_line()
        .color(t.text)
        .grow(1.0)
        .min_w(0.0)
        .px(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .border(1.0, tok::accent(0, true))
}

fn switch(on: bool, t: Theme) -> El {
    let knob = el().size(12.0, 12.0).radius(6.0).fill(rune::Color::WHITE);
    let mut track = row().w(26.0).h(16.0).padding(2.0).radius(8.0).fill(if on { tok::accent(0, true) } else { t.control_off });
    if on {
        track = track.child(el().grow(1.0));
    }
    track.child(knob)
}

/// One tree node: a key (depth 0) or a leaf or container inside one.
struct Node<'a> {
    store: &'a str,
    key: &'a str,
    path: Vec<Seg>,
    /// Its element key's stem (`pref-<store>-<i>[-<j>…]`).
    stem: String,
    label: String,
    ty: &'a str,
    value: &'a Value,
    depth: usize,
}

fn node_rows(out: &mut Vec<El>, n: Node<'_>, d: &Debug, t: Theme) {
    let p = &d.prefs;
    let top = n.path.is_empty();
    let id = node_id(n.store, n.key, &n.path);
    let open = p.open.contains(&id);
    let editing = p.editing.as_ref().is_some_and(|ed| ed.store == n.store && ed.key == n.key && ed.path == n.path);
    let changed = top && p.is_recent(n.store, n.key);
    let indent = n.depth as f32 * 14.0;

    let lead: El = if container(n.ty) {
        let toggle = id.clone();
        text(if open { "▾" } else { "▸" })
            .key(format!("{}-toggle", n.stem))
            .role("button")
            .label(format!("{} {}", if open { "Close" } else { "Open" }, n.label))
            .expanded(open)
            .font(type_::MONO_CAPTION)
            .color(t.text_secondary)
            .w(12.0)
            .min_w(12.0)
            .on_press(move |s: &mut State| {
                let open = &mut s.debug.prefs.open;
                if !open.remove(&toggle) {
                    open.insert(toggle.clone());
                }
            })
    } else {
        el().w(12.0).min_w(12.0)
    };
    let name = text(n.label.clone()).font(type_::MONO_CAPTION).color(t.text).truncate().w_frac(0.36).min_w(0.0);
    let ty = text(n.ty.to_owned()).font(type_::MONO_CAPTION).color(t.text_secondary).w(70.0).min_w(70.0).truncate();
    let value = if editing {
        field(&p.edit, "pref-edit", format!("{} value", n.label), t).on_edit(|s: &mut State| &mut s.debug.prefs.edit).on_input_key(edit_key)
    } else if n.ty == "bool" {
        let on = *n.value == true;
        // The write is made on press, not every frame: it clones the key's whole value.
        let (store, key, path) = (n.store.to_owned(), n.key.to_owned(), n.path.clone());
        row()
            .key(format!("{}-value", n.stem))
            .role("switch")
            .label(format!("{} {}", n.label, if on { "on" } else { "off" }))
            .checked(on)
            .grow(1.0)
            .min_w(0.0)
            .child(switch(on, t))
            .on_press(move |s: &mut State| match s.debug.prefs.write_at(&store, &key, &path, "bool", json!(!on)) {
                Ok(w) => s.actions.push(crate::Action::Debug(w.action())),
                Err(e) => s.debug.prefs.error = Some(e),
            })
    } else {
        let v = text(shown(n.ty, n.value))
            .key(format!("{}-value", n.stem))
            .font(type_::MONO_CAPTION)
            .color(t.text)
            .truncate()
            .grow(1.0)
            .min_w(0.0);
        if editable_type(n.ty) {
            let ed = Editing { store: n.store.into(), key: n.key.into(), path: n.path.clone(), ty: n.ty.into() };
            v.role("button")
                .help("Edit")
                .hover(t.hover)
                .radius(radius::SM)
                .on_press(move |s: &mut State| s.debug.prefs.begin_edit(ed.clone()))
        } else if container(n.ty) {
            v.color(t.text_secondary)
        } else {
            v.color(t.text_secondary).help(format!("{} values are read-only", n.ty))
        }
    };
    let mut r = row()
        .key(n.stem.clone())
        .w_full()
        .h(24.0)
        .gap(6.0)
        .pl(indent)
        .pr(2.0)
        .center_y()
        .radius(radius::SM)
        .child(lead)
        .child(name)
        .child(ty)
        .child(value);
    if changed {
        r = r
            .fill(tok::accent(4, true).alpha(0.18))
            .child(text("changed").key(format!("{}-changed", n.stem)).font(type_::MONO_CAPTION).color(tok::accent(4, true)));
    }
    // Save and Cancel go on a line of their own under the field, so the field keeps the whole
    // value column (#1870).
    let actions = editing.then(|| {
        row()
            .key("pref-edit-actions")
            .w_full()
            .gap(6.0)
            .pr(2.0)
            .child(el().grow(1.0))
            .child(button("pref-edit-save", "Save", "Write the value (Enter)", t, commit))
            .child(button("pref-edit-cancel", "Cancel", "Leave it as it is (Esc)", t, |s| s.debug.prefs.editing = None))
    });
    if top && !editing {
        let tool = delete_tool(n.store, n.key, d.android);
        r = r.child(
            text("×")
                .key(format!("{}-delete", n.stem))
                .role("button")
                .label(format!("Delete {}", n.key))
                .help(format!("Delete {}, after asking", n.key))
                .font(type_::LABEL)
                .color(t.text_secondary)
                .px(4.0)
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(move |s: &mut State| crate::palette::confirm(s, &tool)),
        );
    }
    out.push(r);
    out.extend(actions);
    if container(n.ty) && open {
        let kids = children(n.value);
        if kids.is_empty() {
            out.push(
                text(if n.ty == "array" { "empty array" } else { "empty dictionary" })
                    .key(format!("{}-empty", n.stem))
                    .font(type_::MONO_CAPTION)
                    .color(t.text_secondary)
                    .pl(indent + 32.0),
            );
        }
        for (j, (seg, child)) in kids.into_iter().enumerate() {
            let label = match &seg {
                Seg::Index(i) => format!("[{i}]"),
                Seg::Key(k) => k.clone(),
            };
            let mut path = n.path.clone();
            path.push(seg);
            node_rows(
                out,
                Node {
                    store: n.store,
                    key: n.key,
                    path,
                    stem: format!("{}-{j}", n.stem),
                    label,
                    ty: child["type"].as_str().unwrap_or("unsupported"),
                    value: &child["value"],
                    depth: n.depth + 1,
                },
                d,
                t,
            );
        }
    }
}

/// The add form under a store's header.
fn add_form(p: &Prefs, a: &Adding, kind: &str, android: bool, t: Theme) -> El {
    let mut types = row().key("prefs-add-types").w_full().gap(4.0).flex_wrap();
    for ty in types_for(kind) {
        let on = a.ty == *ty;
        let pick = (*ty).to_owned();
        types = types.child(chip(format!("prefs-add-type-{ty}"), ty, on, t, move |s: &mut State| {
            if let Some(a) = &mut s.debug.prefs.adding {
                a.ty = pick.clone();
            }
        }));
    }
    let hint = match a.ty.as_str() {
        "bool" => "true or false",
        "date" => "ISO 8601: 2026-12-03T10:00:00Z",
        "data" => "base64",
        "string_set" => "a, b, c or a JSON array",
        "array" => "JSON: [\"a\", 1, true] (empty: none)",
        "dictionary" => "JSON: {\"k\": \"v\"} (empty: none)",
        _ => "the value",
    };
    let mut c = col()
        .key("prefs-add")
        .w_full()
        .gap(4.0)
        .padding(6.0)
        .radius(radius::MD)
        .border(1.0, t.control_off)
        .child(text("New key").font(type_::LABEL).color(t.text))
        .child(
            field(&p.add_key, "prefs-add-key", "New key name".into(), t)
                .on_edit(|s: &mut State| &mut s.debug.prefs.add_key)
                .on_input_key(add_key),
        )
        .child(types)
        .child(
            field(&p.add_value, "prefs-add-value", format!("New key value ({hint})"), t)
                .on_edit(|s: &mut State| &mut s.debug.prefs.add_value)
                .on_input_key(add_key),
        )
        .child(text(hint).key("prefs-add-hint").font(type_::MONO_CAPTION).color(t.text_secondary));
    if android {
        c = c.child(note("prefs-add-relaunch", "A running app is stopped first and reads the new key when it launches again.", t));
    }
    c.child(row().gap(6.0).child(button("prefs-add-save", "Add", "Write the new key (Enter)", t, add)).child(button(
        "prefs-add-cancel",
        "Cancel",
        "Add nothing (Esc)",
        t,
        |s| s.debug.prefs.adding = None,
    )))
}

/// The Preferences pane: the app picker, the chosen app's stores, their keys as trees, the live
/// feed's last changes and what the last write did.
pub fn preferences(d: &Debug, t: Theme) -> El {
    let p = &d.prefs;
    let mut c = col().key("panel-preferences").w_full().gap(6.0);
    let about = if d.android {
        "Shared preferences and DataStore, live. A write stops the app if it runs (it would write its old values back); it \
         reads the change when it launches again."
    } else {
        "User defaults and app-group suites, live."
    };
    c = c.child(text(about).key("prefs-about").font(type_::LABEL).color(t.text_secondary).wrap());
    c = c.child(crate::app_follow::picker_row(d, crate::app_follow::Pane::Prefs, p.app.as_deref(), "prefs-apps", t));
    let Some(app) = &p.app else { return c };
    // A change for another app (an answer that landed after the pick) is never shown under this one.
    let change = p.change.as_ref().filter(|ch| ch.bundle == *app);
    let live = match (&p.cursor, p.changes) {
        (None, _) => "Starting the live feed…".to_owned(),
        (Some(_), 0) => "Live: no changes yet".to_owned(),
        (Some(_), 1) => "Live: 1 change".to_owned(),
        (Some(_), n) => format!("Live: {n} changes"),
    };
    c = c.child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(section(&app.to_uppercase(), t).grow(1.0).truncate().min_w(0.0))
            .child(el().size(7.0, 7.0).radius(3.5).fill(if p.cursor.is_some() {
                tok::accent(4, true)
            } else {
                t.text_secondary.alpha(0.5)
            }))
            .child(text(live).key("prefs-live").font(type_::MONO_CAPTION).color(t.text_secondary)),
    );
    for (i, seen) in p.recent.iter().enumerate() {
        c = c.child(
            text(seen.line())
                .key(format!("prefs-recent-{i}"))
                .font(type_::MONO_CAPTION)
                .color(tok::accent(4, true))
                .truncate()
                .w_full()
                .min_w(0.0),
        );
    }
    if let Some(ch) = change {
        let mut r = row()
            .key("prefs-change")
            .w_full()
            .gap(6.0)
            .center_y()
            .child(text(ch.line()).key("prefs-change-line").font(type_::LABEL).color(t.text).wrap().grow(1.0).min_w(0.0));
        if ch.needs_launch() {
            let params = json!({"bundle_id": ch.bundle});
            r = r.child(button(
                "prefs-launch",
                "Launch",
                "Start the app again so it reads its preferences",
                t,
                act::<State>(DebugAction::Api { label: "app launched", method: "launch", params, then: None }),
            ));
        }
        c = c.child(r);
    }
    if let Some(e) = &p.error {
        let line = if p.failures > 0 { format!("{e} (trying again in {:.0} s, or press Reload)", p.backoff()) } else { e.clone() };
        c = c.child(text(line).key("prefs-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    let all = p.all_stores();
    if all.is_empty() {
        return c.child(note("prefs-empty", "No preference stores for this app yet", t));
    }
    if all.len() > 1 {
        let mut picker = row().key("prefs-stores").w_full().gap(4.0).flex_wrap();
        picker =
            picker.child(chip("prefs-store-all".into(), "All stores", p.store.is_none(), t, |s: &mut State| s.debug.prefs.store = None));
        for (s, label) in all.iter().zip(chip_labels(&all)) {
            let (id, on) = (s.id.clone(), p.store.as_deref() == Some(s.id.as_str()));
            let mut pick =
                faded_chip(format!("prefs-store-pick-{}", slug(&s.id)), &label, on, s.rank().faded(), t, move |st: &mut State| {
                    st.debug.prefs.store = Some(id.clone())
                });
            if let Some(why) = &s.error {
                pick = pick.help(why.clone());
            }
            picker = picker.child(pick);
        }
        c = c.child(picker);
    }
    for store in p.shown_stores() {
        let sk = slug(&store.id);
        let id = store.id.clone();
        let (mut name_color, mut kind_color) = (t.text, t.text_secondary);
        if store.rank().faded() {
            (name_color, kind_color) = (name_color.alpha(FADED), kind_color.alpha(FADED));
        }
        c = c.child(
            row()
                .key(format!("prefs-store-{sk}"))
                .w_full()
                .gap(6.0)
                .pt(6.0)
                .center_y()
                .child(text(store.name.clone()).font(type_::LABEL).color(name_color).grow(1.0).truncate().min_w(0.0))
                .child(text(store.kind.clone()).font(type_::MONO_CAPTION).color(kind_color))
                .child(button(&format!("prefs-add-{sk}"), "+ Key", "Add a key to this store", t, move |s: &mut State| {
                    s.debug.prefs.begin_add(&id)
                })),
        );
        if let Some(a) = p.adding.as_ref().filter(|a| a.store == store.id) {
            c = c.child(add_form(p, a, &store.kind, d.android, t));
        }
        if let Some(e) = &store.error {
            // The reason shows for the store chosen (and as its chip's tooltip), never once per
            // store in the list (#4178).
            if p.store.as_deref() == Some(store.id.as_str()) {
                c = c.child(note(&format!("prefs-store-error-{sk}"), e, t));
            }
            continue;
        }
        if store.entries.is_empty() && store.read {
            c = c.child(note(&format!("prefs-store-empty-{sk}"), "No keys", t).color(t.text_secondary.alpha(FADED)));
        }
        let mut rows = Vec::new();
        for (i, e) in store.entries.iter().enumerate() {
            let node = Node {
                store: &store.id,
                key: &e.key,
                path: Vec::new(),
                stem: format!("pref-{sk}-{i}"),
                label: e.key.clone(),
                ty: &e.ty,
                value: &e.value,
                depth: 0,
            };
            node_rows(&mut rows, node, d, t);
        }
        for r in rows {
            c = c.child(r);
        }
    }
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// The pane's demo data, for its `pane-preferences` scenes: a picked app with two stores, a tree
/// and the feed's last changes.
pub fn demo(d: &mut Debug, android: bool) {
    let p = &mut d.prefs;
    if android {
        let app = "com.example.shop";
        p.apps = vec![app.into(), "com.example.notes".into(), "com.android.settings".into()];
        p.app = Some(app.into());
        p.cursor = Some("1:3".into());
        p.changes = 2;
        // Named as the API names them: both files are "settings" (#1870).
        let settings = json!({"id": "shared_prefs/settings.xml", "kind": "shared_preferences", "name": "settings"});
        let flags = json!({"id": "datastore/settings.preferences_pb", "kind": "datastore", "name": "settings"});
        p.known = store_list(&json!([settings, flags]));
        p.stores = stores(&json!([
            {"store": settings, "values": {
                "onboarding_done": {"type": "bool", "value": true},
                "api_base": {"type": "string", "value": "https://api.example.com"},
                "launch_count": {"type": "int", "value": 42},
                "tags": {"type": "string_set", "value": ["beta", "sale"]},
            }},
            {"store": flags, "values": {
                "new_checkout": {"type": "bool", "value": false},
                "zoom": {"type": "double", "value": 1.25},
            }},
        ]));
        p.recent = vec![Seen {
            store: "shared_prefs/settings.xml".into(),
            key: "launch_count".into(),
            old: json!({"type": "int", "value": 41}),
            new: json!({"type": "int", "value": 42}),
        }];
    } else {
        let app = "com.example.Shop";
        p.apps = vec![app.into(), "com.example.notes".into(), "com.apple.Preferences".into()];
        p.app = Some(app.into());
        p.cursor = Some("1:3".into());
        p.changes = 2;
        let domain = json!({"id": app, "kind": "app_domain", "name": app});
        let group = json!({"id": "group.com.example.shop", "kind": "app_group", "name": "group.com.example.shop"});
        p.known = store_list(&json!([domain, group]));
        p.stores = stores(&json!([
            {"store": domain, "values": {
                "onboarding_done": {"type": "bool", "value": true},
                "api_base": {"type": "string", "value": "https://api.example.com"},
                "launch_count": {"type": "long", "value": 42},
                "recent_ids": {"type": "array", "value": [{"type": "string", "value": "a1"}, {"type": "string", "value": "b2"}]},
                "profile": {"type": "dictionary", "value": {
                    "name": {"type": "string", "value": "Ada"},
                    "vip": {"type": "bool", "value": true},
                    "limits": {"type": "dictionary", "value": {"daily": {"type": "long", "value": 5}}},
                }},
                "last_sync": {"type": "date", "value": "2026-12-03T09:41:00Z"},
                "zoom": {"type": "double", "value": 1.25},
            }},
            {"store": group, "values": {"widget_theme": {"type": "string", "value": "dark"}}},
        ]));
        p.open.insert(node_id(app, "profile", &[]));
        p.recent = vec![
            Seen {
                store: app.into(),
                key: "launch_count".into(),
                old: json!({"type": "long", "value": 41}),
                new: json!({"type": "long", "value": 42}),
            },
            Seen {
                store: app.into(),
                key: "last_sync".into(),
                old: Value::Null,
                new: json!({"type": "date", "value": "2026-12-03T09:41:00Z"}),
            },
        ];
    }
}

fn scene(s: &mut State, android: bool) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Preferences, android, true);
}

/// `preferences-edit`: a leaf inside a dictionary edited in place, its tree open.
pub fn edit_scene(s: &mut State) {
    scene(s, false);
    let p = &mut s.debug.prefs;
    let app = p.app.clone().unwrap_or_default();
    p.open.insert(node_id(&app, "profile", &[Seg::Key("limits".into())]));
    p.begin_edit(Editing { store: app, key: "profile".into(), path: vec![Seg::Key("name".into())], ty: "string".into() });
}

/// `preferences-add`: the add form on an Android store, a string set being typed.
pub fn add_scene(s: &mut State) {
    scene(s, true);
    let p = &mut s.debug.prefs;
    p.begin_add("shared_prefs/settings.xml");
    p.add_key = TextEdit::new("favorites");
    if let Some(a) = &mut p.adding {
        a.ty = "string_set".into();
    }
    p.add_value = TextEdit::new("shoes, hats");
}

/// `preferences-delete`: Delete asking first.
pub fn delete_scene(s: &mut State) {
    scene(s, false);
    let app = s.debug.prefs.app.clone().unwrap_or_default();
    crate::palette::confirm(s, &delete_tool(&app, "api_base", false));
}

/// `preferences-relaunch`: an Android write that stopped the app, with Launch.
pub fn relaunch_scene(s: &mut State) {
    scene(s, true);
    // Android's answer when the app was running and stays stopped (`prefs/android.rs`).
    let note = "it was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write; it \
                stays stopped and reads the new values when it starts";
    let app = s.debug.prefs.app.clone().unwrap_or_default();
    s.debug.prefs.change = Some(Change::of(
        &json!({"store": "shared_prefs/settings.xml", "key": "api_base", "visible": "now", "app": "stopped", "note": note}),
        false,
        &app,
    ));
}

pub static SCENES: [crate::Scene; 4] = [
    ("preferences-edit", edit_scene),
    ("preferences-add", add_scene),
    ("preferences-delete", delete_scene),
    ("preferences-relaunch", relaunch_scene),
];

#[cfg(test)]
mod tests;
