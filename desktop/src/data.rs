//! The sidebar's app-data panes (#662): Preferences, Memory, Database and Certificates.
//!
//! - **Preferences:** an app's user defaults (iOS), through the API's prefs methods: pick an app
//!   (`apps`), read every store (`prefs_read`), edit a string, number or switch in place
//!   (`prefs_write`), and follow changes live: while the pane shows, it asks `prefs_watch` for what
//!   changed every [`crate::requests::INTERVAL`] and reads again when something did. A failing
//!   watch backs off ([`Prefs::backoff`]) until Reload; the feed is released
//!   (`prefs_watch {stop: true}`) when the pane hides or its app or device changes. The API
//!   answers Android's shared preferences and DataStore (#179), and [`preferences`] says what an
//!   Android edit does to a running app; until the sidebar and the debug panel route Android
//!   devices to it, the pane shows an empty state there and asks for nothing.
//! - **Memory:** iOS runs the host's memory tools on a process (`mem_leaks`, `mem_heap`,
//!   `mem_vmmap`) and shows their summary. Android's tools are #415; keeping the dumps and reports
//!   as artifacts is #686.
//! - **Certificates** (#685): the device's trusted CAs on both platforms (`certs`): whether it
//!   trusts this host's simee inspection CA, the CAs added to it (each with Remove, which asks
//!   first: `cert_remove`), then the system's own. Install takes a PEM or DER file's path
//!   (`cert_install`; on Android, into the system store or the user store).
//! - **Database** (#185) has no backend yet: an empty state says what's coming, on both
//!   platforms.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_core::platform::Platform;

use crate::State;
use crate::debug::{Debug, DebugAction, act, bytes};
use crate::sidebar::{PaneId, empty_state};

/// The issues the empty states link.
pub const DATABASE_ISSUE: u32 = 185;
pub const ANDROID_MEMORY_ISSUE: u32 = 415;
pub const ARTIFACTS_ISSUE: u32 = 686;
pub const ANDROID_PREFS_ISSUE: u32 = 179;

// ----- Preferences ------------------------------------------------------------------------------

/// One key of a store, as `prefs_read` types it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    /// `string`, `int`, `long`, `float`, `double`, `bool`, `string_set`, `date`, `data`, `array`,
    /// `dictionary` or `unsupported`.
    pub ty: String,
    pub value: Value,
}

impl Entry {
    /// Whether the pane edits it in place: a string, a number or a switch. The rest (sets,
    /// dates, data, arrays, dictionaries) are read-only here; `simee prefs-write` writes them.
    pub fn editable(&self) -> bool {
        matches!(self.ty.as_str(), "string" | "int" | "long" | "float" | "double" | "bool")
    }

    /// Its value as the pane shows it.
    pub fn shown(&self) -> String {
        match &self.value {
            Value::String(s) => s.clone(),
            Value::Null => "null".into(),
            v => v.to_string(),
        }
    }
}

/// One store and its keys (or why it couldn't be read).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Store {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
}

/// A `prefs_read` answer: each store with its keys, sorted by key.
pub fn stores(v: &Value) -> Vec<Store> {
    let Some(list) = v.as_array() else { return Vec::new() };
    list.iter()
        .map(|s| {
            let store = &s["store"];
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
            Store {
                id: store["id"].as_str().unwrap_or_default().to_owned(),
                name: store["name"].as_str().or(store["id"].as_str()).unwrap_or_default().to_owned(),
                kind: store["kind"].as_str().unwrap_or_default().to_owned(),
                entries,
                error: s["error"].as_str().map(str::to_owned),
            }
        })
        .collect()
}

/// `text` as a `ty` value for `prefs_write`, or why it isn't one.
pub fn typed(ty: &str, text: &str) -> Result<Value, String> {
    let t = text.trim();
    match ty {
        "string" => Ok(json!(text)),
        "int" | "long" => t.parse::<i64>().map(|n| json!(n)).map_err(|_| format!("{t:?} isn't a whole number")),
        "float" | "double" => {
            t.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| json!(f)).ok_or_else(|| format!("{t:?} isn't a number"))
        }
        "bool" => match t {
            "true" => Ok(json!(true)),
            "false" => Ok(json!(false)),
            _ => Err(format!("{t:?} isn't true or false")),
        },
        other => Err(format!("{other} values are read-only here: use simee prefs-write")),
    }
}

/// The key being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct Editing {
    pub store: String,
    pub key: String,
    pub ty: String,
}

/// The Preferences pane's state, for the device the window shows.
#[derive(Default)]
pub struct Prefs {
    /// The device's apps (`apps`), the pane's picker.
    pub apps: Vec<String>,
    /// The app whose stores show.
    pub app: Option<String>,
    pub stores: Vec<Store>,
    /// `prefs_watch`'s cursor while a feed runs.
    pub cursor: Option<String>,
    /// Changes the feed has reported since the app was picked.
    pub changes: usize,
    /// The watch call out, by its submission number (its generation): the next waits for it, and
    /// only its answer applies. Releasing the feed (the pane hid, the window did, the app or device
    /// changed) clears it, so a late answer from before (hide and show, or app A, B, then A again
    /// while a watch is out) is dropped instead of seeding the new feed with an old cursor.
    pub watch: Option<u64>,
    /// When the last watch was asked for, in the window's clock; none: the next is due now.
    pub last_watch: Option<f64>,
    /// Watches that failed in a row: the next waits longer ([`Prefs::backoff`]).
    pub failures: u32,
    pub editing: Option<Editing>,
    pub edit: TextEdit,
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
        let events = v["events"].as_array().map_or(0, Vec::len);
        self.changes += events;
        if v["ended"] == true {
            self.cursor = None;
        } else if let Some(c) = v["cursor"].as_str() {
            self.cursor = Some(c.to_owned());
        }
        events > 0 || v["reset"] == true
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

fn section(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

fn edit_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => s.actions.push(crate::Action::Debug(DebugAction::PrefsCommit)),
        Key::Escape => s.debug.prefs.editing = None,
        _ => return false,
    }
    true
}

