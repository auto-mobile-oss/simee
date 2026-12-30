//! `tooling_xcode` (#866): simee's own Xcode selection. A pin is one developer directory saved in
//! `<state dir>/xcode-pin`; `sim_apple_tooling::xcode_host::resolve` prefers it to the `xcode-select` link
//! and exports it as `DEVELOPER_DIR` to every child, so simee and what it runs use that Xcode
//! while `xcode-select` (and anything else on the host) is untouched. No sudo. The choice itself
//! is `sim_apple_tooling::xcode`'s.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};
use sim_apple_tooling::apple_setup::{self, Request};
use sim_apple_tooling::xcode_host;
use sim_apple_tooling::xcode_releases::{self, Origin, Release};
use sim_apple_tooling::xcode_remove::{self, Facts, Installed};
use sim_apple_tooling::{project_pins, project_xcode, xcode_version};

use super::xcode_get;
use super::xcode_install::{self, Install};
use crate::params::{opt_bool, opt_u64, str_param};

/// `developer_dir` and `unpin`; naming both is refused.
pub(crate) fn options(p: &Value) -> Result<(Option<&str>, bool), String> {
    let unpin = opt_bool(p, "unpin")?.unwrap_or(false);
    let dir = str_param(p, "developer_dir");
    if unpin && dir.is_some() {
        return Err("`developer_dir` pins and `unpin` releases the pin: give one".into());
    }
    Ok((dir, unpin))
}

/// `prepare: "plan"` (#6016): the Xcode release to prepare (`version`; else the one simee uses) and
/// whether to `select` it. `None`: the call doesn't ask for it.
pub(crate) fn prepare(p: &Value) -> Result<Option<Request>, String> {
    match str_param(p, "prepare") {
        None => return Ok(None),
        Some("plan") => {}
        Some(other) => {
            return Err(format!("`prepare` is `plan`, not '{other}': simee prints the privileged steps, an administrator runs them"));
        }
    }
    let others = ["action", "developer_dir"].iter().chain(xcode_install::ONLY);
    if let Some(k) = others.into_iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null() && v != &Value::Bool(false))) {
        return Err(format!("`prepare` doesn't take `{k}`: name the Xcode with `version`"));
    }
    if opt_bool(p, "unpin")?.unwrap_or(false) {
        return Err("`prepare` doesn't take `unpin`".into());
    }
    let xcode = str_param(p, "version").map(apple_setup::parse_xcode).transpose()?;
    Ok(Some(Request { xcode, select: opt_bool(p, "select")?.unwrap_or(false), ..Request::default() }))
}

/// What `action` asks for besides reading and pinning (#3662).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action<'a> {
    /// Installed Xcodes and the releases Apple has published.
    List { refresh: bool, prerelease: bool, limit: usize },
    /// Move an installed Xcode to the Trash: named by `version` or by `developer_dir`.
    Remove { version: Option<&'a str>, developer_dir: Option<&'a str>, dry_run: bool },
    /// Install a release from a `.xip` this host can read, or get or download it first.
    Install(Box<Install>),
}

/// The `action` a call names, or `None` for the read-and-pin call. `list` and `remove` take no
/// `unpin`; `remove` names its Xcode with `version` or `developer_dir`, never both and never
/// neither. What only an install takes is refused elsewhere, not ignored.
pub(crate) fn action(p: &Value) -> Result<Option<Action<'_>>, String> {
    let name = str_param(p, "action");
    if name != Some("install")
        && let Some(k) = xcode_install::ONLY.iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null() && v != &Value::Bool(false)))
    {
        return Err(format!("`{k}` is for `action: install`"));
    }
    let Some(name) = name else {
        return Ok(None);
    };
    if opt_bool(p, "unpin")?.unwrap_or(false) {
        return Err(format!("`unpin` is for the pin call: `action: {name}` doesn't take it"));
    }
    let (version, dir) = (str_param(p, "version"), str_param(p, "developer_dir"));
    match name {
        "list" => {
            if version.is_some() || dir.is_some() {
                return Err("`action: list` takes `refresh`, `prerelease` and `limit`, not `version` or `developer_dir`".into());
            }
            let limit = opt_u64(p, "limit").map_or(20, |n| usize::try_from(n).unwrap_or(usize::MAX));
            Ok(Some(Action::List {
                refresh: opt_bool(p, "refresh")?.unwrap_or(false),
                prerelease: opt_bool(p, "prerelease")?.unwrap_or(false),
                limit,
            }))
        }
        "remove" => match (version, dir) {
            (None, None) => Err("`action: remove` needs `version` (16.2) or `developer_dir` (the Xcode app) to say which Xcode".into()),
            (Some(_), Some(_)) => Err("name the Xcode with `version` or `developer_dir`, not both".into()),
            _ => Ok(Some(Action::Remove { version, developer_dir: dir, dry_run: opt_bool(p, "dry_run")?.unwrap_or(false) })),
        },
        "install" => xcode_install::options(p).map(|i| Some(Action::Install(Box::new(i)))),
        other => Err(format!("unknown `action` {other:?}: `list`, `install` or `remove` (omit it to read or pin)")),
    }
}

