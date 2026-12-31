//! `storage`, `reclaim` and `storage_mark` (#1495): disk used by devices, system images, runtimes,
//! goldens, recordings and caches, in one list, and a rule-driven cleanup of it. The pure model and
//! rules are `sim_core::storage`; this module reads the host into it and removes what a reviewed
//! plan selected, each item the way simee already removes it:
//!
//! - a device (an AVD or a simulator) through `delete`, which refuses a running one;
//! - a broken AVD stub (an `.avd` directory with no config and no disk, a `<name>.ini` whose
//!   `path=` is gone) directly, after checking again that it is one, inside its AVD home;
//! - a recording through `recording_delete`;
//! - a CoreSimulator per-device temp or log directory of a device that is gone directly, after
//!   checking again that it is one (`storage_leftovers`, #2748);
//! - with `trim`, a shut-down simulator's regenerable data (logs, caches and, on a slim device,
//!   rendered wallpapers), the device kept, after checking again that it is shut down
//!   (`storage_trim`, #2751);
//! - with `dedupe`, files of shut-down simulators identical to another's of the same runtime
//!   replaced by APFS clones of one copy, the devices kept, after checking again that they are
//!   shut down and that each pair still holds the same bytes (`storage_dedupe`, #2750);
//! - an image, runtime, golden or cache through `tooling_cleanup`'s plan limited to it, so pins,
//!   the lock file, Xcode's runtime pairings and the tooling policy still hold.
//!
//! What the inventory says is in use, or can't say, a device in a link, an image or runtime
//! something uses, and anything marked kept are never selected (`sim_core::storage::protection`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::storage::{
    self as model, Action, AvdDirFacts, AvdEntry, DANGLING_INI, Facts, IniTarget, Item, Kind, Marks, Rule, Selection, UPPER_BOUND_NOTE,
};

use crate::params::{opt_bool, opt_platform, opt_u64, str_param, strings};

pub const METHODS: &[&str] = &["storage", "reclaim", "storage_mark"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub fn call(s: &mut dyn crate::Ctx, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "storage" => storage(s, p),
        "reclaim" => {
            let o = reclaim_options(p)?;
            let (items, notes) = gather(s, o.rule.platform)?;
            let mut host = Live { s, leftovers: None };
            Ok(reclaim(&items, &notes, &o, now(), &mut host))
        }
        "storage_mark" => mark(s, p),
        other => Err(format!("unknown storage method `{other}`")),
    }
}

/// Whether a `reclaim` call deletes (it is a plan unless `dry_run: false`).
pub fn executes(p: &Value) -> bool {
    p.get("dry_run").is_some_and(|v| v == &Value::Bool(false))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `reclaim`'s options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub rule: Rule,
    pub dry_run: bool,
    pub plan_token: Option<String>,
    pub confirm: bool,
}

fn kinds(p: &Value) -> Result<Vec<Kind>, String> {
    if p.get("kinds").is_some_and(|v| !v.is_null() && !v.is_array()) {
        return Err("`kinds` is a list: device, image, runtime, snapshot, recording, cache".into());
    }
    strings(p, "kinds")
        .iter()
        .map(|k| Kind::parse(k).ok_or_else(|| format!("unknown kind `{k}` (device, image, runtime, snapshot, recording or cache)")))
        .collect()
}

/// `reclaim`'s parameters besides the rule's ([`Rule::KEYS`]).
const RUN_KEYS: [&str; 3] = ["dry_run", "plan_token", "confirm"];

/// Refuses a parameter `reclaim` doesn't take: one ignored would drop a rule's narrowing (`kind`
/// for `kinds` selects every kind), and a reclaim deletes what it selects.
fn known_keys(p: &Value) -> Result<(), String> {
    let Some(fields) = p.as_object() else {
        return Err("`reclaim`'s parameters are an object: a rule (`items`, `unused_days`, `orphaned`, ...) and `dry_run`".into());
    };
    let known = |k: &str| Rule::KEYS.contains(&k) || RUN_KEYS.contains(&k) || k == "set";
    let unknown: Vec<&str> = fields.keys().map(String::as_str).filter(|k| !known(k)).collect();
    let Some(first) = unknown.first() else { return Ok(()) };
    let hint = Rule::KEYS
        .iter()
        .chain(&RUN_KEYS)
        .filter(|_| !first.is_empty())
        .find(|k| k.trim_end_matches('s') == first.trim_end_matches('s') || k.starts_with(first) || first.starts_with(*k))
        .map_or(String::new(), |k| format!(" (did you mean `{k}`?)"));
    let names = unknown.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
    Err(format!(
        "unknown parameter {names}{hint}: `reclaim` takes {} and {}; nothing was selected",
        Rule::KEYS.join(", "),
        RUN_KEYS.join(", ")
    ))
}

pub fn reclaim_options(p: &Value) -> Result<Options, String> {
    known_keys(p)?;
    if p.get("items").is_some_and(|v| !v.is_null() && !v.is_array()) {
        return Err("`items` is a list of ids or paths".into());
    }
    let created_by = str_param(p, "created_by").map(str::to_owned);
    if let Some(c) = &created_by
        && !model::valid_tag(c)
    {
        return Err(format!("`created_by` '{c}' isn't a tag (lowercase letters, digits, - and _)"));
    }
    if p.get("unused_days").is_some_and(|v| !v.is_null() && !v.is_u64()) {
        return Err("`unused_days` is a whole number of days".into());
    }
    let rule = Rule {
        items: strings(p, "items"),
        unused_days: opt_u64(p, "unused_days"),
        orphaned: opt_bool(p, "orphaned")?.unwrap_or(false),
        broken: opt_bool(p, "broken")?.unwrap_or(false),
        created_by,
        kinds: kinds(p)?,
        platform: opt_platform(p)?,
        trim: opt_bool(p, "trim")?.unwrap_or(false),
        dedupe: opt_bool(p, "dedupe")?.unwrap_or(false),
    };
    if rule.trim && rule.dedupe {
        return Err("`trim` and `dedupe` are two runs: trim first (it removes what a dedupe would share), then dedupe".into());
    }
    if !rule.names_something() {
        return Err(
            "nothing selected: name `items` or a rule (`unused_days`, `orphaned`, `broken`, `created_by`, `trim` or `dedupe`)".into()
        );
    }
    refuse_set_for_ios_rule(p, &rule)?;
    Ok(Options {
        rule,
        dry_run: opt_bool(p, "dry_run")?.unwrap_or(true),
        plan_token: str_param(p, "plan_token").map(str::to_owned),
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
    })
}