/// One key's row: its name and type, and its value (a field while editing it, a switch for a
/// bool, read-only for what the pane doesn't edit).
fn entry_row(store: &Store, e: &Entry, i: usize, p: &Prefs, t: Theme) -> El {
    let key = format!("pref-{}-{i}", store_key(&store.id));
    let editing = p.editing.as_ref().is_some_and(|ed| ed.store == store.id && ed.key == e.key);
    let name = text(e.key.clone()).font(type_::MONO_CAPTION).color(t.text).truncate().w_frac(0.42).min_w(0.0);
    let ty = text(e.ty.clone()).font(type_::MONO_CAPTION).color(t.text_secondary).w(56.0).min_w(56.0).truncate();
    let value = if editing {
        rune::text_input(&p.edit, type_::MONO_CAPTION)
            .key("pref-edit")
            .label(format!("{} value", e.key))
            .single_line()
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .border(1.0, tok::accent(0, true))
            .on_edit(|s: &mut State| &mut s.debug.prefs.edit)
            .on_input_key(edit_key)
    } else if e.ty == "bool" {
        let on = e.value == true;
        let (store_id, k) = (store.id.clone(), e.key.clone());
        row()
            .key(format!("{key}-value"))
            .role("switch")
            .label(format!("{} {}", e.key, if on { "on" } else { "off" }))
            .checked(on)
            .grow(1.0)
            .min_w(0.0)
            .child(switch(on, t))
            .on_press(move |s: &mut State| {
                s.actions.push(crate::Action::Debug(DebugAction::PrefsWrite {
                    store: store_id.clone(),
                    key: k.clone(),
                    ty: "bool".into(),
                    value: json!(!on),
                }))
            })
    } else {
        let v = text(e.shown()).key(format!("{key}-value")).font(type_::MONO_CAPTION).color(t.text).truncate().grow(1.0).min_w(0.0);
        if e.editable() {
            let ed = Editing { store: store.id.clone(), key: e.key.clone(), ty: e.ty.clone() };
            let shown = e.shown();
            v.role("button").help("Edit").hover(t.hover).radius(radius::SM).on_press(move |s: &mut State| {
                s.debug.prefs.edit = TextEdit::new(shown.clone());
                s.debug.prefs.editing = Some(ed.clone());
            })
        } else {
            v.color(t.text_secondary).help(format!("{} values are read-only here: simee prefs-write writes them", e.ty))
        }
    };
    row().key(key).w_full().h(24.0).gap(6.0).center_y().child(name).child(ty).child(value)
}

fn switch(on: bool, t: Theme) -> El {
    let knob = el().size(12.0, 12.0).radius(6.0).fill(rune::Color::WHITE);
    let mut track = row().w(26.0).h(16.0).padding(2.0).radius(8.0).fill(if on { tok::accent(0, true) } else { t.control_off });
    if on {
        track = track.child(el().grow(1.0));
    }
    track.child(knob)
}

