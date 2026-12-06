//! `simee desktop` (#2082): which desktop build a CLI runs, and where it fetches one from when
//! none is installed. Pure: the CLI looks at the disk, runs curl and tar, and asks the person.
//!
//! The order is a desktop beside the running `simee` (`simee.app` or `simee-desktop` on macOS,
//! `simee-desktop` elsewhere, `simee-desktop.exe` on Windows), then one fetched earlier into
//! `<state dir>/desktop/<version>/`, then a download of the release asset for the CLI's own
//! version: `simee-desktop-v<version>-<target>.tar.gz` (`.zip` on Windows) with its `.sha256` in
//! `shasum -a 256` format, from the `v<version>` GitHub release. The first download goes through
//! the tooling approval policy's download class (`sim_core::tooling_policy`) as the item
//! [`ITEM`] at the revision `<version>`.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::tooling_policy::Decision;

/// The policy's item id for the desktop's download (pins and the lock file name it).
pub const ITEM: &str = "simee-desktop";
/// Where releases are downloaded from.
pub const RELEASES: &str = "https://github.com/kaeawc/simee/releases/download";
/// Under the state directory: one folder per version.
pub const DIR: &str = "desktop";

/// The release targets a desktop is built for.
pub const TARGETS: &[&str] = &["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"];

/// The release target for `os` and `arch` (`std::env::consts`' spelling), `None` where no desktop
/// is published.
pub fn target_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

/// [`target_for`] this host, or why there is no desktop release for it.
pub fn host_target() -> Result<&'static str, String> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    target_for(os, arch).ok_or_else(|| format!("no desktop release is built for {os} on {arch}: build it from source (docs/desktop.md)"))
}

fn is_windows(target: &str) -> bool {
    target.ends_with("-windows-msvc")
}

fn is_macos(target: &str) -> bool {
    target.ends_with("-apple-darwin")
}

/// The release asset for `version` (no leading `v`) on `target`.
pub fn asset_name(version: &str, target: &str) -> String {
    let ext = if is_windows(target) { "zip" } else { "tar.gz" };
    format!("simee-desktop-v{version}-{target}.{ext}")
}

/// Where `asset` of release `version` is downloaded from.
pub fn asset_url(version: &str, asset: &str) -> String {
    format!("{RELEASES}/v{version}/{asset}")
}

/// What an archive for `target` holds at its top level, and what a fetch runs.
pub fn archive_entry(target: &str) -> &'static str {
    if is_macos(target) {
        "simee.app"
    } else if is_windows(target) {
        "simee-desktop.exe"
    } else {
        "simee-desktop"
    }
}

/// The names a desktop installed beside the CLI may have, in the order they are tried.
pub fn beside_entries(target: &str) -> &'static [&'static str] {
    if is_macos(target) {
        &["simee.app", "simee-desktop"]
    } else if is_windows(target) {
        &["simee-desktop.exe"]
    } else {
        &["simee-desktop"]
    }
}

/// `<state dir>/desktop/<version>/`: where a fetch unpacks.
pub fn fetched_dir(state_dir: &Path, version: &str) -> PathBuf {
    state_dir.join(DIR).join(version)
}

/// Where a desktop came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Installed beside the running `simee` (Homebrew, Scoop, an unpacked release).
    BesideCli,
    /// Fetched earlier into the state directory.
    Fetched,
}

impl Source {
    pub fn describe(self) -> &'static str {
        match self {
            Source::BesideCli => "installed beside simee",
            Source::Fetched => "fetched from the release",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: Source,
}

/// Every place a desktop may be, in order: each of `exe_dirs` (the CLI's own directory, then the
/// one its symlink points into, duplicates dropped) with each of [`beside_entries`], then the
/// fetched copy of `version` under `state_dir`.
pub fn candidates(exe_dirs: &[PathBuf], state_dir: Option<&Path>, version: &str, target: &str) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: Vec<&PathBuf> = Vec::new();
    for dir in exe_dirs {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir);
        for name in beside_entries(target) {
            out.push(Candidate { path: dir.join(name), source: Source::BesideCli });
        }
    }
    if let Some(state) = state_dir {
        out.push(Candidate { path: fetched_dir(state, version).join(archive_entry(target)), source: Source::Fetched });
    }
    out
}

/// What `simee desktop` does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Run(Candidate),
    /// Download the release asset (none found, or `--update`).
    Fetch,
}

/// The first of `candidates` that `exists` says is there, unless `update` asks for a fresh fetch.
/// `--update` refetches only what a fetch owns: a desktop beside the CLI is the package manager's
/// and still wins.
pub fn plan(candidates: &[Candidate], update: bool, exists: impl Fn(&Path) -> bool) -> Step {
    candidates
        .iter()
        .filter(|c| !(update && c.source == Source::Fetched))
        .find(|c| exists(&c.path))
        .map_or(Step::Fetch, |c| Step::Run(c.clone()))
}

