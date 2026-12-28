//! `tooling_policy` and `tooling_pin` (#863): the approval policy, the lock file and the pins that
//! the later `tooling_stage`, `apply`, `rollback` and `cleanup` consult. The rules are
//! `sim_core::tooling_policy`'s; this keeps their files and reports them.
//!
//! `<state dir>/tooling.json` holds `{"policy": {download, apply, delete, window}, "pins": [id],
//! "lock": path}`; the lock file defaults to `<state dir>/tooling/simee-tooling.lock`
//! (`sim_core::tooling_policy::Lock`). A state file that doesn't parse is reported and never
//! overwritten: until it is fixed, every class asks. Writes go under `tooling/tooling.lock`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::tooling_policy::{Class, Lock, Mode, Pins, Policy, Window};

use crate::params::{opt_bool, str_param};

/// Under the state directory.
pub const FILE: &str = "tooling.json";
/// Under `<state dir>/tooling/`.
pub const LOCK_FILE: &str = "simee-tooling.lock";
const WRITE_LOCK: &str = "tooling.lock";
/// The pin and lock id of simee's renderer: each revision's inventory id (`emulator;37.3.10`)
/// changes with every update, so the package is named, not the revision.
pub const RENDERER_ID: &str = "simee-renderer";

/// The installed, managed packages as `(id, revision)`: the ids pins and the lock use.
pub type Installed = Vec<(String, Option<String>)>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub pins: Pins,
    /// An absolute path; `None`: [`default_lock`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<PathBuf>,
}

pub fn default_lock(state_dir: &Path) -> PathBuf {
    state_dir.join(super::registry::DIR).join(LOCK_FILE)
}

impl State {
    pub fn lock_path(&self, state_dir: &Path) -> PathBuf {
        self.lock.clone().unwrap_or_else(|| default_lock(state_dir))
    }
}

/// The state under `state_dir`: the defaults (everything asks) when there is no file, an error
/// naming the problem when it can't be read.
pub fn read_state(state_dir: &Path) -> Result<State, String> {
    let path = state_dir.join(FILE);
    match std::fs::read(&path) {
        Ok(b) => {
            serde_json::from_slice(&b).map_err(|e| format!("{} doesn't parse ({e}); every class asks until it is fixed", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(format!("{} can't be read ({e}); every class asks until it is fixed", path.display())),
    }
}

/// The lock at `path`: `Ok(None)` when there is no file, an error when it doesn't read or check.
pub fn read_lock(path: &Path) -> Result<Option<Lock>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Lock::parse(&t).map(Some).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} can't be read ({e})", path.display())),
    }
}

/// Replaces `path` with `body` through a temporary file in the same directory.
pub(super) fn write_atomic(path: &Path, body: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.{}", path.file_name().map_or_else(|| "tooling".into(), |n| n.to_string_lossy()), std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Writes `path` only if nothing is there, at the moment it is created: the content goes to a
/// temporary file, which is hard-linked to `path` (that fails if `path` exists, as a rename
/// wouldn't), so a lock written by someone else in between is never replaced.
fn write_new(path: &Path, body: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp =
        dir.join(format!(".{}.new.{}", path.file_name().map_or_else(|| "tooling".into(), |n| n.to_string_lossy()), std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    linked.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!(
            "{} exists: a lock is a record of what the hosts agreed on, so it is never overwritten; move it away to write a new one",
            path.display()
        ),
        _ => format!("{}: {e}", path.display()),
    })
}

/// Runs `f` on the state read under the write lock; what it returns is saved when `Some`.
fn update<T>(state_dir: &Path, f: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
    let dir = state_dir.join(super::registry::DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let guard = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(WRITE_LOCK))
        .map_err(|e| format!("{}: {e}", dir.join(WRITE_LOCK).display()))?;
    guard.lock().map_err(|e| format!("tooling state lock: {e}"))?;
    // A state that doesn't read is never replaced: the person fixes or removes it.
    let mut state = read_state(state_dir)?;
    let before = state.clone();
    let out = f(&mut state)?;
    if state != before {
        let body = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic(&state_dir.join(FILE), &body)?;
    }
    Ok(out)
}

/// Whether the inventory's renderer item is the one boots use: loaded itself, or under simee's own
/// renderer, which is laid over it and loads by default on Linux.
pub fn renderer_in_force(item: &Value) -> bool {
    item["loaded"] == true || item["under_fork"] == true
}

/// The ids `tooling_pin` and the lock accept from an inventory: system images, platform-tools and
/// simee's renderer (once, by its package). The SDK's own `emulator` isn't managed.
pub fn installed_from(inventory: &Value) -> Installed {
    let mut out: Installed = Vec::new();
    for i in inventory["items"].as_array().into_iter().flatten() {
        let (Some(kind), Some(id)) = (i["kind"].as_str(), i["id"].as_str()) else { continue };
        let revision = i["revision"].as_str().map(str::to_owned);
        match kind {
            "system_image" | "platform_tools" => out.push((id.to_owned(), revision)),
            // The revision emu loads, when one is.
            "renderer" if renderer_in_force(i) => out.push((RENDERER_ID.to_owned(), revision)),
            "renderer" if !out.iter().any(|(id, _)| id == RENDERER_ID) => out.push((RENDERER_ID.to_owned(), None)),
            _ => {}
        }
    }
    // A later loaded renderer replaces the placeholder an earlier unloaded one left.
    let mut seen = std::collections::BTreeSet::new();
    out.sort_by_key(|(id, rev)| (id.clone(), rev.is_none()));
    out.retain(|(id, _)| seen.insert(id.clone()));
    out
}

/// What `tooling_policy` was asked to change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetArgs {
    pub modes: Vec<(Class, Mode)>,
    /// `Some(None)` clears the window.
    pub window: Option<Option<String>>,
    pub lock: Option<PathBuf>,
    pub snapshot_lock: bool,
}

