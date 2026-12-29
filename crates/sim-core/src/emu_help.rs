//! What to tell someone whose `emu` is missing or unsigned (#2368): where simee looked, the
//! install route for the package they run, and the `codesign` command that works outside a
//! checkout. Pure text and path logic; the callers do the probing and the file writes.

use std::path::{Path, PathBuf};

use crate::exe::{self, Os};

/// The hypervisor entitlement plist, embedded so the `codesign` command has a file to name on a
/// machine without a checkout (a test keeps it equal to `scripts/hypervisor.entitlements`).
pub const ENTITLEMENTS: &str = include_str!("emu_hypervisor.entitlements");

/// How the running simee was installed, from where its executable lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    Homebrew,
    Scoop,
    /// A cargo build in a checkout (`target/<profile>/`).
    Checkout,
    /// A release archive (`.tar.gz`, `.zip`, `.msi`) or anything else.
    Archive,
}

impl Package {
    /// The package type of the simee executable at `exe` (symlinks already resolved by the caller).
    pub fn of(exe: Option<&Path>) -> Self {
        let p = exe.map(|e| e.to_string_lossy().replace('\\', "/").to_lowercase()).unwrap_or_default();
        if p.contains("/target/release/") || p.contains("/target/debug/") {
            Self::Checkout
        } else if p.contains("/cellar/") || p.contains("/linuxbrew/") || p.starts_with("/opt/homebrew/bin/") {
            Self::Homebrew
        } else if p.contains("/scoop/") {
            Self::Scoop
        } else {
            Self::Archive
        }
    }

    /// The command or step that puts an `emu` where simee looks.
    pub fn install_route(self) -> &'static str {
        match self {
            Self::Homebrew => "`brew reinstall kaeawc/tap/simee` (emu ships in the formula beside simee)",
            Self::Scoop => "`scoop install simee` (emu ships in the package beside simee)",
            Self::Checkout => "`cargo build --release -p simee-emu`",
            Self::Archive => {
                "unpack the release archive for this host (docs/install.md): `emu` sits beside `simee` in it; or point SIMEE_EMU at one"
            }
        }
    }
}

/// The absolute path a wrapper script runs: its `exec "<path>" "$@"` line, as Homebrew's
/// `write_exec_script` writes. `None` for a file that isn't a script or starts something else.
pub fn exec_target(text: &str) -> Option<PathBuf> {
    let mut lines = text.strip_prefix("#!")?.lines().skip(1);
    let path = lines.find_map(|l| l.trim().strip_prefix("exec \"")?.strip_suffix("\" \"$@\""))?;
    (path.starts_with('/') && !path.contains(['"', '$', '`', '\\'])).then(|| PathBuf::from(path))
}

/// Every place simee looks for `emu`, in the order it looks, as text. `explicit` is `$SIMEE_EMU`
/// (or `$EMU_BIN`); `candidates` is the resolver's own ordered file list, each with a label (so
/// this list cannot drift from `sim-android`'s `choose_emu`); `path` is `$PATH`.
pub fn places(os: Os, explicit: Option<&Path>, candidates: &[(String, PathBuf)], path: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    match explicit {
        // An explicit path is used as given: nothing else is searched while it is set.
        Some(p) => return vec![format!("SIMEE_EMU: {} (used as given; unset SIMEE_EMU to search the other places)", p.display())],
        None => out.push("SIMEE_EMU: not set".to_owned()),
    }
    for (label, p) in candidates {
        out.push(format!("{label}: {}", p.display()));
    }
    out.push(match path {
        Some(p) => {
            let n = exe::split_path(p, os).len();
            format!("PATH: {n} director{}", if n == 1 { "y" } else { "ies" })
        }
        None => "PATH: not set".to_owned(),
    });
    out
}

