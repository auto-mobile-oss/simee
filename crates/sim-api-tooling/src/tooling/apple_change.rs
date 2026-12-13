//! `tooling_stage` and `tooling_apply` with `platform: ios` (#867): simulator runtimes, in the
//! same steps and through the same checks as the Android packages (`change.rs`).
//!
//! - **Stage** downloads a runtime build's disk image into `<state dir>/apple-staged/<os>-<build>/`
//!   with `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath <dir>` (retried once
//!   with `-architectureVariant arm64` on Apple silicon), after the policy's `download` class says
//!   yes and the volume has room for the image. Nothing is installed. `items` names builds
//!   (`tvos:24K122`); by default every SDK pairing the inventory calls `missing` whose fix is a
//!   download is staged.
//! - **Apply** adds a stage with `simctl runtime add <dmg> --move`, after the `apply` class says
//!   yes and no booted device uses a runtime the add could replace (same OS and version; with the
//!   version unknown, any of that OS). `when: "idle"` waits for them as Android's apply does.
//!   Then it builds the new runtime's dyld shared cache
//!   (`simctl runtime dyld_shared_cache update <runtime id>`), so its first boot doesn't; `prewarm:
//!   false` skips that. An SDK made with the new build that an earlier `match set` still pairs with
//!   another runtime is reported with the `simctl runtime match set` that fixes it, not run: the
//!   pairing is CoreSimulator's setting for every tool (Xcode included), not simee's to change.
//!
//! Each build has a lock, `<state dir>/apple-staged/.locks/<os>-<build>.lock`, held while it is
//! staged or applied (as `emu-sdk`'s `stage.rs` holds a package's): a second call for the same
//! build waits for the first (and can be canceled while it waits), then finds its stage, so it
//! never removes a download in progress.
//!
//! There is no rollback copy: an add never removes the runtimes already installed, and a runtime
//! that is no longer wanted goes through `tooling_cleanup {platform: ios}`. Xcode isn't staged or
//! applied here: it needs an Apple ID, which simee never handles (`tooling_setup_plan` prints the
//! `xcodes` command for the user's terminal). The commands run behind [`AppleChangeView::run`],
//! so tests give a fake.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sim_apple_tooling::apple_tooling::stage::{self as rt, Item, Wanted};
use sim_apple_tooling::tooling_apply::{self, Gate};
use sim_core::tooling_policy::{Action, Class};

use super::change::{Rules, Switch, Timing, ask_fields, clear_with, items_param, result, timing};
use super::setup::Exec;
use crate::params::{opt_bool, str_param};
use crate::progress::{call_canceled, call_progress, call_step};

/// What a runtime's dyld shared cache takes once built (measured at about 3 GB).
const DYLD_CACHE_BYTES: u64 = 3_000_000_000;

/// Where `simctl runtime add` puts runtimes: the volume whose free space an apply checks.
pub const RUNTIME_STORE: &str = "/Library/Developer/CoreSimulator";

/// Whether a `tooling_stage` or `tooling_apply` call is for Apple's runtimes.
pub fn is_ios(p: &Value) -> bool {
    str_param(p, "platform") == Some("ios")
}

/// What an Apple stage or apply reads and runs on this host.
pub struct AppleChangeView<'a> {
    pub state: &'a Path,
    /// `tooling_inventory {platform: ios, kind: sim_runtime}`; `true`: with the runtimes' sizes.
    /// Asked again right before each add.
    pub inventory: Box<dyn Fn(bool) -> Result<Value, String> + 'a>,
    /// Runs one `xcodebuild` or `simctl` command line (through `xcrun`, with simee's Xcode) until
    /// it ends or the call is canceled. The first argument names the step for progress.
    pub run: &'a dyn Fn(&str, &[String]) -> Exec,
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    /// Where runtimes are added ([`RUNTIME_STORE`]).
    pub store: &'a Path,
    pub minute: Option<u32>,
    pub poll: Duration,
    /// Apple silicon: a failed download is retried with `-architectureVariant arm64`.
    pub arm64: bool,
}

fn items(p: &Value) -> Result<Option<Vec<Item>>, String> {
    items_param(p)?.map(|list| list.iter().map(|i| rt::parse_item(i)).collect()).transpose()
}

/// `tooling_stage {platform: ios}`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageOptions {
    /// The runtime builds to stage; `None`: every missing pairing the inventory can download.
    pub items: Option<Vec<Item>>,
    pub confirm: bool,
}