impl SetArgs {
    pub fn is_empty(&self) -> bool {
        *self == SetArgs::default()
    }
}

/// `tooling_policy`'s parameters, checked.
pub fn parse_set(p: &Value) -> Result<SetArgs, String> {
    let mut out = SetArgs::default();
    for class in Class::ALL {
        match p.get(class.name()) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => out.modes.push((class, Mode::parse(s).map_err(|e| format!("{}: {e}", class.name()))?)),
            Some(_) => return Err(format!("`{}` is one of {}", class.name(), Mode::NAMES.join(", "))),
        }
    }
    match p.get("window") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() || s == "none" => out.window = Some(None),
        Some(Value::String(s)) => {
            Window::parse(s)?;
            out.window = Some(Some(s.clone()));
        }
        Some(_) => return Err("`window` is HH:MM-HH:MM, or `none` to clear it".into()),
    }
    if let Some(path) = str_param(p, "lock") {
        // A relative path would mean the server's working directory, not the caller's.
        if !Path::new(path).is_absolute() {
            return Err(format!("lock path '{path}' must be absolute: a relative one would resolve against the server's directory"));
        }
        out.lock = Some(PathBuf::from(path));
    }
    out.snapshot_lock = opt_bool(p, "snapshot_lock")?.unwrap_or(false);
    Ok(out)
}

/// `tooling_policy`: applies `args` (when any) and reports the policy, the lock and its drift
/// from `installed`.
pub fn policy(state_dir: &Path, installed: &Installed, args: &SetArgs) -> Result<Value, String> {
    let mut notes: Vec<String> = Vec::new();
    if !args.is_empty() {
        update(state_dir, |state| {
            if let Some(path) = &args.lock {
                match read_lock(path)? {
                    Some(_) => state.lock = Some(path.clone()),
                    None if args.snapshot_lock => state.lock = Some(path.clone()),
                    None => {
                        return Err(format!(
                            "{} doesn't exist: write it with `snapshot_lock: true`, or name a lock file that does",
                            path.display()
                        ));
                    }
                }
            }
            if args.snapshot_lock {
                let path = state.lock_path(state_dir);
                let lock = Lock::from_installed(installed)?;
                write_new(&path, &serde_json::to_vec_pretty(&lock).map_err(|e| e.to_string())?)?;
                notes.push(format!("wrote {} ({} packages, as installed now)", path.display(), lock.packages.len()));
            }
            for (class, mode) in &args.modes {
                state.policy.set(*class, *mode);
            }
            if let Some(w) = &args.window {
                state.policy.window.clone_from(w);
            }
            Ok(())
        })?;
    }
    let mut out = report(state_dir, installed);
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    Ok(out)
}

