//! `tooling_images` (#3673): Android system images by short name (`36`, `36/play`,
//! `37.0/google_apis_ps16k`; the ABI is always the host's), in one method with three actions.
//!
//! - **list**: the images the SDK has (short name, package, size, what uses them) and, when the
//!   working directory's project file (`simee.toml`) asks for images, which of those are there.
//! - **install**: each named image (or the project file's) through `tooling_install`'s path: its
//!   policy, free-space check and license gate.
//! - **remove**: a dry run, then the plan: it is `tooling_cleanup`'s plan limited to the named
//!   images, with its token and its checks. An image an AVD or a golden uses, a pin or the lock
//!   file names, or a device is running is refused, naming what holds it.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::android_image::ImageSpec;
use sim_core::android_project::{self, Project};

use super::cleanup::{self, CleanView};
use super::install::{self, InstallView};
use crate::params::{opt_bool, str_param};

/// `tooling_images`'s actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    List,
    Install,
    Remove,
}

/// `tooling_images`'s parameters.
#[derive(Clone, Debug)]
pub struct Options {
    pub action: Action,
    /// The images asked for: their short names as written and what they mean on this host.
    pub images: Vec<(String, ImageSpec)>,
    /// Whether `images` came from the project file rather than the call.
    pub from_project: bool,
    /// A dry run (remove: the default; install: off).
    pub dry_run: bool,
    pub plan_token: Option<String>,
    pub confirm: bool,
    params: Value,
}

/// The project file at or above the working directory and what it asks for. `Err` says why a
/// file that exists can't be read.
pub type Found = Result<Option<(PathBuf, Project)>, String>;

/// The nearest project file at or above `dir`.
pub fn project_in(dir: &Path) -> Found {
    let Some(file) = android_project::find_up(dir) else { return Ok(None) };
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let project = android_project::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Some((file, project)))
}

/// The nearest project file at or above the working directory.
pub fn project_here() -> Found {
    match std::env::current_dir() {
        Ok(dir) => project_in(&dir),
        Err(_) => Ok(None),
    }
}

pub fn options(p: &Value, abi: &str, project: &Found) -> Result<Options, String> {
    let action = match str_param(p, "action") {
        None | Some("list") => Action::List,
        Some("install") => Action::Install,
        Some("remove") => Action::Remove,
        Some(other) => return Err(format!("`action` is list, install or remove, not '{other}'")),
    };
    let mut names: Vec<String> = match p.get("images") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(|s| s.trim().to_owned()).ok_or("`images` is a list of short names such as 36 or 36/play"))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("`images` is a list of short names such as 36 or 36/play".into()),
    };
    let mut from_project = false;
    if names.is_empty() && action == Action::Install {
        match project {
            Ok(Some((_, pr))) if !pr.images.is_empty() => {
                names.clone_from(&pr.images);
                from_project = true;
            }
            Err(e) => return Err(format!("`images` is empty and the project file doesn't read: {e}")),
            _ => return Err("`images` names what to install (36, 36/play, ...); there is no project file asking for any".into()),
        }
    }
    if names.is_empty() && action == Action::Remove {
        return Err("`images` names what to remove (36, 36/play, ...)".into());
    }
    let images = names.into_iter().map(|n| android_project::resolve_short(&n, abi).map(|spec| (n, spec))).collect::<Result<Vec<_>, _>>()?;
    let dry_run = opt_bool(p, "dry_run")?.unwrap_or(action == Action::Remove);
    Ok(Options {
        action,
        images,
        from_project,
        dry_run,
        plan_token: str_param(p, "plan_token").map(str::to_owned),
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        params: p.clone(),
    })
}

/// Whether a call changes the SDK: an install that isn't a dry run, or a remove that runs a plan.
/// (The MCP safety class and the call's effect read it.)
pub fn changes(p: &Value) -> bool {
    let dry = p.get("dry_run").and_then(Value::as_bool);
    match str_param(p, "action") {
        Some("install") => dry != Some(true),
        Some("remove") => dry == Some(false),
        _ => false,
    }
}

/// A call that downloads: `install` (so the CLI and the task machinery treat it as long).
pub fn installs(p: &Value) -> bool {
    str_param(p, "action") == Some("install")
}

fn envelope(action: &str) -> Value {
    json!({"platform": "android", "method": "tooling_images", "action": action})
}

/// The image's short name and parts for an SDK package id, when it is a system image.
fn parts(package: &str, abi: &str) -> Option<(String, ImageSpec)> {
    let spec = sim_core::android_image::resolve_spec(package, abi).ok().filter(|s| s.package() == package)?;
    Some((android_project::short_name(&spec), spec))
}