/// The program and arguments that open `entry` detached, passing `args` on: `open <app> --args
/// ...` for a macOS app bundle (Launch Services starts it; `open` returns at once), else the
/// executable itself (the caller spawns it in its own process group and doesn't wait).
pub fn launch_command(entry: &Path, args: &[String]) -> (PathBuf, Vec<String>) {
    if entry.extension().is_some_and(|e| e == "app") {
        let mut a = vec![entry.display().to_string()];
        if !args.is_empty() {
            a.push("--args".into());
            a.extend(args.iter().cloned());
        }
        return (PathBuf::from("/usr/bin/open"), a);
    }
    (entry.to_path_buf(), args.to_vec())
}

/// The SHA-256 a `.sha256` file gives for `asset`: `shasum -a 256`'s `<hex>  <name>` (or
/// `<hex> *<name>`, binary mode), or the bare hash. Lowercase. A line that names another file, or
/// a hash that isn't 64 hex digits, is an error.
pub fn parse_sha256(text: &str, asset: &str) -> Result<String, String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).ok_or_else(|| format!("{asset}.sha256 is empty"))?;
    let mut parts = line.splitn(2, char::is_whitespace);
    let hash = parts.next().unwrap_or_default();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{asset}.sha256 doesn't start with a SHA-256: {line:?}"));
    }
    if let Some(name) = parts.next().map(|n| n.trim().trim_start_matches('*')).filter(|n| !n.is_empty()) {
        // shasum prints the path it was given; compare the file name.
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base != asset {
            return Err(format!("{asset}.sha256 is for {base}, not {asset}"));
        }
    }
    Ok(hash.to_ascii_lowercase())
}

/// Lowercase hex SHA-256 of everything `r` reads, streamed.
pub fn sha256_hex(mut r: impl std::io::Read) -> std::io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        h.update(&buf[..n]);
    }
}

/// Whether a download may start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    Go,
    /// Ask the person at the terminal; the policy's note, when it has one.
    Ask(Option<String>),
    Refuse(String),
}

