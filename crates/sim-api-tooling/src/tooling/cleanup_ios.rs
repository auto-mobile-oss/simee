//! `tooling_cleanup {platform: "ios"}` (#864): simulator disk reclaim, in the same two steps as
//! the Android SDK's (`cleanup.rs`: a dry run's plan and `plan_token`, then `dry_run: false` with
//! that token runs the reviewed candidates, each checked again right before it is touched and put
//! through the policy's `delete` class).
//!
//! Offered, least destructive first: **`sim_cache`**, one candidate per device that isn't running,
//! emptying `Library/Caches` and `tmp` in each of its app, plugin and app-group containers (the
//! directories stay; what an app rebuilds goes), and **`sim_runtime`**, a runtime disk image no
//! device uses and no installed Xcode's SDK is paired with, deleted with `simctl runtime delete`.
//! Never offered: a device, a golden (`ios_golden`, #1100) or its caches, an app's own data,
//! anything the Apple inventory can't settle. What
//! counts as unused is `sim_apple_tooling::apple_cleanup`; the files are touched here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};
use sim_apple_tooling::apple_cleanup::{self as rules_of, CLEARED, CONTAINER_ROOTS, Context};
use sim_apple_tooling::project_pins::ProjectPins;
use sim_apple_tooling::tooling_apply::{self, Gate};
use sim_core::tooling_cleanup::{self as plan, Candidate, Step};
use sim_core::tooling_policy::{Action, Class};

use super::change::Rules;
use super::cleanup::{Options, finish, in_use_why, older, protection, result, text};
use crate::progress::{call_canceled, call_step};

/// What an iOS cleanup reads and runs on this host.
pub struct AppleView<'a> {
    pub state: &'a Path,
    /// `tooling_inventory {platform: ios}` with sizes for a plan; a fresh one (no sizes needed)
    /// right before each candidate.
    pub inventory: Box<dyn Fn(bool) -> Result<Value, String> + 'a>,
    /// `simctl runtime delete <image id>`.
    pub delete_runtime: &'a dyn Fn(&str) -> Result<(), String>,
    pub minute: Option<u32>,
    pub now: SystemTime,
    /// The working directory's `.simee/tooling.toml` pins (#3663), empty when there is none; `Err` when
    /// the file can't be read, which keeps every runtime.
    pub project: Result<ProjectPins, String>,
}

impl AppleView<'_> {
    /// Why a project pin keeps this `sim_runtime` item: a pin names it, or the pin file is broken
    /// and what it pins is unknown.
    fn pinned(&self, item: &Value) -> Option<String> {
        match &self.project {
            Ok(p) => p.keeps(item),
            Err(e) => Some(format!("{e}: fix it; no runtime is deleted while what the project pins is unknown")),
        }
    }
}

/// A device's cache and temp directories: `data/<container root>/<container>/<cleared dir>`, each a
/// plain directory (never a symlink) that lies inside the device's `data`.
fn cache_dirs(device: &Path) -> Vec<PathBuf> {
    let data = device.join("data");
    let Ok(real_data) = data.canonicalize() else { return Vec::new() };
    let mut out = Vec::new();
    for root in CONTAINER_ROOTS {
        for container in std::fs::read_dir(data.join(root)).into_iter().flatten().flatten() {
            for cleared in CLEARED {
                let dir = container.path().join(cleared);
                let plain = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
                if plain && dir.canonicalize().is_ok_and(|d| d.starts_with(&real_data)) {
                    out.push(dir);
                }
            }
        }
    }
    out.sort();
    out
}

/// A runtime's pin or lock beside its identifier's: its build as `tooling_pin` and the stage name
/// it (`tvos:24K150`).
fn build_protection(rules: &Rules, item: &Value) -> Option<String> {
    let (os, build) = (text(item, "platform"), text(item, "revision"));
    (!os.is_empty() && !build.is_empty()).then(|| protection(rules, &format!("{os}:{build}"))).flatten()
}

