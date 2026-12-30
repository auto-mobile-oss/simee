//! `tooling_cleanup` (#864): the Android SDK's cleanup, a plan first and then the plan.
//!
//! Called as it is by default, it deletes nothing: it returns the candidates (what, where, how
//! big, why, and what would keep each one), what it keeps and why, and a `plan_token`. Running
//! it takes a second call with `dry_run: false` and that token. That runs the candidates of the
//! reviewed plan (the dry run saved it) and no others, reporting what an earlier call of the run
//! already did as `already_done`; a token nothing matches runs nothing and the new plan comes back
//! (`sim_core::tooling_cleanup`). Then every candidate is checked again right before it is touched
//! (a device that booted meanwhile, a pin, the package lock) and goes through the policy's
//! `delete` class (`apply` for a compaction): `ask` needs `confirm: true`.
//!
//! What is offered, least destructive first: **compaction** (`compact: true`: holes punched in the
//! zero runs of idle images, nothing lost), partial downloads, stages nobody applied, rollback
//! copies past their retention, empty orphan AVD directories, goldens whose image is gone,
//! renderer revisions retention lets go of, system images nothing references. **Devices**
//! (`include_devices: true`: AVDs, and orphan directories with something in them) are listed with
//! size and last use but run only by name in `devices` (one confirmation each) or, with
//! `all_devices`, all at once under `confirm_all_devices`.
//!
//! Never offered: what a device uses or may use (`in_use` not `false`), what any scanned home or
//! golden references, what is pinned or named by the lock file, the SDK's own `emulator`
//! package, `platform-tools`. The iOS side is `cleanup_ios.rs`.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_apple_tooling::tooling_apply::{self, Gate};
use sim_core::tooling_cleanup::{self as plan, Candidate, Step};
use sim_core::tooling_policy::{Action, Class};

use super::change::{HostView, Rules};
use super::policy::RENDERER_ID;
use crate::params::{opt_bool, str_param};
use crate::progress::{call_canceled, call_step};

/// How old a partial download or an unapplied stage must be to be offered, unless `older_than_days`
/// says otherwise.
pub const DEFAULT_AGE_DAYS: u64 = 14;

/// A compaction that would free less than this isn't offered.
const MIN_COMPACT_BYTES: u64 = 1 << 20;

/// `tooling_cleanup`'s parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The Apple side (`platform: ios`): device caches and unused runtimes.
    pub ios: bool,
    /// Only plan (the default): nothing is changed.
    pub dry_run: bool,
    pub compact: bool,
    pub older_than_days: Option<u64>,
    pub include_devices: bool,
    pub plan_token: Option<String>,
    /// Run only these candidates of the plan (ids or paths); `None`: all but the devices.
    pub only: Option<Vec<String>>,
    /// The devices to delete, by name: one confirmation each.
    pub devices: Vec<String>,
    /// Delete every device the plan lists: needs `confirm_all_devices`.
    pub all_devices: bool,
    pub confirm: bool,
    pub confirm_all_devices: bool,
}

impl Options {
    /// What the token binds besides the candidates: the options that decide the plan.
    pub(super) fn canonical(&self) -> String {
        let platform = if self.ios { "platform=ios;" } else { "" };
        format!("{platform}compact={};older_than_days={:?};include_devices={}", self.compact, self.older_than_days, self.include_devices)
    }
}

pub(super) fn strings(p: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`{key}` takes strings")))
            .collect::<Result<_, _>>()
            .map(Some),
        Some(_) => Err(format!("`{key}` is a list of strings")),
    }
}