pub fn stage_options(p: &Value) -> Result<StageOptions, String> {
    if str_param(p, "channel").is_some() {
        return Err("`channel` is the Android SDK's; an iOS runtime is named by its build in `items` (`tvos:24K122`)".into());
    }
    Ok(StageOptions { items: items(p)?, confirm: opt_bool(p, "confirm")?.unwrap_or(false) })
}

/// `tooling_apply {platform: ios}`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOptions {
    /// The stages to add; `None`: every one.
    pub items: Option<Vec<Item>>,
    pub timing: Timing,
    pub confirm: bool,
    /// Build the new runtime's dyld shared cache after the add (default yes).
    pub prewarm: bool,
}

pub fn apply_options(p: &Value) -> Result<ApplyOptions, String> {
    Ok(ApplyOptions {
        items: items(p)?,
        timing: timing(p)?,
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        prewarm: opt_bool(p, "prewarm")?.unwrap_or(true),
    })
}

/// A stage on disk: its directory and manifest.
#[derive(Clone, Debug)]
struct Stage {
    dir: PathBuf,
    item: Item,
    version: Option<String>,
    dmg: PathBuf,
    bytes: u64,
}

fn stages_dir(state: &Path) -> PathBuf {
    state.join(rt::DIR)
}

/// The directory of the builds' lock files, inside [`stages_dir`]; its name has no `-`, so it is
/// never read as a stage.
const LOCKS: &str = ".locks";

/// The lock file of `item`.
fn lock_path(state: &Path, item: &Item) -> PathBuf {
    stages_dir(state).join(LOCKS).join(format!("{}.lock", item.dir_name()))
}

/// Held while one build is staged or applied; released on drop.
struct ItemLock {
    file: std::fs::File,
}

impl Drop for ItemLock {
    /// Unlocks before the file closes: a child forked meanwhile (xcodebuild, simctl) shares the
    /// open file until it execs, and closing alone would leave the lock held by it.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Takes `item`'s lock, waiting while another stage or apply of it (in this process or another)
/// holds it. The result to report instead when the call is canceled while it waits, or the lock
/// file can't be opened.
fn lock_item(v: &AppleChangeView, item: &Item) -> Result<ItemLock, Value> {
    let id = item.id();
    let path = lock_path(v.state, item);
    let fail = |e: std::io::Error| result(&id, "failed", json!({"reason": format!("{}: {e}", path.display()), "revision": item.build}));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(fail)?;
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ItemLock { file }),
            Err(std::fs::TryLockError::Error(e)) => return Err(fail(e)),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        if call_canceled() {
            return Err(result(
                &id,
                "canceled",
                json!({"reason": "canceled while waiting for another stage or apply of this build; its work was left alone", "revision": item.build}),
            ));
        }
        if !told {
            call_progress(&format!("{id}: waiting for another stage or apply of this build to finish"));
            told = true;
        }
        std::thread::sleep(v.poll.min(Duration::from_millis(250)));
    }
}

/// A stage that is already there, as `stage` reports it.
fn reused(s: &Stage) -> Value {
    let id = s.item.id();
    result(
        &id,
        "staged",
        json!({"revision": s.item.build, "dir": s.dir, "dmg": s.dmg, "bytes": s.bytes, "reused": true,
               "next": format!("`tooling_apply` with platform ios and items [\"{id}\"] adds it")}),
    )
}

/// The stage of `item`, when its download finished and its image is still there.
fn read_stage(state: &Path, item: &Item) -> Option<Stage> {
    let dir = stages_dir(state).join(item.dir_name());
    let m: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(rt::MANIFEST)).ok()?).ok()?;
    let name = m["dmg"].as_str().filter(|n| !n.contains('/') && !n.starts_with('.'))?;
    let dmg = dir.join(name);
    let bytes = std::fs::metadata(&dmg).ok().filter(std::fs::Metadata::is_file)?.len();
    Some(Stage { dir, item: item.clone(), version: m["version"].as_str().map(str::to_owned), dmg, bytes })
}

/// Every stage directory's item, by name.
fn staged_items(state: &Path) -> Vec<Item> {
    let mut out: Vec<Item> = std::fs::read_dir(stages_dir(state))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (os, build) = name.split_once('-')?;
            rt::parse_item(&format!("{os}:{build}")).ok()
        })
        .collect();
    out.sort_by_key(Item::id);
    out
}