fn plan_for(v: &AppleView, rules: &Rules, o: &Options, inv: &Value) -> (Vec<Candidate>, Vec<Value>) {
    let ctx = Context::of(inv);
    let days = o.older_than_days;
    let too_young = |item: &Value| days.is_some_and(|d| !older(item["last_used_unix"].as_u64(), d, v.now));
    let (mut candidates, mut kept) = (Vec::new(), Vec::new());
    for item in inv["items"].as_array().into_iter().flatten() {
        let (kind, id) = (text(item, "kind"), text(item, "id"));
        let path = text(item, "path");
        let mut keep = |why: String| kept.push(json!({"kind": kind, "id": id, "path": path, "why": why}));
        match kind {
            "sim_device" => {
                if let Some(why) = rules_of::device_kept(item).or_else(|| protection(rules, id)) {
                    keep(why);
                    continue;
                }
                if too_young(item) {
                    keep(format!("used less than {} days ago", days.unwrap_or(0)));
                    continue;
                }
                let dirs = cache_dirs(Path::new(path));
                let bytes: u64 = dirs.iter().map(|d| super::allocated(d)).sum();
                if bytes == 0 {
                    continue;
                }
                candidates.push(Candidate {
                    step: Step::Clear,
                    kind: "sim_cache".into(),
                    id: id.into(),
                    path: path.into(),
                    bytes: Some(bytes),
                    reason: format!("Library/Caches and tmp in {} containers of {}: apps rebuild them", dirs.len(), text(item, "name")),
                    device: false,
                    policy_id: id.into(),
                    last_used_unix: item["last_used_unix"].as_u64(),
                    home: None,
                });
            }
            // A golden (#1100) is never a candidate: not its caches, not the device.
            k if !plan::plannable(k) => keep(plan::never_planned_why(k).unwrap_or("never offered").to_owned()),
            "sim_runtime" => {
                if let Some(why) = rules_of::runtime_kept(item, ctx)
                    .or_else(|| protection(rules, id))
                    .or_else(|| build_protection(rules, item))
                    .or_else(|| v.pinned(item))
                {
                    keep(why);
                    continue;
                }
                if too_young(item) {
                    keep(format!("used less than {} days ago", days.unwrap_or(0)));
                    continue;
                }
                candidates.push(Candidate {
                    step: Step::Delete,
                    kind: "sim_runtime".into(),
                    id: id.into(),
                    path: text(item, "image_id").into(),
                    bytes: item["bytes"].as_u64(),
                    reason: "no device uses it and no installed Xcode's SDK is paired with it".into(),
                    device: false,
                    policy_id: id.into(),
                    last_used_unix: item["last_used_unix"].as_u64(),
                    home: None,
                });
            }
            _ => {}
        }
    }
    plan::sort(&mut candidates);
    (candidates, kept)
}

/// `tooling_cleanup` with `platform: ios`.
pub fn cleanup(v: &AppleView, o: &Options) -> Result<Value, String> {
    let rules = Rules::read(v.state);
    let inv = (v.inventory)(true)?;
    let (candidates, kept) = plan_for(v, &rules, o, &inv);
    let token = plan::token(&o.canonical(), &candidates);
    let freed = |step: Step| candidates.iter().filter(|c| c.step == step).filter_map(|c| c.bytes).sum::<u64>();
    let mut out = json!({
        "platform": "ios",
        "method": "tooling_cleanup",
        "plan_token": token,
        "candidates": candidates,
        "kept": kept,
        "device_sets": inv["device_sets"],
        "reclaimable_bytes": freed(Step::Clear) + freed(Step::Delete),
        "cache_bytes": freed(Step::Clear),
        "runtime_bytes": freed(Step::Delete),
    });
    if let Some(errors) = inv.get("errors") {
        out["inventory_errors"] = errors.clone();
    }
    finish(v.state, o, &rules, out, &token, &candidates, &|picked, fresh| run(v, &rules, o, picked, fresh))
}

