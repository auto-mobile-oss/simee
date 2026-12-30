//! The Apple half of `tooling_inventory` and `tooling_check` (#865): runs the read-only commands
//! (`simctl runtime list -j`, `simctl runtime match list -j` with each installed Xcode, `simctl
//! list devices -j` in every known device set, `xcodes list|runtimes` for the check) and hands
//! their output to `sim_apple_tooling::apple_tooling`, which does the parsing and judging (tested on every
//! host from fixtures). macOS only: elsewhere both answer that Apple's tools need macOS. They change
//! nothing, but for `delete_runtime` (`tooling_cleanup`), which checks every known device set for a
//! booted device on the runtime itself, right before simctl runs (simctl would shut one down), and
//! `change_exec`, which runs `tooling_stage`/`tooling_apply`'s runtime commands (#867). A device
//! set that doesn't exist isn't listed: simctl would create it.

use serde_json::{Value, json};

/// Why there is no Apple half on this host.
#[cfg(not(target_os = "macos"))]
const NOT_HERE: &str = "Apple's tools (Xcode, simulator runtimes, device sets) are only on macOS";

/// The Apple inventory: `sim_apple_tooling::apple_tooling::inventory`, plus `developer_dir` (the Xcode
/// simee uses and why) and `xcode_select`.
#[cfg(not(target_os = "macos"))]
pub fn inventory(_kind: Option<&str>, _sizes: super::Sizes) -> Result<Value, String> {
    Err(NOT_HERE.to_owned())
}

/// The Apple check: `sim_apple_tooling::apple_tooling::check`. `offline` leaves xcodes out (it fetches);
/// `scope` leaves the other OSes out, and out of the question whether Apple's catalog is needed.
#[cfg(not(target_os = "macos"))]
pub fn check(_offline: bool, _scope: Option<&super::os_scope::Scope>) -> Result<Value, String> {
    Err(NOT_HERE.to_owned())
}

/// `simctl runtime delete <image id>`: the one change this module makes (`tooling_cleanup`).
#[cfg(not(target_os = "macos"))]
pub fn delete_runtime(_image_id: &str) -> Result<(), String> {
    Err(NOT_HERE.to_owned())
}

/// Runs one runtime stage or apply command (`xcodebuild`/`simctl` through `xcrun`, #867).
#[cfg(not(target_os = "macos"))]
pub fn change_exec(_id: &str, _argv: &[String]) -> super::setup::Exec {
    super::setup::Exec::Failed { status: "not run".into(), tail: NOT_HERE.into() }
}

/// An installed Xcode and what of its first run is done; `None`: it couldn't be asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirstRun {
    /// Its developer directory.
    pub dir: String,
    pub app: String,
    pub version: Option<String>,
    pub license_accepted: Option<bool>,
    pub first_launch_done: Option<bool>,
}

impl FirstRun {
    /// Its row in `tooling_check` and `doctor`.
    pub fn json(&self) -> Value {
        json!({"app": self.app, "version": self.version, "license_accepted": self.license_accepted,
               "first_launch_done": self.first_launch_done,
               "needs_root": sim_apple_tooling::xcode_prepare::needs_root(self.license_accepted, self.first_launch_done)})
    }
}

/// Each installed Xcode with its first-run state (#6016); none off macOS.
#[cfg(not(target_os = "macos"))]
pub fn first_runs(_: Option<&str>) -> Vec<FirstRun> {
    Vec::new()
}

/// Whether the license is accepted and the first launch done for the Xcode at the developer directory
/// `dir`; `None`: it couldn't be asked.
#[cfg(not(target_os = "macos"))]
pub fn first_run_of(_dir: &str) -> (Option<bool>, Option<bool>) {
    (None, None)
}

/// A helper on `PATH`, or where Homebrew puts it (a server's `PATH` may not name Homebrew's).
#[cfg(unix)]
pub(crate) fn helper(name: &str) -> Option<String> {
    sim_core::exe::find(name)
        .or_else(|| ["/opt/homebrew/bin", "/usr/local/bin"].iter().map(|d| std::path::Path::new(d).join(name)).find(|p| p.is_file()))
        .map(|p| p.display().to_string())
}