/// The call's result: the per-item results and what they add up to.
fn report(method: &str, results: Vec<Value>, rules: &Rules, extra: Value) -> Value {
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let mut out = json!({
        "platform": "ios",
        "method": method,
        "done": count("staged") + count("applied"),
        "needs_confirmation": count("needs_confirmation") > 0,
        "results": results,
        "note_xcode": "Xcode itself isn't staged or applied here: it needs an Apple ID, which simee never handles (`tooling_setup_plan` prints the xcodes command for your terminal)",
    });
    if count("needs_confirmation") > 0 {
        out["note"] =
            json!("nothing was changed for the items that need confirmation: ask a person, then repeat the call with `confirm: true`");
    }
    if let Some(p) = &rules.problem {
        out["policy_note"] = json!(p);
    }
    if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
        o.extend(e.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    out
}

fn failed(e: &Exec) -> String {
    match e {
        Exec::Failed { status, tail } => {
            let tail = tail.trim();
            if tail.is_empty() { status.clone() } else { format!("{status}: {tail}") }
        }
        Exec::Cancelled => "canceled".into(),
        Exec::Done => String::new(),
    }
}

/// `tooling_stage {platform: ios}`: downloads each runtime build's disk image.
pub fn stage(v: &AppleChangeView, o: &StageOptions) -> Result<Value, String> {
    let rules = Rules::read(v.state);
    let inv = (v.inventory)(true)?;
    let todo: Vec<Wanted> = match &o.items {
        Some(items) => items.iter().map(|item| Wanted { item: item.clone(), version: None, reason: None }).collect(),
        None => rt::wanted(&inv),
    };
    let total = todo.len() as u64;
    let mut results = Vec::new();
    for (n, w) in todo.iter().enumerate() {
        if call_canceled() {
            results.push(result(&w.item.id(), "canceled", json!({"reason": "the call was canceled before it started this runtime"})));
            continue;
        }
        call_step("staging", n as u64, total, format!("{}: checking", w.item.id()));
        results.push(stage_one(v, o.confirm, &rules, &inv, w));
    }
    let extra = if o.items.is_none() && todo.is_empty() {
        json!({"note_nothing": "no SDK pairing is missing a runtime that has to be downloaded (`tooling_check {platform: ios}`); name builds in `items` to stage others"})
    } else {
        json!({})
    };
    Ok(report("tooling_stage", results, &rules, extra))
}

fn stage_one(v: &AppleChangeView, confirm: bool, rules: &Rules, inv: &Value, w: &Wanted) -> Value {
    let item = &w.item;
    let id = item.id();
    if let Some(r) = rt::installed(inv, item) {
        return result(&id, "skipped", json!({"reason": "that build is already installed", "runtime": r["id"], "revision": item.build}));
    }
    if let Some(s) = read_stage(v.state, item) {
        return reused(&s);
    }
    let dir = stages_dir(v.state).join(item.dir_name());
    let argv = rt::download_argv(item, &dir.display().to_string(), false);
    let mut info = json!({"revision": item.build, "command": rt::command(&argv)});
    if let Some(why) = &w.reason {
        info["wanted_because"] = json!(why);
    }
    let action = Action { class: Class::Download, id: &id, revision: Some(&item.build), in_use: None, unreferenced: false };
    match tooling_apply::gate(rules.decide(v.minute, &action), confirm) {
        Gate::Refused(why) => return result(&id, "refused", json!({"reason": why, "revision": item.build})),
        Gate::NeedsPerson(why) => {
            let mut fields = ask_fields(why, info);
            fields["would"] = json!(format!(
                "download the {} {} simulator runtime (several GB) into {}",
                item.download_name(),
                item.build,
                dir.display()
            ));
            return result(&id, "needs_confirmation", fields);
        }
        Gate::Go { .. } => {}
    }
    // The largest installed runtime of the same OS is the estimate.
    let estimate = inv["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["kind"] == "sim_runtime" && i["platform"] == item.os.as_str())
        .filter_map(|i| i["bytes"].as_u64())
        .max();
    let need = tooling_apply::runtime_space_needed(estimate);
    if let Err(why) = tooling_apply::check_runtime_space((v.free)(v.state), need, "stage", &id) {
        return result(&id, "refused", json!({"reason": why, "revision": item.build, "space_needed": need}));
    }
    // Held until the stage is written or removed: another stage of this build waits here, then
    // finds this one's stage instead of removing its download.
    let _lock = match lock_item(v, item) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if let Some(s) = read_stage(v.state, item) {
        return reused(&s);
    }
    // An apply that held the lock meanwhile may have added this build and removed its stage.
    if let Some(r) = (v.inventory)(false).ok().as_ref().and_then(|now| rt::installed(now, item)) {
        return result(&id, "skipped", json!({"reason": "that build is already installed", "runtime": r["id"], "revision": item.build}));
    }
    // With the lock held, a directory with no manifest is an earlier run's leftover: xcodebuild
    // can't resume it.
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return result(&id, "failed", json!({"reason": format!("{}: {e}", dir.display()), "revision": item.build}));
    }
    let mut ran = vec![rt::command(&argv)];
    let mut exec = (v.run)(&id, &argv);
    let mut errors = Vec::new();
    if matches!(exec, Exec::Failed { .. }) && v.arm64 && !call_canceled() {
        errors.push(failed(&exec));
        let retry = rt::download_argv(item, &dir.display().to_string(), true);
        ran.push(rt::command(&retry));
        exec = (v.run)(&id, &retry);
    }
    match exec {
        Exec::Done => {}
        Exec::Cancelled => {
            let _ = std::fs::remove_dir_all(&dir);
            return result(
                &id,
                "canceled",
                json!({"reason": "canceled while downloading; the partial download was removed", "revision": item.build}),
            );
        }
        e @ Exec::Failed { .. } => {
            let _ = std::fs::remove_dir_all(&dir);
            errors.push(failed(&e));
            return result(
                &id,
                "failed",
                json!({"reason": errors.join("; then: "), "commands": ran, "revision": item.build,
                       "hint": "xcodebuild's own error is above; `xcodes runtimes install` in your terminal is the other way to get a runtime"}),
            );
        }
    }
    let entries: Vec<(String, u64)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().map_or(0, |m| m.len())))
        .collect();
    let (name, bytes) = match rt::pick_dmg(&entries) {
        Ok(d) => d,
        Err(why) => return result(&id, "failed", json!({"reason": why, "dir": dir, "commands": ran, "revision": item.build})),
    };
    let version = w.version.clone().or_else(|| rt::version_in_name(&name));
    // `version` is the runtime's (`27.2`), when known.
    let manifest = json!({
        "manifest_version": 1,
        "item": id,
        "platform": item.os.as_str(),
        "build": item.build,
        "version": version,
        "dmg": name,
        "bytes": bytes,
        "staged_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "commands": ran,
    });
    if let Err(e) = std::fs::write(dir.join(rt::MANIFEST), manifest.to_string()) {
        return result(&id, "failed", json!({"reason": format!("writing the stage's manifest: {e}"), "revision": item.build}));
    }
    result(
        &id,
        "staged",
        json!({"revision": item.build, "runtime_version": version, "dir": dir, "dmg": dir.join(&name), "bytes": bytes, "commands": ran,
               "next": format!("`tooling_apply` with platform ios and items [\"{id}\"] adds it")}),
    )
}

