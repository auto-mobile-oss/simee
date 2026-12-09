//! `cargo xtask desktop-app [--open]`: the desktop window as a folder ready for a release, the
//! Windows counterpart of `scripts/desktop-app.sh` (a macOS bundle). On macOS it calls that script;
//! on Linux it builds the same release executable and prints its path (no packaging). The layout and the README are pure, so tests cover
//! them without a release build.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Failure;

pub const USAGE: &str = "       cargo xtask desktop-app [--open]\n  \
     desktop-app      build the desktop in release and package it (a folder on Windows, simee.app on macOS, the bare exe on Linux)";

/// Parses what follows `desktop-app`: nothing, or `--open`. Returns whether to open the result.
pub fn parse(args: &[String]) -> Result<bool, Failure> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => Ok(false),
        ["--open"] => Ok(true),
        _ => Err(Failure::Usage(crate::usage())),
    }
}

/// Where a Windows package is built and put, relative to the repository root.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    /// The cargo target directory, its own so a `--features tooling` build in `desktop/target/release` survives.
    pub target_dir: PathBuf,
    /// The built executable.
    pub exe: PathBuf,
    /// The folder a release archives.
    pub out_dir: PathBuf,
    /// The files in that folder: name and, for the executable, its source.
    pub packaged_exe: PathBuf,
    pub readme: PathBuf,
}

pub fn layout(root: &Path) -> Layout {
    let target_dir = root.join("desktop").join("target").join("app");
    let release = target_dir.join("release");
    let out_dir = release.join("simee-desktop-windows");
    Layout {
        exe: release.join("simee-desktop.exe"),
        packaged_exe: out_dir.join("simee-desktop.exe"),
        readme: out_dir.join("README.txt"),
        out_dir,
        target_dir,
    }
}

/// The package's README: what is in the folder and how it runs.
pub fn readme(version: &str) -> String {
    format!(
        "simee desktop {version} for Windows\r\n\r\n\
         Run simee-desktop.exe. It needs no installer.\r\n\
         The Android devices it shows come from `emu` and the Android SDK; iOS devices need macOS.\r\n\
         State lives in %LOCALAPPDATA%\\simee (SIMEE_STATE_DIR names another folder).\r\n\
         Docs: https://github.com/auto-mobile-oss/simee/blob/main/docs/development.md#developing-on-windows\r\n"
    )
}

/// The `version = \"...\"` line of a manifest's `[package]`.
pub fn version_of(manifest: &str) -> Option<String> {
    manifest.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"').map(str::to_string))
}

/// What one host runs: pure data, so tests cover every host's plan from Linux.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// macOS: `scripts/desktop-app.sh`, which bundles simee.app.
    Script { open: bool },
    /// Windows and Linux: a release build in its own target directory, then (Windows) a folder.
    Build { cargo_args: Vec<String>, exe: PathBuf, package: bool, open: bool },
}

pub fn plan(root: &Path, os: &str, open: bool) -> Plan {
    if os == "macos" {
        return Plan::Script { open };
    }
    let l = layout(root);
    let windows = os == "windows";
    let manifest = root.join("desktop").join("Cargo.toml");
    let cargo_args = ["build", "--release", "--manifest-path"]
        .map(String::from)
        .into_iter()
        .chain([manifest.display().to_string(), "--target-dir".to_string(), l.target_dir.display().to_string()])
        .collect();
    let exe = if windows { l.packaged_exe } else { l.exe.with_file_name("simee-desktop") };
    Plan::Build { cargo_args, exe, package: windows, open }
}

pub fn run(root: &Path, os: &str, args: &[String]) -> Result<(), Failure> {
    let open = parse(args)?;
    match plan(root, os, open) {
        Plan::Script { open } => {
            let mut cmd = Command::new("bash");
            cmd.arg(root.join("scripts/desktop-app.sh")).current_dir(root);
            if open {
                cmd.arg("--open");
            }
            match cmd.status() {
                Ok(s) if s.success() => Ok(()),
                _ => Err(Failure::Check),
            }
        }
        Plan::Build { cargo_args, exe, package, open } => build(root, &cargo_args, &exe, package, open),
    }
}