/// The policy, what each class does now, the lock and its drift, the pins.
pub fn report(state_dir: &Path, installed: &Installed) -> Value {
    let (state, state_err) = match read_state(state_dir) {
        Ok(s) => (s, None),
        Err(e) => (State::default(), Some(e)),
    };
    let path = state.lock_path(state_dir);
    let (lock, lock_err) = match read_lock(&path) {
        Ok(l) => (l, None),
        Err(e) => (None, Some(e)),
    };
    let usable = lock.is_some() && state_err.is_none();
    // `auto` is only as good as its lock: without one a class asks.
    let effective: serde_json::Map<String, Value> = Class::ALL
        .iter()
        .map(|c| {
            let mode = match state.policy.mode(*c) {
                Mode::Auto if !usable => Mode::Ask,
                m => m,
            };
            (c.name().to_owned(), json!(mode.name()))
        })
        .collect();
    let mut out = json!({
        "policy": {
            "download": state.policy.download.name(),
            "apply": state.policy.apply.name(),
            "delete": state.policy.delete.name(),
            "window": state.policy.window,
        },
        "effective": effective,
        "lock": {
            "path": path,
            "exists": lock.is_some() || lock_err.is_some(),
            "packages": lock.as_ref().map(|l| l.packages.len()),
        },
        "pins": state.pins,
        "state_file": state_dir.join(FILE),
    });
    if let Some(e) = lock_err {
        out["lock"]["error"] = json!(e);
    }
    if let Some(l) = &lock {
        out["lock"]["drift"] = json!(l.drift(installed));
    }
    if let Some(e) = state_err {
        out["state_error"] = json!(e);
    }
    if state.policy.any_auto() && !usable {
        out["note"] = json!("`auto` needs a lock file that names the exact revisions: until one reads, those classes ask");
    }
    if state.policy.window.is_some() && state.policy.window().is_none() {
        out["window_error"] = json!("the stored window doesn't parse, so there is no window");
    }
    out
}