/// Every CLI call says its iOS device set (#409). A reclaim reads every set the inventory lists
/// and can't be limited to one, so a rule that could select iOS devices refuses a set other than
/// the default's empty `set`. An Android-only rule, or named `items` alone, selects nothing the set
/// could have narrowed (#4186). Runs after every other parameter is checked.
fn refuse_set_for_ios_rule(p: &Value, rule: &Rule) -> Result<(), String> {
    let Some(set) = p.get("set").filter(|v| !v.is_null() && v.as_str() != Some("")) else { return Ok(()) };
    let named_only = !rule.items.is_empty()
        && rule.unused_days.is_none()
        && !rule.orphaned
        && !rule.broken
        && rule.created_by.is_none()
        && !rule.trim
        && !rule.dedupe;
    if rule.platform == Some(Platform::Android) || named_only {
        return Ok(());
    }
    Err(format!(
        "`reclaim` selects across every device set the inventory lists and can't be limited to the set {set}: run it without \
         `--set` or SIMEE_IOS_DEVICE_SET, set `platform` to android, or name the devices in `items`; nothing was selected"
    ))
}

/// The AVD homes whose stubs `reclaim` may remove: those that exist and aren't scanned only to
/// protect what their AVDs use (a default home beside another `ANDROID_AVD_HOME`, #4186).
fn stub_homes(inv: &Value) -> Vec<&str> {
    let homes = inv["avd_homes"].as_array().into_iter().flatten();
    homes.filter(|h| h["exists"] == true && h["reference_only"] != true).filter_map(|h| h["path"].as_str()).collect()
}

/// `storage`: every item, totals by kind, and one-click suggestions; `sizes: false` lists them
/// without measuring any (a quick look: no directory is walked).
fn storage(s: &mut dyn crate::Ctx, p: &Value) -> Result<Value, String> {
    let (platform, kinds, sized) = storage_options(p)?;
    let (mut items, mut notes) = gather_sized(s, platform, sized)?;
    let runtime_advice = crate::storage_runtimes::for_listing(&items, platform, &kinds, sized, &mut notes);
    items.retain(|i| kinds.is_empty() || i.kind.is_some_and(|k| kinds.contains(&k)));
    let mut out = listing(&items, &notes, now());
    if let Some(a) = runtime_advice {
        out["runtime_advice"] = crate::storage_runtimes::to_json(&a);
    }
    if !sized {
        without_sizes(&mut out);
    }
    Ok(out)
}

/// `storage`'s `platform`, `kinds` and `sizes` (default true).
pub fn storage_options(p: &Value) -> Result<(Option<Platform>, Vec<Kind>, bool), String> {
    Ok((opt_platform(p)?, kinds(p)?, opt_bool(p, "sizes")?.unwrap_or(true)))
}

/// A listing without sizes says so, rather than totals of zero bytes.
fn without_sizes(out: &mut Value) {
    for t in out["totals"].as_object_mut().into_iter().flat_map(|t| t.values_mut()) {
        if let Some(t) = t.as_object_mut() {
            t.remove("bytes");
            t.remove("reclaimable_bytes");
        }
    }
    if let Some(o) = out.as_object_mut() {
        o.remove("bytes");
        o.remove("reclaimable_bytes");
    }
    out["sizes"] = json!(false);
    out["note"] = json!(UNSIZED_NOTE);
}

/// A runtime the project pins (#3663) is in use by that pin; a pin file that can't be read puts
/// every runtime in that state. `raw` is the inventory's items, which carry what a pin matches.
fn pin_runtimes(items: &mut [Item], raw: &[&Value], pins: &Result<sim_apple_tooling::project_pins::ProjectPins, String>) {
    for i in items.iter_mut().filter(|i| i.source == "sim_runtime") {
        let pinned = match pins {
            Ok(p) => raw
                .iter()
                .find(|r| r["kind"] == "sim_runtime" && r["id"].as_str() == Some(i.id.as_str()))
                .is_some_and(|r| p.keeps(r).is_some()),
            Err(_) => true,
        };
        if pinned {
            i.used_by.push("the project's .simee/tooling.toml".into());
        }
    }
}

/// The note of a listing asked for with `sizes: false`.
pub const UNSIZED_NOTE: &str = "sizes weren't measured (sizes: false): ask without it for bytes, totals and what a reclaim frees";

pub fn listing(items: &[Item], notes: &[String], now_unix: u64) -> Value {
    let totals = model::totals(items);
    // An AVD's snapshots are inside its bytes already: leave them out of the grand totals.
    let whole = totals.iter().filter(|(k, _)| **k != model::AVD_SNAPSHOT).map(|(_, t)| t);
    let listed: Vec<Value> = items
        .iter()
        .map(|i| {
            let mut v = serde_json::to_value(i).unwrap_or(Value::Null);
            let why = model::protection(i);
            v["reclaimable"] = json!(why.is_none());
            if let Some(w) = why {
                v["protected"] = json!(w);
            }
            v
        })
        .collect();
    json!({
        "items": listed,
        "totals": totals,
        "bytes": whole.clone().map(|t| t.bytes).sum::<u64>(),
        "private_bytes": whole.clone().map(|t| t.private_bytes).sum::<u64>(),
        "reclaimable_bytes": whole.map(|t| t.reclaimable_bytes).sum::<u64>(),
        "suggestions": model::suggestions(items, now_unix),
        "note": UPPER_BOUND_NOTE,
        "notes": notes,
        "now_unix": now_unix,
    })
}

/// Sets each measured device's and golden's `private_bytes` (what deleting it alone frees, APFS clones
/// subtracted) where the host can tell; elsewhere they stay unset and `bytes` stand.
fn set_private_bytes(items: &mut [Item]) {
    let paths: Vec<(usize, PathBuf)> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.bytes.is_some() && matches!(i.kind, Some(Kind::Device | Kind::Snapshot)))
        .filter_map(|(n, i)| i.path.as_ref().map(|p| (n, PathBuf::from(p))))
        .collect();
    for (n, private) in crate::tooling::measure_private(&paths.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>()).into_iter().enumerate() {
        items[paths[n].0].private_bytes = private;
    }
}

/// The inventory kinds `storage` lists ([`model::from_inventory`]), the only ones it measures: an
/// Xcode, the SDK's `emulator` and `platform-tools` are never walked for it (#1546).
pub const SIZED_KINDS: &[&str] =
    &["avd", "orphan_avd_dir", "golden", "system_image", "renderer", "downloads", "sim_runtime", "sim_device", "ios_golden"];