/// The policy's `decision` about the download, with `--yes` and whether a person can be asked.
/// `--yes` answers `ask` and never overrides `never` or a pin. When nobody can be asked (no
/// terminal), `ask` refuses with the command that allows it.
pub fn approval(decision: Decision, yes: bool, interactive: bool) -> Approval {
    match decision {
        Decision::Allow => Approval::Go,
        Decision::Refuse(why) => Approval::Refuse(why),
        Decision::Ask(_) if yes => Approval::Go,
        Decision::Ask(why) if interactive => Approval::Ask(why),
        Decision::Ask(why) => {
            let note = why.map(|w| format!(" ({w})")).unwrap_or_default();
            Approval::Refuse(format!("downloading the desktop needs a yes and nobody can be asked here{note}: run `simee desktop --yes`"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    #[test]
    fn every_published_target_maps_from_the_host() {
        assert_eq!(target_for("macos", "aarch64"), Some("aarch64-apple-darwin"));
        assert_eq!(target_for("macos", "x86_64"), Some("x86_64-apple-darwin"));
        assert_eq!(target_for("linux", "x86_64"), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(target_for("windows", "x86_64"), Some("x86_64-pc-windows-msvc"));
        assert_eq!(target_for("linux", "aarch64"), None);
        assert_eq!(target_for("windows", "aarch64"), None);
        for t in TARGETS {
            assert!(["macos", "linux", "windows"].iter().any(|os| ["aarch64", "x86_64"].iter().any(|a| target_for(os, a) == Some(t))));
        }
    }

    #[test]
    fn assets_follow_the_release_naming() {
        assert_eq!(asset_name("0.4.0", "aarch64-apple-darwin"), "simee-desktop-v0.4.0-aarch64-apple-darwin.tar.gz");
        assert_eq!(asset_name("0.4.0", "x86_64-unknown-linux-gnu"), "simee-desktop-v0.4.0-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(asset_name("0.4.0", "x86_64-pc-windows-msvc"), "simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip");
        assert_eq!(
            asset_url("0.4.0", "simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip"),
            "https://github.com/kaeawc/simee/releases/download/v0.4.0/simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(archive_entry("x86_64-apple-darwin"), "simee.app");
        assert_eq!(archive_entry("x86_64-unknown-linux-gnu"), "simee-desktop");
        assert_eq!(archive_entry("x86_64-pc-windows-msvc"), "simee-desktop.exe");
    }

    #[test]
    fn beside_the_cli_comes_before_the_fetched_copy() {
        let bin = PathBuf::from("/opt/homebrew/bin");
        let cellar = PathBuf::from("/opt/homebrew/Cellar/simee/0.4.0/bin");
        let c = candidates(&[bin.clone(), cellar.clone(), bin.clone()], Some(Path::new("/s")), "0.4.0", "aarch64-apple-darwin");
        let paths: Vec<_> = c.iter().map(|c| (c.path.clone(), c.source)).collect();
        assert_eq!(
            paths,
            vec![
                (bin.join("simee.app"), Source::BesideCli),
                (bin.join("simee-desktop"), Source::BesideCli),
                (cellar.join("simee.app"), Source::BesideCli),
                (cellar.join("simee-desktop"), Source::BesideCli),
                (PathBuf::from("/s/desktop/0.4.0/simee.app"), Source::Fetched),
            ]
        );
        let w = candidates(&[PathBuf::from("C:/scoop/apps/simee/current")], None, "0.4.0", "x86_64-pc-windows-msvc");
        assert_eq!(w, vec![Candidate { path: PathBuf::from("C:/scoop/apps/simee/current/simee-desktop.exe"), source: Source::BesideCli }]);
    }

    #[test]
    fn the_plan_runs_the_first_present_and_update_refetches_only_its_own() {
        let c = candidates(&[PathBuf::from("/b")], Some(Path::new("/s")), "1.0.0", "x86_64-unknown-linux-gnu");
        let fetched = PathBuf::from("/s/desktop/1.0.0/simee-desktop");
        assert_eq!(plan(&c, false, |_| false), Step::Fetch);
        assert_eq!(plan(&c, false, |p| p == fetched), Step::Run(c[1].clone()));
        assert_eq!(plan(&c, true, |p| p == fetched), Step::Fetch);
        assert_eq!(plan(&c, true, |_| true), Step::Run(c[0].clone()));
        assert_eq!(plan(&c, false, |_| true), Step::Run(c[0].clone()));
    }

    #[test]
    fn an_app_opens_through_launch_services_and_a_binary_runs_itself() {
        let (p, a) = launch_command(Path::new("/x/simee.app"), &[]);
        assert_eq!((p, a), (PathBuf::from("/usr/bin/open"), vec!["/x/simee.app".to_owned()]));
        let (p, a) = launch_command(Path::new("/x/simee.app"), &["--scene".into(), "demo".into()]);
        assert_eq!(a, vec!["/x/simee.app", "--args", "--scene", "demo"]);
        assert_eq!(p, PathBuf::from("/usr/bin/open"));
        let (p, a) = launch_command(Path::new("/x/simee-desktop"), &["-v".into()]);
        assert_eq!((p, a), (PathBuf::from("/x/simee-desktop"), vec!["-v".to_owned()]));
    }

    #[test]
    fn sha256_files_parse_in_shasum_format() {
        let h = "AB".repeat(32);
        let asset = "simee-desktop-v1-x.tar.gz";
        assert_eq!(parse_sha256(&format!("{h}  {asset}\n"), asset), Ok("ab".repeat(32)));
        assert_eq!(parse_sha256(&format!("{h} *dist/{asset}"), asset), Ok("ab".repeat(32)));
        assert_eq!(parse_sha256(&format!("\n{h}\n"), asset), Ok("ab".repeat(32)));
        assert!(parse_sha256(&format!("{h}  other.tar.gz"), asset).expect_err("fails").contains("is for other.tar.gz"));
        assert!(parse_sha256("abc  x", asset).is_err());
        assert!(parse_sha256(&format!("{}  {asset}", "g".repeat(64)), asset).is_err());
        assert!(parse_sha256("  \n", asset).expect_err("fails").contains("empty"));
    }

    #[test]
    fn sha256_is_streamed_lowercase_hex() {
        assert_eq!(sha256_hex(&b"abc"[..]).expect("ok"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(std::io::repeat(0).take(0)).expect("ok"), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn approval_follows_the_policy_and_never_assumes_a_yes() {
        assert_eq!(approval(Decision::Allow, false, false), Approval::Go);
        assert_eq!(approval(Decision::Ask(None), true, false), Approval::Go);
        assert_eq!(approval(Decision::Ask(None), false, true), Approval::Ask(None));
        match approval(Decision::Ask(Some("download is `auto` but x".into())), false, false) {
            Approval::Refuse(w) => assert!(w.contains("simee desktop --yes") && w.contains("`auto` but x"), "{w}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            approval(Decision::Refuse("policy: download is `never`".into()), true, true),
            Approval::Refuse("policy: download is `never`".into())
        );
    }
}