/// The file of the working directory's project that asks for an Xcode.
pub(super) fn project_here() -> Option<project_xcode::Wanted> {
    project_xcode::read_up(&std::env::current_dir().ok()?)
}

/// The digest the working directory's project has for the `.xip` of `version`.
pub(super) fn project_digest(version: sim_core::support::Version) -> project_xcode::Digest {
    std::env::current_dir().map_or(Ok(None), |dir| project_xcode::read_digest_up(&dir, version))
}

/// The file of the working directory's project with a digest that names no release.
pub(super) fn project_unnamed_digest() -> Option<PathBuf> {
    project_xcode::read_unnamed_digest_up(&std::env::current_dir().ok()?)
}

/// What the actions ask of the host, so a test answers them with fakes.
pub(crate) trait Host {
    fn installed(&self) -> Vec<Installed>;
    /// The Xcode in use and why.
    fn in_use(&self) -> Option<(String, String)>;
    /// The project's file, when it decides the Xcode in use.
    fn in_use_file(&self) -> Option<PathBuf>;
    /// The one in use outside the working directory's project, and why.
    fn in_use_elsewhere(&self) -> Option<(String, String)>;
    fn simee_pin(&self) -> Option<String>;
    fn xcode_version_file(&self) -> Option<xcode_version::FoundPin>;
    fn tooling_file(&self) -> Option<project_pins::FoundPins>;
    fn booted(&self) -> Vec<String>;
    fn service_apps(&self) -> Option<Vec<String>>;
    fn releases(&self, refresh: bool) -> Result<(Vec<Release>, Origin), String>;
    fn trash(&self, app: &Path) -> Result<PathBuf, String>;
    fn install(&self, i: &Install) -> Result<Value, String>;
}

/// This host: its filesystem, `simctl` and the process list, the state dir's cache and pin.
pub(crate) struct Real<'a> {
    pub state_dir: &'a Path,
}