/// The items on this host, with what was read beside the inventory, and notes on what couldn't be.
fn gather(s: &mut dyn crate::Ctx, platform: Option<Platform>) -> Result<(Vec<Item>, Vec<String>), String> {
    gather_sized(s, platform, true)
}

/// [`gather`], without sizes when `sizes` is false (what `storage_mark` needs: which ids exist, and
/// `storage {sizes: false}`). Sizes are measured in parallel, each directory once (`crate::sizer`),
/// and the caller hears each step (`crate::progress`).
fn gather_sized(s: &mut dyn crate::Ctx, platform: Option<Platform>, sizes: bool) -> Result<(Vec<Item>, Vec<String>), String> {
    let mut notes = Vec::new();
    crate::progress::call_progress("listing devices, images, runtimes and caches");
    let measured = if sizes { crate::tooling::Sizes::Kinds(SIZED_KINDS) } else { crate::tooling::Sizes::None };
    let inv = crate::tooling::host_inventory(s, None, measured, platform.map(Platform::as_str))?;
    for half in [Some(&inv), inv.get("apple")].into_iter().flatten() {
        if let Some(e) = half.get("error").and_then(Value::as_str) {
            notes.push(format!("the Apple inventory: {e}"));
        }
        for e in half.get("errors").and_then(Value::as_array).into_iter().flatten() {
            notes.push(e.as_str().map_or_else(|| e.to_string(), str::to_owned));
        }
        for n in half.get("notes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            notes.push(n.to_owned());
        }
    }
    let mut facts = Facts::default();
    let raw: Vec<&Value> = [Some(&inv), inv.get("apple")]
        .into_iter()
        .flatten()
        .flat_map(|h| h.get("items").and_then(Value::as_array).into_iter().flatten())
        .collect();
    for i in &raw {
        let Some(path) = i["path"].as_str().filter(|p| !p.is_empty()) else { continue };
        match i["kind"].as_str() {
            Some("orphan_avd_dir") => {
                if let Some(why) = model::broken_avd_dir(&avd_dir_facts(Path::new(path))) {
                    facts.broken.insert(path.to_owned(), why);
                }
            }
            Some("avd") => {
                if let Ok(config) = std::fs::read_to_string(Path::new(path).join("config.ini"))
                    && let (Some(tag), Some(id)) = (model::created_by_of_config(&config), i["id"].as_str())
                {
                    facts.created_by.insert(id.to_owned(), tag);
                }
            }
            _ => {}
        }
        if i["last_used_unix"].is_null()
            && let Some(t) = mtime(Path::new(path))
        {
            facts.mtimes.insert(path.to_owned(), t);
        }
    }
    // Links in every device set the inventory lists, not only the default one: a watch pair in a
    // farm's set protects its devices too.
    let sets: Vec<String> = raw
        .iter()
        .filter(|i| i["kind"] == "sim_device" || i["kind"] == "ios_golden")
        .filter_map(|i| i["set"].as_str().map(str::to_owned))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    crate::progress::call_progress("reading device links and marks");
    match links(s, &sets) {
        Ok(l) => facts.links = l,
        Err(e) => notes.push(format!("links couldn't be read ({e}): every device is kept until they can")),
    }
    let links_unknown = notes.iter().any(|n| n.starts_with("links couldn't"));
    match read_booted(s) {
        Ok(b) => facts.booted = b,
        Err(e) => notes.push(format!("simee's boot record couldn't be read ({e}): last use comes from the tools alone")),
    }
    match read_marks(s) {
        Ok(m) => facts.marks = m,
        Err(e) => return Err(format!("{e}: fix or remove the file; nothing is reclaimed while what is kept is unknown")),
    }
    let mut items = model::from_inventory(&inv, &facts);
    if sizes {
        crate::progress::call_progress("telling what deleting each item frees");
        set_private_bytes(&mut items);
    }
    if links_unknown {
        for i in items.iter_mut().filter(|i| i.kind == Some(Kind::Device) && i.broken.is_none()) {
            i.linked = vec!["unknown".into()];
        }
    }
    if platform != Some(Platform::Ios) {
        // A `.ini` whose directory is gone: the inventory lists it as an AVD at a missing path;
        // here it is the stub it is (the `.ini`, which is all there is to remove).
        let mut dangling: Vec<Item> = stub_homes(&inv).into_iter().flat_map(|h| dangling_inis(Path::new(h))).collect();
        // Whether something runs it is the inventory's running check of the AVD the `.ini` names
        // (an advertisement or a held lock); one the inventory doesn't list stays unknown, kept.
        for d in &mut dangling {
            if let Some(avd) = items.iter().find(|i| i.source == "avd" && i.id == d.name && i.home == d.home) {
                d.in_use = avd.in_use;
                d.in_use_by.clone_from(&avd.in_use_by);
            }
        }
        items.retain(|i| {
            let gone = i.source == "avd" && i.path.as_deref().is_some_and(|p| !Path::new(p).exists());
            !(gone && dangling.iter().any(|d| d.name == i.id && d.home == i.home))
        });
        items.extend(dangling);
        let snapshots = avd_snapshots(&items, sizes);
        items.extend(snapshots);
        if platform.is_none() {
            crate::progress::call_progress("reading recordings");
            match recordings(s, sizes) {
                Ok(r) => items.extend(r),
                Err(e) => notes.push(format!("recordings couldn't be read: {e}")),
            }
        }
    }
    if platform != Some(Platform::Android)
        && let Some(host) = crate::storage_leftovers::live_host()
    {
        crate::progress::call_progress("reading CoreSimulator's per-device temp and log directories");
        let (found, more) = crate::storage_leftovers::scan(&host, sizes, now());
        items.extend(found);
        notes.extend(more);
    }
    if platform != Some(Platform::Android) {
        pin_runtimes(&mut items, &raw, &crate::tooling::project_pins());
    }
    // Marks keep every kind of item: recordings and dangling `.ini` files too.
    model::apply_marks(&mut items, &facts.marks);
    model::sort(&mut items);
    Ok((items, notes))
}

/// The `links` queries for `sets`: the default set's (no `set`), then each custom set's. A set that
/// is the default one (`storage` lists its devices with its path) is not asked a second time, and
/// is never passed as `set`, which would record it as a custom set (#4172).
fn link_queries(sets: &[String], home: Option<&Path>) -> Vec<Value> {
    let custom = sets.iter().filter(|set| !sim_core::device::is_default_device_set(Path::new(set), home));
    std::iter::once(json!({})).chain(custom.map(|set| json!({"set": set}))).collect()
}

