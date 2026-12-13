//! The gfxstream renderer from simee's fork (auto-mobile-oss/gfxstream, #3098), as an overlay of
//! Google's `lib64`.
//!
//! `renderer-pin.txt` names one release tag and, per host, an archive pinned by size and SHA-256.
//! An install copies a base `lib64` (Google's: the SDK's `emulator/lib64`, else simee's own
//! install; hard links where the volume allows) into `<sdk>/simee/renderer-fork/<tag>/lib64`,
//! with the fork's `libgfxstream_backend` in place of the base's. ANGLE, SwiftShader, the Vulkan
//! loader and the ICDs keep coming from Google. Where Google ships nothing (arm64 Linux) the
//! install holds the backend alone. Fork installs live beside, never inside, `<sdk>/simee/renderer`:
//! that directory's names are SDK revisions and its `current` link follows them.
//!
//! Which one loads is [`Preference`]: Google's prebuilt unless `SIMEE_RENDERER_SOURCE=fork`,
//! except on arm64 Linux, which defaults to the fork. A preferred source that isn't installed
//! falls back to the other ([`crate::renderer::choose`]).
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use crate::renderer::{self, BACKEND};
use crate::{Download, Error, Host, Result, Revision, Sdk, TempDir, io, replace_dir, stage};

/// The text of `renderer-pin.txt`.
const PIN: &str = include_str!("../renderer-pin.txt");
/// Where the fork's releases are served from.
pub const RELEASES_URL: &str = "https://github.com/auto-mobile-oss/gfxstream/releases/download/";
/// The environment variable that picks the renderer source: `prebuilt` (Google's) or `fork`.
pub const SOURCE_ENV: &str = "SIMEE_RENDERER_SOURCE";
/// A mirror (or `file://` directory) of [`RELEASES_URL`]; archives are checked against the pin either way.
pub const BASE_URL_ENV: &str = "SIMEE_GFXSTREAM_BASE_URL";
/// In each install: what it was built from ([`Marker`]).
pub const MARKER: &str = "fork.properties";
/// The package name fork installs are recorded under in the history.
pub const HISTORY_PACKAGE: &str = "simee;renderer-fork";
/// Installs kept: the newest and the one before it, which a running emu may still load from.
pub const KEEP: usize = 2;

/// `<sdk>/simee/renderer-fork`.
pub fn root(sdk_root: &Path) -> PathBuf {
    sdk_root.join("simee/renderer-fork")
}

/// `<sdk>/simee/renderer-fork/<release>`.
pub fn dir(sdk_root: &Path, release: &str) -> PathBuf {
    root(sdk_root).join(release)
}

/// One host's archive in the pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub host: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// The release the pin names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub release: String,
    pub commit: String,
    pub upstream: String,
    pub assets: Vec<Asset>,
}

impl Pin {
    /// The archive for `host`, when the release has one.
    pub fn asset_for(&self, host: Host) -> Option<&Asset> {
        let key = host_key(host)?;
        self.assets.iter().find(|a| a.host == key)
    }
}