fn store_key(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The Preferences pane: the app picker, then the chosen app's stores and their keys, with
/// what the live feed has seen.
pub fn preferences(d: &Debug, t: Theme) -> El {
    let p = &d.prefs;
    let mut c = col().key("panel-preferences").w_full().gap(6.0);
    let about = if d.android {
        "Shared preferences and DataStore, live. An edit stops the app if it runs (it would write its old values back) and \
         launches it again. Pick an app:"
    } else {
        "User defaults and app-group suites, live. Pick an app:"
    };
    c = c.child(text(about).key("prefs-about").font(type_::LABEL).color(t.text_secondary).wrap());
    let mut chips = row().key("prefs-apps").w_full().gap(4.0).flex_wrap();
    let apps = picker_order(&p.apps);
    for app in apps.iter().take(60) {
        let on = p.app.as_deref() == Some(app.as_str());
        let id = app.clone();
        chips = chips.child(
            row()
                .key(format!("prefs-app-{app}"))
                .role("button")
                .label(app.clone())
                .checked(on)
                .h(22.0)
                .px(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { tok::accent(0, true) } else { t.control_off })
                .hover(t.hover)
                .on_press(act::<State>(DebugAction::PrefsApp(id)))
                .child(text(app.clone()).font(type_::MONO_CAPTION).color(t.text)),
        );
    }
    if apps.is_empty() {
        chips = chips.child(note("prefs-no-apps", "No apps listed yet", t));
    }
    c = c.child(chips);
    let Some(app) = &p.app else { return c };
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
    if let Some(e) = &p.error {
        let line = if p.failures > 0 { format!("{e} (trying again in {:.0} s, or press Reload)", p.backoff()) } else { e.clone() };
        c = c.child(text(line).key("prefs-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if p.stores.is_empty() {
        return c.child(note("prefs-empty", "No preference stores for this app yet", t));
    }
    for store in &p.stores {
        c = c.child(
            row()
                .key(format!("prefs-store-{}", store_key(&store.id)))
                .w_full()
                .gap(6.0)
                .pt(6.0)
                .center_y()
                .child(text(store.name.clone()).font(type_::LABEL).color(t.text).grow(1.0).truncate().min_w(0.0))
                .child(text(store.kind.clone()).font(type_::MONO_CAPTION).color(t.text_secondary)),
        );
        if let Some(e) = &store.error {
            c = c.child(note(&format!("prefs-store-error-{}", store_key(&store.id)), e, t));
            continue;
        }
        if store.entries.is_empty() {
            c = c.child(note(&format!("prefs-store-empty-{}", store_key(&store.id)), "No keys", t));
        }
        for (i, e) in store.entries.iter().enumerate() {
            c = c.child(entry_row(store, e, i, p, t));
        }
    }
    c
}

// ----- Memory -----------------------------------------------------------------------------------

/// A memory tool the pane runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Leaks,
    Heap,
    Regions,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Leaks, Tool::Heap, Tool::Regions];

    pub fn method(self) -> &'static str {
        match self {
            Tool::Leaks => "mem_leaks",
            Tool::Heap => "mem_heap",
            Tool::Regions => "mem_vmmap",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Leaks => "Leaks",
            Tool::Heap => "Heap",
            Tool::Regions => "Regions",
        }
    }
}

/// The Memory pane's state: the last tool run and its answer.
#[derive(Default)]
pub struct Memory {
    /// The tool and process running now.
    pub running: Option<(Tool, i32)>,
    /// The last answer, with its tool and process.
    pub result: Option<(Tool, i32, Value)>,
    pub error: Option<String>,
}

/// The lines a tool's answer sums up as: label and value.
pub fn summary(tool: Tool, v: &Value) -> Vec<(String, String)> {
    let b = |k: &str| v[k].as_u64().map(bytes);
    let mut out = Vec::new();
    if let Some(f) = b("physical_footprint_bytes") {
        out.push(("Footprint".into(), f));
    }
    if let Some(f) = b("physical_footprint_peak_bytes") {
        out.push(("Peak".into(), f));
    }
    match tool {
        Tool::Leaks => {
            out.push(("Leaks".into(), v["leak_count"].as_u64().unwrap_or(0).to_string()));
            if let Some(l) = b("leaked_bytes") {
                out.push(("Leaked".into(), l));
            }
            if let Some(m) = b("malloced_bytes") {
                out.push(("Malloced".into(), m));
            }
            for l in v["leaks"].as_array().into_iter().flatten().take(12) {
                let name = ["type", "kind", "class", "binary"].iter().find_map(|k| l[*k].as_str()).unwrap_or("leak");
                let size = l["bytes"].as_u64().map(bytes).unwrap_or_default();
                out.push((format!("{}×", l["count"].as_u64().unwrap_or(1)), format!("{name} {size}").trim().to_owned()));
            }
        }
        Tool::Heap => {
            if let Some(n) = v["nodes"].as_u64() {
                out.push(("Nodes".into(), n.to_string()));
            }
            if let Some(t) = b("bytes") {
                out.push(("Bytes".into(), t));
            }
            for c in v["classes"].as_array().into_iter().flatten().take(12) {
                let name = c["class"].as_str().unwrap_or("?");
                out.push((
                    format!("{}×", c["count"].as_u64().unwrap_or(0)),
                    format!("{name} {}", c["bytes"].as_u64().map(bytes).unwrap_or_default()),
                ));
            }
        }
        Tool::Regions => {
            for k in ["virtual_bytes", "resident_bytes", "dirty_bytes", "swapped_bytes"] {
                if let Some(n) = v["total"][k].as_u64() {
                    out.push((k.trim_end_matches("_bytes").replace('_', " "), bytes(n)));
                }
            }
            for r in v["regions"].as_array().into_iter().flatten().take(12) {
                let name = r["type"].as_str().or(r["region"].as_str()).unwrap_or("?");
                out.push((name.to_owned(), r["resident_bytes"].as_u64().map(bytes).unwrap_or_default()));
            }
        }
    }
    out
}