/// Each device id's links (`links`), kept links and CoreSimulator's watch pairs alike: those of
/// the default set and of each of `sets`.
fn links(s: &mut dyn crate::Ctx, sets: &[String]) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for q in link_queries(sets, home.as_deref()) {
        for link in s.call("links", &q)?.as_array().into_iter().flatten() {
            let id = link["id"].as_str().unwrap_or("a link").to_owned();
            for m in link["members"].as_array().into_iter().flatten() {
                if let Some(d) = m["device"].as_str() {
                    let ids = out.entry(d.to_owned()).or_default();
                    if !ids.contains(&id) {
                        ids.push(id.clone());
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The recordings on this host, one item each: in use while a process writes it or a client holds
/// it, kept as its manifest says; `bytes` only when `sizes`.
///
/// The time of a hold on a take counts from the take's end, which a crash doesn't write down. So a held take that
/// no process writes is read through `recording` first, which marks it `partial`: its holds end from then on.
fn recordings(s: &mut dyn crate::Ctx, sizes: bool) -> Result<Vec<Item>, String> {
    let root = s.recordings_root()?;
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let store = sim_recording::recording::RecordingStore::new(&root);
    let usage = store.usage(None).map_err(|e| e.to_string())?;
    Ok(usage
        .into_iter()
        .map(|mut u| {
            let dir = store.dir(&u.device, &u.id).ok();
            let live = s.has_live_owner(&store, &u.device, &u.id);
            let crashed = !live && u.state.is_some_and(|state| state.is_live());
            if crashed
                && !u.holds.is_empty()
                && s.call("recording", &json!({"id": u.id})).is_ok()
                && let Ok(holds) = store.holds(&u.device, &u.id)
            {
                u.holds = holds.active;
            }
            Item {
                platform: None,
                kind: Some(Kind::Recording),
                source: "recording".into(),
                name: format!("{} on {}", u.id, u.device),
                in_use: Some(live || !u.holds.is_empty()),
                // Empty while it is written: the holds aren't the reason then.
                in_use_by: if live { Vec::new() } else { u.holds.iter().map(|h| format!("hold {h}")).collect() },
                last_used_unix: dir.as_deref().and_then(mtime),
                last_used_from: dir.as_ref().map(|_| "mtime".into()),
                path: dir.map(|d| d.display().to_string()),
                bytes: sizes.then_some(u.bytes),
                kept: u.keep,
                id: u.id,
                ..Item::default()
            }
        })
        .collect())
}

fn mtime(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Every entry under an `.avd` directory, links not followed, up to one past
/// [`model::STUB_MAX_ENTRIES`]; anything unreadable makes the facts incomplete (never a stub).
pub fn avd_dir_facts(dir: &Path) -> AvdDirFacts {
    let mut f = AvdDirFacts::default();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(read) = std::fs::read_dir(dir.join(&rel)) else {
            f.incomplete = true;
            return f;
        };
        for entry in read {
            let Ok(entry) = entry else {
                f.incomplete = true;
                return f;
            };
            let Ok(meta) = entry.metadata() else {
                f.incomplete = true;
                return f;
            };
            let child = rel.join(entry.file_name());
            let kind = if meta.file_type().is_symlink() {
                AvdEntry::Other
            } else if meta.is_dir() {
                todo.push(child.clone());
                AvdEntry::Dir
            } else if meta.is_file() {
                AvdEntry::File { size: meta.len() }
            } else {
                AvdEntry::Other
            };
            let name = child.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            f.entries.push((name, kind));
            if f.entries.len() > model::STUB_MAX_ENTRIES {
                f.incomplete = true;
                return f;
            }
        }
    }
    f
}

fn is_dir(p: &Path) -> bool {
    p.is_dir()
}

/// The `<name>.ini` files in an AVD home that lead nowhere, resolved the way every tool boots them
/// (`model::ini_target`): whether one is in use is left unknown here (`gather` takes it from the
/// inventory's running check).
pub fn dangling_inis(home: &Path) -> Vec<Item> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(home).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "ini") || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if !matches!(model::ini_target(&text, home, &name, &is_dir), IniTarget::Dangling(_)) {
            continue;
        }
        let id = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(Item {
            platform: Some(Platform::Android),
            kind: Some(Kind::Device),
            source: "dangling_ini".into(),
            id,
            name,
            path: Some(path.display().to_string()),
            bytes: std::fs::metadata(&path).ok().map(|m| m.len()),
            last_used_unix: mtime(&path),
            last_used_from: Some("mtime".into()),
            in_use: None,
            broken: Some(DANGLING_INI.into()),
            home: Some(home.display().to_string()),
            ..Item::default()
        });
    }
    out
}

/// The emulator snapshots of each AVD in `items` (`<avd>/snapshots/<name>`, the stock layout), one
/// item each with its size and its directory's modification time. They inherit the AVD's running
/// and kept state, so a running AVD's snapshots are protected. A rule never selects one (see
/// [`model::AVD_SNAPSHOT`]); the AVD's own `bytes` already include them.
pub fn avd_snapshots(items: &[Item], sized: bool) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for avd in items.iter().filter(|i| i.source == "avd" && i.broken.is_none()) {
        let Some(dir) = avd.path.as_deref().map(|p| Path::new(p).join("snapshots")) else { continue };
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        names.sort();
        for name in names {
            let path = dir.join(&name);
            let t = mtime(&path);
            out.push(Item {
                platform: Some(Platform::Android),
                kind: Some(Kind::Snapshot),
                source: model::AVD_SNAPSHOT.into(),
                id: model::avd_snapshot_id(&avd.id, &name),
                name: format!("{} / {name}", avd.name),
                path: Some(path.to_string_lossy().into_owned()),
                last_used_unix: t,
                last_used_from: t.map(|_| "mtime".to_owned()),
                in_use: avd.in_use,
                in_use_by: avd.in_use_by.clone(),
                kept: avd.kept,
                home: avd.home.clone(),
                depends_on: Some(avd.id.clone()),
                ..Item::default()
            });
        }
    }
    if sized {
        let paths: Vec<PathBuf> = out.iter().filter_map(|i| i.path.as_ref().map(PathBuf::from)).collect();
        // Silent: the progress steps are the inventory's items, and these are inside them.
        let canceled = crate::progress::call_canceled;
        if let Some(sizes) = crate::sizer::sizes(&paths, crate::sizer::workers(), &mut |_, _, _| {}, &canceled) {
            for (i, b) in out.iter_mut().zip(sizes) {
                i.bytes = Some(b);
            }
            // What deleting each alone frees (macOS, APFS clones), as for the AVDs and goldens.
            for (i, private) in out.iter_mut().zip(crate::tooling::measure_private(&paths)) {
                i.private_bytes = private;
            }
        }
    }
    out
}

/// Removes one emulator snapshot, after checking again that it is a plain directory directly in
/// `<avd>/snapshots` and that its AVD isn't running. Returns the bytes it held.
pub fn remove_avd_snapshot(item: &Item) -> Result<u64, String> {
    remove_avd_snapshot_in(item, emu_avd::running_dir().as_deref())
}

/// [`remove_avd_snapshot`] looking for running emulators' advertisements in `running`.
pub fn remove_avd_snapshot_in(item: &Item, running: Option<&Path>) -> Result<u64, String> {
    let path = item.path.as_deref().map(PathBuf::from).ok_or("it has no path")?;
    let snapshots = path.parent().ok_or("it has no parent directory")?;
    if snapshots.file_name().is_none_or(|n| n != "snapshots") {
        return Err(format!("{} isn't in an AVD's snapshots directory", path.display()));
    }
    if std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?.file_type().is_symlink() || !path.is_dir() {
        return Err(format!("{} isn't a plain directory", path.display()));
    }
    if let Some(avd) = snapshots.parent()
        && let Some(why) = running_avd(avd, running)
    {
        return Err(why);
    }
    let bytes = crate::tooling::allocated(&path);
    std::fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bytes)
}