/// The pin's name for `host`: the hosts the fork builds for.
pub fn host_key(host: Host) -> Option<&'static str> {
    match (host.os, host.arch) {
        ("macosx", "aarch64") => Some("macos-arm64"),
        ("linux", "x64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parses a pin file; an error for one that is malformed (every field is required, every digest
/// is 64 lowercase hex digits, no host appears twice).
pub fn parse_pin(text: &str) -> Result<Pin> {
    let bad = |what: String| Error::Manifest(format!("renderer-pin.txt: {what}"));
    let lines: Vec<(&str, &str)> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let one = |key: &str| {
        lines.iter().find(|(k, v)| *k == key && !v.is_empty()).map(|(_, v)| (*v).to_owned()).ok_or_else(|| bad(format!("no {key}")))
    };
    let release = one("release")?;
    if !valid_tag(&release) {
        return Err(bad(format!("release {release:?} is not a tag name")));
    }
    let (commit, upstream) = (one("commit")?, one("upstream")?);
    if !hex(&commit, 40) || !hex(&upstream, 40) {
        return Err(bad("commit and upstream are 40 lowercase hex digits".into()));
    }
    let mut assets: Vec<Asset> = Vec::new();
    for (_, v) in lines.iter().filter(|(k, _)| *k == "asset") {
        let f: Vec<&str> = v.split_whitespace().collect();
        let [host, file, size, sha256] = f.as_slice() else {
            return Err(bad(format!("asset {v:?}: expected `<host> <file> <size> <sha256>`")));
        };
        if !hex(sha256, 64) {
            return Err(bad(format!("asset {host}: sha256 is 64 lowercase hex digits")));
        }
        if file.contains('/') || file.contains("..") {
            return Err(bad(format!("asset {host}: {file:?} is not a file name")));
        }
        let size = size.parse().map_err(|_| bad(format!("asset {host}: size is not a number")))?;
        if assets.iter().any(|a| a.host == *host) {
            return Err(bad(format!("asset {host} appears twice")));
        }
        assets.push(Asset { host: (*host).to_owned(), file: (*file).to_owned(), size, sha256: (*sha256).to_owned() });
    }
    if assets.is_empty() {
        return Err(bad("no asset".into()));
    }
    Ok(Pin { release, commit, upstream, assets })
}

/// A release tag is one path component: letters, digits, `.`, `_` and `-`.
fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && !tag.starts_with('.') && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The pin compiled in.
pub fn pin() -> Result<Pin> {
    parse_pin(PIN)
}

/// The release server: [`BASE_URL_ENV`], else [`RELEASES_URL`]; ends in `/`.
pub fn base_url() -> String {
    match std::env::var(BASE_URL_ENV) {
        Ok(b) if !b.is_empty() => {
            if b.ends_with('/') {
                b
            } else {
                b + "/"
            }
        }
        _ => RELEASES_URL.to_owned(),
    }
}

/// The download of `asset` from `pin`'s release under `base` (ending in `/`).
pub fn download(pin: &Pin, asset: &Asset, base: &str) -> Download {
    Download {
        path: HISTORY_PACKAGE.into(),
        revision: Revision::default(),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("{base}{}/{}", pin.release, asset.file),
        size: asset.size,
        sha1: String::new(),
    }
}

/// Which renderer a host loads when both are installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preference {
    /// Google's: the SDK's `emulator/lib64`, or simee's install of it.
    Prebuilt,
    /// The fork's release.
    Fork,
}

impl FromStr for Preference {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Preference, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "prebuilt" | "google" | "sdk" => Ok(Preference::Prebuilt),
            "fork" | "simee" => Ok(Preference::Fork),
            other => Err(format!("{SOURCE_ENV}={other:?}: expected prebuilt or fork")),
        }
    }
}

impl fmt::Display for Preference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Preference::Prebuilt => "prebuilt",
            Preference::Fork => "fork",
        })
    }
}

/// What `host` loads when nothing says: Google's prebuilt, except on arm64 Linux, where Google
/// publishes none.
pub fn default_preference(host: Host) -> Preference {
    if host == (Host { os: "linux", arch: "aarch64" }) { Preference::Fork } else { Preference::Prebuilt }
}

/// The preference named by `value` (the text of [`SOURCE_ENV`]) on `host`. An empty or invalid
/// value is the host's default; the error says why an invalid one was ignored.
pub fn preference_from(value: Option<&str>, host: Host) -> (Preference, Option<String>) {
    match value.map(str::trim).filter(|v| !v.is_empty()).map(str::parse) {
        Some(Ok(p)) => (p, None),
        Some(Err(e)) => (default_preference(host), Some(e)),
        None => (default_preference(host), None),
    }
}

/// The preference in force on this host ([`SOURCE_ENV`], else the default).
pub fn preference() -> Preference {
    preference_from(std::env::var(SOURCE_ENV).ok().as_deref(), Host::current()).0
}

/// The contents of [`MARKER`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub release: String,
    pub asset: String,
    pub sha256: String,
    /// What the rest of `lib64` came from: `sdk-package r<rev>`, `simee r<rev>` or `none`.
    pub base: String,
}

impl fmt::Display for Marker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "# The gfxstream renderer from simee's fork, installed by emu -provision-renderer.")?;
        writeln!(f, "Fork.Release={}", self.release)?;
        writeln!(f, "Fork.Asset={}", self.asset)?;
        writeln!(f, "Fork.Sha256={}", self.sha256)?;
        writeln!(f, "Base={}", self.base)
    }
}

impl FromStr for Marker {
    type Err = Error;

    fn from_str(s: &str) -> Result<Marker> {
        let get = |key: &str| {
            s.lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_string())
                .ok_or_else(|| Error::Manifest(format!("{MARKER}: no {key}")))
        };
        Ok(Marker { release: get("Fork.Release")?, asset: get("Fork.Asset")?, sha256: get("Fork.Sha256")?, base: get("Base")? })
    }
}

/// A fork install under `<sdk>/simee/renderer-fork`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub dir: PathBuf,
    pub marker: Marker,
}

impl Installed {
    pub fn lib64(&self) -> PathBuf {
        self.dir.join("lib64")
    }
}