/// What guided setup (`tooling_setup_plan`, #1357) reads of this host.
#[cfg(not(target_os = "macos"))]
pub fn setup_probe() -> Result<sim_apple_tooling::apple_setup::Probe, String> {
    Err(NOT_HERE.to_owned())
}

/// Runs one setup step; never reached off macOS (the probe refuses first).
#[cfg(not(target_os = "macos"))]
pub fn setup_exec(_step: &sim_apple_tooling::apple_setup::Step) -> super::setup::Exec {
    super::setup::Exec::Failed { status: "not run".into(), tail: NOT_HERE.into() }
}

#[cfg(target_os = "macos")]
pub use mac::{change_exec, check, delete_runtime, first_run_of, first_runs, inventory, runtime_hints, setup_exec, setup_probe};

#[cfg(target_os = "macos")]
mod mac {
    use super::{FirstRun, helper};
    use std::io::Read;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use sim_apple_tooling::apple_setup as setup;
    use sim_apple_tooling::apple_tooling::{self as at, Available, DeviceSet, Inventory, Known, Xcode};
    use sim_apple_tooling::xcode_host;
    use sim_core::support::{xcode_app, xcode_version};

    use sim_api_core::bounded::passes;

    /// How long a simctl call may take: CoreSimulator answers in well under a second when healthy.
    const SIMCTL: Duration = Duration::from_secs(30);
    /// How long one listing behind an unavailable runtime's fix may take: it is a hint.
    const HINT: Duration = Duration::from_secs(5);
    /// xcodes fetches its lists from the network.
    const XCODES: Duration = Duration::from_secs(60);
    /// `brew --version` and the like answer at once.
    const VERSION: Duration = Duration::from_secs(15);
    /// One status `xcodebuild` reads for `doctor` or `tooling_check`.
    const FIRST_RUN: Duration = Duration::from_secs(10);
    /// How old a saved copy of Apple's catalog `tooling_check` may use.
    const CATALOG_AGE: Duration = Duration::from_secs(3600);