pub fn options(p: &Value) -> Result<Options, String> {
    let ios = match str_param(p, "platform") {
        None | Some("android") => false,
        Some("ios") => true,
        Some(other) => return Err(format!("`platform` is android or ios, not '{other}'")),
    };
    if ios {
        for key in ["compact", "include_devices", "all_devices", "confirm_all_devices"] {
            if opt_bool(p, key)?.unwrap_or(false) {
                return Err(format!("`{key}` is for Android's SDK: iOS cleans device caches and unused runtimes, never a device"));
            }
        }
        if !strings(p, "devices")?.unwrap_or_default().is_empty() {
            return Err("`devices` is for Android's AVDs: iOS cleanup never deletes a simulator device".into());
        }
    }
    let older_than_days = match p.get("older_than_days") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("`older_than_days` is a number of days")?),
    };
    let o = Options {
        ios,
        dry_run: opt_bool(p, "dry_run")?.unwrap_or(true),
        compact: opt_bool(p, "compact")?.unwrap_or(false),
        older_than_days,
        include_devices: opt_bool(p, "include_devices")?.unwrap_or(false),
        plan_token: str_param(p, "plan_token").map(str::to_owned),
        only: strings(p, "only")?,
        devices: strings(p, "devices")?.unwrap_or_default(),
        all_devices: opt_bool(p, "all_devices")?.unwrap_or(false),
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        confirm_all_devices: opt_bool(p, "confirm_all_devices")?.unwrap_or(false),
    };
    if (!o.devices.is_empty() || o.all_devices) && !o.include_devices {
        return Err("`devices` and `all_devices` need `include_devices: true`, in the plan too: devices are only ever offered by it".into());
    }
    Ok(o)
}

/// Whether a `tooling_cleanup` call changes anything: it isn't a dry run. (The MCP safety class and
/// the call's effect read it.)
pub fn executes(p: &Value) -> bool {
    p.get("dry_run").is_some_and(|v| v == &Value::Bool(false))
}

/// A call that deletes devices, for the confirmation text: the names, or `None` for none.
pub fn device_names(p: &Value) -> Vec<String> {
    strings(p, "devices").ok().flatten().unwrap_or_default()
}

/// What a cleanup reads and runs on this host.
pub struct CleanView<'a> {
    pub host: HostView<'a>,
    /// The inventory with sizes, for the plan (`host.inventory` has none: it is read before every
    /// candidate).
    pub sized: Box<dyn Fn() -> Value + 'a>,
    /// Where running emulators advertise themselves.
    pub running_dir: Option<PathBuf>,
    /// A process's command line, as `emu_avd::running_blocker_with` reads it.
    pub args: &'a dyn Fn(i32) -> Option<String>,
    pub now: SystemTime,
}

struct Plan {
    candidates: Vec<Candidate>,
    /// `{kind, id, path, why}` of what the plan left out.
    kept: Vec<Value>,
    /// Estimated bytes the compactions give back (they delete nothing).
    compactable: u64,
}

pub(super) fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(super) fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or("")
}

/// Whether something last used at `at` (unix seconds) is older than `days` at `now`; unknown ages
/// don't qualify.
pub(super) fn older(at: Option<u64>, days: u64, now: SystemTime) -> bool {
    let cutoff = unix(now).saturating_sub(days.saturating_mul(86_400));
    at.is_some_and(|t| t <= cutoff)
}

/// Why pins or the lock file keep `policy_id` out of a cleanup.
pub(super) fn protection(rules: &Rules, policy_id: &str) -> Option<String> {
    if rules.pins.contains(policy_id) {
        Some(format!("{policy_id} is pinned (`tooling_pin` with `unpin` releases it)"))
    } else if rules.lock.as_ref().and_then(|l| l.get(policy_id)).is_some() {
        Some(format!("the lock file names {policy_id}"))
    } else {
        None
    }
}

pub(super) fn in_use_why(item: &Value) -> Option<String> {
    match item["in_use"].as_bool() {
        Some(false) => None,
        Some(true) => {
            let by: Vec<&str> = item["in_use_by"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            Some(if by.is_empty() { "in use".to_owned() } else { format!("in use by {}", by.join(", ")) })
        }
        None => Some("can't tell whether a device uses it (a stock emulator may, from a home simee doesn't scan)".into()),
    }
}

fn referenced_why(item: &Value) -> Option<String> {
    let refs: Vec<String> = item["referenced_by"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| format!("{} {}", text(r, "kind").replace('_', " "), text(r, "id")))
        .collect();
    (!refs.is_empty()).then(|| format!("referenced by {}", refs.join(", ")))
}

struct Builder<'a> {
    v: &'a CleanView<'a>,
    rules: &'a Rules,
    o: &'a Options,
    homes: usize,
    /// Set when a known AVD home couldn't be read: what only an AVD there could keep is kept.
    blind: Option<String>,
    candidates: Vec<Candidate>,
    kept: Vec<Value>,
    compactable: u64,
}