/// `tooling_apply {platform: ios}`: adds staged runtimes.
pub fn apply(v: &AppleChangeView, o: &ApplyOptions) -> Result<Value, String> {
    let rules = Rules::read(v.state);
    let items = match &o.items {
        Some(items) => items.clone(),
        None => staged_items(v.state),
    };
    if items.is_empty() {
        // Nothing staged here is no answer off macOS: the inventory says Apple's tools need it.
        (v.inventory)(false)?;
    }
    let total = items.len() as u64;
    let mut results = Vec::new();
    for (n, item) in items.iter().enumerate() {
        let id = item.id();
        if call_canceled() {
            results.push(result(&id, "canceled", json!({"reason": "the call was canceled before it started this runtime"})));
            continue;
        }
        call_step("applying", n as u64, total, format!("{id}: checking"));
        // Held across the add: a stage of this build still downloading is waited for.
        let _lock = match lock_item(v, item) {
            Ok(l) => l,
            Err(r) => {
                results.push(r);
                continue;
            }
        };
        let Some(stage) = read_stage(v.state, item) else {
            results.push(result(&id, "not_staged", json!({"reason": "nothing is staged for it: `tooling_stage` with platform ios first"})));
            continue;
        };
        results.push(apply_one(v, &rules, o, &stage, (n as u64, total)));
    }
    Ok(report("tooling_apply", results, &rules, json!({})))
}

