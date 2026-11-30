//! Probing this host for Xcodes and applying [`crate::xcode::choose`]: the thin filesystem side.
//! One resolution per process, shared by the service connection, `doctor`, and every child process
//! that needs the toolchain (`xcrun`, `simctl`, clang, swiftc).

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use crate::support::{xcode_app, xcode_version};
use crate::xcode::{Candidate, Choice, Source, choose, not_found, simulator_kit_paths};

/// Where `xcode-select -s` records the selected developer directory.
pub const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";

/// The outcome of looking for an Xcode: the choice, or the message naming what was tried; and
/// everything that was found either way.
#[derive(Clone, Debug)]
pub struct Resolution {
    pub chosen: Result<Choice, String>,
    pub tried: Vec<Candidate>,
}

fn candidate(dir: &str, source: Source) -> Candidate {
    let dir = dir.trim_end_matches('/').to_owned();
    let exists = Path::new(&dir).is_dir();
    let simulator_kit = exists && simulator_kit_paths(&dir).iter().any(|p| Path::new(p).is_file());
    let version = xcode_app(&dir)
        .and_then(|app| std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok())
        .and_then(|plist| xcode_version(&plist))
        .map(|v| v.0);
    Candidate { dir, source, exists, simulator_kit, version }
}

/// The Xcode apps in `/Applications` and `~/Applications` (`Xcode*.app`), as developer directories.
fn installed() -> Vec<Candidate> {
    installed_dirs().iter().map(|d| candidate(d, Source::Installed)).collect()
}

/// The developer directories of the Xcode apps in `/Applications` and `~/Applications`
/// (`Xcode*.app`), sorted.
pub fn installed_dirs() -> Vec<String> {
    let mut roots = vec![Path::new("/Applications").to_path_buf()];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(Path::new(&home).join("Applications"));
    }
    let mut apps: Vec<String> = roots
        .iter()
        .filter_map(|r| std::fs::read_dir(r).ok())
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("Xcode") && n.ends_with(".app")
        })
        .map(|e| format!("{}/Contents/Developer", e.path().display()))
        .collect();
    apps.sort();
    apps
}

fn probe() -> Resolution {
    let mut tried = Vec::new();
    if cfg!(target_os = "macos") {
        // Stage by stage, so a healthy selection costs no process spawn and no directory scan.
        if let Some(target) =
            std::fs::read_link(XCODE_SELECT_LINK).ok().filter(|t| t.is_absolute()).and_then(|t| t.to_str().map(str::to_owned))
        {
            tried.push(candidate(&target, Source::Link));
        }
        if choose(&tried).is_none()
            && let Ok(out) = Command::new("/usr/bin/xcode-select").arg("-p").output()
        {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if out.status.success() && !dir.is_empty() && !tried.iter().any(|c| c.dir == dir.trim_end_matches('/')) {
                tried.push(candidate(&dir, Source::XcodeSelect));
            }
        }
        if choose(&tried).is_none() {
            tried.extend(installed());
        }
    }
    let chosen = choose(&tried).ok_or_else(|| not_found(&tried));
    if let Ok(c) = &chosen
        && c.source == Source::Installed
    {
        eprintln!("simee: using Xcode at {} ({}); `sudo xcode-select -s` would make it the system's", c.dir, c.reason);
    }
    Resolution { chosen, tried }
}

/// The Xcode to use: `DEVELOPER_DIR`, else the first that works in the order of
/// [`crate::xcode`]. The environment is read on every call, the rest once per process (every
/// context, API connection, capture and boot thread asks). A fallback to an installed Xcode is
/// logged to stderr once.
pub fn resolve() -> Resolution {
    if let Some(dir) = std::env::var("DEVELOPER_DIR").ok().filter(|d| !d.is_empty()) {
        let c = candidate(&dir, Source::Env);
        return Resolution { chosen: choose(std::slice::from_ref(&c)).ok_or_else(String::new), tried: vec![c] };
    }
    static SELECTED: OnceLock<Resolution> = OnceLock::new();
    SELECTED.get_or_init(probe).clone()
}

/// The developer directory to use, or the message naming what was tried.
pub fn developer_dir() -> Result<String, String> {
    resolve().chosen.map(|c| c.dir)
}

/// Gives `cmd` the chosen `DEVELOPER_DIR`, when one was chosen: a child that runs `xcrun`,
/// `simctl` or a compiler then finds the same Xcode simee does, whatever `xcode-select` says.
pub fn apply(cmd: &mut Command) -> &mut Command {
    apply_dir(cmd, developer_dir().ok())
}

fn apply_dir(cmd: &mut Command, dir: Option<String>) -> &mut Command {
    match dir {
        Some(dir) => cmd.env("DEVELOPER_DIR", dir),
        None => cmd,
    }
}

/// `/usr/bin/xcrun` with [`apply`]'s environment.
pub fn xcrun() -> Command {
    let mut cmd = Command::new("/usr/bin/xcrun");
    apply(&mut cmd);
    cmd
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // Xcode's paths are Unix paths (`candidate` matches `.app/Contents/Developer` with `/`), so the fake
    // tree is built where `/` is the separator.
    #[cfg(unix)]
    #[test]
    fn candidate_reads_a_fake_xcode_tree() {
        let root = std::env::temp_dir().join(format!("simee-xcode-{}", std::process::id()));
        let app = root.join("Xcode-27.2.0.app");
        let dev = app.join("Contents/Developer");
        let kit = app.join("Contents/SharedFrameworks/SimulatorKit.framework");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&kit).unwrap();
        std::fs::write(kit.join("SimulatorKit"), b"").unwrap();
        std::fs::write(
            app.join("Contents/version.plist"),
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>27.2</string></dict></plist>",
        )
        .unwrap();
        let got = candidate(dev.to_str().unwrap(), Source::Installed);
        assert!(got.exists && got.simulator_kit, "{got:?}");
        assert_eq!(got.version, Some(crate::support::Version::new(27, 2, 0)));
        let missing = candidate(root.join("Xcode.app/Contents/Developer").to_str().unwrap(), Source::Link);
        assert!(!missing.exists && !missing.simulator_kit);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_chosen_developer_dir_is_applied_to_children_and_none_leaves_them_alone() {
        let mut cmd = Command::new("/usr/bin/true");
        apply_dir(&mut cmd, Some("/x/Xcode.app/Contents/Developer".to_owned()));
        assert!(cmd.get_envs().any(|(k, v)| k == "DEVELOPER_DIR" && v.is_some_and(|v| v == "/x/Xcode.app/Contents/Developer")));
        let mut bare = Command::new("/usr/bin/true");
        apply_dir(&mut bare, None);
        assert!(bare.get_envs().next().is_none());
    }
}