impl Builder<'_> {
    fn keep(&mut self, kind: &str, id: &str, path: &Path, why: String) {
        self.kept.push(json!({"kind": kind, "id": id, "path": path, "why": why}));
    }

    #[allow(clippy::too_many_arguments)]
    fn offer(&mut self, step: Step, kind: &str, id: &str, path: &Path, bytes: Option<u64>, reason: String, device: bool, policy_id: &str) {
        self.candidates.push(Candidate {
            step,
            kind: kind.to_owned(),
            id: id.to_owned(),
            path: path.display().to_string(),
            bytes,
            reason,
            device,
            policy_id: policy_id.to_owned(),
            last_used_unix: None,
            home: None,
        });
    }

    fn last(&mut self) -> &mut Candidate {
        self.candidates.last_mut().expect("a candidate was just offered")
    }

    /// An item the inventory shows, offered when nothing keeps it.
    fn item(&mut self, item: &Value, retained: &[PathBuf]) {
        let kind = text(item, "kind");
        let id = text(item, "id");
        let path = PathBuf::from(text(item, "path"));
        let last_used = item["last_used_unix"].as_u64();
        let home = item["home"].as_str().map(str::to_owned);
        let days = self.o.older_than_days;
        let now = self.v.now;
        // Everything below is the user's to lose, or an idle package: busy and unknown never go.
        let too_young = |at: Option<u64>| days.is_some_and(|d| !older(at.or_else(|| super::mtime(&path)), d, now));
        if let Some(why) = self.blind.clone().filter(|_| matches!(kind, "system_image" | "golden" | "orphan_avd_dir")) {
            return self.keep(kind, id, &path, why);
        }
        match kind {
            "system_image" => {
                if let Some(why) = referenced_why(item).or_else(|| in_use_why(item)).or_else(|| protection(self.rules, id)) {
                    return self.keep(kind, id, &path, why);
                }
                if too_young(last_used) {
                    return self.keep(kind, id, &path, format!("used less than {} days ago", days.unwrap_or(0)));
                }
                let reason = format!("no AVD or golden in the {} scanned homes uses it", self.homes);
                self.offer(Step::Delete, kind, id, &path, item["bytes"].as_u64(), reason, false, id);
                self.last().last_used_unix = last_used;
            }
            "renderer" => {
                if !retained.contains(&path) {
                    return self.keep(kind, id, &path, "the current renderer, or its rollback copy within retention".into());
                }
                if let Some(why) = in_use_why(item).or_else(|| protection(self.rules, RENDERER_ID)) {
                    return self.keep(kind, id, &path, why);
                }
                let reason = "an older revision: neither the current renderer nor its rollback copy".to_owned();
                self.offer(Step::Delete, kind, id, &path, item["bytes"].as_u64(), reason, false, RENDERER_ID);
            }
            "orphan_avd_dir" => {
                let empty = item["empty"].as_bool().unwrap_or(false);
                if !empty && !self.o.include_devices {
                    return self.keep(kind, id, &path, "has files in it: `include_devices` offers it".into());
                }
                if let Some(why) = in_use_why(item) {
                    return self.keep(kind, id, &path, why);
                }
                if !empty && too_young(last_used) {
                    return self.keep(kind, id, &path, format!("changed less than {} days ago", days.unwrap_or(0)));
                }
                let reason =
                    if empty { "an empty AVD directory no .ini points at" } else { "an AVD directory no .ini points at (not empty)" };
                self.offer(Step::Delete, kind, id, &path, item["bytes"].as_u64(), reason.into(), !empty, id);
                self.last().last_used_unix = last_used;
                self.last().home = home;
            }
            "golden" => {
                if item["image_installed"].as_bool() != Some(false) {
                    return;
                }
                if let Some(why) = in_use_why(item).or_else(|| protection(self.rules, id)) {
                    return self.keep(kind, id, &path, why);
                }
                let image = text(item, "image");
                let reason = format!("its image {image} isn't installed, so no clone can start from it");
                self.offer(Step::Delete, kind, id, &path, item["bytes"].as_u64(), reason, false, id);
                self.last().last_used_unix = last_used;
                self.last().home = home;
            }
            "avd" if self.o.include_devices => {
                if let Some(why) = in_use_why(item) {
                    return self.keep(kind, id, &path, why);
                }
                if too_young(last_used) {
                    return self.keep(kind, id, &path, format!("used less than {} days ago", days.unwrap_or(0)));
                }
                self.offer(Step::Delete, kind, id, &path, item["bytes"].as_u64(), "a device, deleted only by name".into(), true, id);
                self.last().last_used_unix = last_used;
                self.last().home = home;
            }
            _ => {}
        }
    }

    /// Compactions of the idle images nothing else removes.
    fn compactions(&mut self, items: &[Value]) {
        for item in items.iter().filter(|i| text(i, "kind") == "system_image") {
            let (id, path) = (text(item, "id"), PathBuf::from(text(item, "path")));
            let removing = self.candidates.iter().any(|c| c.step == Step::Delete && Path::new(&c.path) == path);
            if removing || in_use_why(item).is_some() || protection(self.rules, id).is_some() {
                continue;
            }
            let estimate = compactable_bytes(&path);
            if estimate >= MIN_COMPACT_BYTES {
                self.compactable += estimate;
                let reason = "zero runs in its disk images take space: holes give it back and the contents stay byte-identical".to_owned();
                self.offer(Step::Compact, "system_image", id, &path, Some(estimate), reason, false, id);
            }
        }
    }

    /// Downloads and rollback copies simee keeps under the SDK.
    fn leftovers(&mut self, items: &[Value]) {
        let (sdk, now) = (self.v.host.sdk, self.v.now);
        let days = self.o.older_than_days.unwrap_or(DEFAULT_AGE_DAYS);
        for item in items.iter().filter(|i| text(i, "kind") == "downloads") {
            for name in item["partial"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let path = Path::new(text(item, "path")).join(name);
                if older(super::mtime(&path), days, now) {
                    let bytes = Some(super::allocated(&path));
                    self.offer(
                        Step::Delete,
                        "partial_download",
                        name,
                        &path,
                        bytes,
                        format!("a partial download untouched for {days}+ days"),
                        false,
                        ".downloads",
                    );
                }
            }
        }
        for s in sdk.staged() {
            if older(Some(s.meta.staged_at), days, now) {
                let id = format!("{}@{}", s.meta.package, s.meta.revision);
                let bytes = Some(super::allocated(&s.dir));
                let why = format!("staged {days}+ days ago and never applied");
                self.offer(Step::Delete, "staged", &id, &s.dir, bytes, why, false, &s.meta.package);
            }
        }
        for p in sdk.previous_all() {
            if emu_sdk::stage::past_retention(p.meta.replaced_at, now) {
                let id = format!("{}@{}", p.meta.package, p.meta.revision.as_deref().unwrap_or("unknown"));
                let bytes = Some(super::allocated(&p.dir));
                let why = format!("a rollback copy kept past its {} days", emu_sdk::stage::RETENTION_DAYS);
                self.offer(Step::Delete, "previous", &id, &p.dir, bytes, why, false, &p.meta.package);
            }
        }
    }
}