/// The Memory pane on iOS: the processes (largest first), each with the tools to run on it, the
/// last answer's summary, and the artifacts line (#686).
pub fn memory(d: &Debug, t: Theme) -> El {
    let m = &d.mem;
    let mut c = col().key("panel-memory").w_full().gap(4.0);
    if let Some((tool, pid)) = m.running {
        c = c.child(
            text(format!("Running {} on pid {pid}…", tool.label().to_lowercase())).key("mem-running").font(type_::LABEL).color(t.text),
        );
    }
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("mem-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some((tool, pid, v)) = &m.result {
        let name = d.processes.iter().find(|p| p.pid == *pid).map_or_else(|| format!("pid {pid}"), |p| p.name.clone());
        let mut card = col()
            .key("mem-result")
            .w_full()
            .padding(8.0)
            .gap(2.0)
            .radius(radius::MD)
            .fill(t.control_off)
            .child(section(&format!("{} · {name}", tool.label().to_uppercase()), t));
        for (i, (label, value)) in summary(*tool, v).into_iter().enumerate() {
            card = card.child(
                row()
                    .key(format!("mem-line-{i}"))
                    .w_full()
                    .gap(8.0)
                    .child(text(label).font(type_::MONO_CAPTION).color(t.text_secondary).w(90.0).min_w(90.0).truncate())
                    .child(text(value).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).truncate()),
            );
        }
        c = c.child(card);
    }
    c = c.child(
        text(format!("Heap dumps and reports aren't kept yet (#{ARTIFACTS_ISSUE}): each answer shows here until the next."))
            .key("mem-artifacts")
            .help(format!("Tracked in #{ARTIFACTS_ISSUE}: https://github.com/kaeawc/simee/issues/{ARTIFACTS_ISSUE}"))
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap(),
    );
    let mut procs: Vec<_> = d.processes.iter().collect();
    procs.sort_by_key(|p| std::cmp::Reverse(p.rss_kb));
    c = c.child(section(&format!("PROCESSES ({})", procs.len()), t));
    for (i, p) in procs.into_iter().take(40).enumerate() {
        let mut r = row()
            .key(format!("mem-process-{i}"))
            .w_full()
            .h(28.0)
            .gap(4.0)
            .center_y()
            .child(text(p.name.clone()).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).truncate())
            .child(text(bytes(p.rss_kb * 1024)).font(type_::MONO_CAPTION).color(t.text_secondary).w(60.0).min_w(60.0));
        for tool in Tool::ALL {
            let pid = p.pid;
            r = r.child(
                row()
                    .key(format!("mem-{}-{i}", tool.label().to_lowercase()))
                    .role("button")
                    .label(format!("{} of {}", tool.label(), p.name))
                    .h(22.0)
                    .px(6.0)
                    .center_y()
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .hover(t.hover)
                    .on_press(act::<State>(DebugAction::Mem(tool, pid)))
                    .child(text(tool.label()).font(type_::LABEL).color(t.text)),
            );
        }
        c = c.child(r);
    }
    c
}

/// A pane simee can't fill yet on a platform: what it will show, why it's empty and the issue.
pub struct Placeholder {
    pub what: &'static str,
    pub why: &'static str,
    pub issue: u32,
}

/// What `pane` is on `platform` while it has no data to show, or `None` once it has some. The
/// pane's empty state and the palette's line under its name both read this, so they agree.
pub fn placeholder(pane: PaneId, platform: Platform) -> Option<Placeholder> {
    let android = platform == Platform::Android;
    match pane {
        PaneId::Preferences if android => Some(Placeholder {
            what: "An app's shared preferences and DataStore, live, with edits in place, as iOS has",
            why: "The API reads, writes and watches Android app preferences (simee prefs-read); this pane shows them next.",
            issue: ANDROID_PREFS_ISSUE,
        }),
        PaneId::Memory if android => Some(Placeholder {
            what: "Leaks, heap and memory regions for an app, as iOS has",
            why: "Android's memory tools aren't built yet: dumpsys meminfo, heap dumps and their artifacts come with them.",
            issue: ANDROID_MEMORY_ISSUE,
        }),
        PaneId::Database => Some(Placeholder {
            what: "Browse an app's SQLite databases: tables, rows and read-only queries, live",
            why: "simee can't list or open app databases yet, on iOS (app containers) or Android (/data/data/<package>/databases).",
            issue: DATABASE_ISSUE,
        }),
        _ => None,
    }
}

fn placeholder_state(pane: PaneId, platform: Platform, t: Theme) -> El {
    let p = placeholder(pane, platform).expect("a placeholder pane");
    empty_state(pane, p.what, p.why, p.issue, t)
}

/// The Preferences pane on Android: the API's Android backend is #179.
pub fn preferences_android(t: Theme) -> El {
    placeholder_state(PaneId::Preferences, Platform::Android, t)
}

/// The Memory pane on Android: its tools are #415.
pub fn memory_android(t: Theme) -> El {
    placeholder_state(PaneId::Memory, Platform::Android, t)
}

/// The Database pane: #185, on both platforms.
pub fn database(t: Theme) -> El {
    placeholder_state(PaneId::Database, Platform::Ios, t)
}

// ----- Certificates -----------------------------------------------------------------------------

/// One CA as `certs` lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CertRow {
    pub sha256: String,
    pub label: String,
    pub subject: String,
    /// `system` or `user`.
    pub store: String,
    pub expires: String,
    pub expired: bool,
    /// Added to the device (cert_install, Settings, HTTPS inspection): Remove takes it away.
    pub removable: bool,
    /// A simee inspection CA.
    pub simee: bool,
    /// An Android system CA turned off in Settings.
    pub disabled: bool,
}

/// A `certs` answer's rows, in its order (user first, then what was added, then the system's).
pub fn cert_rows(v: &Value) -> Vec<CertRow> {
    let s = |c: &Value, k: &str| c[k].as_str().unwrap_or_default().to_owned();
    v["certs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| CertRow {
            sha256: s(c, "sha256"),
            label: s(c, "label"),
            subject: s(c, "subject"),
            store: s(c, "store"),
            expires: s(c, "expires"),
            expired: c["expired"] == true,
            removable: c["removable"] == true,
            simee: c["simee"] == true,
            disabled: c["disabled"] == true,
        })
        .collect()
}

