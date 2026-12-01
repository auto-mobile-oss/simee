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

#[cfg(target_os = "macos")]
pub use mac::{check, delete_runtime, inventory};

#[cfg(target_os = "macos")]
mod mac {
    use std::io::Read;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use sim_core::apple_tooling::{self as at, Available, DeviceSet, Inventory, Xcode};
    use sim_core::support::{xcode_app, xcode_version};
    use sim_core::xcode_host;

    /// How long a simctl call may take: CoreSimulator answers in well under a second when healthy.
    const SIMCTL: Duration = Duration::from_secs(30);
    /// xcodes fetches its lists from the network.
    const XCODES: Duration = Duration::from_secs(60);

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