    pub fn inventory(kind: Option<&str>, sizes: super::super::Sizes) -> Result<Value, String> {
        let resolution = xcode_host::resolve();
        let simee_dir = resolution.chosen.as_ref().ok().map(|c| c.dir.clone());
        let wants = |k: &str| kind.is_none_or(|w| w == k);
        let xcodes = xcodes(simee_dir.as_deref(), sizes.of("xcode") && wants("xcode"));
        let runtimes = simctl(&[], &["runtime", "list", "-j"]).and_then(|o| sim_core::apple_runtime::parse_runtimes(&o));
        let sets = if wants("sim_runtime") || wants("sim_device") || wants("ios_golden") { device_sets() } else { Vec::new() };
        let (goldens, goldens_error) = match golden_marks() {
            Ok(g) => (g, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let device_types = device_types();
        let mut out = at::inventory(&Inventory { xcodes, runtimes, device_types, sets, sizes: sizes.any(), goldens, goldens_error }, kind);
        out["developer_dir"] = match &resolution.chosen {
            Ok(c) => json!({"dir": c.dir, "source": c.source.label(), "reason": c.reason}),
            Err(e) => json!({"error": e}),
        };
        out["xcode_select"] = json!(select_link());
        // What guided setup (`tooling_setup_plan`, #1357) shows of the helpers; it needs none.
        out["helpers"] = json!(
            [
                ("brew", helper_tool("brew", "--version", setup::parse_brew_version)),
                ("xcodes", helper_tool("xcodes", "version", setup::parse_xcodes_version)),
                ("aria2c", helper_tool("aria2c", "--version", setup::parse_aria2_version)),
            ]
            .iter()
            .map(|(name, t)| super::super::setup::tool_json(name, t))
            .collect::<Vec<_>>()
        );
        Ok(out)
    }

    /// The goldens the registry records (#1100), each with whether a clone of it is in flight.
    /// An unreadable registry is an error, never an empty list: the inventory then says no
    /// device's use is known (a golden must not pass for a plain device).
    fn golden_marks() -> Result<Vec<at::GoldenMark>, String> {
        let Some(state) = crate::state_dir() else { return Ok(Vec::new()) };
        let reg = sim_apple_tooling::ios_golden::read(&state)?;
        Ok(reg
            .goldens
            .into_iter()
            .map(|golden| {
                let cloning = sim_apple_tooling::ios_golden::cloning(&state, &golden.udid);
                at::GoldenMark { golden, cloning }
            })
            .collect())
    }

    /// Deletes one runtime disk image. `image_id` is a UUID from the inventory, checked here too:
    /// it becomes an argument of `simctl`. Right before the call the runtimes and every known
    /// device set are listed again, and a booted device on the runtime (or a set that can't be
    /// listed) refuses: `simctl runtime delete` would shut those devices down (#867).
    pub fn delete_runtime(image_id: &str) -> Result<(), String> {
        if image_id.is_empty() || !image_id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(format!("'{image_id}' isn't a runtime image identifier"));
        }
        let runtimes = simctl(&[], &["runtime", "list", "-j"]).and_then(|o| sim_core::apple_runtime::parse_runtimes(&o))?;
        let sets: Vec<(String, Result<Vec<at::SimDevice>, String>)> =
            device_sets().into_iter().filter(|s| s.exists).map(|s| (s.path, s.devices)).collect();
        if let Some(why) = at::stage::delete_blocked(image_id, &runtimes, &sets) {
            return Err(why);
        }
        simctl(&[], &["runtime", "delete", image_id]).map(|_| ())
    }

    /// Runs one runtime stage or apply command line (`xcodebuild ...` or `simctl ...`) through
    /// `xcrun` with simee's developer directory, in its own process group, until it ends or the
    /// call is canceled (`setup::run_command`).
    pub fn change_exec(id: &str, argv: &[String]) -> super::super::setup::Exec {
        use super::super::setup::{CANCEL_GRACE, Exec, run_command};
        if let Err(e) = xcode_host::developer_dir() {
            return Exec::Failed { status: "not run".into(), tail: e };
        }
        let mut cmd = xcode_host::xcrun();
        cmd.args(argv).env("NO_COLOR", "1");
        run_command(cmd, id, &crate::progress::call_canceled, CANCEL_GRACE)
    }

    pub fn check(offline: bool, scope: Option<&super::super::os_scope::Scope>) -> Result<Value, String> {
        let simee_dir = xcode_host::developer_dir().ok();
        let xcodes = xcodes(simee_dir.as_deref(), false);
        let runtimes = simctl(&[], &["runtime", "list", "-j"]).and_then(|o| sim_core::apple_runtime::parse_runtimes(&o));
        let available = if offline {
            Available::Unavailable("offline: xcodes wasn't asked (it fetches Apple's and xcodereleases.com's lists)".into())
        } else {
            match sim_core::exe::find("xcodes") {
                None => Available::Unavailable(
                    "xcodes isn't installed, so newer Xcodes and runtimes aren't known (`brew install xcodes`)".into(),
                ),
                Some(bin) => Available::Lists {
                    xcodes: run(xcodes_cmd(&bin, "list"), XCODES, "xcodes list").map(|o| at::parse_xcodes_list(&o)),
                    runtimes: run(xcodes_cmd(&bin, "runtimes"), XCODES, "xcodes runtimes").map(|o| at::parse_xcodes_runtimes(&o)),
                },
            }
        };
        let types = device_types();
        let known = Known { device_types: types.as_ref().ok(), catalog: None };
        let installed = runtimes.as_deref().unwrap_or_default();
        let check = |known: &Known| {
            let mut out = at::check(&xcodes, installed, &available, known);
            if let Some(s) = scope {
                s.check(&mut out);
            }
            out
        };
        let mut out = check(&known);
        // Apple's catalog is asked only when a download is the fix: whether that build exists there.
        if at::wants_download(&out) {
            match if offline { Err("offline: it wasn't read".to_owned()) } else { catalog() } {
                Ok(c) => out = check(&Known { catalog: Some((&c, sim_apple_tooling::runtime_catalog::Arch::host())), ..known }),
                Err(e) => out["published_unknown"] = json!(format!("whether Apple publishes the builds to download isn't known: {e}")),
            }
        }
        out["xcodes"] = json!(first_runs(simee_dir.as_deref()).iter().map(FirstRun::json).collect::<Vec<_>>());
        let errors: Vec<String> = [runtimes.err(), types.err()].into_iter().flatten().collect();
        if !errors.is_empty() {
            out["errors"] = json!(errors);
        }
        Ok(out)
    }

    /// Apple's runtime catalog, read only when the Xcode license is accepted here (`apple_native`).
    fn catalog() -> Result<sim_apple_tooling::runtime_catalog::Catalog, String> {
        use super::super::apple_native as native;
        let mut license = xcode_host::xcrun();
        license.args(["xcodebuild", "-license", "check"]);
        if passes(license, SIMCTL) != Some(true) {
            return Err("the Xcode license isn't accepted on this host, and the catalog is only read after it is".to_owned());
        }
        let state = crate::state_dir().ok_or("no home directory for simee's state")?;
        let url = native::catalog_url();
        if let Some(c) = native::saved_catalog(&url, &state, CATALOG_AGE) {
            return Ok(c);
        }
        native::read_catalog(&sim_apple_tooling::runtime_fetch::Curl::default(), &url, &state).map_err(|m| m.reason())
    }

    /// The device types each runtime runs; `simctl runtime list` doesn't say.
    fn device_types() -> Result<at::DeviceTypes, String> {
        simctl(&[], &["list", "runtimes", "-j"]).and_then(|o| at::parse_device_types(&o))
    }

    fn xcodes_cmd(bin: &Path, sub: &str) -> Command {
        let mut cmd = Command::new(bin);
        cmd.arg(sub).env("NO_COLOR", "1");
        cmd
    }

    /// Every installed Xcode app, and simee's developer directory when it is an app elsewhere. Each
    /// Xcode's `simctl runtime match list` runs on a thread of its own, and their sizes are walked
    /// together (`measure`): a few Xcodes are a few hundred thousand files.
    fn xcodes(simee_dir: Option<&str>, sizes: bool) -> Vec<Xcode> {
        let selected = select_link();
        let mut dirs = xcode_host::installed_dirs();
        if let Some(d) = simee_dir.filter(|d| xcode_app(d).is_some() && !dirs.iter().any(|x| x == d)) {
            dirs.push(d.to_owned());
        }
        let mut found: Vec<Xcode> = std::thread::scope(|scope| {
            let jobs: Vec<_> = dirs
                .iter()
                .filter_map(|dir| {
                    let app = xcode_app(dir)?;
                    let mut cmd = Command::new(xcode_host::xcrun_program());
                    cmd.env("DEVELOPER_DIR", dir).args(["simctl", "runtime", "match", "list", "-j"]);
                    Some((
                        dir,
                        app,
                        scope.spawn(move || run(cmd, SIMCTL, "simctl runtime match list -j").and_then(|o| at::parse_matches(&o))),
                    ))
                })
                .collect();
            jobs.into_iter()
                .map(|(dir, app, matches)| {
                    let (version, build) = std::fs::read_to_string(Path::new(app).join("Contents/version.plist"))
                        .ok()
                        .and_then(|p| xcode_version(&p))
                        .map_or((None, None), |(v, b)| (Some(v), b));
                    Xcode {
                        app: app.to_owned(),
                        version,
                        build,
                        bytes: None,
                        selected: selected.as_deref().is_some_and(|s| s.trim_end_matches('/') == dir),
                        simee: simee_dir == Some(dir.as_str()),
                        matches: matches.join().unwrap_or_else(|_| Err("simctl runtime match list -j: its thread panicked".to_owned())),
                    }
                })
                .collect()
        });
        if sizes {
            let apps: Vec<std::path::PathBuf> = found.iter().map(|x| std::path::PathBuf::from(&x.app)).collect();
            // Canceled: the Xcodes are listed without sizes.
            if let Ok(bytes) = super::super::measure(&apps) {
                for (x, b) in found.iter_mut().zip(bytes) {
                    x.bytes = Some(b);
                }
            }
        }
        found
    }

    /// What `xcode-select -s` chose: the `/var/db/xcode_select_link` target.
    fn select_link() -> Option<String> {
        std::fs::read_link(xcode_host::XCODE_SELECT_LINK).ok().map(|t| t.display().to_string())
    }

    /// The default set, the process's (`SIMEE_IOS_DEVICE_SET` or a `use_device_set`), and the
    /// registry's, each once, with its devices.
    fn device_sets() -> Vec<DeviceSet> {
        let mut sets: Vec<(String, Vec<&'static str>)> = Vec::new();
        let mut add = |path: String, source: &'static str| match sets.iter_mut().find(|(p, _)| *p == path) {
            Some((_, s)) => s.push(source),
            None => sets.push((path, vec![source])),
        };
        if let Some(home) = std::env::var_os("HOME") {
            add(Path::new(&home).join("Library/Developer/CoreSimulator/Devices").display().to_string(), "default");
        }
        if let Ok(Some(set)) = crate::default_device_set() {
            add(set, "env");
        }
        // Xcode's own sets: a test run and a SwiftUI preview keep devices (and their runtimes in
        // use) there. Only those that exist: simctl would create the rest.
        if let Some(home) = std::env::var_os("HOME") {
            let home = Path::new(&home);
            for (rel, source) in
                [("Library/Developer/XCTestDevices", "xctest"), ("Library/Developer/Xcode/UserData/Previews/Simulator Devices", "previews")]
            {
                if home.join(rel).is_dir() {
                    add(home.join(rel).display().to_string(), source);
                }
            }
        }
        if let Some(reg) = crate::state_dir().and_then(|d| super::super::registry::read(&d).ok()) {
            for e in reg.device_sets {
                add(e.path.display().to_string(), "registry");
            }
        }
        sets.into_iter()
            .map(|(path, sources)| {
                let exists = Path::new(&path).is_dir();
                let devices = if !exists {
                    Err("not listed: the set doesn't exist (simctl would create it)".to_owned())
                } else if sources.contains(&"default") {
                    simctl(&[], &["list", "devices", "-j"]).and_then(|o| at::parse_devices(&o))
                } else {
                    simctl(&["--set", &path], &["list", "devices", "-j"]).and_then(|o| at::parse_devices(&o))
                };
                DeviceSet { path, sources, exists, devices }
            })
            .collect()
    }

    /// `xcrun simctl <pre> <args>` with simee's developer directory.
    fn simctl(pre: &[&str], args: &[&str]) -> Result<String, String> {
        xcode_host::developer_dir()?;
        let mut cmd = xcode_host::xcrun();
        cmd.arg("simctl").args(pre).args(args);
        run(cmd, SIMCTL, &format!("simctl {}", args.join(" ")))
    }

    fn helper_tool(name: &str, arg: &str, parse: fn(&str) -> Option<String>) -> setup::Tool {
        let path = helper(name);
        let version = path.as_ref().and_then(|p| {
            let mut cmd = Command::new(p);
            cmd.arg(arg).env("HOMEBREW_NO_AUTO_UPDATE", "1").env("NO_COLOR", "1");
            run(cmd, VERSION, name).ok().and_then(|o| parse(&o))
        });
        setup::Tool { path, version }
    }

    /// What explains an unavailable runtime (#2379): the disk images (`simctl runtime list -j`)
    /// and, for each installed Xcode but the one simee uses, the runtimes it can run (`simctl list
    /// runtimes -j` with its developer directory). Read-only, but each listing under another
    /// Xcode starts a CoreSimulator service context for that developer directory, so callers ask
    /// only for detail or on an error path ([`sim_core::runtime_why::explain`]), never on a
    /// listing a farm repeats. The listings run at once, each within `HINT`; one that fails or
    /// is late is left out (it is a hint).
    pub fn runtime_hints() -> sim_core::runtime_why::Hints {
        let in_use = xcode_host::developer_dir().ok();
        let same = |d: &str| in_use.as_deref().is_some_and(|u| u.trim_end_matches('/') == d.trim_end_matches('/'));
        let dirs: Vec<String> = xcode_host::installed_dirs().into_iter().filter(|dir| !same(dir)).collect();
        std::thread::scope(|scope| {
            let images = scope.spawn(|| {
                let mut cmd = xcode_host::xcrun();
                cmd.args(["simctl", "runtime", "list", "-j"]);
                in_use
                    .as_ref()
                    .and_then(|_| run(cmd, HINT, "simctl runtime list -j").ok())
                    .and_then(|o| sim_core::apple_runtime::parse_runtimes(&o).ok())
            });
            let others: Vec<_> = dirs
                .iter()
                .map(|dir| {
                    scope.spawn(move || {
                        let mut cmd = Command::new(xcode_host::xcrun_program());
                        cmd.env("DEVELOPER_DIR", dir).args(["simctl", "list", "runtimes", "-j"]);
                        let listed = run(cmd, HINT, "simctl list runtimes -j").ok()?;
                        let listed = sim_core::runtime_why::parse_list_runtimes(&listed).ok()?;
                        Some((xcode_app(dir).unwrap_or(dir).to_owned(), listed))
                    })
                })
                .collect();
            sim_core::runtime_why::Hints {
                images: images.join().ok().flatten().unwrap_or_default(),
                others: others.into_iter().filter_map(|h| h.join().ok().flatten()).collect(),
            }
        })
    }

    pub fn setup_probe() -> Result<setup::Probe, String> {
        let simee_dir = xcode_host::developer_dir().ok();
        let selected = select_link();
        let mut dirs = xcode_host::installed_dirs();
        if let Some(d) = simee_dir.as_deref().filter(|d| xcode_app(d).is_some() && !dirs.iter().any(|x| x == d)) {
            dirs.push(d.to_owned());
        }
        // One runtime list serves every Xcode: the runtimes are the host's.
        let runtimes = dirs.first().map(|d| {
            let mut cmd = Command::new(xcode_host::xcrun_program());
            cmd.env("DEVELOPER_DIR", d).args(["simctl", "runtime", "list", "-j"]);
            run(cmd, SIMCTL, "simctl runtime list -j").and_then(|o| sim_core::apple_runtime::parse_runtimes(&o))
        });
        let types = dirs.first().and_then(|d| {
            let mut cmd = Command::new(xcode_host::xcrun_program());
            cmd.env("DEVELOPER_DIR", d).args(["simctl", "list", "runtimes", "-j"]);
            run(cmd, SIMCTL, "simctl list runtimes -j").and_then(|o| at::parse_device_types(&o)).ok()
        });
        let known = Known { device_types: types.as_ref(), catalog: None };
        let installed = dirs
            .iter()
            .filter_map(|dir| {
                let app = xcode_app(dir)?;
                let (version, build) = std::fs::read_to_string(Path::new(app).join("Contents/version.plist"))
                    .ok()
                    .and_then(|p| xcode_version(&p))
                    .map_or((None, None), |(v, b)| (Some(v), b));
                let (license_accepted, first_launch_done) = first_run(dir, SIMCTL);
                let mut matches = Command::new(xcode_host::xcrun_program());
                matches.env("DEVELOPER_DIR", dir).args(["simctl", "runtime", "match", "list", "-j"]);
                let ready = match (run(matches, SIMCTL, "simctl runtime match list -j").and_then(|o| at::parse_matches(&o)), &runtimes) {
                    (Ok(m), Some(Ok(r))) => Ok(at::check_matches(&m, r, &known)
                        .into_iter()
                        .filter(|c| c.status != at::MatchStatus::Missing)
                        .filter_map(|c| c.sdk.os)
                        .collect()),
                    (Err(e), _) => Err(e),
                    (_, Some(Err(e))) => Err(e.clone()),
                    (_, None) => Err("no runtime list".to_owned()),
                };
                Some(setup::XcodeState {
                    app: app.to_owned(),
                    version,
                    build,
                    license_accepted,
                    first_launch_done,
                    license_id: std::fs::read_to_string(Path::new(app).join("Contents/Resources/LicenseInfo.plist"))
                        .ok()
                        .and_then(|p| setup::license_id(&p)),
                    ready,
                    simee: simee_dir.as_deref() == Some(dir.as_str()),
                    selected: selected.as_deref().is_some_and(|s| s.trim_end_matches('/') == dir),
                })
            })
            .collect();
        Ok(setup::Probe {
            brew: helper_tool("brew", "--version", setup::parse_brew_version),
            xcodes: helper_tool("xcodes", "version", setup::parse_xcodes_version),
            aria2: helper_tool("aria2c", "--version", setup::parse_aria2_version),
            installed,
            xcode_select: selected,
            homebrew_ask: std::env::var_os("HOMEBREW_ASK").is_some_and(|v| !v.is_empty()),
            arm64: cfg!(target_arch = "aarch64"),
            // `tooling::setup` looks it up when an Xcode is to be installed.
            download: None,
            can_sudo: id("-u").zip(id("-Gn")).and_then(|(uid, groups)| sim_apple_tooling::xcode_prepare::can_sudo(&uid, &groups)),
        })
    }

    fn id(arg: &str) -> Option<String> {
        let mut cmd = Command::new("/usr/bin/id");
        cmd.arg(arg);
        run(cmd, VERSION, "id").ok()
    }

    /// Whether the license is accepted and the first launch done for the Xcode at `dir`, as
    /// `xcodebuild` says without root; `None`: it couldn't be asked, or didn't answer in `limit`.
    fn first_run(dir: &str, limit: Duration) -> (Option<bool>, Option<bool>) {
        let asked = |args: &[&str]| {
            let mut cmd = Command::new(format!("{dir}/usr/bin/xcodebuild"));
            cmd.env("DEVELOPER_DIR", dir).args(args);
            passes(cmd, limit)
        };
        (asked(&["-license", "check"]), asked(&["-checkFirstLaunchStatus"]))
    }

    /// `first_run` of an Xcode that was just installed (`tooling_xcode {action: install}`): its first
    /// `xcodebuild` may take a while.
    pub fn first_run_of(dir: &str) -> (Option<bool>, Option<bool>) {
        first_run(dir, SIMCTL)
    }

    /// Each installed Xcode with its first-run state (#6016), each asked once; `also`, the developer
    /// directory in use, is asked too when it isn't among them.
    pub fn first_runs(also: Option<&str>) -> Vec<FirstRun> {
        let mut dirs = xcode_host::installed_dirs();
        if let Some(d) = also.filter(|d| !dirs.iter().any(|x| x == d) && Path::new(d).join("usr/bin/xcodebuild").exists()) {
            dirs.push(d.to_owned());
        }
        std::thread::scope(|scope| {
            let jobs: Vec<_> = dirs.into_iter().map(|dir| (dir.clone(), scope.spawn(move || first_run(&dir, FIRST_RUN)))).collect();
            jobs.into_iter()
                .map(|(dir, job)| {
                    let version = std::fs::read_to_string(Path::new(&dir).join("../version.plist"))
                        .ok()
                        .and_then(|p| xcode_version(&p))
                        .map(|(v, _)| v.to_string());
                    let (license_accepted, first_launch_done) = job.join().unwrap_or((None, None));
                    FirstRun { app: xcode_app(&dir).unwrap_or(&dir).to_owned(), dir, version, license_accepted, first_launch_done }
                })
                .collect()
        })
    }

    /// Runs one step: as `sudo -n` (never a password prompt) when it needs root, in its own
    /// process group with nothing on stdin (a prompt reads end of file and the tool stops), until it
    /// ends or the call is cancelled (`setup::run_command`).
    pub fn setup_exec(step: &setup::Step) -> super::super::setup::Exec {
        use super::super::setup::{CANCEL_GRACE, Exec, make_directory, run_command};
        if let Err(tail) = make_directory(step) {
            return Exec::Failed { status: "not started".into(), tail };
        }
        // xcodes may ask on the terminal: it gets none, and an end.
        if step.id == "xcode_install" && !step.sudo {
            return super::super::xcode_get::tool("xcodes", &step.argv);
        }
        let mut cmd = if step.sudo {
            let mut c = Command::new("/usr/bin/sudo");
            c.arg("-n").args(&step.argv);
            c
        } else {
            let Some((program, args)) = step.argv.split_first() else {
                return Exec::Failed { status: "not run".into(), tail: "an empty command".into() };
            };
            let mut c = Command::new(program);
            c.args(args);
            c
        };
        cmd.envs(step.env.iter().map(|(k, v)| (k, v))).env("NO_COLOR", "1");
        run_command(cmd, &step.id, &crate::progress::call_canceled, CANCEL_GRACE)
    }

    /// Runs `cmd` to completion within `limit`, its stdout as text; killed past the limit.
    fn run(mut cmd: Command, limit: Duration, what: &str) -> Result<String, String> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("{what}: {e}"))?;
        let pipe = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_string(&mut s);
                }
                s
            })
        };
        let out = pipe(child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>));
        let err = pipe(child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>));
        let deadline = Instant::now() + limit;
        let pace = sim_core::child_wait::Pace::new(Duration::from_millis(20));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => pace.rest(),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{what}: no answer within {} s", limit.as_secs()));
                }
            }
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        if status.success() { Ok(out) } else { Err(format!("{what}: {status}: {}", err.trim())) }
    }
}