/// The Certificates pane's state, for the device the window shows.
#[derive(Default)]
pub struct Certs {
    /// Whether a listing has come back for this device.
    pub listed: bool,
    pub rows: Vec<CertRow>,
    /// Whether the device trusts this host's simee inspection CA (Android's stores are trust).
    pub inspection_trusted: bool,
    /// Whether that CA is in the device's stores: on iOS, whose per-root trust settings the API
    /// doesn't read, this is all it says.
    pub inspection_present: bool,
    /// That CA's name, if this host made one.
    pub inspection_name: Option<String>,
    pub notes: Vec<String>,
    /// The file Install reads.
    pub path: TextEdit,
    /// Android: Install puts the CA in the user store, not the system store.
    pub user_scope: bool,
    /// The CA whose Remove was pressed once: the second press removes it.
    pub confirm: Option<String>,
    /// What the last install or removal did.
    pub status: Option<String>,
    pub error: Option<String>,
}

impl Certs {
    /// Applies a `certs` answer.
    pub fn listed(&mut self, v: &Value) {
        self.listed = true;
        self.rows = cert_rows(v);
        self.inspection_trusted = v["inspection_ca"]["trusted"] == true;
        self.inspection_present = v["inspection_ca"]["present"] == true || self.inspection_trusted;
        self.inspection_name = v["inspection_ca"]["subject"].as_str().map(str::to_owned);
        self.notes = v["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
    }

    /// Clears what was shown, keeping the typed path and scope.
    pub fn clear(&mut self) {
        let (path, user_scope) = (std::mem::take(&mut self.path), self.user_scope);
        *self = Certs { path, user_scope, ..Certs::default() };
    }
}

/// `cert_install`'s parameters for the file at `path`: its certificate as PEM, read here (so a
/// server elsewhere reads nothing of this host's), and the scope on Android.
pub fn install_params(path: &str, android: bool, user_scope: bool) -> Result<Value, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("type the path of a PEM or DER certificate file first".into());
    }
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => std::env::var("HOME").map(|h| format!("{h}/{rest}")).unwrap_or_else(|_| path.to_owned()),
        None => path.to_owned(),
    };
    let bytes = std::fs::read(&expanded).map_err(|e| format!("{path}: {e}"))?;
    let cert = sim_core::cert::Cert::parse(&bytes).map_err(|e| format!("{path}: {e}"))?;
    let mut p = json!({"pem": cert.pem()});
    if android {
        p["scope"] = json!(if user_scope { "user" } else { "system" });
    }
    Ok(p)
}

fn badge(word: &str, color: rune::Color, t: Theme) -> El {
    text(word.to_owned()).font(type_::MONO_CAPTION).color(color).px(4.0).radius(radius::SM).fill(t.control_off)
}

fn cert_row(c: &CertRow, i: usize, confirm: bool, t: Theme) -> El {
    let key = format!("cert-{i}");
    let mut r = row().key(key.clone()).w_full().h(26.0).gap(6.0).center_y().help(format!("{}\nSHA-256 {}", c.subject, c.sha256)).child(
        text(c.label.clone()).font(type_::LABEL).color(if c.disabled { t.text_secondary } else { t.text }).grow(1.0).min_w(0.0).truncate(),
    );
    if c.simee {
        r = r.child(badge("simee", tok::accent(0, true), t));
    }
    if c.store == "system" && c.removable {
        r = r.child(badge("added", t.text_secondary, t));
    }
    if c.disabled {
        r = r.child(badge("off", t.text_secondary, t));
    }
    let expiry = if c.expired { format!("expired {}", c.expires) } else { c.expires.clone() };
    r = r.child(
        text(expiry).font(type_::MONO_CAPTION).color(if c.expired { tok::accent(2, true) } else { t.text_secondary }).w(118.0).min_w(118.0),
    );
    // Every row keeps the action's width, so the expiry dates line up.
    let mut action = row().w(76.0).min_w(76.0).child(el().grow(1.0));
    if c.removable {
        let sha = c.sha256.clone();
        let label = if confirm { "Confirm" } else { "Remove" };
        action = action.child(
            row()
                .key(format!("{key}-remove"))
                .role("button")
                .label(format!("{label} {}", c.label))
                .help(if confirm { "Press again to stop trusting it" } else { "Stop trusting this CA (asks first)" })
                .h(22.0)
                .px(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if confirm { tok::accent(2, true) } else { t.control_off })
                .hover(t.hover)
                .on_press(move |s: &mut State| {
                    if s.debug.certs.confirm.as_deref() == Some(sha.as_str()) {
                        s.actions.push(crate::Action::Debug(DebugAction::CertRemove(sha.clone())));
                    } else {
                        s.debug.certs.confirm = Some(sha.clone());
                    }
                })
                .child(text(label).font(type_::LABEL).color(if confirm { rune::Color::WHITE } else { t.text })),
        );
    }
    r.child(action)
}

fn install_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    if k.key == Key::Enter {
        s.actions.push(crate::Action::Debug(DebugAction::CertInstall));
        return true;
    }
    false
}