impl Host for Real<'_> {
    fn installed(&self) -> Vec<Installed> {
        xcode_host::installed().into_iter().map(|c| Installed { dir: c.dir, version: c.version }).collect()
    }

    fn in_use(&self) -> Option<(String, String)> {
        xcode_host::resolve().chosen.ok().map(|c| (c.dir, c.reason))
    }

    fn in_use_file(&self) -> Option<PathBuf> {
        xcode_host::resolve().chosen.ok().filter(|c| c.source == sim_apple_tooling::xcode::Source::Project)?;
        project_here().map(|w| w.file)
    }

    fn in_use_elsewhere(&self) -> Option<(String, String)> {
        xcode_host::resolve_outside_projects().chosen.ok().map(|c| (c.dir, c.reason))
    }

    fn simee_pin(&self) -> Option<String> {
        xcode_host::read_pin(self.state_dir)
    }

    fn xcode_version_file(&self) -> Option<xcode_version::FoundPin> {
        std::env::current_dir().ok().and_then(|d| xcode_version::read_up(&d))
    }

    fn tooling_file(&self) -> Option<project_pins::FoundPins> {
        std::env::current_dir().ok().and_then(|d| project_pins::read_up(&d))
    }

    #[cfg(target_os = "macos")]
    fn booted(&self) -> Vec<String> {
        let out = xcode_host::xcrun().args(["simctl", "list", "devices", "-j"]).output();
        let text = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        text.and_then(|t| sim_apple_tooling::apple_tooling::parse_devices(&t).ok())
            .unwrap_or_default()
            .iter()
            .filter(|d| d.booted())
            .map(|d| format!("{} ({})", d.name, d.udid))
            .collect()
    }

    #[cfg(not(target_os = "macos"))]
    fn booted(&self) -> Vec<String> {
        Vec::new()
    }

    #[cfg(target_os = "macos")]
    fn service_apps(&self) -> Option<Vec<String>> {
        let out = std::process::Command::new("/bin/ps").args(["-axo", "command="]).output().ok().filter(|o| o.status.success())?;
        xcode_remove::service_apps(&String::from_utf8_lossy(&out.stdout))
    }

    #[cfg(not(target_os = "macos"))]
    fn service_apps(&self) -> Option<Vec<String>> {
        None
    }

    fn releases(&self, refresh: bool) -> Result<(Vec<Release>, Origin), String> {
        let path = xcode_releases::cache_path(self.state_dir);
        xcode_releases::load(
            SystemTime::now(),
            refresh,
            || {
                let text = std::fs::read_to_string(&path).ok()?;
                Some((text, std::fs::metadata(&path).ok()?.modified().ok()?))
            },
            xcode_releases::fetch,
            |text| {
                // Best effort: the list is good whether or not it could be kept.
                if std::fs::create_dir_all(self.state_dir).is_ok() {
                    std::fs::write(&path, text).ok();
                }
            },
        )
    }

    fn trash(&self, app: &Path) -> Result<PathBuf, String> {
        xcode_remove::trash(app)
    }

    fn install(&self, i: &Install) -> Result<Value, String> {
        let installed = self.installed();
        let mut i = xcode_install::pinned(i, &installed, project_digest(i.request.version))?;
        i.unnamed_digest = project_unnamed_digest();
        let i = &i;
        match &i.fetch {
            Some(fetch) => xcode_get::here(self.state_dir, installed, i, fetch),
            None => xcode_install::here(self.state_dir, &installed, i),
        }
    }
}

fn facts(host: &dyn Host) -> Facts {
    Facts {
        in_use: host.in_use(),
        in_use_file: host.in_use_file(),
        in_use_elsewhere: host.in_use_elsewhere(),
        simee_pin: host.simee_pin(),
        xcode_version_file: host.xcode_version_file(),
        tooling_file: host.tooling_file(),
        booted: host.booted(),
        service_apps: host.service_apps(),
    }
}

/// Runs `action`.
pub(crate) fn run(host: &dyn Host, action: &Action<'_>) -> Result<Value, String> {
    match action {
        Action::List { refresh, prerelease, limit } => Ok(list(host, *refresh, *prerelease, *limit)),
        Action::Remove { version, developer_dir, dry_run } => remove(host, *version, *developer_dir, *dry_run),
        Action::Install(i) => host.install(i),
    }
}

