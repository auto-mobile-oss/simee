//! `simee ui` (#2082): which desktop build a CLI runs, and where it fetches one from when
//! none is installed. Pure: the CLI looks at the disk, runs curl and tar, and asks the person.
//!
//! The order is a desktop beside the running `simee` (`simee.app` or `simee-desktop` on macOS,
//! `simee-desktop` elsewhere, `simee-desktop.exe` on Windows), then one in the package's prefix
//! (Homebrew's `Cellar/simee/<v>/simee.app` or `libexec/simee.app` beside the `bin/` the CLI
//! resolves into), then on macOS `/Applications/simee.app` and `~/Applications/simee.app` (a cask,
//! or a drag from the dmg), then one fetched earlier into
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
pub const RELEASES: &str = "https://github.com/auto-mobile-oss/simee/releases/download";
/// Under the state directory: one folder per version.
pub const DIR: &str = "desktop";

/// The release targets a desktop is built for.
pub const TARGETS: &[&str] =
    &["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-pc-windows-msvc"];

/// The release target for `os` and `arch` (`std::env::consts`' spelling), `None` where no desktop
/// is published.
pub fn target_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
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
    /// Installed beside the running `simee` (Scoop, an unpacked release).
    BesideCli,
    /// In the prefix of the package the CLI came from (Homebrew's formula).
    Prefix,
    /// An app in `/Applications` or `~/Applications` (a cask, or dragged from the dmg): not
    /// assumed to be the CLI's version.
    Applications,
    /// Fetched earlier into the state directory.
    Fetched,
}

impl Source {
    pub fn describe(self) -> &'static str {
        match self {
            Source::BesideCli => "installed beside simee",
            Source::Prefix => "installed with simee's package",
            Source::Applications => "installed in Applications",
            Source::Fetched => "fetched from the release",
        }
    }

    /// Whether a desktop from here is taken to be the CLI's own version (installed together).
    pub fn matches_cli(self) -> bool {
        !matches!(self, Source::Applications)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: Source,
}

/// Where a desktop may be installed on a host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// The running CLI's own directory, then the one its symlinks resolve into. Scoop runs the real
    /// `apps/simee/current/simee.exe` from its shim, so its `simee-desktop.exe` is beside this.
    pub exe_dirs: Vec<PathBuf>,
    /// The directory the CLI resolves into, after every symlink: Homebrew's
    /// `Cellar/simee/<v>/bin`, whose parent is the formula's prefix.
    pub resolved_dir: Option<PathBuf>,
    /// `/Applications` and `~/Applications` (macOS; empty elsewhere).
    pub apps_dirs: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

/// Every place a desktop may be, in order: each of `exe_dirs` (duplicates dropped) with each of
/// [`beside_entries`]; the prefix above `resolved_dir` (`<prefix>/<entry>`, then
/// `<prefix>/libexec/<entry>`; not on Windows); each of `apps_dirs` (macOS); then the fetched
/// copy of `version` under `state_dir`.
pub fn candidates(places: &Places, version: &str, target: &str) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: Vec<&PathBuf> = Vec::new();
    for dir in &places.exe_dirs {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir);
        for name in beside_entries(target) {
            out.push(Candidate { path: dir.join(name), source: Source::BesideCli });
        }
    }
    let entry = archive_entry(target);
    if !is_windows(target)
        && let Some(prefix) = places.resolved_dir.as_deref().and_then(Path::parent)
    {
        for path in [prefix.join(entry), prefix.join("libexec").join(entry)] {
            if !out.iter().any(|c| c.path == path) {
                out.push(Candidate { path, source: Source::Prefix });
            }
        }
    }
    if is_macos(target) {
        for dir in &places.apps_dirs {
            out.push(Candidate { path: dir.join(entry), source: Source::Applications });
        }
    }
    if let Some(state) = places.state_dir.as_deref() {
        out.push(Candidate { path: fetched_dir(state, version).join(archive_entry(target)), source: Source::Fetched });
    }
    out
}