/// `list`: the images in `inventory` (`tooling_inventory`'s answer) and what the project asks for.
pub fn list(inventory: &Value, abi: &str, project: &Found) -> Value {
    let mut have: Vec<String> = Vec::new();
    let images: Vec<Value> = inventory["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["kind"] == "system_image")
        .map(|i| {
            let package = cleanup::text(i, "id");
            have.push(package.to_owned());
            let used_by: Vec<String> = i["referenced_by"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| format!("{} {}", cleanup::text(r, "kind").replace('_', " "), cleanup::text(r, "id")))
                .chain(i["in_use_by"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned))
                .collect();
            let (name, spec) = parts(package, abi).map_or((Value::Null, None), |(n, s)| (json!(n), Some(s)));
            json!({
                "name": name, "package": package, "api": spec.as_ref().map(|s| &s.api), "tag": spec.as_ref().map(|s| &s.tag),
                "abi": spec.as_ref().map(|s| &s.abi), "revision": i["revision"], "bytes": i["bytes"], "path": i["path"],
                "in_use": i["in_use"], "used_by": used_by,
            })
        })
        .collect();
    let mut out = envelope("list");
    out["abi"] = json!(abi);
    out["images"] = json!(images);
    match project {
        Ok(Some((file, pr))) => {
            let wanted: Vec<Value> = pr
                .images
                .iter()
                .map(|n| match android_project::resolve_short(n, abi) {
                    Ok(spec) => json!({"name": n, "package": spec.package(), "installed": have.contains(&spec.package())}),
                    Err(e) => json!({"name": n, "error": e}),
                })
                .collect();
            out["project"] = json!({"file": file, "images": wanted});
        }
        Ok(None) => {}
        Err(e) => out["project_error"] = json!(e),
    }
    out
}

/// `install`: each image through `tooling_install`'s path, one after another.
pub fn install(h: &InstallView, o: &Options) -> Result<Value, String> {
    let mut results = Vec::new();
    let mut policy_note = None;
    for (name, spec) in &o.images {
        let mut p = o.params.clone();
        for key in ["action", "images", "plan_token"] {
            p.as_object_mut().map(|m| m.remove(key));
        }
        p["items"] = json!([install::IMAGE]);
        p["api"] = json!(spec.api);
        p["tag"] = json!(spec.tag);
        p["abi"] = json!(spec.abi);
        p["dry_run"] = json!(o.dry_run);
        let io = install::options(&p)?;
        let mut out = install::run(h, &io)?;
        policy_note = policy_note.or_else(|| out["policy_note"].as_str().map(str::to_owned));
        for r in out["results"].as_array_mut().into_iter().flatten() {
            r["image"] = json!(name);
            r["id"] = json!(spec.package());
            results.push(r.take());
        }
    }
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let mut out = envelope("install");
    out["dry_run"] = json!(o.dry_run);
    out["from_project"] = json!(o.from_project);
    out["done"] = json!(count("installed"));
    out["needs_confirmation"] = json!(count("needs_confirmation") > 0);
    out["needs_license"] = json!(count("needs_license") > 0);
    if count("needs_confirmation") > 0 {
        out["note"] =
            json!("nothing was installed for the images that need confirmation: ask a person, then repeat the call with `confirm: true`");
    }
    if count("needs_license") > 0 {
        out["license_note"] = json!(
            "nothing was downloaded for the images that need a license: read it at the URL each names, then repeat the call with \
             `accept_android_sdk_license: true` (or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 where simee runs)"
        );
    }
    if let Some(n) = policy_note {
        out["policy_note"] = json!(n);
    }
    out["results"] = json!(results);
    Ok(out)
}

/// What a `remove` plan token binds besides cleanup's plan: the images the dry run named (FNV-1a
/// of their sorted packages), so a token reviewed for one set of images can't remove another.
fn binding(images: &[(String, ImageSpec)]) -> String {
    let mut packages: Vec<String> = images.iter().map(|(_, s)| s.package()).collect();
    packages.sort();
    packages.dedup();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in packages.join("\n").bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// `remove`: `tooling_cleanup`'s plan limited to the named images. The dry run says per image
/// whether it would go (`would_remove`), isn't there (`not_installed`) or is `refused` with why
/// (naming the AVDs and goldens that use it); the run takes the dry run's `plan_token` and runs
/// the cleanup candidates of the images that would go.
pub fn remove(v: &CleanView, o: &Options) -> Result<Value, String> {
    let plan_opts = cleanup::Options { dry_run: true, ..Default::default() };
    let plan = cleanup::cleanup(v, &plan_opts)?;
    let mut results: Vec<Value> = Vec::new();
    let mut go: Vec<String> = Vec::new();
    for (name, spec) in &o.images {
        let package = spec.package();
        let row = |status: &str, extra: Value| {
            let mut r = json!({"image": name, "id": package, "status": status});
            if let (Some(m), Some(e)) = (r.as_object_mut(), extra.as_object()) {
                m.extend(e.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            r
        };
        let candidate = plan["candidates"].as_array().into_iter().flatten().find(|c| c["kind"] == "system_image" && c["id"] == package);
        let kept = plan["kept"].as_array().into_iter().flatten().find(|k| k["kind"] == "system_image" && k["id"] == package);
        results.push(match (candidate, kept) {
            (Some(c), _) => {
                go.push(package.clone());
                row("would_remove", json!({"path": c["path"], "bytes": c["bytes"], "reason": c["reason"]}))
            }
            (None, Some(k)) => row("refused", json!({"path": k["path"], "reason": k["why"]})),
            (None, None) => row("not_installed", json!({"reason": format!("{package} isn't in the SDK")})),
        });
    }
    let mut out = envelope("remove");
    out["dry_run"] = json!(o.dry_run);
    out["executed"] = json!(false);
    let bound = binding(&o.images);
    out["plan_token"] = json!(format!("{}.{bound}", plan["plan_token"].as_str().unwrap_or("")));
    if let Some(n) = plan.get("policy_note") {
        out["policy_note"] = n.clone();
    }
    let count = |rs: &[Value], s: &str| rs.iter().filter(|r| r["status"] == s).count();
    if o.dry_run {
        out["done"] = json!(0);
        out["needs_confirmation"] = json!(false);
        out["next"] = json!(if go.is_empty() {
            "nothing to remove".to_owned()
        } else {
            format!(
                "repeat with `dry_run: false` and `plan_token: \"{}\"` to remove what `would_remove`",
                out["plan_token"].as_str().unwrap_or("")
            )
        });
        out["results"] = json!(results);
        return Ok(out);
    }
    let Some(token) = o.plan_token.as_deref() else {
        return Err("tooling_images remove deletes only a plan that was reviewed: call it with `dry_run: true` (the default) first, then repeat with `dry_run: false` and the `plan_token` it returned".into());
    };
    // A plan that changed, or that was reviewed for other images: nothing runs, the fresh plan comes back.
    let replanned = |mut out: Value, results: &[Value], why: &str| {
        out["status"] = json!("replanned");
        out["note"] = json!(format!("{why}: nothing was changed. Review this plan, then repeat with its `plan_token`"));
        out["done"] = json!(0);
        out["needs_confirmation"] = json!(false);
        out["results"] = json!(results);
        Ok(out)
    };
    let cleanup_token = match token.rsplit_once('.') {
        Some((t, b)) if b == bound => t,
        _ => return replanned(out, &results, "that token wasn't reviewed for these images"),
    };
    if let Some(reviewed) = cleanup::load_plan(v.host.state, cleanup_token, &plan_opts.canonical())
        && go.iter().any(|g| !reviewed.iter().any(|c| c.kind == "system_image" && c.id == *g))
    {
        return replanned(out, &results, "an image the reviewed plan didn't offer can go now");
    }
    if go.is_empty() {
        out["done"] = json!(0);
        out["needs_confirmation"] = json!(false);
        out["note"] = json!("none of the images can be removed: nothing was changed");
        out["results"] = json!(results);
        return Ok(out);
    }
    let run_opts = cleanup::Options {
        dry_run: false,
        plan_token: Some(cleanup_token.to_owned()),
        only: Some(go),
        confirm: o.confirm,
        ..Default::default()
    };
    let ran = cleanup::cleanup(v, &run_opts)?;
    if ran["status"] == "replanned" {
        return replanned(out, &results, "that plan isn't known any more");
    }
    for r in &mut results {
        if r["status"] != "would_remove" {
            continue;
        }
        let ran_row = ran["results"].as_array().into_iter().flatten().find(|x| x["id"] == r["id"]);
        match ran_row {
            Some(x) => {
                r["status"] = x["status"].clone();
                for k in ["reason", "freed_bytes"] {
                    if !x[k].is_null() {
                        r[k] = x[k].clone();
                    }
                }
            }
            None => r["status"] = json!("skipped"),
        }
    }
    out["executed"] = json!(true);
    out["plan_token"] = json!(token);
    out["done"] = json!(count(&results, "deleted"));
    out["freed_bytes"] = ran["freed_bytes"].clone();
    out["needs_confirmation"] = ran["needs_confirmation"].clone();
    if let Some(n) = ran.get("note") {
        out["note"] = n.clone();
    }
    out["results"] = json!(results);
    Ok(out)
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