/// `tooling_pin`: pins or unpins `item`; without one, lists the pins.
///
/// An iOS simulator runtime is pinned by its build, `<os>:<build>` (`tvos:24K122`), the id
/// `tooling_stage` and `tooling_apply` check and `tooling_cleanup {platform: ios}` checks beside
/// the runtime's identifier. Installed or not: pinned before a download, it isn't staged.
pub fn pin(state_dir: &Path, installed: &Installed, item: Option<&str>, unpin: bool) -> Result<Value, String> {
    let Some(item) = item else {
        let state = read_state(state_dir)?;
        return Ok(json!({"pins": state.pins}));
    };
    let ios = sim_apple_tooling::apple_tooling::stage::parse_item(item).ok().map(|i| i.id());
    let item = ios.as_deref().unwrap_or(item.trim());
    let changed = update(state_dir, |state| {
        if unpin {
            return Ok(state.pins.unpin(item));
        }
        if ios.is_some() {
            return Ok(state.pins.pin(item));
        }
        if item == "emulator" {
            return Err("the SDK's own `emulator` package isn't managed by simee (sdkmanager owns it): there is nothing to pin".into());
        }
        if !installed.iter().any(|(id, _)| id == item) {
            let known: Vec<&str> = installed.iter().map(|(id, _)| id.as_str()).collect();
            return Err(format!(
                "'{item}' isn't an installed package simee manages: one of {}, or an iOS runtime build as `<os>:<build>` (`<os>` is ios, tvos, watchos or visionos; `tooling_inventory` with `platform: ios` lists the installed runtimes' builds)",
                known.join(", ")
            ));
        }
        Ok(state.pins.pin(item))
    })?;
    let state = read_state(state_dir)?;
    Ok(json!({"item": item, "pinned": !unpin, "changed": changed, "pins": state.pins}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> sim_core::scratch::Scratch {
        let d = sim_core::scratch::Scratch::new(&format!("simee-tooling-policy-{name}"));
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    const IMG: &str = "system-images;android-36;google_apis;arm64-v8a";

    fn installed() -> Installed {
        vec![(IMG.into(), Some("6".into())), ("platform-tools".into(), Some("37.0.3".into())), (RENDERER_ID.into(), Some("37.3.10".into()))]
    }

    fn set(p: Value) -> SetArgs {
        parse_set(&p).expect("args")
    }

    #[test]
    fn the_default_is_everything_asks() {
        let d = tmp("default");
        let r = report(&d, &installed());
        assert_eq!(r["policy"], json!({"download": "ask", "apply": "ask", "delete": "ask", "window": null}));
        assert_eq!(
            r["effective"],
            r["policy"].as_object().map(|p| json!({"download": p["download"], "apply": p["apply"], "delete": p["delete"]})).expect("p")
        );
        assert_eq!(r["lock"]["exists"], false);
        assert_eq!(r["pins"], json!([]));
        assert!(!d.join(FILE).exists(), "reading writes nothing");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn auto_without_a_lock_is_set_but_asks() {
        let d = tmp("nolock");
        let r = policy(&d, &installed(), &set(json!({"download": "auto", "apply": "never"}))).expect("set");
        assert_eq!(r["policy"]["download"], "auto");
        assert_eq!(r["effective"], json!({"download": "ask", "apply": "never", "delete": "ask"}));
        assert!(r["note"].as_str().expect("note").contains("lock file"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_snapshot_lock_makes_auto_effective_and_never_overwrites() {
        let d = tmp("snap");
        let r = policy(&d, &installed(), &set(json!({"download": "auto", "snapshot_lock": true}))).expect("snapshot");
        assert_eq!(r["effective"]["download"], "auto");
        assert_eq!(r["lock"]["packages"], 3);
        assert_eq!(r["lock"]["drift"], json!([]));
        let text = std::fs::read_to_string(default_lock(&d)).expect("lock file");
        assert_eq!(Lock::parse(&text).expect("lock").get(IMG).map(|l| l.revision.as_str()), Some("6"));
        let e = policy(&d, &installed(), &set(json!({"snapshot_lock": true}))).expect_err("exists");
        assert!(e.contains("never overwritten"), "{e}");
        assert_eq!(std::fs::read_to_string(default_lock(&d)).expect("kept"), text);
        // The platform-tools moved on: the lock reports drift and says what.
        let newer: Installed = vec![(IMG.into(), Some("7".into())), (RENDERER_ID.into(), Some("37.3.10".into()))];
        let r = report(&d, &newer);
        assert_eq!(
            r["lock"]["drift"],
            json!([
                {"id": "platform-tools", "locked": "37.0.3", "installed": null, "kind": "missing"},
                {"id": IMG, "locked": "6", "installed": "7", "kind": "different"},
            ])
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_lock_that_appears_during_the_write_is_not_replaced() {
        let d = tmp("race");
        let path = d.join("tooling").join(LOCK_FILE);
        write_new(&path, b"first").expect("new");
        let e = write_new(&path, b"second").expect_err("exists");
        assert!(e.contains("never overwritten"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).expect("kept"), "first");
        let left: Vec<_> = std::fs::read_dir(d.join("tooling")).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "no temporary file is left: {left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_broken_lock_is_reported_and_auto_asks() {
        let d = tmp("badlock");
        policy(&d, &installed(), &set(json!({"apply": "auto"}))).expect("set");
        std::fs::create_dir_all(d.join("tooling")).expect("dir");
        std::fs::write(default_lock(&d), r#"{"version":1,"packages":[{"id":"a","revision":"latest"}]}"#).expect("write");
        let r = report(&d, &installed());
        assert!(r["lock"]["error"].as_str().expect("error").contains("isn't exact"), "{r}");
        assert_eq!(r["effective"]["apply"], "ask");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_state_file_that_doesnt_parse_is_kept_and_everything_asks() {
        let d = tmp("badstate");
        std::fs::write(d.join(FILE), "{nope").expect("write");
        let r = report(&d, &installed());
        assert!(r["state_error"].as_str().expect("err").contains("doesn't parse"));
        assert_eq!(r["effective"], json!({"download": "ask", "apply": "ask", "delete": "ask"}));
        let e = policy(&d, &installed(), &set(json!({"delete": "never"}))).expect_err("refused");
        assert!(e.contains("doesn't parse"), "{e}");
        assert_eq!(std::fs::read_to_string(d.join(FILE)).expect("untouched"), "{nope");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parameters_are_checked() {
        for (p, want) in [
            (json!({"download": "always"}), "ask, auto, never"),
            (json!({"apply": 3}), "`apply` is one of"),
            (json!({"window": "9-5"}), "isn't HH:MM"),
            (json!({"window": 5}), "HH:MM-HH:MM"),
            (json!({"lock": "farm.lock"}), "must be absolute"),
        ] {
            let e = parse_set(&p).expect_err(&p.to_string());
            assert!(e.contains(want), "{p}: {e}");
        }
        assert!(parse_set(&json!({})).expect("empty").is_empty());
        assert_eq!(set(json!({"window": "none"})).window, Some(None));
    }

    #[test]
    fn a_window_is_stored_and_cleared() {
        let d = tmp("window");
        let r = policy(&d, &installed(), &set(json!({"window": "02:00-04:30"}))).expect("set");
        assert_eq!(r["policy"]["window"], "02:00-04:30");
        let r = policy(&d, &installed(), &set(json!({"window": "none"}))).expect("clear");
        assert_eq!(r["policy"]["window"], Value::Null);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn naming_a_lock_file_checks_it() {
        let d = tmp("named");
        let mine = d.join("farm.lock");
        let e = policy(&d, &installed(), &set(json!({"lock": mine.to_str()}))).expect_err("missing");
        assert!(e.contains("doesn't exist"), "{e}");
        std::fs::write(&mine, r#"{"version":1,"packages":[{"id":"platform-tools","revision":"37.0.3"}]}"#).expect("write");
        let r = policy(&d, &installed(), &set(json!({"lock": mine.to_str(), "download": "auto"}))).expect("named");
        assert_eq!(r["lock"]["path"], json!(mine));
        assert_eq!(r["effective"]["download"], "auto");
        std::fs::write(&mine, "junk").expect("break");
        let e = policy(&d, &installed(), &set(json!({"lock": mine.to_str()}))).expect_err("bad");
        assert!(e.contains("doesn't parse"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pins_are_added_listed_and_removed() {
        let d = tmp("pins");
        assert_eq!(pin(&d, &installed(), None, false).expect("list"), json!({"pins": []}));
        let r = pin(&d, &installed(), Some(IMG), false).expect("pin");
        assert_eq!((r["pinned"].clone(), r["changed"].clone()), (json!(true), json!(true)));
        assert_eq!(pin(&d, &installed(), Some(IMG), false).expect("again")["changed"], false);
        assert_eq!(report(&d, &installed())["pins"], json!([IMG]));
        assert!(pin(&d, &installed(), Some("system-images;android-1;x;y"), false).expect_err("unknown").contains("isn't an installed"));
        assert!(pin(&d, &installed(), Some("emulator"), false).expect_err("sdk emulator").contains("isn't managed"));
        // An iOS runtime build, installed or not, by the id stage and apply check.
        let r = pin(&d, &installed(), Some(" tvOS:24K122 "), false).expect("ios pin");
        assert_eq!((r["item"].clone(), r["changed"].clone()), (json!("tvos:24K122"), json!(true)));
        assert!(pin(&d, &installed(), Some("tvos:x"), false).expect_err("not a build").contains("<os>:<build>"));
        let e = pin(&d, &installed(), Some("tvos:x"), false).expect_err("not a build");
        assert!(!e.contains("24K122") && e.contains("tooling_inventory"), "no example that may not be installed; says where to look: {e}");
        assert_eq!(pin(&d, &Vec::new(), Some("tvos:24K122"), true).expect("ios unpin")["changed"], true);
        // Unpinning what's gone from disk still works.
        let r = pin(&d, &Vec::new(), Some(IMG), true).expect("unpin");
        assert_eq!((r["pinned"].clone(), r["changed"].clone(), r["pins"].clone()), (json!(false), json!(true), json!([])));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn installed_packages_come_from_the_inventory() {
        let inv = json!({"items": [
            {"kind": "system_image", "id": IMG, "revision": "6"},
            {"kind": "renderer", "id": "emulator;37.2.0", "revision": "37.2.0", "loaded": false},
            {"kind": "renderer", "id": "emulator;37.3.10", "revision": "37.3.10", "loaded": true},
            {"kind": "sdk_emulator", "id": "emulator", "revision": "37.2.13"},
            {"kind": "platform_tools", "id": "platform-tools", "revision": "37.0.3"},
            {"kind": "avd", "id": "pixel"},
        ]});
        let mut want = installed();
        want.sort();
        assert_eq!(installed_from(&inv), want);
        let mut under = inv;
        under["items"][2]["loaded"] = json!(false);
        under["items"][2]["under_fork"] = json!(true);
        assert_eq!(installed_from(&under), want, "simee's renderer laid over it");
    }
}