fn apply_one(v: &AppleChangeView, rules: &Rules, o: &ApplyOptions, s: &Stage, (n, total): (u64, u64)) -> Value {
    let item = &s.item;
    let id = item.id();
    let inv = match (v.inventory)(false) {
        Ok(i) => i,
        Err(e) => return result(&id, "failed", json!({"reason": format!("the inventory can't be read: {e}")})),
    };
    if let Some(r) = rt::installed(&inv, item) {
        return result(
            &id,
            "skipped",
            json!({"reason": format!("that build is already installed; the stage in {} is left for you to remove", s.dir.display()),
                   "runtime": r["id"], "revision": item.build}),
        );
    }
    let what = format!(
        "add the {} {} simulator runtime with `simctl runtime add --move` (the runtimes installed stay){}",
        item.download_name(),
        item.build,
        if o.prewarm { ", then build its dyld shared cache (about 3 GB more)" } else { "" }
    );
    let sw = Switch { id: &id, to: &item.build, timing: o.timing, confirm: o.confirm, what: &what };
    let version = s.version.as_deref();
    let use_now = || match (v.inventory)(false) {
        Ok(inv) => rt::replaced_use(&inv, item, version),
        Err(_) => tooling_apply::Use::Unknown,
    };
    let who = match clear_with(rules, v.minute, v.poll, &use_now, &sw) {
        Ok(w) => w,
        Err(r) => return r,
    };
    // `--move` on the same volume takes nothing; elsewhere the image is copied.
    let cache = if o.prewarm { DYLD_CACHE_BYTES } else { 0 };
    let need = s.bytes.saturating_add(tooling_apply::MARGIN).saturating_add(cache);
    if let Err(why) = tooling_apply::check_runtime_space((v.free)(v.store), need, "add", &id) {
        return result(&id, "refused", json!({"reason": why, "revision": item.build, "space_needed": need}));
    }
    if call_canceled() {
        return result(&id, "canceled", json!({"reason": "canceled before the add"}));
    }
    let argv = rt::add_argv(&s.dmg.display().to_string());
    match (v.run)(&id, &argv) {
        Exec::Done => {}
        Exec::Cancelled => {
            return result(
                &id,
                "canceled",
                json!({"reason": "canceled during `simctl runtime add`: it may have finished, `tooling_inventory {platform: ios}` says", "command": rt::command(&argv)}),
            );
        }
        e @ Exec::Failed { .. } => {
            return result(&id, "failed", json!({"reason": failed(&e), "command": rt::command(&argv), "revision": item.build}));
        }
    }
    // The image moved; the stage's directory has only its manifest left.
    let _ = std::fs::remove_dir_all(&s.dir);
    let after = (v.inventory)(false).ok();
    let runtime_id = after.as_ref().and_then(|i| rt::installed(i, item)).and_then(|r| r["id"].as_str()).map(str::to_owned);
    let mut out = result(
        &id,
        "applied",
        json!({"to": item.build, "runtime": runtime_id, "by": who, "command": rt::command(&argv),
               "notes": ["the runtimes installed before stay: `tooling_cleanup {platform: ios}` offers one no device or SDK uses",
                         "`xcrun simctl runtime match list` shows which runtime each SDK pairs with; `match set` changes it"],
               "undo": "`tooling_cleanup {platform: ios}` deletes the new runtime once no device uses it"}),
    );
    let pairings = after.as_ref().map(|i| rt::match_after_add(i, item)).unwrap_or_default();
    if !pairings.is_empty() {
        out["match"] = json!({"status": "not_run", "pairings": pairings,
            "reason": "these SDKs are still paired with another runtime by an earlier `match set`; simee leaves the pairing to you (it applies to Xcode and every tool)"});
    }
    out["prewarm"] = if !o.prewarm {
        json!({"status": "skipped", "reason": "`prewarm: false`: the runtime's first boot builds its dyld shared cache"})
    } else {
        match &runtime_id {
            None => json!({"status": "skipped", "reason": "simctl doesn't list the new runtime yet, so its identifier isn't known"}),
            Some(rid) => {
                let argv = rt::prewarm_argv(rid);
                call_step("applying", n, total, format!("{id}: building the dyld shared cache"));
                match (v.run)(&id, &argv) {
                    Exec::Done => json!({"status": "done", "command": rt::command(&argv)}),
                    e => json!({"status": if matches!(e, Exec::Cancelled) { "canceled" } else { "failed" }, "reason": failed(&e),
                                "command": rt::command(&argv), "note": "the runtime is added; its first boot builds the cache instead"}),
                }
            }
        }
    };
    out
}

#[cfg(test)]
#[path = "apple_change_tests.rs"]
mod tests;