/// `CFBundleShortVersionString` of an app's `Contents/Info.plist` (XML).
pub fn bundle_version(plist: &str) -> Option<String> {
    crate::plist::parse_dict(plist)?.into_iter().find_map(|(k, v)| match (k.as_str(), v) {
        ("CFBundleShortVersionString", crate::plist::Scalar::String(s)) => Some(s.trim().to_owned()),
        _ => None,
    })
}

/// The note `simee ui` prints before opening a desktop whose version isn't the CLI's: `found` is
/// its `CFBundleShortVersionString`, `None` when that couldn't be read. It still opens; nothing is
/// downloaded over it.
pub fn version_note(path: &Path, found: Option<&str>, cli: &str) -> Option<String> {
    match found {
        Some(v) if v == cli => None,
        Some(v) => Some(format!("{} is version {v}, not this simee's {cli}: opening it anyway", path.display())),
        None => Some(format!("{}'s version can't be read (this simee is {cli}): opening it anyway", path.display())),
    }
}

/// What `simee ui` does next.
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

/// The program and arguments that open `entry` detached, passing `args` on. For a macOS app
/// bundle, Launch Services starts it and `open` returns at once: plain `open <app>` brings a
/// running one to the front, and only when there are arguments to pass does `open -n <app> --args
/// ...` start a new instance (a running app would ignore them). Else the executable itself (the
/// caller spawns it in its own process group and doesn't wait).
pub fn launch_command(entry: &Path, args: &[String]) -> (PathBuf, Vec<String>) {
    if entry.extension().is_some_and(|e| e == "app") {
        let mut a = Vec::new();
        if !args.is_empty() {
            a.push("-n".to_owned());
        }
        a.push(entry.display().to_string());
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
            Approval::Refuse(format!("downloading the desktop needs a yes and nobody can be asked here{note}: run `simee ui --yes`"))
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
        assert_eq!(target_for("linux", "aarch64"), Some("aarch64-unknown-linux-gnu"));
        assert_eq!(target_for("windows", "aarch64"), None);
        for t in TARGETS {
            assert!(["macos", "linux", "windows"].iter().any(|os| ["aarch64", "x86_64"].iter().any(|a| target_for(os, a) == Some(t))));
        }
    }

    #[test]
    fn assets_follow_the_release_naming() {
        assert_eq!(asset_name("0.4.0", "aarch64-apple-darwin"), "simee-desktop-v0.4.0-aarch64-apple-darwin.tar.gz");
        assert_eq!(asset_name("0.4.0", "x86_64-unknown-linux-gnu"), "simee-desktop-v0.4.0-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(asset_name("0.4.0", "aarch64-unknown-linux-gnu"), "simee-desktop-v0.4.0-aarch64-unknown-linux-gnu.tar.gz");
        assert_eq!(asset_name("0.4.0", "x86_64-pc-windows-msvc"), "simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip");
        assert_eq!(
            asset_url("0.4.0", "simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip"),
            "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-desktop-v0.4.0-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(archive_entry("x86_64-apple-darwin"), "simee.app");
        assert_eq!(archive_entry("x86_64-unknown-linux-gnu"), "simee-desktop");
        assert_eq!(archive_entry("aarch64-unknown-linux-gnu"), "simee-desktop");
        assert_eq!(archive_entry("x86_64-pc-windows-msvc"), "simee-desktop.exe");
    }

    fn places(exe_dirs: &[&str], resolved: Option<&str>, apps: &[&str], state: Option<&str>) -> Places {
        Places {
            exe_dirs: exe_dirs.iter().map(PathBuf::from).collect(),
            resolved_dir: resolved.map(PathBuf::from),
            apps_dirs: apps.iter().map(PathBuf::from).collect(),
            state_dir: state.map(PathBuf::from),
        }
    }

    /// Paths compare by component, so a Windows host's `\\` matches the `/` written here.
    fn listed(c: &[Candidate]) -> Vec<(PathBuf, Source)> {
        c.iter().map(|c| (c.path.clone(), c.source)).collect()
    }

    #[test]
    fn homebrew_finds_the_app_in_the_formula_prefix_before_applications_and_the_fetched_copy() {
        let cellar = "/opt/homebrew/Cellar/simee/0.4.0/bin";
        let p = places(
            &["/opt/homebrew/bin", cellar, "/opt/homebrew/bin"],
            Some(cellar),
            &["/Applications", "/Users/u/Applications"],
            Some("/s"),
        );
        let s = |p: &str, src| (PathBuf::from(p), src);
        assert_eq!(
            listed(&candidates(&p, "0.4.0", "aarch64-apple-darwin")),
            vec![
                s("/opt/homebrew/bin/simee.app", Source::BesideCli),
                s("/opt/homebrew/bin/simee-desktop", Source::BesideCli),
                s("/opt/homebrew/Cellar/simee/0.4.0/bin/simee.app", Source::BesideCli),
                s("/opt/homebrew/Cellar/simee/0.4.0/bin/simee-desktop", Source::BesideCli),
                s("/opt/homebrew/Cellar/simee/0.4.0/simee.app", Source::Prefix),
                s("/opt/homebrew/Cellar/simee/0.4.0/libexec/simee.app", Source::Prefix),
                s("/Applications/simee.app", Source::Applications),
                s("/Users/u/Applications/simee.app", Source::Applications),
                s("/s/desktop/0.4.0/simee.app", Source::Fetched),
            ]
        );
    }

    #[test]
    fn scoop_and_linux_tarballs_find_the_desktop_beside_the_cli() {
        // Scoop's shim runs the real `apps/simee/current/simee.exe`, so `current_exe` is there.
        let current = "C:/scoop/apps/simee/current";
        let w = candidates(&places(&[current], Some(current), &["C:/Applications"], None), "0.4.0", "x86_64-pc-windows-msvc");
        assert_eq!(w, vec![Candidate { path: PathBuf::from(current).join("simee-desktop.exe"), source: Source::BesideCli }]);
        let l = candidates(&places(&["/opt/simee"], Some("/opt/simee"), &["/Applications"], None), "0.4.0", "x86_64-unknown-linux-gnu");
        assert_eq!(
            listed(&l),
            vec![
                (PathBuf::from("/opt/simee/simee-desktop"), Source::BesideCli),
                (PathBuf::from("/opt/simee-desktop"), Source::Prefix),
                (PathBuf::from("/opt/libexec/simee-desktop"), Source::Prefix),
            ]
        );
        assert!(!Source::Applications.matches_cli() && Source::Prefix.matches_cli() && Source::BesideCli.matches_cli());
    }

    #[test]
    fn an_app_of_another_version_is_noted_and_still_opened() {
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleName</key><string>simee</string><key>CFBundleShortVersionString</key><string>0.3.9</string></dict></plist>"#;
        assert_eq!(bundle_version(plist).as_deref(), Some("0.3.9"));
        assert_eq!(bundle_version("<plist><dict></dict></plist>"), None);
        let app = Path::new("/Applications/simee.app");
        assert_eq!(version_note(app, Some("0.4.0"), "0.4.0"), None);
        let n = version_note(app, Some("0.3.9"), "0.4.0").expect("a note");
        assert!(n.contains("0.3.9") && n.contains("0.4.0") && n.contains("opening it anyway") && !n.contains('\n'), "{n}");
        assert!(version_note(app, None, "0.4.0").expect("a note").contains("can't be read"));
    }

    #[test]
    fn the_plan_runs_the_first_present_and_update_refetches_only_its_own() {
        let c = candidates(&places(&["/b"], None, &[], Some("/s")), "1.0.0", "x86_64-unknown-linux-gnu");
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
        assert_eq!(a, vec!["-n", "/x/simee.app", "--args", "--scene", "demo"]);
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
            Approval::Refuse(w) => assert!(w.contains("simee ui --yes") && w.contains("`auto` but x"), "{w}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            approval(Decision::Refuse("policy: download is `never`".into()), true, true),
            Approval::Refuse("policy: download is `never`".into())
        );
    }
}