/// Bytes compaction would free in the image directory `dir`: for each disk image, what it takes
/// beyond its non-zero blocks. Reads every `*.img` once; a file that can't be read counts nothing.
fn compactable_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() || path.extension().is_none_or(|e| e != "img") {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else { continue };
        let Ok(scan) = emu_sparse::compact(&file, true) else { continue };
        let allocated = emu_sparse::allocated_bytes(&file).unwrap_or(0);
        total += allocated.saturating_sub(scan.len - scan.zero_bytes);
    }
    total
}

/// Why nothing an unseen AVD could use is deleted: a known AVD home was missing or unreadable, so
/// an image (or a directory no `.ini` points at) may be used from there.
fn blind_why(inv: &Value) -> Option<String> {
    let w: Vec<&str> = inv["avd_home_warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    (!w.is_empty()).then(|| format!("an AVD home couldn't be scanned, so what uses this is unknown: {}", w.join("; ")))
}

fn make_plan(v: &CleanView, rules: &Rules, o: &Options, inv: &Value) -> Plan {
    let homes = inv["avd_homes"].as_array().map_or(0, Vec::len);
    let blind = blind_why(inv);
    let mut b = Builder { v, rules, o, homes, blind, candidates: Vec::new(), kept: Vec::new(), compactable: 0 };
    let items: Vec<Value> = inv["items"].as_array().cloned().unwrap_or_default();
    let retained: Vec<PathBuf> = emu_sdk::renderer::expired(v.host.sdk.root(), v.now).into_iter().map(|r| r.dir).collect();
    for item in &items {
        b.item(item, &retained);
    }
    b.leftovers(&items);
    if o.compact {
        b.compactions(&items);
    }
    let Builder { mut candidates, kept, compactable, .. } = b;
    plan::sort(&mut candidates);
    Plan { candidates, kept, compactable }
}

/// The plan's report, the part both a dry run and a run carry.
fn plan_json(plan: &Plan, token: &str, inv: &Value) -> Value {
    let freed: u64 = plan.candidates.iter().filter(|c| c.step == Step::Delete && !c.device).filter_map(|c| c.bytes).sum();
    let devices: u64 = plan.candidates.iter().filter(|c| c.device).filter_map(|c| c.bytes).sum();
    json!({
        "platform": "android",
        "method": "tooling_cleanup",
        "plan_token": token,
        "candidates": plan.candidates,
        "kept": plan.kept,
        "avd_homes": inv["avd_homes"],
        "avd_home_warnings": inv["avd_home_warnings"],
        "reclaimable_bytes": freed,
        "compactable_bytes": plan.compactable,
        "device_bytes": devices,
    })
}

// ----- reviewed plans ---------------------------------------------------------------------------

/// How many saved plans are kept, and for how long.
const KEEP_PLANS: usize = 16;
const PLAN_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// `<state>/tooling/plans`: each dry run's plan under its token, so the call that runs it runs the
/// candidates that were reviewed: what a first attempt already did (an `auto` class runs without
/// asking, and the repeat after a confirmation follows it) is then reported as done, not read as a
/// changed plan.
fn plans_dir(state: &Path) -> PathBuf {
    state.join(super::registry::DIR).join("plans")
}

/// Saves a plan under its token; best effort (a plan that can't be saved still runs when a fresh
/// plan hashes to its token), and old ones go.
pub(super) fn save_plan(state: &Path, token: &str, candidates: &[Candidate]) {
    let dir = plans_dir(state);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(candidates) {
        let _ = std::fs::write(dir.join(format!("{token}.json")), bytes);
    }
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let now = SystemTime::now();
    for (i, (at, path)) in files.iter().enumerate() {
        let old = now.duration_since(*at).is_ok_and(|age| age > PLAN_MAX_AGE);
        if (i >= KEEP_PLANS || old) && path != &dir.join(format!("{token}.json")) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The plan saved under `token`, if it is there, intact (it hashes to `token` with `options`) and
/// the token is shaped like one.
pub(super) fn load_plan(state: &Path, token: &str, options: &str) -> Option<Vec<Candidate>> {
    if !plan::is_token(token) {
        return None;
    }
    let bytes = std::fs::read(plans_dir(state).join(format!("{token}.json"))).ok()?;
    let candidates: Vec<Candidate> = serde_json::from_slice(&bytes).ok()?;
    plan::token_matches(token, options, &candidates).then_some(candidates)
}

/// `tooling_cleanup` on the Android SDK.
pub fn cleanup(v: &CleanView, o: &Options) -> Result<Value, String> {
    let rules = Rules::read(v.host.state);
    let inv = (v.sized)();
    let p = make_plan(v, &rules, o, &inv);
    let token = plan::token(&o.canonical(), &p.candidates);
    let out = plan_json(&p, &token, &inv);
    finish(v.host.state, o, &rules, out, &token, &p.candidates, &|picked, fresh| run(v, &rules, o, picked, fresh))
}

/// Runs the picked candidates, given the lines of what a fresh plan still offers.
pub(super) type RunPicked<'a> = dyn Fn(&[&Candidate], &std::collections::BTreeSet<String>) -> Vec<Value> + 'a;

/// The two steps both platforms share: a dry run saves the plan under its token; a run needs the
/// token of a reviewed plan and runs `run` on that plan's picked candidates, given the lines of
/// what a fresh plan still offers.
pub(super) fn finish(
    state: &Path,
    o: &Options,
    rules: &Rules,
    mut out: Value,
    token: &str,
    candidates: &[Candidate],
    run: &RunPicked,
) -> Result<Value, String> {
    if let Some(note) = &rules.problem {
        out["policy_note"] = json!(note);
    }
    if o.dry_run {
        save_plan(state, token, candidates);
        out["dry_run"] = json!(true);
        out["executed"] = json!(false);
        out["next"] = json!(if candidates.is_empty() {
            "nothing to clean".to_owned()
        } else {
            format!(
                "review the candidates, then repeat with `dry_run: false` and `plan_token: \"{token}\"` (devices only by name in `devices`)"
            )
        });
        return Ok(out);
    }
    out["dry_run"] = json!(false);
    let Some(given) = o.plan_token.as_deref() else {
        return Err(
            "tooling_cleanup deletes only a plan that was reviewed: call it with `dry_run: true` (the default) first, then repeat with `dry_run: false` and the `plan_token` it returned"
                .into(),
        );
    };
    // The reviewed candidates: the saved plan of that token, else a fresh plan that hashes to it.
    let reviewed = load_plan(state, given, &o.canonical())
        .or_else(|| plan::token_matches(given, &o.canonical(), candidates).then(|| candidates.to_vec()));
    let Some(reviewed) = reviewed else {
        save_plan(state, token, candidates);
        out["executed"] = json!(false);
        out["status"] = json!("replanned");
        out["note"] = json!(
            "that plan isn't known any more, or the options differ from it: nothing was changed. Review this plan, then repeat with its `plan_token`"
        );
        return Ok(out);
    };
    let reviewed_lines: std::collections::BTreeSet<String> = reviewed.iter().map(Candidate::line).collect();
    out["plan_token"] = json!(given.trim().to_ascii_lowercase());
    out["candidates"] = json!(reviewed);
    // Offered now but not reviewed: never run by this call.
    out["new_since_plan"] = json!(candidates.iter().filter(|c| !reviewed_lines.contains(&c.line())).map(|c| &c.path).collect::<Vec<_>>());
    // A device name two homes share would delete both: it must be named by its path.
    for name in &o.devices {
        let same: Vec<&str> = reviewed.iter().filter(|c| c.device && c.id == *name).map(|c| c.path.as_str()).collect();
        if same.len() > 1 {
            return Err(format!("`{name}` names {} devices ({}): name the one to delete by its path", same.len(), same.join(", ")));
        }
    }
    let (picked, unknown) = plan::select(&reviewed, o.only.as_deref(), &o.devices, o.all_devices);
    if !unknown.is_empty() {
        return Err(format!("not in the plan: {} (the plan's `candidates` give ids and paths)", unknown.join(", ")));
    }
    // What a fresh plan still offers: a reviewed candidate that isn't in it changed since (a partial
    // download resumed, a stage replaced, a golden's image came back) and is left alone.
    let fresh: std::collections::BTreeSet<String> = candidates.iter().map(Candidate::line).collect();
    let results = run(&picked, &fresh);
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let freed: u64 = results.iter().filter_map(|r| r["freed_bytes"].as_u64()).sum();
    out["executed"] = json!(true);
    out["done"] = json!(count("deleted") + count("compacted") + count("cleared"));
    out["already_done"] = json!(count("already_done"));
    out["freed_bytes"] = json!(freed);
    out["needs_confirmation"] = json!(count("needs_confirmation") > 0);
    if count("needs_confirmation") > 0 {
        out["note"] = json!(
            "nothing was changed for the items that need confirmation: ask a person, then repeat the call with `confirm: true` (devices: `devices` names, or `all_devices` with `confirm_all_devices`)"
        );
    }
    out["results"] = json!(results);
    Ok(out)
}

pub(super) fn result(c: &Candidate, status: &str, fields: Value) -> Value {
    let mut v = json!({"id": c.id, "kind": c.kind, "step": c.step.name(), "path": c.path, "status": status});
    if let (Some(out), Some(extra)) = (v.as_object_mut(), fields.as_object()) {
        out.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    v
}

/// The inventory's row for a candidate, when it is one the inventory scans.
fn row<'a>(inv: &'a Value, c: &Candidate) -> Option<&'a Value> {
    let kind = if c.kind == "orphan_avd_dir" || c.kind == "golden" || c.kind == "avd" || c.kind == "renderer" || c.kind == "system_image" {
        c.kind.as_str()
    } else {
        return None;
    };
    inv["items"].as_array()?.iter().find(|i| i["kind"] == kind && i["path"].as_str() == Some(c.path.as_str()))
}

fn run(v: &CleanView, rules: &Rules, o: &Options, picked: &[&Candidate], fresh: &std::collections::BTreeSet<String>) -> Vec<Value> {
    let total = picked.len() as u64;
    let mut out = Vec::new();
    for (n, c) in picked.iter().enumerate() {
        if call_canceled() {
            out.push(result(c, "canceled", json!({"reason": "the call was canceled before it got to this one"})));
            continue;
        }
        call_step("cleaning", n as u64, total, format!("{}: checking", c.id));
        out.push(run_one(v, rules, o, c, fresh));
    }
    out
}

fn run_one(v: &CleanView, rules: &Rules, o: &Options, c: &Candidate, fresh: &std::collections::BTreeSet<String>) -> Value {
    // Gone since the plan: an earlier call of this run (the policy let some go unasked) did it.
    if !Path::new(&c.path).exists() {
        return result(c, "already_done", json!({"reason": "it is gone since the plan: an earlier call did it"}));
    }
    // Still there, and no longer offered: a compaction an earlier call did, or something that changed.
    if !fresh.contains(&c.line()) {
        if c.step == Step::Compact && compactable_bytes(Path::new(&c.path)) < MIN_COMPACT_BYTES {
            return result(c, "already_done", json!({"reason": "nothing left to compact: an earlier call did it"}));
        }
        return result(
            c,
            "skipped",
            json!({"reason": "changed since the plan: it is no longer a candidate (resumed, replaced, referenced or too new), so it was left alone"}),
        );
    }
    // Right before it is touched: what the plan saw may be old.
    let inv = (v.host.inventory)();
    let item = row(&inv, c);
    let tracked = matches!(c.kind.as_str(), "system_image" | "renderer" | "golden" | "orphan_avd_dir" | "avd");
    if tracked {
        let Some(item) = item else {
            return result(c, "gone", json!({"reason": "the inventory no longer lists it: nothing was changed"}));
        };
        if let Some(why) = in_use_why(item) {
            let status = if item["in_use"].is_null() { "unknown_use" } else { "busy" };
            return result(c, status, json!({"reason": why, "in_use_by": item["in_use_by"]}));
        }
        if c.step == Step::Delete
            && c.kind == "system_image"
            && let Some(why) = referenced_why(item)
        {
            return result(c, "skipped", json!({"reason": format!("{why} now: not removed")}));
        }
    }
    if let Some(why) = protection(rules, &c.policy_id) {
        return result(c, "refused", json!({"reason": why}));
    }
    let class = if c.step == Step::Compact { Class::Apply } else { Class::Delete };
    let action = Action { class, id: &c.policy_id, revision: None, in_use: Some(false), unreferenced: c.step == Step::Delete && !c.device };
    match tooling_apply::gate(rules.decide(v.host.minute, &action), o.confirm) {
        Gate::Refused(why) => return result(c, "refused", json!({"reason": why})),
        Gate::NeedsPerson(why) => {
            let would = if c.step == Step::Compact { "punch holes in its disk images" } else { "delete it" };
            let reason = why.unwrap_or_else(|| "the policy asks a person first".into());
            return result(c, "needs_confirmation", json!({"reason": reason, "would": would}));
        }
        Gate::Go { .. } => {}
    }
    if c.device && !o.devices.iter().any(|d| c.named(d)) && !o.confirm_all_devices {
        return result(
            c,
            "needs_confirmation",
            json!({"reason": "deleting a device that isn't named in `devices` is a bulk delete: it needs `confirm_all_devices: true` on top", "would": "delete the device"}),
        );
    }
    if call_canceled() {
        return result(c, "canceled", json!({"reason": "canceled before it was touched"}));
    }
    match c.step {
        Step::Compact => {
            // A switch of the image holds its package lock; compaction writes the image's files.
            let Some(_lock) = v.host.sdk.try_lock_package(&c.policy_id) else {
                return result(c, "busy", json!({"reason": format!("a stage, apply or rollback of {} is running", c.policy_id)}));
            };
            if compactable_bytes(Path::new(&c.path)) < MIN_COMPACT_BYTES {
                return result(c, "already_done", json!({"reason": "nothing left to compact: an earlier call did it"}));
            }
            compact(c)
        }
        Step::Delete => delete(v, c),
        Step::Clear => result(c, "refused", json!({"reason": "an iOS step: the Android SDK has no directories to clear"})),
    }
}

fn compact(c: &Candidate) -> Value {
    let dir = Path::new(&c.path);
    let (mut before, mut after) = (0u64, 0u64);
    let mut files = 0;
    let mut unsupported = false;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() || path.extension().is_none_or(|e| e != "img") {
            continue;
        }
        let file = match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) => return result(c, "failed", json!({"reason": format!("{}: {e}", path.display())})),
        };
        before += emu_sparse::allocated_bytes(&file).unwrap_or(0);
        match emu_sparse::compact(&file, false) {
            Ok(_) => {}
            Err(e) if emu_sparse::is_unsupported(&e) => {
                unsupported = true;
                break;
            }
            Err(e) => return result(c, "failed", json!({"reason": format!("{}: {e}", path.display())})),
        }
        files += 1;
        after += emu_sparse::allocated_bytes(&file).unwrap_or(0);
    }
    if unsupported {
        return result(c, "skipped", json!({"reason": "this filesystem has no holes: the images stay as they are"}));
    }
    result(c, "compacted", json!({"files": files, "freed_bytes": before.saturating_sub(after)}))
}