fn chip(key: &str, label: &str, on: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key.to_owned())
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
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// The Certificates pane: whether simee's inspection CA is trusted, Install, then the device's
/// CAs (added first, each with Remove) and the notes the listing carries.
pub fn certificates(d: &Debug, t: Theme) -> El {
    let c = &d.certs;
    let mut col_ = col().key("panel-certificates").w_full().gap(6.0);
    let (dot, line) = match (&c.inspection_name, c.inspection_trusted, c.inspection_present) {
        (_, true, _) => (tok::accent(4, true), "simee's inspection CA is trusted on this device".to_owned()),
        (_, false, true) => (tok::accent(4, true), "simee's inspection CA is in this device's trust store".to_owned()),
        (Some(_), false, false) => {
            (t.text_secondary.alpha(0.5), "simee's inspection CA isn't trusted here (Inspect HTTPS adds it)".to_owned())
        }
        (None, false, false) => {
            (t.text_secondary.alpha(0.5), "No simee inspection CA on this host yet (Inspect HTTPS makes one)".to_owned())
        }
    };
    col_ = col_.child(
        row()
            .key("certs-inspection")
            .w_full()
            .gap(6.0)
            .center_y()
            .child(el().size(7.0, 7.0).radius(3.5).fill(dot))
            .child(text(line).font(type_::LABEL).color(t.text_secondary).grow(1.0).min_w(0.0).wrap())
            // The CA itself is the host's, not this device's: Settings' Network page (#1372).
            .child(
                row()
                    .key("certs-ca-settings")
                    .role("button")
                    .label("simee's inspection CA in Settings")
                    .help("The host's inspection CA and every device given it: Settings, Network")
                    .h(18.0)
                    .px(6.0)
                    .center_y()
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .hover(t.hover)
                    .on_press_tx(|s: &mut State, tx: &mut rune::Tx| {
                        crate::settings_window::open_on(s, tx, crate::settings_window::Page::Network);
                    })
                    .child(text("CA in Settings").font(type_::LABEL).color(t.text)),
            ),
    );
    // Install: a file's path, the scope on Android, and the button.
    let mut install = row().key("certs-install").w_full().gap(6.0).center_y().child(
        rune::text_input(&c.path, type_::MONO_CAPTION)
            .key("certs-path")
            .label("Certificate file (PEM or DER)")
            .placeholder("Path to a .pem, .crt or .cer file", t.text_secondary)
            .single_line()
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .h(24.0)
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .on_edit(|s: &mut State| &mut s.debug.certs.path)
            .on_input_key(install_key),
    );
    if d.android {
        install = install
            .child(chip("certs-scope-system", "System", !c.user_scope, t, |s: &mut State| s.debug.certs.user_scope = false))
            .child(chip("certs-scope-user", "User", c.user_scope, t, |s: &mut State| s.debug.certs.user_scope = true));
    }
    install = install.child(
        row()
            .key("certs-install-button")
            .role("button")
            .label("Install the certificate")
            .help(if d.android {
                "System: every app trusts it until the device reboots. User: only apps whose network security config trusts user CAs"
            } else {
                "A root in the device's trust store"
            })
            .h(24.0)
            .px(8.0)
            .center_y()
            .radius(radius::SM)
            .fill(tok::accent(0, true))
            .hover(t.hover)
            .on_press(act::<State>(DebugAction::CertInstall))
            .child(text("Install").font(type_::LABEL).color(rune::Color::WHITE)),
    );
    col_ = col_.child(install);
    if let Some(e) = &c.error {
        col_ = col_.child(text(e.clone()).key("certs-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(st) = &c.status {
        col_ = col_.child(text(st.clone()).key("certs-status").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if !c.listed {
        // A listing that failed says so above, with Reload in the header: nothing is being read.
        if c.error.is_none() {
            col_ = col_.child(note("certs-loading", "Reading the device's trust stores…", t));
        }
        return col_;
    }
    let (added, system): (Vec<_>, Vec<_>) = c.rows.iter().enumerate().partition(|(_, r)| r.removable);
    col_ = col_.child(section(&format!("ADDED ({})", added.len()), t).key("certs-added"));
    if added.is_empty() {
        col_ = col_.child(note("certs-none-added", "No CAs added to this device", t));
    }
    for (i, r) in &added {
        col_ = col_.child(cert_row(r, *i, c.confirm.as_deref() == Some(r.sha256.as_str()), t));
    }
    col_ = col_.child(section(&format!("SYSTEM ({})", system.len()), t).key("certs-system"));
    for (i, r) in system.iter().take(400) {
        col_ = col_.child(cert_row(r, *i, false, t));
    }
    for (i, n) in c.notes.iter().enumerate() {
        col_ = col_.child(note(&format!("certs-note-{i}"), n, t));
    }
    col_
}

// ----- scenes -----------------------------------------------------------------------------------

/// Made-up data for `pane`'s headless scene on iOS or Android.
pub fn demo(d: &mut Debug, pane: PaneId, android: bool) {
    use sim_debug::process::Process;
    let process = |pid: i32, name: &str, cpu: f64, rss_kb: u64| Process {
        pid,
        ppid: 1,
        cpu,
        rss_kb,
        elapsed: "12:04".into(),
        path: format!("/usr/bin/{name}"),
        name: name.into(),
    };
    let app = if android { "com.example.shop" } else { "com.example.Shop" };
    match pane {
        PaneId::Network => {
            crate::requests::demo(&mut d.requests, android);
            d.requests.selected =
                d.requests.rows.iter().find(|r| r.host == "api.example.com" || r.category == crate::requests::Category::Dns).map(|r| r.id);
            d.net_state = if android {
                json!({"profile": {"latency_ms": 400, "down_kbps": 780, "up_kbps": 330}})
            } else {
                json!({"profile": {"latency_ms": 400, "down_kbps": 780, "up_kbps": 330}, "proxy_port": 50123})
            };
            d.traffic = serde_json::from_value(json!([
                {"pid": 812, "process": if android { "com.example.shop" } else { "Shop" }, "bytes_in": 4_812_000, "bytes_out": 310_000},
                {"pid": 90, "process": if android { "com.google.android.gms" } else { "nsurlsessiond" }, "bytes_in": 1_200_000, "bytes_out": 48_000}
            ]))
            .unwrap_or_default();
        }
        PaneId::Logs => {
            d.logs = (0..24)
                .map(|i| {
                    format!(
                        "2026-11-28 10:41:{:02}.{:03} Shop[812:{}] <Notice> request {} finished in {} ms",
                        i * 2,
                        i * 37 % 1000,
                        4000 + i,
                        i,
                        40 + i * 7
                    )
                })
                .collect();
        }
        PaneId::Storage => {
            d.containers = serde_json::from_value(json!([
                {"bundle_id": app, "data": "Data/Shop", "bundle": "Bundle/Shop", "data_bytes": 48_000_000, "bundle_bytes": 92_000_000},
                {"bundle_id": "com.example.notes", "data": "Data/Notes", "bundle": "Bundle/Notes", "data_bytes": 2_400_000, "bundle_bytes": 18_000_000}
            ]))
            .unwrap_or_default();
        }
        PaneId::Processes | PaneId::Memory => {
            d.processes = vec![
                process(812, if android { "com.example.shop" } else { "Shop" }, 12.5, 182_000),
                process(90, if android { "system_server" } else { "SpringBoard" }, 3.1, 96_000),
                process(141, if android { "surfaceflinger" } else { "backboardd" }, 1.4, 41_000),
                process(77, if android { "logd" } else { "cfprefsd" }, 0.2, 9_800),
            ];
            if pane == PaneId::Memory && !android {
                d.mem.result = Some((
                    Tool::Heap,
                    812,
                    json!({"physical_footprint_bytes": 186_000_000u64, "nodes": 13031, "bytes": 1_870_800, "classes": [
                        {"class": "NSMutableDictionary", "count": 2276, "bytes": 105_440},
                        {"class": "UIImage", "count": 412, "bytes": 921_600},
                        {"class": "Shop.CartItem", "count": 188, "bytes": 30_080}
                    ]}),
                ));
            }
        }
        PaneId::Certificates => {
            let row = |label: &str, store: &str, expires: &str, removable: bool, simee: bool| {
                json!({"sha256": format!("{:064x}", label.len()), "label": label, "subject": format!("CN={label}"), "store": store,
                    "expires": expires, "expired": false, "removable": removable, "simee": simee})
            };
            d.certs.listed(&json!({
                "certs": [
                    row("simee inspection CA 1a2b3c4d", if android { "system" } else { "user" }, "2027-12-31", true, true),
                    row("Example Corp Root CA", "user", "2031-06-30", true, false),
                    row("DigiCert Global Root G2", "system", "2038-01-15", false, false),
                    row("GlobalSign Root CA - R3", "system", "2029-03-18", false, false),
                    row("ISRG Root X1", "system", "2035-06-04", false, false),
                ],
                "inspection_ca": {"present": true, "trusted": if android { json!(true) } else { Value::Null },
                    "subject": "CN=simee inspection CA 1a2b3c4d, O=simee"},
                "notes": if android {
                    json!([r#"apps targeting API 24 and later trust user CAs only when their network security config says <certificates src="user"/>; use scope system for every app"#])
                } else {
                    json!([])
                },
            }));
        }
        // Android's shows its empty state (#179): no made-up stores.
        PaneId::Preferences if !android => {
            d.prefs.apps = vec![app.into(), "com.example.notes".into(), "com.apple.Preferences".into()];
            d.prefs.app = Some(app.into());
            d.prefs.cursor = Some("1:3".into());
            d.prefs.changes = 2;
            d.prefs.stores = stores(&json!([{
                "store": {"id": app, "kind": "domain", "name": app},
                "values": {
                    "onboarding_done": {"type": "bool", "value": true},
                    "api_base": {"type": "string", "value": "https://api.example.com"},
                    "launch_count": {"type": "long", "value": 42},
                    "recent_ids": {"type": "array", "value": ["a1", "b2"]},
                    "zoom": {"type": "double", "value": 1.25}
                }
            }]));
        }
        PaneId::Camera | PaneId::CameraSources => crate::camera_tool::demo(&mut d.camera),
        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A CA certificate (`CN=Example Root CA, O=Example Org, C=US`).
    pub(crate) const ROOT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";

    #[test]
    fn typed_values_for_prefs_write() {
        assert_eq!(typed("string", " hi "), Ok(json!(" hi ")), "a string is kept as typed");
        assert_eq!(typed("int", " 42 "), Ok(json!(42)));
        assert_eq!(typed("long", "-7"), Ok(json!(-7)));
        assert_eq!(typed("double", "1.5"), Ok(json!(1.5)));
        assert_eq!(typed("bool", "true"), Ok(json!(true)));
        assert!(typed("int", "4.2").is_err() && typed("float", "nan").is_err() && typed("bool", "yes").is_err());
        assert!(typed("string_set", "a").is_err_and(|e| e.contains("read-only")));
    }

    #[test]
    fn stores_read_sorted_with_errors_kept() {
        let v = json!([
            {"store": {"id": "shared_prefs/a.xml", "kind": "shared_prefs", "name": "a.xml"}, "values": {"z": {"type": "bool", "value": false}, "b": {"type": "string_set", "value": ["x"]}}},
            {"store": {"id": "group.x", "kind": "suite"}, "error": "unreadable"}
        ]);
        let s = stores(&v);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["b", "z"]);
        assert!(!s[0].entries[0].editable() && s[0].entries[1].editable());
        assert_eq!(s[0].entries[0].shown(), r#"["x"]"#);
        assert_eq!((s[1].name.as_str(), s[1].error.as_deref()), ("group.x", Some("unreadable")));
        assert!(stores(&json!({})).is_empty());
    }

    #[test]
    fn the_feed_counts_changes_and_asks_for_a_read() {
        let mut p = Prefs::default();
        p.pick("com.example".into());
        assert!(!p.watched(&json!({"cursor": "1:0", "events": []})));
        assert_eq!(p.cursor.as_deref(), Some("1:0"));
        assert!(p.watched(&json!({"cursor": "1:2", "events": [{}, {}]})));
        assert_eq!(p.changes, 2);
        assert!(p.watched(&json!({"cursor": "2:0", "events": [], "reset": true})), "a reset reads again");
        assert!(!p.watched(&json!({"events": [], "ended": true})));
        assert_eq!(p.cursor, None, "an ended feed starts anew");
    }

    #[test]
    fn the_picker_lists_the_devices_own_apps_first() {
        let apps = ["com.apple.Preferences", "com.zeta.app", "com.android.settings", "com.alpha.app"].map(String::from);
        assert_eq!(picker_order(&apps), ["com.alpha.app", "com.zeta.app", "com.android.settings", "com.apple.Preferences"]);
    }

    #[test]
    fn cert_listings_and_install_params() {
        let v = json!({"certs": [{"sha256": "ab", "label": "Root", "store": "user", "expires": "2030-01-01", "removable": true, "simee": true},
            {"sha256": "cd", "label": "Sys", "store": "system", "disabled": true, "expired": true}],
            "inspection_ca": {"trusted": true, "subject": "CN=simee"}, "notes": ["n"]});
        let mut c = Certs { path: TextEdit::new("x.pem"), user_scope: true, ..Certs::default() };
        c.listed(&v);
        assert!(c.listed && c.inspection_trusted && c.inspection_present && c.notes == ["n"]);
        let mut ios = Certs::default();
        ios.listed(&json!({"certs": [], "inspection_ca": {"present": true, "trusted": null}}));
        assert!(ios.inspection_present && !ios.inspection_trusted, "iOS says only that it is there");
        assert_eq!(c.rows.len(), 2);
        assert!(c.rows[0].removable && c.rows[0].simee && c.rows[1].disabled && c.rows[1].expired);
        c.clear();
        assert!(!c.listed && c.rows.is_empty() && c.user_scope && c.path.text == "x.pem", "the typed path and scope stay");

        assert!(install_params(" ", true, false).expect_err("empty").contains("path"));
        assert!(install_params("/nonexistent/ca.pem", true, false).is_err());
        let dir = std::env::temp_dir().join(format!("simee-desktop-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let junk = dir.join("junk.pem");
        std::fs::write(&junk, "hello").expect("junk");
        assert!(install_params(junk.to_str().expect("path"), false, false).expect_err("junk").contains("not a certificate"));
        let pem = dir.join("root.pem");
        std::fs::write(&pem, ROOT_PEM).expect("pem");
        let ios = install_params(pem.to_str().expect("path"), false, true).expect("ios");
        assert!(ios.get("scope").is_none(), "iOS takes no scope");
        assert_eq!(install_params(pem.to_str().expect("path"), true, false).expect("android")["scope"], json!("system"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn memory_summaries() {
        let leaks =
            summary(Tool::Leaks, &json!({"leak_count": 2, "leaked_bytes": 2048, "leaks": [{"type": "Leaky", "count": 2, "bytes": 2048}]}));
        assert_eq!(leaks[0], ("Leaks".to_owned(), "2".to_owned()));
        assert!(leaks.iter().any(|(l, v)| l == "2×" && v.starts_with("Leaky")));
        let heap = summary(
            Tool::Heap,
            &json!({"physical_footprint_bytes": 1048576, "classes": [{"class": "UIImage", "count": 3, "bytes": 3072}]}),
        );
        assert_eq!(heap[0], ("Footprint".to_owned(), "1.0 MB".to_owned()));
        assert!(heap.iter().any(|(l, v)| l == "3×" && v == "UIImage 3 KB"));
        assert!(summary(Tool::Regions, &json!({"total": {"resident_bytes": 4096}})).contains(&("resident".to_owned(), "4 KB".to_owned())));
    }
}