/// Why the AVD in `avd` (its `<name>.avd` directory) is running, or `None`: an emulator advertised
/// in `running` (a `-read-only` boot holds no lock) or holding the AVD's lock, settled as `delete` does.
fn running_avd(avd: &Path, running: Option<&Path>) -> Option<String> {
    let name = avd.file_stem()?.to_string_lossy().into_owned();
    emu_avd::running_blocker(&name, avd, running).map(|_| format!("its AVD {name} is running: shut it down first"))
}

/// Removes a broken stub, after checking again that it is one: a plain (non-symlink) `.avd`
/// directory directly in its AVD home with no config and no disk, or a plain `.ini` there whose
/// target is still gone. Returns the bytes it held.
pub fn remove_stub(item: &Item) -> Result<u64, String> {
    let (Some(path), Some(home)) = (item.path.as_deref().map(PathBuf::from), item.home.as_deref().map(PathBuf::from)) else {
        return Err("it has no path or AVD home".into());
    };
    if path.parent() != Some(home.as_path()) {
        return Err(format!("{} isn't directly in its AVD home {}", path.display(), home.display()));
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    match item.source.as_str() {
        "orphan_avd_dir" => {
            if !meta.is_dir() || path.extension().is_none_or(|e| e != "avd") {
                return Err(format!("{} isn't an .avd directory", path.display()));
            }
            if model::broken_avd_dir(&avd_dir_facts(&path)).is_none() {
                return Err("it holds something now (a file, a snapshots/ or data/ directory): not a stub any more".into());
            }
            std::fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        "dangling_ini" => {
            if !meta.is_file() || path.extension().is_none_or(|e| e != "ini") {
                return Err(format!("{} isn't an .ini file", path.display()));
            }
            let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            match model::ini_target(&text, &home, &name, &is_dir) {
                IniTarget::Dangling(_) => {}
                IniTarget::Present(d) => return Err(format!("it leads to {}, which exists now", d.display())),
                IniTarget::Unknown(why) => return Err(format!("where it leads can't be told now: {why}")),
            }
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        other => return Err(format!("a {other} isn't a stub")),
    }
    Ok(item.bytes.unwrap_or(0))
}

/// What a reclaim does to the host: the live one, or a fake in tests.
pub(crate) trait Host {
    fn delete_device(&mut self, item: &Item) -> Result<(), String>;
    fn remove_stub(&mut self, item: &Item) -> Result<u64, String>;
    /// Removes a CoreSimulator per-device temp or log directory, after checking its device again.
    fn remove_leftover(&mut self, item: &Item) -> Result<u64, String>;
    fn delete_recording(&mut self, item: &Item) -> Result<(), String>;
    /// Removes one emulator snapshot of an AVD that isn't running.
    fn remove_snapshot(&mut self, item: &Item) -> Result<u64, String> {
        remove_avd_snapshot(item)
    }
    /// What a trim of the simulator `item` removes (#2751), measured.
    fn trim_plan(&mut self, item: &Item) -> Result<crate::storage_trim::Plan, String>;
    /// Removes from the simulator `item` the pieces `planned` names, after checking it again.
    fn trim(&mut self, item: &Item, planned: &[String]) -> Result<u64, String>;
    /// What a dedupe across the simulators `items` replaces (#2750).
    fn dedupe_plan(&mut self, items: &[&Item]) -> crate::storage_dedupe::Plan;
    /// Replaces the files of the simulator `item` that `plan` names with clones, after checking
    /// it and its sources again before each file: what it replaced, what it left as it was, and
    /// where it stopped when one of them started booting.
    fn dedupe(&mut self, item: &Item, plan: &crate::storage_dedupe::Plan) -> Result<crate::storage_dedupe::Outcome, String>;
    /// Runs `tooling_cleanup` for `platform` limited to `ids`: one result per id, `{id, status, reason?, freed_bytes?}`.
    fn cleanup(&mut self, platform: Platform, ids: &[String]) -> Result<Vec<Value>, String>;
}

struct Live<'a> {
    s: &'a mut dyn crate::Ctx,
    /// The host's leftover roots and what runs, read once at the first removal of a run.
    leftovers: Option<Option<crate::storage_leftovers::Host>>,
}

/// The `set` a `delete` of a simulator in `home` names: empty for the default set.
fn set_param(home: Option<&str>) -> Value {
    let user = std::env::var_os("HOME").map(PathBuf::from);
    match home {
        Some(h) if !sim_core::device::is_default_device_set(Path::new(h), user.as_deref()) => json!(h),
        _ => json!(""),
    }
}

impl Host for Live<'_> {
    fn delete_device(&mut self, item: &Item) -> Result<(), String> {
        let mut p = json!({"device": item.id, "platform": item.platform.map(Platform::as_str)});
        if item.platform == Some(Platform::Ios) {
            p["set"] = set_param(item.home.as_deref());
        }
        self.s.call("delete", &p).map(|_| ())
    }

    fn remove_stub(&mut self, item: &Item) -> Result<u64, String> {
        remove_stub(item)
    }

    fn remove_leftover(&mut self, item: &Item) -> Result<u64, String> {
        let host = self.leftovers.get_or_insert_with(crate::storage_leftovers::live_host);
        let host = host.as_ref().ok_or("CoreSimulator's directories are only read on macOS")?;
        crate::storage_leftovers::remove(host, item, now())
    }

    fn delete_recording(&mut self, item: &Item) -> Result<(), String> {
        self.s.call("recording_delete", &json!({"id": item.id})).map(|_| ())
    }

    fn trim_plan(&mut self, item: &Item) -> Result<crate::storage_trim::Plan, String> {
        crate::storage_trim::plan(item, &crate::storage_trim::LiveFacts, true)
    }

    fn trim(&mut self, item: &Item, planned: &[String]) -> Result<u64, String> {
        crate::storage_trim::run(item, planned, &crate::storage_trim::LiveFacts)
    }

    fn dedupe_plan(&mut self, items: &[&Item]) -> crate::storage_dedupe::Plan {
        crate::progress::call_progress("reading the devices' files for a dedupe");
        crate::storage_dedupe::plan(items)
    }

    fn dedupe(&mut self, item: &Item, plan: &crate::storage_dedupe::Plan) -> Result<crate::storage_dedupe::Outcome, String> {
        crate::storage_dedupe::run(item, plan, &crate::storage_trim::LiveFacts, crate::storage_dedupe::clone_file)
    }

    fn cleanup(&mut self, platform: Platform, ids: &[String]) -> Result<Vec<Value>, String> {
        let base = json!({"platform": platform.as_str()});
        let plan = crate::tooling::call(self.s, "tooling_cleanup", &base)?;
        let offered: Vec<&str> = plan["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["device"] != true && c["step"] == "delete")
            .filter_map(|c| c["id"].as_str())
            .collect();
        let kept_why = |id: &str| {
            plan["kept"].as_array().into_iter().flatten().find(|k| k["id"] == id).and_then(|k| k["why"].as_str()).map(str::to_owned)
        };
        let (only, not): (Vec<&String>, Vec<&String>) = ids.iter().partition(|id| offered.contains(&id.as_str()));
        let mut out: Vec<Value> = not
            .into_iter()
            .map(|id| {
                let why = kept_why(id).unwrap_or_else(|| "tooling_cleanup doesn't offer it now".into());
                json!({"id": id, "status": "kept", "reason": why})
            })
            .collect();
        if only.is_empty() {
            return Ok(out);
        }
        let mut run = base;
        run["dry_run"] = json!(false);
        run["plan_token"] = plan["plan_token"].clone();
        run["only"] = json!(only);
        run["confirm"] = json!(true);
        let r = crate::tooling::call(self.s, "tooling_cleanup", &run)?;
        if r["status"] == "replanned" {
            out.extend(only.iter().map(|id| json!({"id": id, "status": "skipped", "reason": "the cleanup plan changed while it ran"})));
            return Ok(out);
        }
        for id in only {
            let res = r["results"].as_array().into_iter().flatten().find(|x| x["id"] == id.as_str());
            out.push(match res {
                Some(x) => json!({"id": id, "status": x["status"], "reason": x["reason"], "freed_bytes": x["freed_bytes"]}),
                None => json!({"id": id, "status": "skipped", "reason": "the cleanup run didn't report it"}),
            });
        }
        Ok(out)
    }
}

/// A reclaim over `items`: the plan, or with `dry_run: false`, `confirm` and the plan's token its run.
pub(crate) fn reclaim(items: &[Item], notes: &[String], o: &Options, now_unix: u64, host: &mut dyn Host) -> Value {
    let Selection { selected, mut kept } = model::select(items, &o.rule, now_unix);
    // A trim (#2751) plans each device's pieces now; one with nothing to remove, or whose pieces
    // can't be read, is kept and says why.
    let mut trims: BTreeMap<usize, crate::storage_trim::Plan> = BTreeMap::new();
    let mut chosen_idx: Vec<usize> = Vec::new();
    for i in selected {
        if model::action_for(&items[i], &o.rule) != Action::Trim {
            chosen_idx.push(i);
            continue;
        }
        match host.trim_plan(&items[i]) {
            Ok(p) if p.found.is_empty() => kept.push((i, "nothing regenerable on it to trim".into())),
            Ok(p) => {
                trims.insert(i, p);
                chosen_idx.push(i);
            }
            Err(e) => kept.push((i, format!("its data couldn't be read for a trim: {e}"))),
        }
    }
    // A dedupe (#2750) plans across every selected device at once: a device that can't be read,
    // or holds no file identical to another's, is kept and says why.
    let dedupe_idx: Vec<usize> = chosen_idx.iter().copied().filter(|&i| model::action_for(&items[i], &o.rule) == Action::Dedupe).collect();
    let dedupe = (!dedupe_idx.is_empty()).then(|| host.dedupe_plan(&dedupe_idx.iter().map(|&i| &items[i]).collect::<Vec<_>>()));
    if let Some(d) = &dedupe {
        chosen_idx.retain(|&i| {
            let id = items[i].id.as_str();
            if !dedupe_idx.contains(&i) {
                return true;
            }
            let why = match (d.unreadable.get(id), d.summary(id)) {
                (Some(e), _) => format!("its files couldn't be read for a dedupe: {e}"),
                (None, None) => "no file on it is identical to another shut-down device's of its runtime".into(),
                (None, Some(_)) => return true,
            };
            kept.push((i, why));
            false
        });
    }
    // A snapshot goes with its AVD when both are chosen: counting it again would double its bytes.
    let whole_avds: Vec<(&str, Option<&str>)> =
        chosen_idx.iter().map(|&i| &items[i]).filter(|i| i.source == "avd").map(|i| (i.id.as_str(), i.home.as_deref())).collect();
    chosen_idx.retain(|&i| {
        let it = &items[i];
        let Some(avd) = whole_avds
            .iter()
            .find(|(id, home)| it.source == model::AVD_SNAPSHOT && Some(*id) == it.depends_on.as_deref() && *home == it.home.as_deref())
        else {
            return true;
        };
        kept.push((i, format!("goes with its AVD {}", avd.0)));
        false
    });
    let chosen: Vec<&Item> = chosen_idx.iter().map(|&i| &items[i]).collect();
    let mut extra: Vec<String> = trims.iter().flat_map(|(&i, p)| p.token_lines(&items[i].id)).collect();
    extra.extend(dedupe.iter().flat_map(crate::storage_dedupe::Plan::token_lines));
    let token = model::token_with(&o.rule, &chosen, &extra);
    let bytes_of = |i: usize| match (&dedupe, trims.get(&i)) {
        (_, Some(p)) => p.bytes(),
        (Some(d), None) if dedupe_idx.contains(&i) => d.summary(&items[i].id).map_or(0, |s| s.bytes),
        _ => items[i].freed_bytes(),
    };
    let reclaimable: u64 = chosen_idx.iter().map(|&i| bytes_of(i)).sum();
    let mut plan = json!({
        "dry_run": o.dry_run,
        "rule": o.rule,
        "plan_token": token,
        "selected": chosen_idx.iter().map(|i| {
            let item = &items[*i];
            let mut v = serde_json::to_value(item).unwrap_or(Value::Null);
            v["action"] = json!(model::action_for(item, &o.rule));
            if let Some(p) = trims.get(i) {
                v["trim"] = p.to_json();
            }
            if let Some(d) = dedupe.as_ref().filter(|_| dedupe_idx.contains(i)) {
                v["dedupe"] = d.device_json(&item.id);
            }
            v
        }).collect::<Vec<_>>(),
        "kept": kept.iter().map(|(i, why)| {
            let it = &items[*i];
            json!({"id": it.id, "name": it.name, "kind": it.kind, "platform": it.platform, "bytes": it.bytes, "private_bytes": it.private_bytes, "why": why})
        }).collect::<Vec<_>>(),
        "count": chosen.len(),
        "reclaimable_bytes": reclaimable,
        "note": UPPER_BOUND_NOTE,
        "notes": notes,
    });
    if dedupe.is_some() {
        plan["dedupe_note"] = json!(crate::storage_dedupe::NOTE);
    }
    let unknown = model::unknown_names(items, &o.rule);
    if !unknown.is_empty() {
        plan["unknown"] = json!(unknown);
    }
    let named_only =
        o.rule.unused_days.is_none() && !o.rule.orphaned && !o.rule.broken && o.rule.created_by.is_none() && !o.rule.trim && !o.rule.dedupe;
    if o.dry_run {
        if !chosen.is_empty() {
            plan["next"] = json!(format!("reclaim with the same rule, dry_run: false and plan_token: {token}"));
        }
        return plan;
    }
    match o.plan_token.as_deref() {
        Some(t) if t != token => {
            plan["status"] = json!("replanned");
            plan["executed"] = json!(false);
            plan["note"] = json!(format!(
                "nothing was deleted: what the rule selects changed since the plan with token {t} (a device was used, booted or \
                 created, or something was removed). Review this plan and run it with its own token"
            ));
            return plan;
        }
        None if !named_only => {
            plan["executed"] = json!(false);
            plan["note"] =
                json!("nothing was deleted: a rule's run takes the plan_token of the plan a person reviewed (run it as a dry run first)");
            return plan;
        }
        _ => {}
    }
    if !o.confirm {
        plan["executed"] = json!(false);
        plan["needs_confirmation"] = json!(true);
        plan["note"] = json!(format!(
            "nothing was deleted: removing {} items ({}) needs a person's yes (`confirm: true`; the CLI asks, the MCP server confirms)",
            chosen.len(),
            model::human_bytes(reclaimable)
        ));
        return plan;
    }
    let planned: BTreeMap<&str, Vec<String>> = trims.iter().map(|(&i, p)| (items[i].id.as_str(), p.names())).collect();
    run(&chosen, &o.rule, &planned, dedupe.as_ref(), host, plan)
}

/// Carries out a plan: `planned` is what each trimmed device's plan removes, `dedupe` what a
/// dedupe replaces.
fn run(
    chosen: &[&Item],
    rule: &Rule,
    planned: &BTreeMap<&str, Vec<String>>,
    dedupe: Option<&crate::storage_dedupe::Plan>,
    host: &mut dyn Host,
    mut plan: Value,
) -> Value {
    let mut results: Vec<Value> = Vec::new();
    let mut freed = 0u64;
    let mut record = |item: &Item, status: &str, reason: Option<String>, bytes: Option<u64>, results: &mut Vec<Value>| {
        let mut r =
            json!({"id": item.id, "kind": item.kind, "platform": item.platform, "action": model::action_for(item, rule), "status": status});
        if let Some(w) = reason {
            r["reason"] = json!(w);
        }
        if let Some(b) = bytes {
            r["freed_bytes"] = json!(b);
            freed += b;
        }
        results.push(r);
    };
    // Stubs and recordings first, then devices, then what the tooling cleanup removes: an image
    // the last of its devices used is offered once those devices are gone.
    let by = |a: Action| chosen.iter().copied().filter(move |i| model::action_for(i, rule) == a);
    for item in by(Action::Trim) {
        let names = planned.get(item.id.as_str()).map(Vec::as_slice).unwrap_or_default();
        match host.trim(item, names) {
            Ok(b) => record(item, "trimmed", None, Some(b), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    for (item, d) in dedupe.into_iter().flat_map(|d| by(Action::Dedupe).map(move |i| (i, d))) {
        // A device that is only a source loses nothing: its files are the copies the others share.
        // A file left as it was (it changed since the plan) is said in the reason; a run a boot
        // stopped partway is `stopped`, with the bytes it had already replaced.
        match host.dedupe(item, d) {
            Ok(o) => record(item, if o.stopped.is_some() { "stopped" } else { "deduped" }, o.reason(), Some(o.bytes), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    for item in by(Action::RemoveStub) {
        match host.remove_stub(item) {
            Ok(b) => record(item, "deleted", None, Some(b), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    // A snapshot named alone; one chosen with its AVD went with it ([`reclaim`]).
    for item in by(Action::DeleteSnapshot) {
        match host.remove_snapshot(item) {
            Ok(b) => record(item, "deleted", None, Some(b), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    for item in by(Action::RemoveLeftover) {
        match host.remove_leftover(item) {
            Ok(b) => record(item, "deleted", None, Some(b), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    for item in by(Action::RecordingDelete).chain(by(Action::Delete)) {
        let r = if model::action(item) == Action::Delete { host.delete_device(item) } else { host.delete_recording(item) };
        match r {
            Ok(()) => record(item, "deleted", None, Some(item.freed_bytes()), &mut results),
            Err(e) => record(item, "failed", Some(e), None, &mut results),
        }
    }
    for platform in Platform::ALL {
        let group: Vec<&Item> = by(Action::ToolingCleanup).filter(|i| i.platform == Some(platform)).collect();
        if group.is_empty() {
            continue;
        }
        let ids: Vec<String> = group.iter().map(|i| i.id.clone()).collect();
        match host.cleanup(platform, &ids) {
            Ok(rs) => {
                for item in group {
                    let r = rs.iter().find(|r| r["id"] == item.id.as_str());
                    let status = r.and_then(|r| r["status"].as_str()).unwrap_or("skipped");
                    let reason = r.and_then(|r| r["reason"].as_str()).map(str::to_owned);
                    let bytes =
                        (status == "deleted").then(|| r.and_then(|r| r["freed_bytes"].as_u64()).or(Some(item.freed_bytes()))).flatten();
                    record(item, status, reason, bytes, &mut results);
                }
            }
            Err(e) => {
                for item in group {
                    record(item, "failed", Some(format!("tooling_cleanup: {e}")), None, &mut results);
                }
            }
        }
    }
    plan["executed"] = json!(true);
    plan["done"] = json!(results.iter().filter(|r| matches!(r["status"].as_str(), Some("deleted" | "trimmed" | "deduped"))).count());
    plan["freed_bytes"] = json!(freed);
    plan["results"] = json!(results);
    plan
}

/// `<state dir>/storage/<name>`.
fn storage_file(s: &dyn crate::Ctx, name: &str) -> Result<PathBuf, String> {
    s.state_dir().map(|d| d.join("storage").join(name)).ok_or_else(|| "no state directory: set SIMEE_STATE_DIR or HOME".into())
}

fn marks_path(s: &dyn crate::Ctx) -> Result<PathBuf, String> {
    storage_file(s, "marks.json")
}

/// Holds `<file>.lock` while a file of the state dir's `storage/` is read, changed and written,
/// so two writers (two lanes' `create {created_by}` or boots at once) can't lose each other's
/// changes. Released on drop.
fn lock_marks(path: &Path) -> Result<std::fs::File, String> {
    let dir = path.parent().ok_or("the marks file has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock = path.with_extension("lock");
    let file =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).map_err(|e| format!("{}: {e}", lock.display()))?;
    file.lock().map_err(|e| format!("{}: {e}", lock.display()))?;
    Ok(file)
}

/// Replaces the marks file in one rename: a reader sees the old marks or the new.
fn write_marks(path: &Path, marks: &Marks) -> Result<(), String> {
    write_whole(path, &marks.to_text())
}

/// Replaces `path` with `text` in one rename.
fn write_whole(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// When simee last booted each device: `<state dir>/storage/booted.json`. None recorded when
/// there is no file or no state directory.
fn read_booted(s: &dyn crate::Ctx) -> Result<BTreeMap<String, u64>, String> {
    let Ok(path) = storage_file(s, "booted.json") else { return Ok(BTreeMap::new()) };
    match std::fs::read_to_string(&path) {
        Ok(text) => model::parse_booted(&text).map_err(|e| format!("{e} ({})", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Records that simee booted `ids` (of `platform`) now, for `storage`'s last use (#1495). A record
/// that can't be written loses only that: the boot happened, and the tool's own record and the
/// directory's time still stand in. A record that doesn't parse is started again.
pub fn note_booted(s: &dyn crate::Ctx, platform: Platform, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let Ok(path) = storage_file(s, "booted.json") else { return };
    let Ok(_lock) = lock_marks(&path) else { return };
    let mut booted = read_booted(s).unwrap_or_default();
    let keys: Vec<String> = ids.iter().map(|id| model::booted_key(platform, id)).collect();
    model::note_booted(&mut booted, &keys, now());
    if let Ok(text) = serde_json::to_string(&booted) {
        let _ = write_whole(&path, &text);
    }
}

/// `create`'s `created_by`: a tag, checked before anything is made.
pub fn created_by_param(p: &Value) -> Result<Option<&str>, String> {
    match p.get("created_by") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) if model::valid_tag(t) => Ok(Some(t)),
        Some(v) => Err(format!("`created_by` {v} isn't a tag (lowercase letters, digits, - and _, at most 32)")),
    }
}

/// Tags device `id`, just created, with who made it: the `storage_mark` tag `reclaim
/// {created_by}` reads. No listing first: the device is this call's own.
pub fn tag_created(s: &dyn crate::Ctx, id: &str, tag: &str) -> Result<(), String> {
    let path = marks_path(s)?;
    let _lock = lock_marks(&path)?;
    let mut marks = read_marks(s)?;
    if marks.set(&[id.to_owned()], None, Some(tag)) {
        write_marks(&path, &marks)?;
    }
    Ok(())
}

/// The marks; none when there is no state directory (nothing could have been marked).
fn read_marks(s: &dyn crate::Ctx) -> Result<Marks, String> {
    let Ok(path) = marks_path(s) else { return Ok(Marks::default()) };
    match std::fs::read_to_string(&path) {
        Ok(text) => Marks::parse(&text).map_err(|e| format!("{e} ({})", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Marks::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `storage_mark`: keep items out of every reclaim, or record who created them.
fn mark(s: &mut dyn crate::Ctx, p: &Value) -> Result<Value, String> {
    let ids = strings(p, "items");
    if ids.is_empty() {
        return Err("give `items`: the ids `storage` lists".into());
    }
    let keep = opt_bool(p, "keep")?;
    let created_by = str_param(p, "created_by").or_else(|| p.get("created_by").filter(|v| v.as_str() == Some("")).map(|_| ""));
    if keep.is_none() && created_by.is_none() {
        return Err("nothing to mark: pass `keep` (true or false) or `created_by` (a tag; empty clears it)".into());
    }
    if let Some(c) = created_by.filter(|c| !c.is_empty() && !model::valid_tag(c)) {
        return Err(format!("`created_by` '{c}' isn't a tag (lowercase letters, digits, - and _, at most 32)"));
    }
    let path = marks_path(s)?;
    let _lock = lock_marks(&path)?;
    let mut marks = read_marks(s)?;
    // Only what `storage` lists can be marked; a mark already there can still be cleared (the
    // item may be gone).
    let platform = opt_platform(p)?;
    let (items, _) = gather_sized(s, platform, false)?;
    let clears = keep != Some(true) && created_by.is_none_or(str::is_empty);
    let unknown: Vec<&String> = ids
        .iter()
        .filter(|id| !items.iter().any(|i| i.id == **id))
        .filter(|id| !(clears && marks.items.contains_key(id.as_str())))
        .collect();
    if !unknown.is_empty() {
        let names = unknown.iter().map(|u| format!("`{u}`")).collect::<Vec<_>>().join(", ");
        let scope = platform.map_or(String::new(), |p| format!(" among {} items", p.as_str()));
        return Err(format!("no item {names}{scope}: mark the ids `storage` lists (nothing was marked)"));
    }
    let changed = marks.set(&ids, keep, created_by);
    if changed {
        write_marks(&path, &marks)?;
    }
    let now: BTreeMap<&String, Value> =
        ids.iter().map(|id| (id, marks.items.get(id).map_or_else(|| json!({}), |m| serde_json::to_value(m).unwrap_or_default()))).collect();
    Ok(json!({"changed": changed, "marks": now, "path": path}))
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