/// The directory a kind's candidates must lie under, so a plan can never remove anything else.
fn allowed_root(v: &CleanView, c: &Candidate) -> Option<PathBuf> {
    let sdk = v.host.sdk.root();
    match c.kind.as_str() {
        "system_image" => Some(sdk.join("system-images")),
        "renderer" => Some(sdk.join("simee/renderer")),
        "previous" => Some(sdk.join("simee/previous")),
        "staged" => Some(v.host.sdk.staged_root()),
        "partial_download" => Some(sdk.join(".downloads")),
        "orphan_avd_dir" | "golden" | "avd" => c.home.as_ref().map(PathBuf::from),
        _ => None,
    }
}

/// Whether `path` is a real entry strictly inside `root` (no symlink, no `..` games).
fn inside(path: &Path, root: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return false;
    }
    match (path.canonicalize(), root.canonicalize()) {
        (Ok(p), Ok(r)) => p != r && p.starts_with(&r),
        _ => false,
    }
}

/// Removes empty directories from `dir` up to, not including, `stop`.
fn prune_empty_parents(dir: &Path, stop: &Path) {
    let mut at = dir.parent().map(Path::to_path_buf);
    while let Some(d) = at {
        if d == stop || !d.starts_with(stop) || std::fs::remove_dir(&d).is_err() {
            break;
        }
        at = d.parent().map(Path::to_path_buf);
    }
}

