//! The Apple half of `tooling_inventory` and `tooling_check` (#865): runs the read-only commands
//! (`simctl runtime list -j`, `simctl runtime match list -j` with each installed Xcode, `simctl
//! list devices -j` in every known device set, `xcodes list|runtimes` for the check) and hands
//! their output to `sim_core::apple_tooling`, which does the parsing and judging (tested on every
//! host from fixtures). macOS only: elsewhere both answer that Apple's tools need macOS. They change
//! nothing (`delete_runtime`, for `tooling_cleanup`, is the one change). A device set that doesn't
//! exist isn't listed: simctl would create it.

#[cfg(not(target_os = "macos"))]
use serde_json::Value;

/// Why there is no Apple half on this host.
#[cfg(not(target_os = "macos"))]
const NOT_HERE: &str = "Apple's tools (Xcode, simulator runtimes, device sets) are only on macOS";

/// The Apple inventory: `sim_core::apple_tooling::inventory`, plus `developer_dir` (the Xcode
/// simee uses and why) and `xcode_select`.
#[cfg(not(target_os = "macos"))]
pub fn inventory(_kind: Option<&str>, _sizes: bool) -> Result<Value, String> {
    Err(NOT_HERE.to_owned())
}

/// The Apple check: `sim_core::apple_tooling::check`. `offline` leaves xcodes out (it fetches).
#[cfg(not(target_os = "macos"))]
pub fn check(_offline: bool) -> Result<Value, String> {
    Err(NOT_HERE.to_owned())
}

/// `simctl runtime delete <image id>`: the one change this module makes (`tooling_cleanup`).
#[cfg(not(target_os = "macos"))]
pub fn delete_runtime(_image_id: &str) -> Result<(), String> {
    Err(NOT_HERE.to_owned())
}

/// What guided setup (`tooling_setup_plan`, #1357) reads of this host.
#[cfg(not(target_os = "macos"))]
pub fn setup_probe() -> Result<sim_core::apple_setup::Probe, String> {
    Err(NOT_HERE.to_owned())
}

/// Runs one setup step; never reached off macOS (the probe refuses first).
#[cfg(not(target_os = "macos"))]
pub fn setup_exec(_step: &sim_core::apple_setup::Step) -> super::setup::Exec {
    super::setup::Exec::Failed { status: "not run".into(), tail: NOT_HERE.into() }
}

#[cfg(target_os = "macos")]
pub use mac::{check, delete_runtime, inventory, setup_exec, setup_probe};

#[cfg(target_os = "macos")]
mod mac {
    use std::io::Read;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use sim_core::apple_setup as setup;
    use sim_core::apple_tooling::{self as at, Available, DeviceSet, Inventory, Xcode};
    use sim_core::support::{xcode_app, xcode_version};
    use sim_core::xcode_host;

    /// How long a simctl call may take: CoreSimulator answers in well under a second when healthy.
    const SIMCTL: Duration = Duration::from_secs(30);
    /// xcodes fetches its lists from the network.
    const XCODES: Duration = Duration::from_secs(60);
    /// `brew --version` and the like answer at once.
    const VERSION: Duration = Duration::from_secs(15);

    pub fn inventory(kind: Option<&str>, sizes: bool) -> Result<Value, String> {
        let resolution = xcode_host::resolve();
        let simee_dir = resolution.chosen.as_ref().ok().map(|c| c.dir.clone());
        let wants = |k: &str| kind.is_none_or(|w| w == k);
        let xcodes = xcodes(simee_dir.as_deref(), sizes && wants("xcode"));
        let runtimes = simctl(&[], &["runtime", "list", "-j"]).and_then(|o| at::parse_runtimes(&o));
        let sets = if wants("sim_runtime") || wants("sim_device") { device_sets() } else { Vec::new() };
        let mut out = at::inventory(&Inventory { xcodes, runtimes, sets, sizes }, kind);
        out["developer_dir"] = match &resolution.chosen {
            Ok(c) => json!({"dir": c.dir, "source": c.source.label(), "reason": c.reason}),
            Err(e) => json!({"error": e}),
        };
        out["xcode_select"] = json!(select_link());
        // What guided setup (`tooling_setup_plan`, #1357) would use to install an Xcode.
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

    /// Deletes one runtime disk image. `image_id` is a UUID from the inventory, checked here too:
    /// it becomes an argument of `simctl`.
    pub fn delete_runtime(image_id: &str) -> Result<(), String> {
        if image_id.is_empty() || !image_id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(format!("'{image_id}' isn't a runtime image identifier"));
        }
        simctl(&[], &["runtime", "delete", image_id]).map(|_| ())
    }

    pub fn check(offline: bool) -> Result<Value, String> {
        let simee_dir = xcode_host::developer_dir().ok();
        let xcodes = xcodes(simee_dir.as_deref(), false);
        let runtimes = simctl(&[], &["runtime", "list", "-j"]).and_then(|o| at::parse_runtimes(&o));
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
        let mut out = at::check(&xcodes, runtimes.as_deref().unwrap_or_default(), &available);
        if let Err(e) = runtimes {
            out["errors"] = json!([e]);
        }
        Ok(out)
    }

    fn xcodes_cmd(bin: &Path, sub: &str) -> Command {
        let mut cmd = Command::new(bin);
        cmd.arg(sub).env("NO_COLOR", "1");
        cmd
    }