fn build(root: &Path, cargo_args: &[String], exe: &Path, package: bool, open: bool) -> Result<(), Failure> {
    let l = layout(root);
    let built = Command::new("cargo").args(cargo_args).status();
    if !matches!(built, Ok(s) if s.success()) {
        return Err(Failure::Check);
    }
    if package {
        let version = std::fs::read_to_string(root.join("desktop/Cargo.toml")).ok().and_then(|m| version_of(&m)).unwrap_or_default();
        let packaged = std::fs::create_dir_all(&l.out_dir)
            .and_then(|()| std::fs::copy(&l.exe, &l.packaged_exe))
            .and_then(|_| std::fs::write(&l.readme, readme(&version)));
        if let Err(e) = packaged {
            eprintln!("desktop-app: packaging {}: {e}", l.out_dir.display());
            return Err(Failure::Check);
        }
        println!("{}", l.out_dir.display());
    } else {
        println!("{}", exe.display());
    }
    if open && Command::new(exe).spawn().is_err() {
        return Err(Failure::Check);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_nothing_or_open() {
        assert_eq!(parse(&args(&[])), Ok(false));
        assert_eq!(parse(&args(&["--open"])), Ok(true));
        assert!(matches!(parse(&args(&["--zip"])), Err(Failure::Usage(_))));
        assert!(matches!(parse(&args(&["--open", "x"])), Err(Failure::Usage(_))));
    }

    #[test]
    fn the_package_is_built_apart_from_the_tooling_build() {
        let l = layout(Path::new("repo"));
        assert_eq!(l.target_dir, Path::new("repo/desktop/target/app"));
        assert_eq!(l.exe, Path::new("repo/desktop/target/app/release/simee-desktop.exe"));
        assert_eq!(l.packaged_exe, l.out_dir.join("simee-desktop.exe"));
        assert_eq!(l.readme, l.out_dir.join("README.txt"));
        assert!(!l.out_dir.starts_with("repo/desktop/target/release"));
    }

    #[test]
    fn the_readme_names_the_version_and_the_exe() {
        let text = readme("1.2.3");
        assert!(text.contains("desktop 1.2.3") && text.contains("simee-desktop.exe"));
    }

    #[test]
    fn the_version_comes_from_the_manifest() {
        assert_eq!(version_of("[package]\nname = \"x\"\nversion = \"0.1.0\"\n").as_deref(), Some("0.1.0"));
        assert_eq!(version_of("[package]\n"), None);
    }

    #[test]
    fn a_bad_argument_fails_before_any_build() {
        assert!(matches!(run(Path::new("."), "linux", &args(&["-x"])), Err(Failure::Usage(_))));
    }

    #[test]
    fn every_host_builds_into_the_same_target_directory() {
        for os in ["windows", "linux"] {
            let Plan::Build { cargo_args, .. } = plan(Path::new("repo"), os, false) else { panic!("{os} builds with cargo") };
            assert_eq!(cargo_args[..3], ["build", "--release", "--manifest-path"]);
            assert!(cargo_args[3].ends_with("Cargo.toml") && cargo_args[3].contains("desktop"));
            assert_eq!(cargo_args[4], "--target-dir");
            assert!(cargo_args[5].ends_with("app") && cargo_args.len() == 6);
        }
    }

    #[test]
    fn windows_packages_a_folder_and_linux_prints_the_bare_exe() {
        let Plan::Build { exe, package, open, .. } = plan(Path::new("repo"), "windows", true) else { panic!() };
        assert!(package && open && exe.ends_with("simee-desktop-windows/simee-desktop.exe"));
        let Plan::Build { exe, package, .. } = plan(Path::new("repo"), "linux", false) else { panic!() };
        assert!(!package);
        assert_eq!(exe, Path::new("repo/desktop/target/app/release/simee-desktop"));
    }

    #[test]
    fn macos_runs_the_script() {
        assert_eq!(plan(Path::new("repo"), "macos", true), Plan::Script { open: true });
    }
}