fn delete(v: &CleanView, c: &Candidate) -> Value {
    let path = Path::new(&c.path);
    if c.kind == "avd" {
        let Some(home) = &c.home else { return result(c, "failed", json!({"reason": "the plan names no AVD home"})) };
        let env = emu_avd::Env { sdk_root: Some(v.host.sdk.root().to_path_buf()), avd_home: PathBuf::from(home) };
        return match env.delete_avd_with(&c.id, v.running_dir.as_deref(), v.args) {
            Ok(()) => result(c, "deleted", json!({"freed_bytes": c.bytes})),
            Err(e) => result(c, "failed", json!({"reason": e.to_string()})),
        };
    }
    let Some(root) = allowed_root(v, c) else { return result(c, "refused", json!({"reason": "not a kind cleanup removes"})) };
    if !inside(path, &root) {
        return result(
            c,
            "refused",
            json!({"reason": format!("{} isn't a plain entry inside {}: not removed", path.display(), root.display())}),
        );
    }
    // A stage, apply or rollback of the package holds its lock while it works on these (an image's
    // too; the renderer's install takes none, so for it the lock only keeps two cleanups apart).
    let _lock = if matches!(c.kind.as_str(), "staged" | "previous" | "system_image" | "renderer") {
        match v.host.sdk.try_lock_package(&c.policy_id) {
            Some(l) => Some(l),
            None => return result(c, "busy", json!({"reason": format!("a stage, apply or rollback of {} is running", c.policy_id)})),
        }
    } else {
        None
    };
    let removed = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    match removed {
        Ok(()) => {
            if matches!(c.kind.as_str(), "system_image" | "previous" | "staged") {
                prune_empty_parents(path, &root);
            }
            result(c, "deleted", json!({"freed_bytes": c.bytes}))
        }
        Err(e) => result(c, "failed", json!({"reason": format!("{}: {e}", path.display())})),
    }
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