fn run(v: &AppleView, rules: &Rules, o: &Options, picked: &[&Candidate], fresh: &BTreeSet<String>) -> Vec<Value> {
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

fn run_one(v: &AppleView, rules: &Rules, o: &Options, c: &Candidate, fresh: &BTreeSet<String>) -> Value {
    // Right before it is touched: what the plan saw may be old.
    let inv = match (v.inventory)(false) {
        Ok(i) => i,
        Err(e) => return result(c, "failed", json!({"reason": format!("the inventory can't be read: {e}")})),
    };
    let ctx = Context::of(&inv);
    let (kind, key) = if c.kind == "sim_cache" { ("sim_device", "path") } else { ("sim_runtime", "image_id") };
    let item = inv["items"].as_array().and_then(|a| a.iter().find(|i| i["kind"] == kind && i[key].as_str() == Some(c.path.as_str())));
    let Some(item) = item else {
        let status = if c.kind == "sim_runtime" { "already_done" } else { "gone" };
        return result(c, status, json!({"reason": "the inventory no longer lists it: nothing was changed"}));
    };
    let kept =
        if c.kind == "sim_cache" { rules_of::device_kept(item) } else { rules_of::runtime_kept(item, ctx).or_else(|| v.pinned(item)) };
    if let Some(why) = kept {
        let status = match item["in_use"].as_bool() {
            Some(true) => "busy",
            None => "unknown_use",
            Some(false) => "skipped",
        };
        let reason = in_use_why(item).filter(|_| status != "skipped").unwrap_or(why);
        return result(c, status, json!({"reason": reason, "in_use_by": item["in_use_by"]}));
    }
    if !fresh.contains(&c.line()) {
        return result(c, "skipped", json!({"reason": "changed since the plan: it is no longer a candidate, so it was left alone"}));
    }
    let by_build = if c.kind == "sim_runtime" { build_protection(rules, item) } else { None };
    if let Some(why) = protection(rules, &c.policy_id).or(by_build) {
        return result(c, "refused", json!({"reason": why}));
    }
    let action = Action { class: Class::Delete, id: &c.policy_id, revision: None, in_use: Some(false), unreferenced: true };
    match tooling_apply::gate(rules.decide(v.minute, &action), o.confirm) {
        Gate::Refused(why) => return result(c, "refused", json!({"reason": why})),
        Gate::NeedsPerson(why) => {
            let would = if c.step == Step::Clear { "empty its apps' caches and tmp" } else { "delete the runtime" };
            let reason = why.unwrap_or_else(|| "the policy asks a person first".into());
            return result(c, "needs_confirmation", json!({"reason": reason, "would": would}));
        }
        Gate::Go { .. } => {}
    }
    if call_canceled() {
        return result(c, "canceled", json!({"reason": "canceled before it was touched"}));
    }
    match c.step {
        Step::Clear => clear(c),
        _ => match (v.delete_runtime)(&c.path) {
            Ok(()) => result(c, "deleted", json!({"freed_bytes": c.bytes})),
            Err(e) => result(c, "failed", json!({"reason": e})),
        },
    }
}

/// Empties each cache and temp directory of the device, keeping the directories.
fn clear(c: &Candidate) -> Value {
    let (mut before, mut after, mut failures) = (0, 0, Vec::new());
    let dirs = cache_dirs(Path::new(&c.path));
    for dir in &dirs {
        before += super::allocated(dir);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let real_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
            let removed = if real_dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            if let Err(e) = removed {
                failures.push(format!("{}: {e}", path.display()));
            }
        }
        after += super::allocated(dir);
    }
    let freed = before.saturating_sub(after);
    if failures.is_empty() {
        result(c, "cleared", json!({"directories": dirs.len(), "freed_bytes": freed}))
    } else {
        let status = if freed == 0 { "failed" } else { "cleared" };
        result(c, status, json!({"directories": dirs.len(), "freed_bytes": freed, "reason": failures.join("; ")}))
    }
}

#[cfg(test)]
#[path = "cleanup_ios_tests.rs"]
mod tests;