fn list(host: &dyn Host, refresh: bool, prerelease: bool, limit: usize) -> Value {
    let installed = host.installed();
    let facts = facts(host);
    let rows: Vec<Value> = installed
        .iter()
        .map(|i| {
            let blockers = xcode_remove::decide(i, &facts);
            json!({
                "dir": i.dir,
                "app": sim_core::support::xcode_app(&i.dir),
                "version": i.version.map(|v| v.to_string()),
                "in_use": blockers.iter().any(|b| b.why == xcode_remove::Why::InUse),
                "removable": blockers.is_empty(),
                "blocked_by": blockers.iter().map(|b| json!({"why": b.why.as_str(), "reason": b.reason})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut out = json!({"installed": rows, "source": xcode_releases::SOURCE_URL, "limit": limit});
    let notes = xcode_remove::unreadable_pins(&facts);
    if !notes.is_empty() {
        out["unreadable_pins"] = json!(notes);
    }
    match host.releases(refresh) {
        Ok((releases, origin)) => {
            let have = |r: &Release| installed.iter().any(|i| i.version == Some(r.version));
            let shown: Vec<Value> = releases
                .iter()
                .filter(|r| prerelease || r.channel.is_final())
                .take(limit)
                .map(|r| {
                    json!({
                        "name": r.name(), "version": r.version.to_string(), "build": r.build, "date": r.date,
                        "prerelease": !r.channel.is_final(), "requires_macos": r.requires, "download": r.download,
                        "installed": have(r),
                    })
                })
                .collect();
            out["available"] = json!(shown);
            out["origin"] = json!(origin.label());
        }
        Err(e) => out["available_error"] = json!(e),
    }
    out
}

fn remove(host: &dyn Host, version: Option<&str>, developer_dir: Option<&str>, dry_run: bool) -> Result<Value, String> {
    let installed = host.installed();
    let names =
        || installed.iter().map(|i| sim_core::support::xcode_app(&i.dir).unwrap_or(&i.dir).to_owned()).collect::<Vec<_>>().join(", ");
    let found: Vec<&Installed> = match (version, developer_dir) {
        (Some(v), _) => {
            let want = sim_core::support::Version::parse(v).ok_or_else(|| format!("'{v}' isn't a version like 16.2"))?;
            installed.iter().filter(|i| i.version == Some(want)).collect()
        }
        (None, Some(d)) => {
            let d = d.trim_end_matches('/');
            installed.iter().filter(|i| i.dir.trim_end_matches('/') == d || sim_core::support::xcode_app(&i.dir) == Some(d)).collect()
        }
        (None, None) => Vec::new(),
    };
    let target = match found.as_slice() {
        [one] => *one,
        [] => {
            return Err(format!(
                "no installed Xcode matches {}; installed: {}",
                version.or(developer_dir).unwrap_or("?"),
                if installed.is_empty() { "none".into() } else { names() }
            ));
        }
        many => {
            let apps = many.iter().map(|i| sim_core::support::xcode_app(&i.dir).unwrap_or(&i.dir)).collect::<Vec<_>>().join(", ");
            return Err(format!("{} Xcodes match ({apps}): name one with `developer_dir`", many.len()));
        }
    };
    let app = sim_core::support::xcode_app(&target.dir).ok_or_else(|| format!("{} isn't inside an Xcode app", target.dir))?;
    let refusals = xcode_remove::decide(target, &facts(host));
    if !refusals.is_empty() {
        let reasons = refusals.iter().map(|r| r.reason.as_str()).collect::<Vec<_>>().join("; ");
        return Err(format!("not removing {app}: {reasons}"));
    }
    if dry_run {
        return Ok(json!({"removed": false, "dry_run": true, "app": app, "version": target.version.map(|v| v.to_string())}));
    }
    let to = host.trash(Path::new(app))?;
    Ok(json!({"removed": true, "app": app, "version": target.version.map(|v| v.to_string()), "trashed_to": to}))
}

/// Reads the pin and the Xcode in use, or sets or clears the pin first.
pub fn xcode(state_dir: &Path, developer_dir: Option<&str>, unpin: bool) -> Result<Value, String> {
    let mut changed = None;
    if let Some(arg) = developer_dir {
        let target = xcode_host::pin_target(arg)?;
        let was = xcode_host::read_pin(state_dir);
        xcode_host::write_pin(state_dir, &target.dir).map_err(|e| format!("{}: {e}", xcode_host::pin_path(state_dir).display()))?;
        changed = Some(was.as_deref() != Some(target.dir.as_str()));
    } else if unpin {
        changed = Some(xcode_host::clear_pin(state_dir).map_err(|e| format!("{}: {e}", xcode_host::pin_path(state_dir).display()))?);
    }
    Ok(report(state_dir, changed))
}

fn report(state_dir: &Path, changed: Option<bool>) -> Value {
    let pin = xcode_host::read_pin(state_dir);
    // The pin as this call's `state_dir` has it; `resolve` reads the process's own.
    let resolution = xcode_host::resolve();
    let in_use = match &resolution.chosen {
        Ok(c) => json!({"dir": c.dir, "source": c.source.label(), "reason": c.reason}),
        Err(e) => json!({"error": e}),
    };
    let pin_state = pin.as_deref().map(|dir| {
        let c = xcode_host::candidate(dir, sim_apple_tooling::xcode::Source::Pinned);
        json!({"dir": dir, "exists": c.exists, "simulator_kit": c.simulator_kit, "version": c.version.map(|v| v.to_string())})
    });
    let mut out = json!({
        "pin": pin_state,
        "in_use": in_use,
        "state_file": xcode_host::pin_path(state_dir),
        "installed": xcode_host::installed().iter().map(|c| json!({
            "dir": c.dir, "version": c.version.map(|v| v.to_string()), "simulator_kit": c.simulator_kit,
        })).collect::<Vec<_>>(),
    });
    if let Some(changed) = changed {
        out["changed"] = json!(changed);
    }
    if std::env::var_os("DEVELOPER_DIR").is_some_and(|d| !d.is_empty()) && pin.is_some() {
        out["note"] = json!("DEVELOPER_DIR is set in this process and wins over the pin");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn scratch(tag: &str) -> sim_core::scratch::Scratch {
        let d = sim_core::scratch::Scratch::new(&format!("simee-tooling-xcode-{tag}"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn pin_and_unpin_together_are_refused_and_neither_only_reads() {
        assert!(options(&json!({"developer_dir": "/x", "unpin": true})).is_err());
        assert_eq!(options(&json!({})).unwrap(), (None, false));
        assert!(!crate::tooling::xcode_sets(&json!({})));
        assert!(!crate::tooling::xcode_sets(&json!({"unpin": false})));
        assert!(crate::tooling::xcode_sets(&json!({"unpin": true})));
        assert!(crate::tooling::xcode_sets(&json!({"developer_dir": "/x"})));
        // A list and a dry run only read; a remove moves an app.
        assert!(!crate::tooling::xcode_sets(&json!({"action": "list"})));
        assert!(!crate::tooling::xcode_sets(&json!({"action": "remove", "version": "16.2", "dry_run": true})));
        assert!(crate::tooling::xcode_sets(&json!({"action": "remove", "version": "16.2"})));
    }

    #[cfg(unix)]
    #[test]
    fn a_pin_is_saved_reported_and_released() {
        let root = scratch("pin");
        let state = root.join("state");
        let app = root.join("Xcode-26.6.app");
        let kit = app.join("Contents/SharedFrameworks/SimulatorKit.framework");
        std::fs::create_dir_all(app.join("Contents/Developer")).unwrap();
        std::fs::create_dir_all(&kit).unwrap();
        std::fs::write(kit.join("SimulatorKit"), b"").unwrap();
        let dev = format!("{}/Contents/Developer", app.display());

        assert_eq!(xcode(&state, None, false).unwrap()["pin"], Value::Null);
        // The app path is accepted and saved as its developer directory.
        let r = xcode(&state, Some(app.to_str().unwrap()), false).unwrap();
        assert_eq!(
            (r["changed"].clone(), r["pin"]["dir"].clone(), r["pin"]["simulator_kit"].clone()),
            (json!(true), json!(dev), json!(true))
        );
        assert_eq!(xcode_host::read_pin(&state).as_deref(), Some(dev.as_str()));
        assert_eq!(xcode(&state, Some(&dev), false).unwrap()["changed"], json!(false));
        let r = xcode(&state, None, true).unwrap();
        assert_eq!((r["changed"].clone(), r["pin"].clone()), (json!(true), Value::Null));
        assert_eq!(xcode(&state, None, true).unwrap()["changed"], json!(false));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_target_that_is_not_a_usable_xcode_is_refused_and_nothing_is_saved() {
        let root = scratch("refuse");
        let state = root.join("state");
        let err = xcode(&state, Some("/nonexistent/Xcode.app"), false).unwrap_err();
        assert!(err.contains("doesn't exist"), "{err}");
        assert!(xcode(&state, Some("relative/Xcode.app"), false).unwrap_err().contains("absolute"));
        assert_eq!(xcode_host::read_pin(&state), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    use std::cell::RefCell;

    use sim_core::support::Version;

    const APP: &str = "/Applications/Xcode-16.2.app";
    const NEW: &str = "/Applications/Xcode-27.2.app";

    /// A host with two Xcodes installed, 27.2 in use, and nothing else in the way.
    struct Fake {
        in_use: Option<(String, String)>,
        in_use_file: Option<PathBuf>,
        in_use_elsewhere: Option<(String, String)>,
        simee_pin: Option<String>,
        version_file: Option<&'static str>,
        booted: Vec<String>,
        service: Option<Vec<String>>,
        releases: Result<(Vec<Release>, Origin), String>,
        trashed: RefCell<Vec<PathBuf>>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                in_use: Some((format!("{NEW}/Contents/Developer"), "the newest installed Xcode".into())),
                in_use_file: None,
                in_use_elsewhere: None,
                simee_pin: None,
                version_file: None,
                booted: Vec::new(),
                service: Some(Vec::new()),
                releases: Ok((
                    sim_apple_tooling::xcode_releases::parse(include_str!("../../../sim-apple-tooling/testdata/xcodereleases.json"))
                        .unwrap(),
                    Origin::Cache,
                )),
                trashed: RefCell::new(Vec::new()),
            }
        }
    }

    impl Host for Fake {
        fn installed(&self) -> Vec<Installed> {
            vec![
                Installed { dir: format!("{APP}/Contents/Developer"), version: Some(Version::new(16, 2, 0)) },
                Installed { dir: format!("{NEW}/Contents/Developer"), version: Some(Version::new(27, 2, 0)) },
            ]
        }
        fn in_use(&self) -> Option<(String, String)> {
            self.in_use.clone()
        }
        fn in_use_file(&self) -> Option<PathBuf> {
            self.in_use_file.clone()
        }
        fn in_use_elsewhere(&self) -> Option<(String, String)> {
            self.in_use_elsewhere.clone()
        }
        fn simee_pin(&self) -> Option<String> {
            self.simee_pin.clone()
        }
        fn xcode_version_file(&self) -> Option<xcode_version::FoundPin> {
            self.version_file.and_then(|t| xcode_version::find(Path::new("/proj"), |_| Ok(t.to_owned())))
        }
        fn tooling_file(&self) -> Option<project_pins::FoundPins> {
            None
        }
        fn booted(&self) -> Vec<String> {
            self.booted.clone()
        }
        fn service_apps(&self) -> Option<Vec<String>> {
            self.service.clone()
        }
        fn releases(&self, _refresh: bool) -> Result<(Vec<Release>, Origin), String> {
            self.releases.clone()
        }
        fn trash(&self, app: &Path) -> Result<PathBuf, String> {
            self.trashed.borrow_mut().push(app.to_owned());
            Ok(PathBuf::from(format!("/home/u/.Trash/{}", app.file_name().unwrap().to_str().unwrap())))
        }
        fn install(&self, _: &Install) -> Result<Value, String> {
            unreachable!("`xcode_install`'s tests install")
        }
    }

    #[test]
    fn actions_are_parsed_and_misuse_is_refused() {
        assert_eq!(action(&json!({})).unwrap(), None);
        assert_eq!(
            action(&json!({"action": "list", "prerelease": true, "limit": 3})).unwrap(),
            Some(Action::List { refresh: false, prerelease: true, limit: 3 })
        );
        assert_eq!(
            action(&json!({"action": "remove", "version": "16.2", "dry_run": true})).unwrap(),
            Some(Action::Remove { version: Some("16.2"), developer_dir: None, dry_run: true })
        );
        for bad in [
            json!({"action": "remove"}),
            json!({"action": "remove", "version": "16.2", "developer_dir": "/x.app"}),
            json!({"action": "list", "version": "16.2"}),
            json!({"action": "list", "unpin": true}),
            json!({"action": "install"}),
        ] {
            assert!(action(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn list_marks_what_cannot_be_removed_and_what_is_installed() {
        let mut host = Fake::new();
        host.version_file = Some("16.2");
        let r = run(&host, &Action::List { refresh: false, prerelease: false, limit: 20 }).unwrap();
        let inst = r["installed"].as_array().unwrap();
        assert_eq!((inst[0]["app"].as_str(), inst[0]["removable"].clone()), (Some(APP), json!(false)));
        assert_eq!(inst[0]["blocked_by"][0]["why"], "project_pin");
        assert!(
            inst[0]["blocked_by"][0]["reason"].as_str().unwrap().contains(&Path::new("/proj").join(".xcode-version").display().to_string())
        );
        assert_eq!((inst[1]["in_use"].clone(), inst[1]["removable"].clone()), (json!(true), json!(false)));
        assert_eq!((r["source"].as_str(), r["origin"].as_str()), (Some("https://xcodereleases.com/data.json"), Some("cache")));
        // Final releases only by default, newest first, each saying whether it is installed.
        let names: Vec<&str> = r["available"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["27.2", "16.2", "12.1 GM"]);
        assert_eq!(r["available"][0]["installed"], true);
        let all = run(&host, &Action::List { refresh: false, prerelease: true, limit: 2 }).unwrap();
        assert_eq!(all["available"].as_array().unwrap().len(), 2);
        assert_eq!(all["available"][0]["prerelease"], true);
    }

    #[test]
    fn a_failed_release_fetch_still_lists_what_is_installed() {
        let mut host = Fake::new();
        host.releases = Err("cannot list Xcode releases from https://xcodereleases.com/data.json: offline".into());
        let r = run(&host, &Action::List { refresh: true, prerelease: false, limit: 20 }).unwrap();
        assert_eq!(r["installed"].as_array().unwrap().len(), 2);
        assert!(r["available_error"].as_str().unwrap().contains("offline") && r.get("available").is_none());
    }

    #[test]
    fn remove_trashes_an_unused_xcode_and_a_dry_run_moves_nothing() {
        let host = Fake::new();
        let act = |dry_run| Action::Remove { version: Some("16.2"), developer_dir: None, dry_run };
        let r = run(&host, &act(true)).unwrap();
        assert_eq!((r["removed"].clone(), r["dry_run"].clone(), r["app"].as_str()), (json!(false), json!(true), Some(APP)));
        assert!(host.trashed.borrow().is_empty());
        let r = run(&host, &act(false)).unwrap();
        assert_eq!((r["removed"].clone(), r["trashed_to"].as_str()), (json!(true), Some("/home/u/.Trash/Xcode-16.2.app")));
        assert_eq!(*host.trashed.borrow(), [PathBuf::from(APP)]);
        // By app path as well.
        let by_dir = Action::Remove { version: None, developer_dir: Some(APP), dry_run: true };
        assert_eq!(run(&host, &by_dir).unwrap()["app"], APP);
    }

    #[test]
    fn remove_refuses_and_names_every_reason_without_moving_anything() {
        let mut host = Fake::new();
        host.in_use = Some((format!("{APP}/Contents/Developer"), "DEVELOPER_DIR is set".into()));
        host.simee_pin = Some(format!("{APP}/Contents/Developer"));
        host.version_file = Some("16.2");
        host.booted = vec!["iPhone 17 (A1)".into()];
        host.service = Some(vec![APP.to_owned()]);
        let err = run(&host, &Action::Remove { version: Some("16.2"), developer_dir: None, dry_run: false }).unwrap_err();
        let file = Path::new("/proj").join(".xcode-version").display().to_string();
        for part in ["DEVELOPER_DIR is set", "simee's own pin", file.as_str(), "iPhone 17 (A1)"] {
            assert!(err.contains(part), "{part}: {err}");
        }
        assert!(host.trashed.borrow().is_empty());
        // The other Xcode is free of all of it.
        assert!(run(&host, &Action::Remove { version: Some("27.2"), developer_dir: None, dry_run: true }).is_ok());
    }

    #[test]
    fn remove_refuses_the_xcode_used_outside_the_project_and_names_a_file_that_chose_a_stand_in() {
        let act = |version| Action::Remove { version: Some(version), developer_dir: None, dry_run: false };
        let mut host = Fake::new();
        host.in_use_elsewhere = Some((format!("{APP}/Contents/Developer"), "xcode-select names it".into()));
        let err = run(&host, &act("16.2")).unwrap_err();
        assert!(err.contains("outside this project"), "{err}");
        host.in_use_file = Some("/proj/.xcode-version".into());
        let err = run(&host, &act("27.2")).unwrap_err();
        assert!(err.contains("the release /proj/.xcode-version names"), "{err}");
        // A file that says nothing readable may pin any of them.
        host = Fake::new();
        host.version_file = Some("soon");
        assert!(run(&host, &act("16.2")).unwrap_err().contains(".xcode-version"));
        assert!(host.trashed.borrow().is_empty());
    }

    #[test]
    fn remove_says_which_xcodes_exist_when_none_matches() {
        let host = Fake::new();
        let err = run(&host, &Action::Remove { version: Some("9.9"), developer_dir: None, dry_run: false }).unwrap_err();
        assert!(err.contains(APP) && err.contains(NEW), "{err}");
        assert!(
            run(&host, &Action::Remove { version: Some("soon"), developer_dir: None, dry_run: false })
                .unwrap_err()
                .contains("isn't a version")
        );
    }
}