/// Complete fork installs, newest tag first: directories named after their release, holding a
/// marker for it and the backend library.
pub fn installed(sdk_root: &Path) -> Vec<Installed> {
    let Ok(entries) = std::fs::read_dir(root(sdk_root)) else { return Vec::new() };
    let mut out: Vec<Installed> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let dir = e.path();
            let marker: Marker = std::fs::read_to_string(dir.join(MARKER)).ok()?.parse().ok()?;
            (marker.release == name && dir.join("lib64").join(BACKEND).is_file()).then_some(Installed { dir, marker })
        })
        .collect();
    // Tags are `simee-YYYY.MM.DD`: newest sorts last.
    out.sort_by(|a, b| b.marker.release.cmp(&a.marker.release));
    out
}

/// The installs retention lets go of: all but the newest [`KEEP`] and the pinned one, which a
/// pin moved back to an older release still loads.
pub fn expired(sdk_root: &Path) -> Vec<Installed> {
    expired_with(sdk_root, pin().ok().map(|p| p.release).as_deref())
}

/// [`expired`] with the pinned release given.
pub fn expired_with(sdk_root: &Path, pinned: Option<&str>) -> Vec<Installed> {
    installed(sdk_root).into_iter().skip(KEEP).filter(|i| Some(i.marker.release.as_str()) != pinned).collect()
}

/// The base `lib64` an overlay starts from, and the marker's name for it: what loads when Google's
/// prebuilt is preferred, so the overlay swaps one library and nothing else.
fn base_lib64(sdk_root: &Path) -> Option<(PathBuf, String)> {
    let c = renderer::choose_with(sdk_root, None, Preference::Prebuilt).ok().flatten()?;
    let rev = |r: Option<Revision>| r.map_or_else(|| "unknown".to_owned(), |r| format!("r{r}"));
    match c.source {
        renderer::Source::SdkPackage => {
            let r = crate::local::package(&sdk_root.join("emulator")).and_then(|l| l.revision);
            Some((c.lib64, format!("sdk-package {}", rev(r))))
        }
        renderer::Source::Simee => {
            let r = renderer::installed(sdk_root).into_iter().find(|i| i.lib64() == c.lib64).map(|i| i.marker.revision);
            Some((c.lib64, format!("simee {}", rev(r))))
        }
        // Not reachable without an override or a fork, neither of which `choose_with` was given.
        _ => None,
    }
}

/// The marker's name for the base an overlay installed now would start from (`sdk-package r<rev>`,
/// `simee r<rev>`, or `none` when there is no Google renderer). An install whose [`Marker::base`]
/// differs was laid over another `lib64` (Google's renderer moved since), so a provision redoes it.
pub fn overlay_base(sdk_root: &Path) -> String {
    base_lib64(sdk_root).map_or_else(|| "none".to_owned(), |(_, name)| name)
}

/// The install of `release` when it is current: present, and laid over the base an install now
/// would use ([`overlay_base`]).
pub fn current_install(sdk_root: &Path, release: &str) -> Option<Installed> {
    let base = overlay_base(sdk_root);
    installed(sdk_root).into_iter().find(|i| i.marker.release == release && i.marker.base == base)
}