/// The error for an `emu` that is nowhere: the places tried and the install route.
pub fn not_found(places: &[String], package: Package) -> String {
    let mut s = String::from("emu (the Android emulator) was not found. Looked in:");
    for p in places {
        s.push_str("\n  ");
        s.push_str(p);
    }
    s.push_str("\nTo get it: ");
    s.push_str(package.install_route());
    s.push_str("; SIMEE_EMU=/path/to/emu picks one explicitly.");
    s
}

/// Where the entitlements plist is written: `<state dir>/hypervisor.entitlements`.
pub fn entitlements_path(state_dir: &Path) -> PathBuf {
    state_dir.join("hypervisor.entitlements")
}

/// The command that signs `emu` so it may create a VM, naming the plist by its absolute path.
pub fn codesign_command(entitlements: &Path, emu: &Path) -> String {
    format!("codesign -s - -f --entitlements {} {}", entitlements.display(), emu.display())
}

/// Writes [`ENTITLEMENTS`] to [`entitlements_path`] (once: an identical file stays as is) and
/// returns where it is.
pub fn write_entitlements(state_dir: &Path) -> std::io::Result<PathBuf> {
    let path = entitlements_path(state_dir);
    if std::fs::read_to_string(&path).is_ok_and(|t| t == ENTITLEMENTS) {
        return Ok(path);
    }
    std::fs::create_dir_all(state_dir)?;
    // Write beside it and rename, so a concurrent codesign never reads a truncated file.
    let tmp = state_dir.join(format!(".hypervisor.entitlements.{}.tmp", std::process::id()));
    std::fs::write(&tmp, ENTITLEMENTS)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(path)
}

/// The line `emu` prints after `HV_DENIED`: the full signing command, plist written to the state
/// directory first. When the plist can't be written, the command is still named with where it
/// would go and why it wasn't made.
pub fn sign_hint(state_dir: Option<&Path>, emu: &Path) -> String {
    let Some(dir) = state_dir else {
        return format!(
            "sign it: write the plist below to a file and run `codesign -s - -f --entitlements <file> {}`\n{ENTITLEMENTS}",
            emu.display()
        );
    };
    match write_entitlements(dir) {
        Ok(path) => format!("sign it with: {}", codesign_command(&path, emu)),
        Err(e) => format!("sign it with: {} (could not write {}: {e})", codesign_command(&entitlements_path(dir), emu), dir.display()),
    }
}