    /// Every installed Xcode app, and simee's developer directory when it is an app elsewhere.
    fn xcodes(simee_dir: Option<&str>, sizes: bool) -> Vec<Xcode> {
        let selected = select_link();
        let mut dirs = xcode_host::installed_dirs();
        if let Some(d) = simee_dir.filter(|d| xcode_app(d).is_some() && !dirs.iter().any(|x| x == d)) {
            dirs.push(d.to_owned());
        }
        dirs.iter()
            .filter_map(|dir| {
                let app = xcode_app(dir)?;
                let (version, build) = std::fs::read_to_string(Path::new(app).join("Contents/version.plist"))
                    .ok()
                    .and_then(|p| xcode_version(&p))
                    .map_or((None, None), |(v, b)| (Some(v), b));
                let mut cmd = Command::new("/usr/bin/xcrun");
                cmd.env("DEVELOPER_DIR", dir).args(["simctl", "runtime", "match", "list", "-j"]);
                Some(Xcode {
                    app: app.to_owned(),
                    version,
                    build,
                    bytes: sizes.then(|| super::super::allocated(Path::new(app))),
                    selected: selected.as_deref().is_some_and(|s| s.trim_end_matches('/') == dir),
                    simee: simee_dir == Some(dir.as_str()),
                    matches: run(cmd, SIMCTL, "simctl runtime match list -j").and_then(|o| at::parse_matches(&o)),
                })
            })
            .collect()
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

    /// A helper on `PATH`, or where Homebrew puts it (a server's `PATH` may not name Homebrew's).
    fn helper(name: &str) -> Option<String> {
        sim_core::exe::find(name)
            .or_else(|| ["/opt/homebrew/bin", "/usr/local/bin"].iter().map(|d| Path::new(d).join(name)).find(|p| p.is_file()))
            .map(|p| p.display().to_string())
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

    /// Whether `cmd` exits 0 within `limit`; `None` when it couldn't be asked.
    fn passes(mut cmd: Command, limit: Duration) -> Option<bool> {
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(status.success()),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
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
            let mut cmd = Command::new("/usr/bin/xcrun");
            cmd.env("DEVELOPER_DIR", d).args(["simctl", "runtime", "list", "-j"]);
            run(cmd, SIMCTL, "simctl runtime list -j").and_then(|o| at::parse_runtimes(&o))
        });
        let installed = dirs
            .iter()
            .filter_map(|dir| {
                let app = xcode_app(dir)?;
                let (version, build) = std::fs::read_to_string(Path::new(app).join("Contents/version.plist"))
                    .ok()
                    .and_then(|p| xcode_version(&p))
                    .map_or((None, None), |(v, b)| (Some(v), b));
                let xcodebuild = |arg: &str| {
                    let mut cmd = Command::new(format!("{dir}/usr/bin/xcodebuild"));
                    cmd.env("DEVELOPER_DIR", dir).arg(arg);
                    cmd
                };
                let mut check = xcodebuild("-license");
                check.arg("check");
                let mut matches = Command::new("/usr/bin/xcrun");
                matches.env("DEVELOPER_DIR", dir).args(["simctl", "runtime", "match", "list", "-j"]);
                let ready = match (run(matches, SIMCTL, "simctl runtime match list -j").and_then(|o| at::parse_matches(&o)), &runtimes) {
                    (Ok(m), Some(Ok(r))) => Ok(at::check_matches(&m, r)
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
                    license_accepted: passes(check, SIMCTL),
                    first_launch_done: passes(xcodebuild("-checkFirstLaunchStatus"), SIMCTL),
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
        })
    }

    /// Runs one step: as `sudo -n` (never a password prompt) when it needs root, with nothing on
    /// stdin (a prompt reads end of file and the tool stops), until it ends or the call is
    /// cancelled. Its last line is the call's progress.
    pub fn setup_exec(step: &setup::Step) -> super::super::setup::Exec {
        use super::super::setup::Exec;
        use std::sync::{Arc, Mutex};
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
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Exec::Failed { status: "not started".into(), tail: e.to_string() },
        };
        // The end of what it prints (both streams), and its last line.
        let tail = Arc::new(Mutex::new(String::new()));
        let pump = |r: Option<Box<dyn Read + Send>>| {
            let tail = Arc::clone(&tail);
            std::thread::spawn(move || {
                let Some(mut r) = r else { return };
                let mut buf = [0u8; 4096];
                while let Ok(n) = r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut t = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    t.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if t.len() > 8192 {
                        let cut = t.len() - 4096;
                        let cut = (cut..t.len()).find(|i| t.is_char_boundary(*i)).unwrap_or(t.len());
                        t.drain(..cut);
                    }
                }
            })
        };
        let readers = [
            pump(child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>)),
            pump(child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>)),
        ];
        let mut last = String::new();
        let mut told = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if crate::progress::call_cancelled() => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Exec::Cancelled;
                }
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(200));
                    if told.elapsed() >= Duration::from_secs(2) {
                        let line = {
                            let t = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            t.rsplit(['\n', '\r']).map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned()
                        };
                        if line != last {
                            crate::progress::call_progress(&format!("{}: {line}", step.id));
                            last = line;
                        }
                        told = Instant::now();
                    }
                }
                Err(e) => return Exec::Failed { status: "lost".into(), tail: e.to_string() },
            }
        };
        for r in readers {
            let _ = r.join();
        }
        let tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if status.success() { Exec::Done } else { Exec::Failed { status: status.to_string(), tail } }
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
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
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