/// Copies the tree `src` to `dst`, linking files where the volume allows, copying where not, and
/// recreating symlinks; the file named `skip` at the top is left out.
fn link_tree(src: &Path, dst: &Path, skip: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(dst).map_err(io(dst))?;
    for e in std::fs::read_dir(src).map_err(io(src))? {
        let e = e.map_err(io(src))?;
        let name = e.file_name();
        if skip.is_some_and(|s| name == s) {
            continue;
        }
        let (from, to) = (e.path(), dst.join(&name));
        let ty = e.file_type().map_err(io(&from))?;
        if ty.is_symlink() {
            let target = std::fs::read_link(&from).map_err(io(&from))?;
            link_symlink(&target, &to).map_err(io(&to))?;
        } else if ty.is_dir() {
            link_tree(&from, &to, None)?;
        } else if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to).map_err(io(&to))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn link_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn link_symlink(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the fork renderer overlay needs symlinks (macOS and Linux hosts)"))
}

impl Sdk {
    /// Installs `pin`'s archive for `host` from under `base` ([`download`]): fetched (resuming a
    /// partial download), checked against the pin's size and SHA-256 (a bad archive is deleted,
    /// never unpacked), unpacked, laid over a copy of Google's `lib64` and moved into
    /// `<sdk>/simee/renderer-fork/<release>` whole, replacing an install of the same tag. Older
    /// tags stay for [`KEEP`] installs: a running emu may still load from the one it started with.
    /// Recorded in [`Sdk::history`].
    pub fn install_renderer_fork(&self, pin: &Pin, host: Host, base: &str) -> Result<Installed> {
        let asset = pin.asset_for(host).ok_or_else(|| Error::NoArchive(format!("gfxstream {}", pin.release), host.to_string()))?;
        let d = download(pin, asset, base);
        let _lock = self.lock_package(HISTORY_PACKAGE)?;
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}.part", asset.file));
        self.fetch_checked(&d, &asset.sha256, &part)?;
        self.check_canceled()?;

        self.say(&format!("unpacking {}", asset.file));
        let tmp = TempDir(dl.join(format!("unpack-{}", stage::unique())));
        let unpacked = tmp.0.join("archive");
        std::fs::create_dir_all(&unpacked).map_err(io(&unpacked))?;
        let status = self.run(std::process::Command::new("tar").arg("-xzf").arg(&part).arg("-C").arg(&unpacked))?;
        if !status.success() {
            return Err(Error::Command(format!("tar of {} failed ({status})", asset.file)));
        }
        let top = single_dir(&unpacked).ok_or_else(|| Error::Layout(part.clone(), 0))?;
        let backend = top.join("lib64").join(BACKEND);
        if !backend.is_file() {
            let _ = std::fs::remove_file(&part);
            return Err(Error::NoRenderer(part, BACKEND));
        }

        let built = tmp.0.join("build");
        let lib64 = built.join("lib64");
        let base_name = match base_lib64(&self.root) {
            Some((base_lib, name)) => {
                link_tree(&base_lib, &lib64, Some(BACKEND))?;
                name
            }
            None => {
                std::fs::create_dir_all(&lib64).map_err(io(&lib64))?;
                "none".to_owned()
            }
        };
        let to = lib64.join(BACKEND);
        std::fs::copy(&backend, &to).map_err(io(&to))?;
        if top.join("LICENSE").is_file() {
            let to = built.join("LICENSE");
            std::fs::copy(top.join("LICENSE"), &to).map_err(io(&to))?;
        }
        let marker = Marker { release: pin.release.clone(), asset: asset.file.clone(), sha256: asset.sha256.clone(), base: base_name };
        let m = built.join(MARKER);
        std::fs::write(&m, marker.to_string()).map_err(io(&m))?;

        let dest = dir(&self.root, &pin.release);
        let from = installed(&self.root).first().map(|i| i.marker.release.clone());
        replace_dir(&built, &dest, &dl)?;
        let _ = std::fs::remove_file(&part);
        self.record(&stage::HistoryEntry {
            action: stage::Action::Apply,
            package: HISTORY_PACKAGE.to_owned(),
            from,
            to: Some(pin.release.clone()),
            at: stage::unix_secs(SystemTime::now()),
            who: "install".to_owned(),
        });
        Ok(Installed { dir: dest, marker })
    }
}

/// The one directory in `dir`, when that is all it holds.
fn single_dir(dir: &Path) -> Option<PathBuf> {
    let mut it = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path());
    let one = it.next()?;
    (it.next().is_none() && one.is_dir()).then_some(one)
}

#[cfg(test)]
mod tests {
    use super::*;
    const MAC: Host = Host::MACOS_ARM64;
    const LINUX_X64: Host = Host { os: "linux", arch: "x64" };
    const LINUX_ARM64: Host = Host { os: "linux", arch: "aarch64" };