/// Why a launcher or emu that exited before booting did, from what it left: its last log line,
/// else a plain statement that it wrote nothing (a launcher that fails before emu starts logs
/// its own stderr there, since both share the file).
pub fn exit_reason(last_line: &str) -> String {
    if last_line.trim().is_empty() {
        "it wrote nothing before exiting (no emu at that path, or the launcher failed before starting it)".to_owned()
    } else {
        last_line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_script_names_the_program_it_starts() {
        let brew = "#!/bin/bash\nexec \"/opt/homebrew/Cellar/simee/0.7.0/libexec/emu\" \"$@\"\n";
        assert_eq!(exec_target(brew), Some(PathBuf::from("/opt/homebrew/Cellar/simee/0.7.0/libexec/emu")));
        assert_eq!(exec_target(&brew.replace("#!/bin/bash\n", "")), None, "not a script");
        assert_eq!(exec_target("#!/bin/sh\nexec \"$HOME/emu\" \"$@\"\n"), None, "a path only a shell can read");
        assert_eq!(exec_target("#!/bin/sh\nexec \"emu\" \"$@\"\n"), None, "not absolute");
        assert_eq!(exec_target("#!/bin/sh\necho hi\n"), None);
    }

    #[test]
    fn the_embedded_plist_is_the_scripts_one() {
        let on_disk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/hypervisor.entitlements");
        if let Ok(t) = std::fs::read_to_string(on_disk) {
            assert_eq!(t, ENTITLEMENTS);
        }
        assert!(ENTITLEMENTS.contains("<key>com.apple.security.hypervisor</key>"));
    }

    #[test]
    fn package_type_comes_from_the_exe_path() {
        let of = |p: &str| Package::of(Some(Path::new(p)));
        assert_eq!(of("/opt/homebrew/Cellar/simee/1.0/bin/simee"), Package::Homebrew);
        assert_eq!(of("/home/linuxbrew/.linuxbrew/Cellar/simee/1.0/bin/simee"), Package::Homebrew);
        assert_eq!(of("C:\\Users\\a\\scoop\\apps\\simee\\current\\simee.exe"), Package::Scoop);
        assert_eq!(of("/src/simee/target/release/simee"), Package::Checkout);
        assert_eq!(of("/opt/homebrew/src/simee/target/release/simee"), Package::Checkout);
        assert_eq!(of("/Users/a/code/homebrew/simee/target/debug/simee"), Package::Checkout);
        assert_eq!(of("/Users/a/code/homebrew/simee-1.0/simee"), Package::Archive);
        assert_eq!(of("/opt/homebrew/bin/simee"), Package::Homebrew);
        assert_eq!(of("/usr/local/bin/simee"), Package::Archive);
        assert_eq!(Package::of(None), Package::Archive);
    }

    #[test]
    fn the_message_lists_every_place_and_the_route() {
        let exe = Path::new("/opt/homebrew/Cellar/simee/1.0/bin/simee");
        let cands = vec![
            ("beside this executable".to_owned(), PathBuf::from("/opt/homebrew/Cellar/simee/1.0/bin/emu")),
            ("a checkout's release build".to_owned(), PathBuf::from("/src/target/release/emu")),
            ("a checkout's debug build".to_owned(), PathBuf::from("/src/target/debug/emu")),
        ];
        let given = places(Os::Unix, Some(Path::new("/nonexistent/emu")), &cands, None);
        assert_eq!(given.len(), 1);
        assert!(given[0].starts_with("SIMEE_EMU: /nonexistent/emu"), "{given:?}");
        let places = places(Os::Unix, None, &cands, Some("/usr/bin:/bin"));
        let msg = not_found(&places, Package::of(Some(exe)));
        for want in [
            "SIMEE_EMU: not set",
            "beside this executable: /opt/homebrew/Cellar/simee/1.0/bin/emu",
            "/src/target/release/emu",
            "PATH: 2 directories",
            "brew reinstall kaeawc/tap/simee",
        ] {
            assert!(msg.contains(want), "{want}: {msg}");
        }
        let unset = self::places(Os::Windows, None, &[], None);
        assert_eq!(unset[0], "SIMEE_EMU: not set");
        assert!(unset.last().is_some_and(|l| l == "PATH: not set"));
    }

    #[test]
    fn each_package_type_has_its_own_route() {
        assert!(Package::Scoop.install_route().contains("scoop"));
        assert!(Package::Checkout.install_route().contains("cargo build --release -p simee-emu"));
        assert!(Package::Archive.install_route().contains("SIMEE_EMU"));
    }

    #[test]
    fn hv_denied_hint_writes_the_plist_and_names_the_full_command() {
        let dir = std::env::temp_dir().join(format!("emu-help-{}", std::process::id()));
        let hint = sign_hint(Some(&dir), Path::new("/opt/homebrew/bin/emu"));
        let want = format!("codesign -s - -f --entitlements {} /opt/homebrew/bin/emu", dir.join("hypervisor.entitlements").display());
        assert!(hint.contains(&want), "{hint}");
        assert_eq!(std::fs::read_to_string(dir.join("hypervisor.entitlements")).expect("written"), ENTITLEMENTS);
        assert!(sign_hint(None, Path::new("emu")).contains("com.apple.security.hypervisor"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_reason_says_so() {
        assert!(exit_reason("  ").contains("wrote nothing"));
        assert_eq!(exit_reason("sign-run.sh: codesign failed"), "sign-run.sh: codesign failed");
    }
}