    fn scratch(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("emu-sdk-fork-{name}"))
    }

    fn text(release: &str, size: u64, sha: &str) -> String {
        let h = "ab".repeat(20);
        format!("release={release}\ncommit={h}\nupstream={h}\nasset=macos-arm64 a.tar.gz {size} {sha}\n")
    }

    #[test]
    fn the_compiled_in_pin_names_every_host_the_fork_builds_for() {
        let p = pin().expect("renderer-pin.txt is well formed");
        assert!(p.release.starts_with("simee-"), "{}", p.release);
        for h in [MAC, LINUX_X64, LINUX_ARM64] {
            let a = p.asset_for(h).unwrap_or_else(|| panic!("no asset for {h}"));
            assert!(a.file.contains(&p.release) && a.file.ends_with(".tar.gz"), "{a:?}");
            assert!(a.size > 0, "{a:?}");
        }
        assert_eq!(p.asset_for(Host { os: "macosx", arch: "x64" }), None, "no Intel Mac build");
        assert_eq!(p.asset_for(Host { os: "windows", arch: "x64" }), None, "no Windows build yet");
        let a = p.asset_for(LINUX_ARM64).expect("arm64 linux");
        assert_eq!(download(&p, a, "https://x/").url, format!("https://x/{}/{}", p.release, a.file));
    }

    #[test]
    fn a_malformed_pin_is_an_error() {
        let sha = "cd".repeat(32);
        assert_eq!(parse_pin(&text("simee-2026.12.12", 12, &sha)).expect("parse").assets[0].size, 12);
        for (what, t) in [
            ("no release", text("", 12, &sha)),
            ("path in the tag", text("../x", 12, &sha)),
            ("short sha", text("simee-1", 12, "abc")),
            ("upper-case sha", text("simee-1", 12, &sha.to_uppercase())),
            ("size", text("simee-1", 0, &sha).replace(" 0 ", " big ")),
            ("no asset", text("simee-1", 12, &sha).replace("asset=", "#asset=")),
            ("path in the file", text("simee-1", 12, &sha).replace("a.tar.gz", "../a.tar.gz")),
            ("same host twice", format!("{}asset=macos-arm64 b.tar.gz 1 {sha}\n", text("simee-1", 12, &sha))),
            ("no commit", text("simee-1", 12, &sha).replace("commit=", "commit=zz")),
        ] {
            assert!(parse_pin(&t).is_err(), "{what} should be refused");
        }
    }

    #[test]
    fn google_is_the_default_except_where_it_ships_nothing() {
        assert_eq!(default_preference(MAC), Preference::Prebuilt);
        assert_eq!(default_preference(LINUX_X64), Preference::Prebuilt);
        assert_eq!(default_preference(LINUX_ARM64), Preference::Fork);
        assert_eq!(preference_from(Some("fork"), MAC), (Preference::Fork, None));
        assert_eq!(preference_from(Some(" Prebuilt "), LINUX_ARM64), (Preference::Prebuilt, None));
        assert_eq!(preference_from(Some(""), LINUX_ARM64), (Preference::Fork, None));
        assert_eq!(preference_from(None, MAC), (Preference::Prebuilt, None));
        let (p, why) = preference_from(Some("both"), MAC);
        assert_eq!(p, Preference::Prebuilt, "an invalid value is the host's default");
        assert!(why.is_some_and(|w| w.contains("SIMEE_RENDERER_SOURCE")));
    }

    #[test]
    fn a_marker_round_trips() {
        let m =
            Marker { release: "simee-1".into(), asset: "a.tar.gz".into(), sha256: "ab".repeat(32), base: "sdk-package r37.3.10".into() };
        assert_eq!(m.to_string().parse::<Marker>().expect("round trip"), m);
        assert!("Fork.Release=x\n".parse::<Marker>().is_err());
    }

    /// The install path needs `tar`, `curl` and symlinks: Unix hosts.
    #[cfg(unix)]
    mod install {
        use super::*;
        use crate::testing::have_tools;

        /// A fork archive for the host: `<name>/lib64/<backend>` with `contents`, a LICENSE.
        fn archive(work: &Path, release: &str, contents: &[u8]) -> (PathBuf, u64, String) {
            let top = work.join(format!("gfxstream-backend-{release}-test"));
            std::fs::create_dir_all(top.join("lib64")).expect("mkdir");
            std::fs::write(top.join("lib64").join(BACKEND), contents).expect("backend");
            std::fs::write(top.join("LICENSE"), b"license").expect("license");
            let tar = work.join(format!("{release}.tar.gz"));
            let status = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&tar)
                .arg("-C")
                .arg(work)
                .arg(top.file_name().expect("name"))
                .status()
                .expect("tar");
            assert!(status.success());
            let size = std::fs::metadata(&tar).expect("stat").len();
            let sha = crate::tracing::sha256_file(&tar).expect("sha");
            (tar, size, sha)
        }

        fn pin_for(release: &str, file: &str, size: u64, sha: &str) -> Pin {
            let h = "ab".repeat(20);
            let t = format!("release={release}\ncommit={h}\nupstream={h}\nasset=macos-arm64 {file} {size} {sha}\n");
            parse_pin(&t).expect("pin")
        }

        /// The release server: a directory `<base>/<release>/<file>`.
        fn serve(base: &Path, release: &str, tar: &Path) -> String {
            std::fs::create_dir_all(base.join(release)).expect("mkdir");
            std::fs::copy(tar, base.join(release).join(tar.file_name().expect("name"))).expect("copy");
            format!("file://{}/", base.display())
        }

        fn sdk_with_google(work: &Path) -> Sdk {
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let lib = sdk.root().join("emulator/lib64");
            std::fs::create_dir_all(lib.join("vulkan")).expect("mkdir");
            std::fs::write(lib.join(BACKEND), b"google backend").expect("backend");
            std::fs::write(lib.join("libEGL.so"), b"angle").expect("angle");
            std::fs::write(lib.join("vulkan/icd.json"), b"{}").expect("icd");
            std::os::unix::fs::symlink("libEGL.so", lib.join("libEGL.so.1")).expect("symlink");
            std::fs::write(sdk.root().join("emulator/source.properties"), "Pkg.Revision=37.3.10\n").expect("props");
            sdk
        }

        /// The install path, offline: verified against the pin, laid over a copy of Google's `lib64`
        /// with only the backend swapped, Google's own files untouched, newer tags beside older ones.
        #[test]
        fn installs_the_fork_as_an_overlay_of_googles_lib64() {
            if !have_tools("installs_the_fork_as_an_overlay_of_googles_lib64", &["tar", "curl"]) {
                return;
            }
            let work = scratch("overlay");
            let sdk = sdk_with_google(&work);
            let (tar, size, sha) = archive(&work, "simee-2026.12.13", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.13", &tar);
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            let p = pin_for("simee-2026.12.13", file, size, &sha);

            let inst = sdk.install_renderer_fork(&p, MAC, &base).expect("install");
            assert_eq!(inst.dir, sdk.root().join("simee/renderer-fork/simee-2026.12.13"));
            let lib = inst.lib64();
            assert_eq!(std::fs::read(lib.join(BACKEND)).expect("backend"), b"fork backend");
            assert_eq!(std::fs::read(lib.join("libEGL.so")).expect("angle"), b"angle");
            assert_eq!(std::fs::read(lib.join("vulkan/icd.json")).expect("icd"), b"{}");
            assert_eq!(std::fs::read_link(lib.join("libEGL.so.1")).expect("link"), Path::new("libEGL.so"));
            assert_eq!(inst.marker.base, "sdk-package r37.3.10");
            assert_eq!(std::fs::read(inst.dir.join("LICENSE")).expect("license"), b"license");
            // Google's package still holds its own backend: the overlay never wrote through a link.
            assert_eq!(std::fs::read(sdk.root().join("emulator/lib64").join(BACKEND)).expect("google"), b"google backend");
            assert_eq!(installed(sdk.root()), vec![inst.clone()]);
            assert!(!sdk.downloads().join(format!("{file}.part")).exists(), "the archive is deleted");
            assert!(sdk.history_entries().iter().any(|h| h.package == HISTORY_PACKAGE && h.to.as_deref() == Some("simee-2026.12.13")));

            // Google's prebuilt stays the default; the setting picks the fork; absent it, it falls back.
            let c = renderer::choose_with(sdk.root(), None, Preference::Prebuilt).expect("ok").expect("choice");
            assert_eq!((c.source, c.lib64), (renderer::Source::SdkPackage, sdk.root().join("emulator/lib64")));
            let c = renderer::choose_with(sdk.root(), None, Preference::Fork).expect("ok").expect("choice");
            assert_eq!((c.source, c.lib64.clone()), (renderer::Source::Fork, lib));
            assert!(c.reason.contains("simee-2026.12.13") && c.reason.contains("sdk-package r37.3.10"), "{}", c.reason);

            // The install is current until Google's renderer moves under it; then a provision redoes it.
            assert_eq!(overlay_base(sdk.root()), "sdk-package r37.3.10");
            assert_eq!(current_install(sdk.root(), "simee-2026.12.13"), Some(inst.clone()));
            assert_eq!(current_install(sdk.root(), "simee-2027.01.05"), None);
            let props = sdk.root().join("emulator/source.properties");
            std::fs::write(&props, "Pkg.Revision=37.4.1\n").expect("props");
            assert_eq!(current_install(sdk.root(), "simee-2026.12.13"), None, "laid over r37.3.10, Google's is now r37.4.1");
            std::fs::write(&props, "Pkg.Revision=37.3.10\n").expect("props");

            // A later tag is installed beside it, and only the newest two are kept.
            let (tar2, size2, sha2) = archive(&work, "simee-2027.01.05", b"fork backend 2");
            let base2 = serve(&work.join("srv"), "simee-2027.01.05", &tar2);
            let file2 = tar2.file_name().and_then(|n| n.to_str()).expect("name");
            sdk.install_renderer_fork(&pin_for("simee-2027.01.05", file2, size2, &sha2), MAC, &base2).expect("second");
            let (tar3, size3, sha3) = archive(&work, "simee-2027.02.01", b"fork backend 3");
            let base3 = serve(&work.join("srv"), "simee-2027.02.01", &tar3);
            let file3 = tar3.file_name().and_then(|n| n.to_str()).expect("name");
            sdk.install_renderer_fork(&pin_for("simee-2027.02.01", file3, size3, &sha3), MAC, &base3).expect("third");
            let tags: Vec<String> = installed(sdk.root()).into_iter().map(|i| i.marker.release).collect();
            assert_eq!(tags, ["simee-2027.02.01", "simee-2027.01.05", "simee-2026.12.13"]);
            let gone: Vec<String> = expired_with(sdk.root(), Some("simee-2027.02.01")).into_iter().map(|i| i.marker.release).collect();
            assert_eq!(gone, ["simee-2026.12.13"]);
            // The pinned release is kept even when older, so pinning back to it still loads.
            assert!(expired_with(sdk.root(), Some("simee-2026.12.13")).is_empty());
            // `prune` follows the compiled-in pin, which is simee-2026.12.13.
            sdk.prune(SystemTime::now());
            assert_eq!(installed(sdk.root()).len(), 3, "the pinned tag is never pruned");
            let _ = std::fs::remove_dir_all(work);
        }

        /// Where Google ships nothing (arm64 Linux), the install is the backend alone and wins by default.
        #[test]
        fn installs_the_backend_alone_without_a_google_package() {
            if !have_tools("installs_the_backend_alone_without_a_google_package", &["tar", "curl"]) {
                return;
            }
            let work = scratch("alone");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let (tar, size, sha) = archive(&work, "simee-2026.12.12", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.12", &tar);
            let p = pin_for("simee-2026.12.12", tar.file_name().and_then(|n| n.to_str()).expect("name"), size, &sha);
            let inst = sdk.install_renderer_fork(&p, MAC, &base).expect("install");
            assert_eq!(inst.marker.base, "none");
            assert_eq!(std::fs::read_dir(inst.lib64()).expect("ls").count(), 1);
            // Nothing else installed: the fork loads even when Google's is preferred.
            for pref in [Preference::Prebuilt, Preference::Fork] {
                let c = renderer::choose_with(sdk.root(), None, pref).expect("ok").expect("choice");
                assert_eq!((c.source, c.lib64), (renderer::Source::Fork, inst.lib64()), "{pref}");
            }
            let _ = std::fs::remove_dir_all(work);
        }

        /// An archive that differs from the pin (a corrupted download, a tampered mirror) is deleted
        /// and installs nothing; an install of a host with no asset says so.
        #[test]
        fn an_archive_that_differs_from_the_pin_installs_nothing() {
            if !have_tools("an_archive_that_differs_from_the_pin_installs_nothing", &["tar", "curl"]) {
                return;
            }
            let work = scratch("tamper");
            let sdk = sdk_with_google(&work);
            let (tar, size, sha) = archive(&work, "simee-2026.12.12", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.12", &tar);
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            let wrong_sha = "00".repeat(32);
            let err = sdk.install_renderer_fork(&pin_for("simee-2026.12.12", file, size, &wrong_sha), MAC, &base).expect_err("sha256");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            let err = sdk.install_renderer_fork(&pin_for("simee-2026.12.12", file, size + 1, &sha), MAC, &base).expect_err("size");
            assert!(matches!(err, Error::Verify { what: "size", .. }), "{err}");
            assert!(installed(sdk.root()).is_empty());
            assert!(!sdk.downloads().join(format!("{file}.part")).exists(), "the bad archive is deleted");
            let p = pin_for("simee-2026.12.12", file, size, &sha);
            let err = sdk.install_renderer_fork(&p, Host { os: "windows", arch: "x64" }, &base).expect_err("no asset");
            assert!(matches!(err, Error::NoArchive(..)), "{err}");
            // Still Google's.
            let c = renderer::choose_with(sdk.root(), None, Preference::Fork).expect("ok").expect("choice");
            assert_eq!(c.source, renderer::Source::SdkPackage);
            assert!(c.skipped.iter().any(|s| s.contains("not installed")), "{:?}", c.skipped);
            let _ = std::fs::remove_dir_all(work);
        }
    }

    /// The fork's rank against revisions: an SDK revision higher than anything of simee's doesn't
    /// beat a preferred fork, and a higher-numbered simee install of Google's doesn't either.
    #[test]
    fn the_setting_not_the_revision_number_picks_the_source() {
        let work = scratch("rank");
        let sdk = work.join("sdk");
        let fake = |name: &str, root: &Path, file: &str, marker: String| {
            let d = root.join(name);
            std::fs::create_dir_all(d.join("lib64")).expect("mkdir");
            std::fs::write(d.join("lib64").join(BACKEND), b"").expect("backend");
            std::fs::write(d.join(file), marker).expect("marker");
            d
        };
        // The compiled-in pin's tag, so the fork found is the one a pin bump names.
        let tag = pin().expect("pin").release;
        let m = Marker { release: tag.clone(), asset: "a".into(), sha256: "0".repeat(64), base: "none".into() };
        let fork = fake(&tag, &root(&sdk), MARKER, m.to_string()).join("lib64");
        let google = sdk.join("emulator/lib64");
        std::fs::create_dir_all(&google).expect("mkdir");
        std::fs::write(google.join(BACKEND), b"").expect("backend");
        std::fs::write(sdk.join("emulator/source.properties"), "Pkg.Revision=99.0.0\n").expect("props");
        let pick = |p| renderer::choose_with(&sdk, None, p).expect("ok").expect("choice");
        assert_eq!(pick(Preference::Prebuilt).lib64, google);
        assert_eq!(pick(Preference::Fork).lib64, fork);
        // Simee's own copy of Google's renderer, numbered above the SDK's.
        let r = renderer::Marker { revision: "100.0.0".parse().expect("rev"), sha1: "0".repeat(40), url: "file:///e.zip".into() };
        let own = fake("100.0.0", &renderer::root(&sdk), renderer::MARKER, r.to_string()).join("lib64");
        assert_eq!(pick(Preference::Prebuilt).lib64, own);
        assert_eq!(pick(Preference::Fork).lib64, fork);
        // A fork install that isn't complete (no marker for its tag) never loads.
        std::fs::write(fork.parent().expect("dir").join(MARKER), "").expect("clear");
        assert_eq!(pick(Preference::Fork).lib64, own);
        let _ = std::fs::remove_dir_all(work);
    }

    /// The pin, not the newest install, names the fork that loads: pinning back to an older
    /// installed tag rolls a bad release back; an unpinned tag never loads while Google's does.
    #[test]
    fn the_pinned_tag_loads_not_the_newest() {
        let work = scratch("pinned");
        let sdk = work.join("sdk");
        let google = sdk.join("emulator/lib64");
        std::fs::create_dir_all(&google).expect("mkdir");
        std::fs::write(google.join(BACKEND), b"").expect("backend");
        for tag in ["simee-2026.12.12", "simee-2027.01.05"] {
            let d = dir(&sdk, tag);
            std::fs::create_dir_all(d.join("lib64")).expect("mkdir");
            std::fs::write(d.join("lib64").join(BACKEND), b"").expect("backend");
            let m = Marker { release: tag.into(), asset: "a".into(), sha256: "0".repeat(64), base: "none".into() };
            std::fs::write(d.join(MARKER), m.to_string()).expect("marker");
        }
        let pick = |pinned: Option<&str>| renderer::choose_pinned(&sdk, None, Preference::Fork, pinned).expect("ok").expect("choice");
        let new = dir(&sdk, "simee-2027.01.05").join("lib64");
        let old = dir(&sdk, "simee-2026.12.12").join("lib64");
        assert_eq!(pick(Some("simee-2027.01.05")).lib64, new);
        let c = pick(Some("simee-2026.12.12"));
        assert_eq!((c.source, c.lib64), (renderer::Source::Fork, old.clone()));
        assert!(c.reason.contains("simee-2026.12.12"), "{}", c.reason);
        // A pinned tag that isn't installed: Google's loads, and the choice names what was passed over.
        let c = pick(Some("simee-2027.02.01"));
        assert_eq!((c.source, c.lib64), (renderer::Source::SdkPackage, google.clone()));
        assert!(
            c.skipped.iter().any(|s| s.contains("simee-2027.02.01") && s.contains("simee-2027.01.05") && s.contains("not installed")),
            "{:?}",
            c.skipped
        );
        // With no Google renderer the newest installed tag is better than none, and says so.
        std::fs::remove_dir_all(sdk.join("emulator")).expect("rm");
        let c = pick(Some("simee-2027.02.01"));
        assert_eq!((c.source, c.lib64), (renderer::Source::Fork, new));
        assert!(c.skipped.iter().any(|s| s.contains("using the newest installed")), "{:?}", c.skipped);
        let _ = std::fs::remove_dir_all(work);
    }

    /// An invalid `SIMEE_RENDERER_SOURCE` is ignored in favor of the host's default, and the
    /// choice says so with the valid values.
    #[test]
    fn an_invalid_source_setting_is_recorded() {
        let work = scratch("invalid");
        let google = work.join("sdk/emulator/lib64");
        std::fs::create_dir_all(&google).expect("mkdir");
        std::fs::write(google.join(BACKEND), b"").expect("backend");
        let sdk = work.join("sdk");
        let c = renderer::choose_for_source(&sdk, None, Some("both")).expect("ok").expect("choice");
        let note = c.skipped.iter().find(|s| s.contains(SOURCE_ENV)).unwrap_or_else(|| panic!("{:?}", c.skipped));
        assert!(note.contains("\"both\"") && note.contains("prebuilt or fork") && note.contains("ignored"), "{note}");
        for ok in [None, Some(""), Some("fork"), Some("prebuilt")] {
            let c = renderer::choose_for_source(&sdk, None, ok).expect("ok").expect("choice");
            assert!(!c.skipped.iter().any(|s| s.contains(SOURCE_ENV)), "{ok:?}: {:?}", c.skipped);
        }
        let _ = std::fs::remove_dir_all(work);
    }
}
