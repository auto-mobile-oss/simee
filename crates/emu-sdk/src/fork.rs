//! The gfxstream renderer from simee's fork (auto-mobile-oss/gfxstream, #3098), as an overlay of
//! Google's `lib64`.
//!
//! `renderer-pin.txt` names one release tag and, per host, an archive pinned by size and SHA-256.
//! An install copies a base `lib64` (Google's: the SDK's `emulator/lib64`, else simee's own
//! install; hard links where the volume allows) into `<sdk>/simee/renderer-fork/<tag>/lib64`,
//! with the fork's `libgfxstream_backend` in place of the base's. ANGLE, SwiftShader, the Vulkan
//! loader and the ICDs keep coming from Google. Where Google ships nothing (arm64 Linux and Windows) the
//! install holds the backend alone. Fork installs live beside, never inside, `<sdk>/simee/renderer`:
//! that directory's names are SDK revisions and its `current` link follows them.
//!
//! Which one loads is [`Preference`]: what `SIMEE_RENDERER_SOURCE` says, else the fork's on Linux,
//! Apple silicon Macs and arm64 Windows and Google's elsewhere. A preferred source that isn't installed
//! falls back to the other ([`crate::renderer::choose`]), except that a boot refuses to replace one
//! named by `SIMEE_RENDERER_SOURCE` ([`crate::renderer::check_named_source`]).
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use sim_core::host_class::HostClass;

use crate::renderer::{self, BACKEND};
use crate::{Download, Error, Host, Result, Revision, Sdk, TempDir, io, replace_dir, stage};

/// The text of `renderer-pin.txt`.
const PIN: &str = include_str!("../renderer-pin.txt");
/// The text of `lavapipe-pin.txt`.
const LAVAPIPE_PIN: &str = include_str!("../lavapipe-pin.txt");
/// The text of `guest-lavapipe-pin.txt`.
const GUEST_LAVAPIPE_PIN: &str = include_str!("../guest-lavapipe-pin.txt");
/// Where the gfxstream fork's releases are served from.
pub const RELEASES_URL: &str = "https://github.com/auto-mobile-oss/gfxstream/releases/download/";
/// Where the Mesa fork's lavapipe releases are served from.
pub const LAVAPIPE_RELEASES_URL: &str = "https://github.com/auto-mobile-oss/mesa/releases/download/";
/// The environment variable that picks the renderer source: `prebuilt` (Google's) or `fork`.
pub const SOURCE_ENV: &str = "SIMEE_RENDERER_SOURCE";
/// A mirror (or `file://` directory) of [`RELEASES_URL`] and [`LAVAPIPE_RELEASES_URL`]; archives are
/// checked against the pin either way.
pub const BASE_URL_ENV: &str = "SIMEE_GFXSTREAM_BASE_URL";
/// In each install: what it was built from ([`Marker`]).
pub const MARKER: &str = "fork.properties";
/// The package name fork installs are recorded under in the history.
pub const HISTORY_PACKAGE: &str = "simee;renderer-fork";
/// The package name lavapipe installs are recorded under in the history.
pub const LAVAPIPE_HISTORY_PACKAGE: &str = "simee;lavapipe";
/// Where lavapipe's files sit in an overlay's `lib64`; `gfxstream` reads `lvp_icd.json` here.
pub const LVP_LIBRARY: &str = "vulkan/libvulkan_lvp.so";
pub const LVP_ICD: &str = "vulkan/lvp_icd.json";
/// Android's lavapipe in an install of [`Sdk::install_guest_lavapipe`].
pub const GUEST_LVP_LIBRARY: &str = "lib64/hw/vulkan.lvp.so";
/// SwiftShader's loader manifest, relative to `lib64`.
pub const SWIFTSHADER_ICD: &str = "vulkan/vk_swiftshader_icd.json";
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
        ("macosx", "x64") => Some("macos-x86_64"),
        ("linux", "x64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("windows", "x64") => Some("windows-x86_64"),
        ("windows", "aarch64") => Some("windows-arm64"),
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
    let assets = parse_assets(&lines, &bad)?;
    Ok(Pin { release, commit, upstream, assets })
}

/// The `asset=` lines of a pin file; at least one, no host twice.
fn parse_assets(lines: &[(&str, &str)], bad: &dyn Fn(String) -> Error) -> Result<Vec<Asset>> {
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
    Ok(assets)
}

/// A release tag is one path component: letters, digits, `.`, `_` and `-`.
fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && !tag.starts_with('.') && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The lavapipe release `lavapipe-pin.txt` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LavapipePin {
    pub release: String,
    pub mesa: String,
    pub llvm: String,
    pub assets: Vec<Asset>,
}

impl LavapipePin {
    /// The archive for `host`; none on a host without lavapipe (macOS).
    pub fn asset_for(&self, host: Host) -> Option<&Asset> {
        let key = host_key(host)?;
        self.assets.iter().find(|a| a.host == key)
    }
}

/// Parses `lavapipe-pin.txt`: like [`parse_pin`], with the Mesa and LLVM versions in place of the commits.
pub fn parse_lavapipe_pin(text: &str) -> Result<LavapipePin> {
    let bad = |what: String| Error::Manifest(format!("lavapipe-pin.txt: {what}"));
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
    let assets = parse_assets(&lines, &bad)?;
    Ok(LavapipePin { release, mesa: one("mesa")?, llvm: one("llvm")?, assets })
}

/// The lavapipe pin compiled in.
pub fn lavapipe_pin() -> Result<LavapipePin> {
    parse_lavapipe_pin(LAVAPIPE_PIN)
}

/// The pin of the lavapipe that runs inside a container's Android (#210).
pub fn guest_lavapipe_pin() -> Result<LavapipePin> {
    parse_lavapipe_pin(GUEST_LAVAPIPE_PIN)
}

/// The installed [`GUEST_LVP_LIBRARY`] of `pin`, if it is there: `<sdk>/simee/guest-lavapipe/<release>/…`.
pub fn guest_lavapipe(sdk_root: &Path, pin: &LavapipePin) -> Option<PathBuf> {
    let library = guest_lavapipe_dir(sdk_root, &pin.release).join(GUEST_LVP_LIBRARY);
    library.is_file().then_some(library)
}

fn guest_lavapipe_dir(sdk_root: &Path, release: &str) -> PathBuf {
    sdk_root.join("simee/guest-lavapipe").join(release)
}

/// The pin compiled in.
pub fn pin() -> Result<Pin> {
    parse_pin(PIN)
}

/// The renderer's release server: [`BASE_URL_ENV`], else [`RELEASES_URL`]; ends in `/`.
pub fn base_url() -> String {
    base_url_or(RELEASES_URL)
}

/// lavapipe's release server: [`BASE_URL_ENV`], else [`LAVAPIPE_RELEASES_URL`]; ends in `/`.
pub fn lavapipe_base_url() -> String {
    base_url_or(LAVAPIPE_RELEASES_URL)
}

fn base_url_or(releases: &str) -> String {
    match std::env::var(BASE_URL_ENV) {
        Ok(b) if !b.is_empty() => {
            if b.ends_with('/') {
                b
            } else {
                b + "/"
            }
        }
        _ => releases.to_owned(),
    }
}

/// The download of `asset` from `pin`'s release under `base` (ending in `/`).
pub fn download(pin: &Pin, asset: &Asset, base: &str) -> Download {
    download_of(&pin.release, asset, base)
}

/// The download of `asset` from release `release` under `base` (ending in `/`).
pub fn download_of(release: &str, asset: &Asset, base: &str) -> Download {
    Download {
        path: HISTORY_PACKAGE.into(),
        revision: Revision::default(),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("{base}{release}/{}", asset.file),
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

/// What `host` loads when nothing says ([`HostClass::prefers_own_renderer`], where the reasons are).
pub fn default_preference(host: Host) -> Preference {
    let class = match (host.os, host.arch) {
        ("linux", "aarch64") => HostClass::LinuxArm64,
        ("linux", _) => HostClass::LinuxX86_64,
        ("macosx", "aarch64") => HostClass::MacosArm64,
        ("macosx", _) => HostClass::MacosX86_64,
        ("windows", "aarch64") => HostClass::WindowsArm64,
        _ => HostClass::WindowsX86_64,
    };
    if class.prefers_own_renderer() { Preference::Fork } else { Preference::Prebuilt }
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

/// The source `value` (the text of [`SOURCE_ENV`]) asks for by name; `None` when it is unset, empty or
/// invalid (then the host's default is in force, [`preference_from`]).
pub fn named_in(value: Option<&str>) -> Option<Preference> {
    value?.parse().ok()
}

static PINNED: std::sync::OnceLock<Preference> = std::sync::OnceLock::new();

/// Records the source a project file pins (`renderer_source`, #6174) for this process. [`SOURCE_ENV`] wins over it.
pub fn set_pinned(source: Preference) {
    // `emu` reads one project file; a second call keeps the first.
    let _ = PINNED.set(source);
}

/// The text that names a source: [`SOURCE_ENV`]'s, else the pinned one's.
pub fn source_text() -> Option<String> {
    let env = std::env::var(SOURCE_ENV).ok().filter(|v| !v.trim().is_empty());
    env.or_else(|| PINNED.get().map(Preference::to_string))
}

/// How a project file names the source `want`.
pub fn pinned_as(want: Preference) -> String {
    format!("renderer_source = \"{want}\" in the project file")
}

/// What names the source `want`, for an error: the variable, or the project file's key.
pub fn asked_by(want: Preference) -> String {
    let env = std::env::var(SOURCE_ENV).is_ok_and(|v| !v.trim().is_empty());
    if !env && PINNED.get().is_some() { pinned_as(want) } else { format!("{SOURCE_ENV}={want}") }
}

/// The source [`SOURCE_ENV`] or a project's pin asks for by name.
pub fn named() -> Option<Preference> {
    named_in(source_text().as_deref())
}

/// The preference in force on this host ([`source_text`], else the default).
pub fn preference() -> Preference {
    preference_from(source_text().as_deref(), Host::current()).0
}

/// The lavapipe an overlay carries: its release and the archive it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lavapipe {
    pub release: String,
    pub asset: String,
    pub sha256: String,
}

impl Lavapipe {
    /// What an install on `host` should carry for `pin`: none where the release has no archive.
    pub fn pinned(pin: &LavapipePin, host: Host) -> Option<Lavapipe> {
        pin.asset_for(host).map(|a| Lavapipe { release: pin.release.clone(), asset: a.file.clone(), sha256: a.sha256.clone() })
    }
}

/// The contents of [`MARKER`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub release: String,
    pub asset: String,
    pub sha256: String,
    /// What the rest of `lib64` came from: `sdk-package r<rev>`, `simee r<rev>` or `none`.
    pub base: String,
    /// The lavapipe laid over Google's, when the host has one. Released under its own tag.
    pub lavapipe: Option<Lavapipe>,
}

impl fmt::Display for Marker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "# The gfxstream renderer from simee's fork, installed by emu -provision-renderer.")?;
        writeln!(f, "Fork.Release={}", self.release)?;
        writeln!(f, "Fork.Asset={}", self.asset)?;
        writeln!(f, "Fork.Sha256={}", self.sha256)?;
        writeln!(f, "Base={}", self.base)?;
        if let Some(l) = &self.lavapipe {
            writeln!(f, "Lavapipe.Release={}", l.release)?;
            writeln!(f, "Lavapipe.Asset={}", l.asset)?;
            writeln!(f, "Lavapipe.Sha256={}", l.sha256)?;
        }
        Ok(())
    }
}

impl FromStr for Marker {
    type Err = Error;

    fn from_str(s: &str) -> Result<Marker> {
        let find =
            |key: &str| s.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string());
        let get = |key: &str| find(key).ok_or_else(|| Error::Manifest(format!("{MARKER}: no {key}")));
        // Markers of installs from before lavapipe have none of its keys; a partial set is malformed.
        let lavapipe = match find("Lavapipe.Release") {
            Some(release) => Some(Lavapipe { release, asset: get("Lavapipe.Asset")?, sha256: get("Lavapipe.Sha256")? }),
            None => None,
        };
        Ok(Marker { release: get("Fork.Release")?, asset: get("Fork.Asset")?, sha256: get("Fork.Sha256")?, base: get("Base")?, lavapipe })
    }
}

/// The lavapipe simee laid into the overlay `lib64` belongs to; `None` for any other renderer
/// (Google's own lavapipe crashes or draws black, #4158).
pub fn lavapipe_in(lib64: &Path) -> Option<Lavapipe> {
    let marker: Marker = std::fs::read_to_string(lib64.parent()?.join(MARKER)).ok()?.parse().ok()?;
    marker.lavapipe.filter(|_| lib64.join(LVP_LIBRARY).is_file() && lib64.join(LVP_ICD).is_file())
}

/// Whether the renderer in `lib64` ships SwiftShader.
pub fn swiftshader_in(lib64: &Path) -> bool {
    lib64.join(SWIFTSHADER_ICD).is_file()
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

/// The install of `release` when it is current: present, laid over the base an install now would
/// use ([`overlay_base`]), and carrying `lavapipe` (what [`Lavapipe::pinned`] says for this host).
pub fn current_install(sdk_root: &Path, release: &str, lavapipe: Option<&Lavapipe>) -> Option<Installed> {
    let base = overlay_base(sdk_root);
    installed(sdk_root).into_iter().find(|i| {
        i.marker.release == release
            && i.marker.base == base
            && i.marker.lavapipe.as_ref() == lavapipe
            && lavapipe.is_none_or(|_| i.lib64().join(LVP_LIBRARY).is_file() && i.lib64().join(LVP_ICD).is_file())
    })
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

/// Puts `from` at `to`, replacing what is there: a hard link where the volume allows, else a copy.
/// The old file is unlinked first, so a hard link to Google's copy is never written through.
fn put(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(io(parent))?;
    }
    match std::fs::remove_file(to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(to)(e)),
    }
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).map_err(io(to))?;
    }
    Ok(())
}

impl Sdk {
    /// Downloads `asset` of `release` under `base`, checks it against the pin and unpacks it into
    /// a new directory of `tmp`; the archive's one top directory and the archive are returned.
    fn fetch_release_archive(&self, release: &str, asset: &Asset, base: &str, tmp: &Path) -> Result<(PathBuf, PathBuf)> {
        let d = download_of(release, asset, base);
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}.part", asset.file));
        self.fetch_checked(&d, &asset.sha256, &part)?;
        self.check_canceled()?;
        self.say(&format!("unpacking {}", asset.file));
        let unpacked = tmp.join(format!("archive-{}", stage::unique()));
        std::fs::create_dir_all(&unpacked).map_err(io(&unpacked))?;
        let status = self.run(std::process::Command::new("tar").arg("-xzf").arg(&part).arg("-C").arg(&unpacked))?;
        if !status.success() {
            return Err(Error::Command(format!("tar of {} failed ({status})", asset.file)));
        }
        let top = single_dir(&unpacked).ok_or_else(|| Error::Layout(part.clone(), 0))?;
        Ok((top, part))
    }

    /// Installs `pin`'s archive for `host` from under `base` and returns its driver ([`guest_lavapipe`]), checked
    /// against the pin like the renderer's. One that is there is kept: only a checked archive is ever put there.
    pub fn install_guest_lavapipe(&self, pin: &LavapipePin, host: Host, base: &str) -> Result<PathBuf> {
        let asset = pin.asset_for(host).ok_or_else(|| Error::NoArchive(format!("Android's lavapipe {}", pin.release), host.to_string()))?;
        let _lock = self.lock_package("simee;guest-lavapipe")?;
        if let Some(library) = guest_lavapipe(&self.root, pin) {
            return Ok(library);
        }
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let tmp = TempDir(dl.join(format!("unpack-{}", stage::unique())));
        let (top, part) = self.fetch_release_archive(&pin.release, asset, base, &tmp.0)?;
        let driver = top.join(GUEST_LVP_LIBRARY);
        if !driver.is_file() {
            let _ = std::fs::remove_file(&part);
            return Err(Error::NoRenderer(part, GUEST_LVP_LIBRARY));
        }
        // Android's processes are other users, whatever umask tar ran with.
        #[cfg(unix)]
        std::fs::set_permissions(&driver, std::os::unix::fs::PermissionsExt::from_mode(0o644)).map_err(io(&driver))?;
        let dest = guest_lavapipe_dir(&self.root, &pin.release);
        replace_dir(&top, &dest, &dl)?;
        let _ = std::fs::remove_file(part);
        Ok(dest.join(GUEST_LVP_LIBRARY))
    }

    /// Installs `pin`'s archive for `host` from under `base` ([`download`]): fetched (resuming a
    /// partial download), checked against the pin's size and SHA-256 (a bad archive is deleted,
    /// never unpacked), unpacked, laid over a copy of Google's `lib64` and moved into
    /// `<sdk>/simee/renderer-fork/<release>` whole, replacing an install of the same tag. Older
    /// tags stay for [`KEEP`] installs: a running emu may still load from the one it started with.
    /// Recorded in [`Sdk::history`].
    ///
    /// `lavapipe`, a pin and the base it is under, when the host has an archive in it, is laid into the same overlay
    /// (`lib64/vulkan/libvulkan_lvp.so` and `lvp_icd.json` over Google's) and `licenses/` beside
    /// `lib64`. The two are released under their own tags, so a part an installed overlay already
    /// carries (same SHA-256) is reused from it, not downloaded again: a new renderer tag keeps
    /// the lavapipe, a new lavapipe tag keeps the backend.
    pub fn install_renderer_fork(&self, pin: &Pin, lavapipe: Option<(&LavapipePin, &str)>, host: Host, base: &str) -> Result<Installed> {
        let asset = pin.asset_for(host).ok_or_else(|| Error::NoArchive(format!("gfxstream {}", pin.release), host.to_string()))?;
        let lvp = lavapipe.and_then(|(l, lvp_base)| l.asset_for(host).map(|a| (l.release.as_str(), a, lvp_base)));
        let _lock = self.lock_package(HISTORY_PACKAGE)?;
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let have = installed(&self.root);
        let tmp = TempDir(dl.join(format!("unpack-{}", stage::unique())));
        std::fs::create_dir_all(&tmp.0).map_err(io(&tmp.0))?;
        let mut parts: Vec<PathBuf> = Vec::new();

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

        // The backend: from an install with this archive's digest, else the download.
        let kept = have.iter().find(|i| i.marker.sha256 == asset.sha256);
        if let Some(i) = kept {
            self.say(&format!("keeping the installed {BACKEND} of {}", i.marker.release));
            put(&i.lib64().join(BACKEND), &lib64.join(BACKEND))?;
            if i.dir.join("LICENSE").is_file() {
                put(&i.dir.join("LICENSE"), &built.join("LICENSE"))?;
            }
        } else {
            let (top, part) = self.fetch_release_archive(&pin.release, asset, base, &tmp.0)?;
            parts.push(part.clone());
            let backend = top.join("lib64").join(BACKEND);
            if !backend.is_file() {
                let _ = std::fs::remove_file(&part);
                return Err(Error::NoRenderer(part, BACKEND));
            }
            put(&backend, &lib64.join(BACKEND))?;
            if top.join("LICENSE").is_file() {
                put(&top.join("LICENSE"), &built.join("LICENSE"))?;
            }
        }

        // lavapipe: the driver and its manifest over Google's, the licenses of what it links beside lib64.
        let mut lvp_fetched = false;
        if let Some((release, a, lvp_base)) = lvp {
            let kept = have.iter().find(|i| {
                i.marker.lavapipe.as_ref().is_some_and(|l| l.sha256 == a.sha256)
                    && i.lib64().join(LVP_LIBRARY).is_file()
                    && i.lib64().join(LVP_ICD).is_file()
            });
            if let Some(i) = kept {
                self.say(&format!("keeping the installed lavapipe {release} of {}", i.marker.release));
                for f in [LVP_LIBRARY, LVP_ICD] {
                    put(&i.lib64().join(f), &lib64.join(f))?;
                }
                if i.dir.join("licenses").is_dir() {
                    link_tree(&i.dir.join("licenses"), &built.join("licenses"), None)?;
                }
            } else {
                let (top, part) = self.fetch_release_archive(release, a, lvp_base, &tmp.0)?;
                parts.push(part.clone());
                let (lib, icd) = (top.join("lib64").join(LVP_LIBRARY), top.join("lib64").join(LVP_ICD));
                if !lib.is_file() || !icd.is_file() {
                    let _ = std::fs::remove_file(&part);
                    return Err(Error::NoRenderer(part, LVP_LIBRARY));
                }
                put(&lib, &lib64.join(LVP_LIBRARY))?;
                put(&icd, &lib64.join(LVP_ICD))?;
                if top.join("licenses").is_dir() {
                    link_tree(&top.join("licenses"), &built.join("licenses"), None)?;
                }
                lvp_fetched = true;
            }
        }

        let marker = Marker {
            release: pin.release.clone(),
            asset: asset.file.clone(),
            sha256: asset.sha256.clone(),
            base: base_name,
            lavapipe: lvp.map(|(release, a, _)| Lavapipe { release: release.to_owned(), asset: a.file.clone(), sha256: a.sha256.clone() }),
        };
        let m = built.join(MARKER);
        std::fs::write(&m, marker.to_string()).map_err(io(&m))?;

        let dest = dir(&self.root, &pin.release);
        let from = have.first().map(|i| i.marker.release.clone());
        replace_dir(&built, &dest, &dl)?;
        for part in parts {
            let _ = std::fs::remove_file(part);
        }
        let at = stage::unix_secs(SystemTime::now());
        // An update of lavapipe alone keeps the renderer: no entry from a release to itself.
        if from.as_ref() != Some(&pin.release) {
            self.record(&stage::HistoryEntry {
                action: stage::Action::Apply,
                package: HISTORY_PACKAGE.to_owned(),
                from,
                to: Some(pin.release.clone()),
                at,
                who: "install".to_owned(),
            });
        }
        if let (true, Some((release, ..))) = (lvp_fetched, lvp) {
            let from = have.iter().find_map(|i| i.marker.lavapipe.as_ref().map(|l| l.release.clone()));
            self.record(&stage::HistoryEntry {
                action: stage::Action::Apply,
                package: LAVAPIPE_HISTORY_PACKAGE.to_owned(),
                from,
                to: Some(release.to_owned()),
                at,
                who: "install".to_owned(),
            });
        }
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
    const MAC_X64: Host = Host { os: "macosx", arch: "x64" };
    const WIN_X64: Host = Host { os: "windows", arch: "x64" };
    const WIN_ARM64: Host = Host { os: "windows", arch: "aarch64" };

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
        for h in [MAC, MAC_X64, LINUX_X64, LINUX_ARM64, WIN_X64, WIN_ARM64] {
            let a = p.asset_for(h).unwrap_or_else(|| panic!("no asset for {h}"));
            assert!(a.file.contains(&p.release) && a.file.ends_with(".tar.gz"), "{a:?}");
            assert!(a.size > 0, "{a:?}");
        }
        assert_eq!(p.assets.len(), 6, "one archive per host: {:?}", p.assets);
        assert_eq!(p.asset_for(Host { os: "freebsd", arch: "x64" }), None);
        let a = p.asset_for(LINUX_ARM64).expect("arm64 linux");
        assert_eq!(download(&p, a, "https://x/").url, format!("https://x/{}/{}", p.release, a.file));
    }

    #[test]
    fn every_host_has_its_own_key_and_the_key_names_its_archive() {
        let keys = [
            (MAC, "macos-arm64"),
            (MAC_X64, "macos-x86_64"),
            (LINUX_X64, "linux-x86_64"),
            (LINUX_ARM64, "linux-arm64"),
            (WIN_X64, "windows-x86_64"),
            (WIN_ARM64, "windows-arm64"),
        ];
        let p = pin().expect("pin");
        for (h, key) in keys {
            assert_eq!(host_key(h), Some(key), "{h}");
            assert!(p.asset_for(h).is_some_and(|a| a.file.ends_with(&format!("-{key}.tar.gz"))), "{h}");
        }
        assert_eq!(host_key(Host { os: "windows", arch: "riscv" }), None);
        assert!(Host::KNOWN.iter().filter(|h| h.os != "windows" || h.arch == "x64").all(|h| host_key(*h).is_some()));
    }

    #[test]
    fn the_compiled_in_lavapipe_pin_names_the_linux_hosts() {
        let p = lavapipe_pin().expect("lavapipe-pin.txt is well formed");
        assert_eq!((p.release.as_str(), p.mesa.as_str(), p.llvm.as_str()), ("lavapipe-26.2.8-15", "26.2.8", "22.1.8"));
        let x = p.asset_for(LINUX_X64).expect("x86_64");
        assert_eq!((x.size, x.sha256.as_str()), (21_092_822, "2959615b80cf209326353cb800b2852899256b537dc7cd85bacc1d6cbae937c4"));
        let a = p.asset_for(LINUX_ARM64).expect("arm64");
        assert_eq!((a.size, a.sha256.as_str()), (19_765_977, "11f01a8bf1ce2aa82e87f66cd42559f81ea886d60f114305a3f3689ee4de0ce4"));
        assert_eq!(p.asset_for(MAC), None, "macOS has MoltenVK");
        assert_eq!(p.asset_for(Host { os: "windows", arch: "x64" }), None);
        assert_eq!(download_of(&p.release, a, "https://x/").url, format!("https://x/lavapipe-26.2.8-15/{}", a.file));
        let sha = "cd".repeat(32);
        for (what, t) in [
            ("no mesa", format!("release=l-1\nllvm=1\nasset=linux-arm64 a.tar.gz 1 {sha}\n")),
            ("no llvm", format!("release=l-1\nmesa=1\nasset=linux-arm64 a.tar.gz 1 {sha}\n")),
            ("path in the tag", format!("release=../l\nmesa=1\nllvm=1\nasset=linux-arm64 a.tar.gz 1 {sha}\n")),
            ("short sha", "release=l-1\nmesa=1\nllvm=1\nasset=linux-arm64 a.tar.gz 1 abc\n".to_owned()),
            ("no asset", "release=l-1\nmesa=1\nllvm=1\n".to_owned()),
        ] {
            assert!(parse_lavapipe_pin(&t).is_err(), "{what} should be refused");
        }
    }

    #[test]
    fn a_marker_without_lavapipe_still_parses_and_a_partial_one_does_not() {
        let old = "Fork.Release=simee-1\nFork.Asset=a\nFork.Sha256=ab\nBase=none\n";
        assert_eq!(old.parse::<Marker>().expect("old marker").lavapipe, None);
        let m = Marker {
            release: "simee-1".into(),
            asset: "a".into(),
            sha256: "ab".into(),
            base: "none".into(),
            lavapipe: Some(Lavapipe { release: "l-1".into(), asset: "l.tar.gz".into(), sha256: "cd".into() }),
        };
        assert_eq!(m.to_string().parse::<Marker>().expect("round trip"), m);
        assert!(format!("{old}Lavapipe.Release=l-1\n").parse::<Marker>().is_err());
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
    fn the_fork_is_the_default_on_linux_apple_silicon_and_where_google_ships_nothing() {
        assert_eq!(default_preference(MAC), Preference::Fork);
        assert_eq!(default_preference(LINUX_X64), Preference::Fork);
        assert_eq!(default_preference(LINUX_ARM64), Preference::Fork);
        assert_eq!(default_preference(MAC_X64), Preference::Prebuilt);
        assert_eq!(default_preference(WIN_X64), Preference::Prebuilt);
        assert_eq!(default_preference(WIN_ARM64), Preference::Fork);
        assert_eq!(preference_from(Some("fork"), MAC), (Preference::Fork, None));
        assert_eq!(preference_from(Some(" Prebuilt "), LINUX_ARM64), (Preference::Prebuilt, None));
        assert_eq!(preference_from(Some(""), LINUX_ARM64), (Preference::Fork, None));
        assert_eq!(preference_from(None, MAC), (Preference::Fork, None));
        assert_eq!(preference_from(None, MAC_X64), (Preference::Prebuilt, None));
        let (p, why) = preference_from(Some("both"), MAC);
        assert_eq!(p, Preference::Fork, "an invalid value is the host's default");
        assert!(why.is_some_and(|w| w.contains("SIMEE_RENDERER_SOURCE")));
    }

    #[test]
    fn a_marker_round_trips() {
        let m = Marker {
            release: "simee-1".into(),
            asset: "a.tar.gz".into(),
            sha256: "ab".repeat(32),
            base: "sdk-package r37.3.10".into(),
            lavapipe: None,
        };
        assert_eq!(m.to_string().parse::<Marker>().expect("round trip"), m);
        assert!("Fork.Release=x\n".parse::<Marker>().is_err());
    }

    /// The install path needs `tar`, `curl` and symlinks: Unix hosts.
    #[cfg(unix)]
    mod install {
        use super::*;
        use crate::testing::have_tools;

        /// Packs `work/<top>` into `tar` (a `.tar.gz`) reproducibly: the same tree gives the same
        /// bytes, so a rebuilt release keeps its pin. Every entry's mtime is pinned (a rewrite
        /// refreshes it) and gzip runs with `-n`: bsdtar's own `-z` stamps the gzip header
        /// with the current time.
        fn pack(work: &Path, top: &Path, tar: &Path) {
            fn pin_mtimes(path: &Path) {
                let fixed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
                if path.is_dir() {
                    for entry in std::fs::read_dir(path).expect("read_dir") {
                        pin_mtimes(&entry.expect("entry").path());
                    }
                }
                std::fs::File::open(path).and_then(|f| f.set_modified(fixed)).expect("set mtime");
            }
            pin_mtimes(top);
            let plain = tar.with_extension("");
            let status = std::process::Command::new("tar")
                .arg("-cf")
                .arg(&plain)
                .arg("-C")
                .arg(work)
                .arg(top.file_name().expect("name"))
                .status()
                .expect("tar");
            assert!(status.success());
            let out = std::fs::File::create(tar).expect("create");
            let status = std::process::Command::new("gzip").arg("-n").arg("-c").arg(&plain).stdout(out).status().expect("gzip");
            assert!(status.success());
            std::fs::remove_file(plain).expect("rm");
        }

        /// A fork archive for the host: `<name>/lib64/<backend>` with `contents`, a LICENSE.
        fn archive(work: &Path, release: &str, contents: &[u8]) -> (PathBuf, u64, String) {
            let top = work.join(format!("gfxstream-backend-{release}-test"));
            std::fs::create_dir_all(top.join("lib64")).expect("mkdir");
            std::fs::write(top.join("lib64").join(BACKEND), contents).expect("backend");
            std::fs::write(top.join("LICENSE"), b"license").expect("license");
            let tar = work.join(format!("{release}.tar.gz"));
            pack(work, &top, &tar);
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
            std::fs::write(lib.join(LVP_LIBRARY), b"google lavapipe").expect("lvp");
            std::fs::write(lib.join(LVP_ICD), b"google icd").expect("lvp icd");
            std::os::unix::fs::symlink("libEGL.so", lib.join("libEGL.so.1")).expect("symlink");
            std::fs::write(sdk.root().join("emulator/source.properties"), "Pkg.Revision=37.3.10\n").expect("props");
            sdk
        }

        /// A lavapipe archive: `lib64/vulkan/{libvulkan_lvp.so,lvp_icd.json}` and `licenses/`.
        fn lvp_archive(work: &Path, release: &str, contents: &[u8]) -> (PathBuf, u64, String) {
            let top = work.join(format!("lavapipe-{release}-test"));
            std::fs::create_dir_all(top.join("lib64/vulkan")).expect("mkdir");
            std::fs::create_dir_all(top.join("licenses")).expect("mkdir");
            std::fs::write(top.join(LVP_LIBRARY.replace("vulkan/", "lib64/vulkan/")), contents).expect("lvp");
            std::fs::write(top.join("lib64").join(LVP_ICD), b"simee icd").expect("icd");
            std::fs::write(top.join("licenses/mesa.txt"), b"mesa license").expect("license");
            let tar = work.join(format!("lvp-{release}.tar.gz"));
            pack(work, &top, &tar);
            let size = std::fs::metadata(&tar).expect("stat").len();
            (tar.clone(), size, crate::tracing::sha256_file(&tar).expect("sha"))
        }

        fn lvp_pin(release: &str, tar: &Path, size: u64, sha: &str) -> LavapipePin {
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            let t = format!("release={release}\nmesa=26.2.8\nllvm=22.1.8\nasset=linux-x86_64 {file} {size} {sha}\n");
            parse_lavapipe_pin(&t).expect("lavapipe pin")
        }

        /// A renderer pin with the Linux x86_64 archive `tar`.
        fn linux_pin(release: &str, tar: &Path, size: u64, sha: &str) -> Pin {
            let h = "ab".repeat(20);
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            parse_pin(&format!("release={release}\ncommit={h}\nupstream={h}\nasset=linux-x86_64 {file} {size} {sha}\n")).expect("pin")
        }

        struct Part {
            pin: Pin,
            lvp: LavapipePin,
        }

        /// Builds both archives and serves them under `<work>/srv`; returns the pins and the base URL.
        fn release(work: &Path, renderer: (&str, &[u8]), lavapipe: (&str, &[u8])) -> (Part, String) {
            let (tar, size, sha) = archive(work, renderer.0, renderer.1);
            let base = serve(&work.join("srv"), renderer.0, &tar);
            let pin = linux_pin(renderer.0, &tar, size, &sha);
            let (ltar, lsize, lsha) = lvp_archive(work, lavapipe.0, lavapipe.1);
            serve(&work.join("srv"), lavapipe.0, &ltar);
            (Part { pin, lvp: lvp_pin(lavapipe.0, &ltar, lsize, &lsha) }, base)
        }

        fn read(path: PathBuf) -> Vec<u8> {
            std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        }

        #[test]
        fn a_containers_lavapipe_is_checked_readable_to_android_and_kept() {
            if !have_tools("a_containers_lavapipe_is_checked_readable_to_android_and_kept", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-guest");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let top = work.join("android-lavapipe-1-android-x86_64");
            std::fs::create_dir_all(top.join("lib64/hw")).expect("mkdir");
            let packed = top.join(GUEST_LVP_LIBRARY);
            std::fs::write(&packed, b"android's lavapipe").expect("driver");
            std::fs::set_permissions(&packed, std::os::unix::fs::PermissionsExt::from_mode(0o600)).expect("chmod");
            let tar = work.join("android-lavapipe-1-android-x86_64.tar.gz");
            pack(&work, &top, &tar);
            let size = std::fs::metadata(&tar).expect("stat").len();
            let base = serve(&work.join("srv"), "android-lavapipe-1", &tar);
            let wrong = lvp_pin("android-lavapipe-1", &tar, size, &"0".repeat(64));
            sdk.install_guest_lavapipe(&wrong, LINUX_X64, &base).expect_err("not the pinned archive");
            assert_eq!(guest_lavapipe(sdk.root(), &wrong), None);

            let pin = lvp_pin("android-lavapipe-1", &tar, size, &crate::tracing::sha256_file(&tar).expect("sha"));
            let driver = sdk.install_guest_lavapipe(&pin, LINUX_X64, &base).expect("install");
            assert_eq!(read(driver.clone()), b"android's lavapipe");
            let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&driver).expect("stat").permissions());
            assert_eq!(mode & 0o777, 0o644);
            assert_eq!(guest_lavapipe(sdk.root(), &pin), Some(driver.clone()));
            std::fs::remove_dir_all(work.join("srv")).expect("rm");
            assert_eq!(sdk.install_guest_lavapipe(&pin, LINUX_X64, &base).expect("kept"), driver, "without a download");
            let _ = std::fs::remove_dir_all(work);
        }

        /// A fresh install lays lavapipe over Google's copy in the overlay, beside the backend, with
        /// its licenses, and never writes into the SDK's `emulator` directory.
        #[test]
        fn a_fresh_install_carries_the_pinned_lavapipe() {
            if !have_tools("a_fresh_install_carries_the_pinned_lavapipe", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-fresh");
            let sdk = sdk_with_google(&work);
            let (p, base) = release(&work, ("simee-2026.12.31.1", b"fork backend"), ("lavapipe-26.2.8-1", b"lavapipe one"));
            let inst = sdk.install_renderer_fork(&p.pin, Some((&p.lvp, &base)), LINUX_X64, &base).expect("install");
            let lib = inst.lib64();
            assert_eq!(read(lib.join(BACKEND)), b"fork backend");
            assert_eq!(read(lib.join(LVP_LIBRARY)), b"lavapipe one");
            assert_eq!(read(lib.join(LVP_ICD)), b"simee icd");
            assert_eq!(read(lib.join("libEGL.so")), b"angle", "the rest is Google's");
            assert_eq!(read(inst.dir.join("licenses/mesa.txt")), b"mesa license");
            let want = Lavapipe::pinned(&p.lvp, LINUX_X64);
            assert_eq!(inst.marker.lavapipe, want);
            assert_eq!(installed(sdk.root()), vec![inst.clone()], "the marker round-trips from disk");
            // Google's files were never written through the links.
            let google = sdk.root().join("emulator/lib64");
            assert_eq!(read(google.join(LVP_LIBRARY)), b"google lavapipe");
            assert_eq!(read(google.join(LVP_ICD)), b"google icd");
            assert_eq!(read(google.join(BACKEND)), b"google backend");
            let tags = |pkg: &str| sdk.history_entries().iter().filter(|h| h.package == pkg).map(|h| h.to.clone()).collect::<Vec<_>>();
            assert_eq!(tags(HISTORY_PACKAGE), [Some("simee-2026.12.31.1".to_owned())]);
            assert_eq!(tags(LAVAPIPE_HISTORY_PACKAGE), [Some("lavapipe-26.2.8-1".to_owned())]);
            // Current while both pins hold; a different lavapipe makes a provision redo it.
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", want.as_ref()), Some(inst.clone()));
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", None), None);
            let other = Lavapipe { sha256: "00".repeat(32), ..want.clone().expect("pinned") };
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", Some(&other)), None);
            // Retention counts overlays, whichever part moved.
            assert!(expired_with(sdk.root(), None).is_empty());
            let _ = std::fs::remove_dir_all(work);
        }

        /// A new lavapipe tag keeps the installed backend, a new renderer tag keeps the installed
        /// lavapipe: each is fetched only when its digest isn't in an installed overlay. The server
        /// is emptied of the part that mustn't be downloaded again, so a refetch would fail.
        #[test]
        fn an_update_of_either_part_downloads_only_that_part() {
            if !have_tools("an_update_of_either_part_downloads_only_that_part", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-update");
            let sdk = sdk_with_google(&work);
            let (one, base) = release(&work, ("simee-2026.12.31.1", b"backend one"), ("lavapipe-1", b"lavapipe one"));
            sdk.install_renderer_fork(&one.pin, Some((&one.lvp, &base)), LINUX_X64, &base).expect("first");

            // lavapipe alone: the renderer's release is gone from the server.
            let (two, base) = release(&work, ("simee-2026.12.31.1", b"backend one"), ("lavapipe-2", b"lavapipe two"));
            std::fs::remove_dir_all(work.join("srv/simee-2026.12.31.1")).expect("rm");
            assert_eq!(two.pin, one.pin, "the same archive, the same pin");
            // Each part comes from its own address, and what is kept from none.
            let inst =
                sdk.install_renderer_fork(&two.pin, Some((&two.lvp, &base)), LINUX_X64, "file:///nonexistent/").expect("lavapipe only");
            assert_eq!(read(inst.lib64().join(BACKEND)), b"backend one");
            assert_eq!(read(inst.lib64().join(LVP_LIBRARY)), b"lavapipe two");
            assert_eq!(inst.marker.lavapipe.as_ref().map(|l| l.release.as_str()), Some("lavapipe-2"));
            assert_eq!(installed(sdk.root()).len(), 1, "the same renderer tag is replaced in place");
            let lvp_history: Vec<_> =
                sdk.history_entries().into_iter().filter(|h| h.package == LAVAPIPE_HISTORY_PACKAGE).map(|h| (h.from, h.to)).collect();
            assert_eq!(
                lvp_history,
                [(None, Some("lavapipe-1".to_owned())), (Some("lavapipe-1".to_owned()), Some("lavapipe-2".to_owned()))]
            );
            let n = sdk.history_entries().iter().filter(|h| h.package == HISTORY_PACKAGE).count();
            assert_eq!(n, 1, "a kept renderer is not a new install");

            // The renderer alone: lavapipe-2's release is gone from the server.
            let (three, base) = release(&work, ("simee-2027.01.05", b"backend two"), ("lavapipe-2", b"lavapipe two"));
            std::fs::remove_dir_all(work.join("srv/lavapipe-2")).expect("rm");
            let inst =
                sdk.install_renderer_fork(&three.pin, Some((&three.lvp, "file:///nonexistent/")), LINUX_X64, &base).expect("renderer only");
            assert_eq!(read(inst.lib64().join(BACKEND)), b"backend two");
            assert_eq!(read(inst.lib64().join(LVP_LIBRARY)), b"lavapipe two");
            assert_eq!(read(inst.dir.join("licenses/mesa.txt")), b"mesa license");
            let tags: Vec<String> = installed(sdk.root()).into_iter().map(|i| i.marker.release).collect();
            assert_eq!(tags, ["simee-2027.01.05", "simee-2026.12.31.1"], "the older overlay stays for a running emu");
            let n = sdk.history_entries().iter().filter(|h| h.package == LAVAPIPE_HISTORY_PACKAGE).count();
            assert_eq!(n, 2, "a kept lavapipe is not a new install");
            let _ = std::fs::remove_dir_all(work);
        }

        /// A lavapipe archive that differs from its pin is deleted, nothing is installed (not even
        /// the renderer), and a mirror serves the same archives under the same checks.
        #[test]
        fn a_wrong_lavapipe_checksum_installs_nothing() {
            if !have_tools("a_wrong_lavapipe_checksum_installs_nothing", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-tamper");
            let sdk = sdk_with_google(&work);
            let (mut p, base) = release(&work, ("simee-2026.12.31.1", b"fork backend"), ("lavapipe-1", b"lavapipe one"));
            let good = p.lvp.clone();
            p.lvp.assets[0].sha256 = "00".repeat(32);
            let err = sdk.install_renderer_fork(&p.pin, Some((&p.lvp, &base)), LINUX_X64, &base).expect_err("sha256");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            p.lvp.assets[0].sha256 = good.assets[0].sha256.clone();
            p.lvp.assets[0].size += 1;
            let err = sdk.install_renderer_fork(&p.pin, Some((&p.lvp, &base)), LINUX_X64, &base).expect_err("size");
            assert!(matches!(err, Error::Verify { what: "size", .. }), "{err}");
            assert!(installed(sdk.root()).is_empty());
            assert!(!sdk.downloads().join(&good.assets[0].file).with_extension("gz.part").exists());
            assert!(sdk.history_entries().iter().all(|h| h.package != LAVAPIPE_HISTORY_PACKAGE));
            // The good pin installs from the same server.
            let inst = sdk.install_renderer_fork(&p.pin, Some((&good, &base)), LINUX_X64, &base).expect("install");

            // An update that differs from its pin leaves the installed one as it was.
            let history = sdk.history_entries().len();
            let (mut two, base) = release(&work, ("simee-2026.12.31.1", b"fork backend"), ("lavapipe-2", b"lavapipe two"));
            two.lvp.assets[0].sha256 = "00".repeat(32);
            let err = sdk.install_renderer_fork(&two.pin, Some((&two.lvp, &base)), LINUX_X64, &base).expect_err("sha256");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            assert_eq!(read(inst.lib64().join(LVP_LIBRARY)), b"lavapipe one");
            assert_eq!(installed(sdk.root()), [inst]);
            assert_eq!(sdk.history_entries().len(), history);
            let _ = std::fs::remove_dir_all(work);
        }

        /// A host the lavapipe release has no archive for (macOS, which has MoltenVK) installs the
        /// renderer alone and leaves Google's lavapipe as it is.
        #[test]
        fn a_host_without_a_lavapipe_archive_installs_the_renderer_alone() {
            if !have_tools("a_host_without_a_lavapipe_archive_installs_the_renderer_alone", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-none");
            let sdk = sdk_with_google(&work);
            let (tar, size, sha) = archive(&work, "simee-2026.12.31.1", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.31.1", &tar);
            let p = pin_for("simee-2026.12.31.1", tar.file_name().and_then(|n| n.to_str()).expect("name"), size, &sha);
            let (ltar, lsize, lsha) = lvp_archive(&work, "lavapipe-1", b"lavapipe one");
            let lvp = lvp_pin("lavapipe-1", &ltar, lsize, &lsha);
            assert_eq!(lvp.asset_for(MAC), None);
            assert_eq!(Lavapipe::pinned(&lvp, MAC), None);
            let inst = sdk.install_renderer_fork(&p, Some((&lvp, &base)), MAC, &base).expect("install");
            assert_eq!(inst.marker.lavapipe, None);
            assert_eq!(read(inst.lib64().join(LVP_LIBRARY)), b"google lavapipe", "Google's, untouched");
            assert!(!inst.dir.join("licenses").exists());
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", None), Some(inst));
            assert!(sdk.history_entries().iter().all(|h| h.package != LAVAPIPE_HISTORY_PACKAGE));
            let _ = std::fs::remove_dir_all(work);
        }

        /// A Linux host with no Google package at all (arm64) gets the backend and lavapipe, the
        /// software driver it had none of.
        #[test]
        fn lavapipe_is_the_software_driver_where_google_ships_none() {
            if !have_tools("lavapipe_is_the_software_driver_where_google_ships_none", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("lvp-arm");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let (p, base) = release(&work, ("simee-2026.12.31.1", b"fork backend"), ("lavapipe-1", b"lavapipe one"));
            let inst = sdk.install_renderer_fork(&p.pin, Some((&p.lvp, &base)), LINUX_X64, &base).expect("install");
            assert_eq!(inst.marker.base, "none");
            assert_eq!(read(inst.lib64().join(LVP_LIBRARY)), b"lavapipe one");
            assert_eq!(read(inst.lib64().join(LVP_ICD)), b"simee icd");
            let _ = std::fs::remove_dir_all(work);
        }

        /// The install path, offline: verified against the pin, laid over a copy of Google's `lib64`
        /// with only the backend swapped, Google's own files untouched, newer tags beside older ones.
        #[test]
        fn installs_the_fork_as_an_overlay_of_googles_lib64() {
            if !have_tools("installs_the_fork_as_an_overlay_of_googles_lib64", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("overlay");
            let sdk = sdk_with_google(&work);
            let (tar, size, sha) = archive(&work, "simee-2026.12.31.1", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.31.1", &tar);
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            let p = pin_for("simee-2026.12.31.1", file, size, &sha);

            let inst = sdk.install_renderer_fork(&p, None, MAC, &base).expect("install");
            assert_eq!(inst.dir, sdk.root().join("simee/renderer-fork/simee-2026.12.31.1"));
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
            assert!(sdk.history_entries().iter().any(|h| h.package == HISTORY_PACKAGE && h.to.as_deref() == Some("simee-2026.12.31.1")));

            // Each preference picks its own.
            let c = renderer::choose_with(sdk.root(), None, Preference::Prebuilt).expect("ok").expect("choice");
            assert_eq!((c.source, c.lib64), (renderer::Source::SdkPackage, sdk.root().join("emulator/lib64")));
            let c = renderer::choose_with(sdk.root(), None, Preference::Fork).expect("ok").expect("choice");
            assert_eq!((c.source, c.lib64.clone()), (renderer::Source::Fork, lib));
            assert!(c.reason.contains("simee-2026.12.31.1") && c.reason.contains("sdk-package r37.3.10"), "{}", c.reason);

            // The install is current until Google's renderer moves under it; then a provision redoes it.
            assert_eq!(overlay_base(sdk.root()), "sdk-package r37.3.10");
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", None), Some(inst.clone()));
            assert_eq!(current_install(sdk.root(), "simee-2027.01.05", None), None);
            let props = sdk.root().join("emulator/source.properties");
            std::fs::write(&props, "Pkg.Revision=37.4.1\n").expect("props");
            assert_eq!(current_install(sdk.root(), "simee-2026.12.31.1", None), None, "laid over r37.3.10, Google's is now r37.4.1");
            std::fs::write(&props, "Pkg.Revision=37.3.10\n").expect("props");

            // A later tag is installed beside it, and only the newest two are kept.
            let (tar2, size2, sha2) = archive(&work, "simee-2027.01.05", b"fork backend 2");
            let base2 = serve(&work.join("srv"), "simee-2027.01.05", &tar2);
            let file2 = tar2.file_name().and_then(|n| n.to_str()).expect("name");
            sdk.install_renderer_fork(&pin_for("simee-2027.01.05", file2, size2, &sha2), None, MAC, &base2).expect("second");
            let (tar3, size3, sha3) = archive(&work, "simee-2027.02.01", b"fork backend 3");
            let base3 = serve(&work.join("srv"), "simee-2027.02.01", &tar3);
            let file3 = tar3.file_name().and_then(|n| n.to_str()).expect("name");
            sdk.install_renderer_fork(&pin_for("simee-2027.02.01", file3, size3, &sha3), None, MAC, &base3).expect("third");
            let tags: Vec<String> = installed(sdk.root()).into_iter().map(|i| i.marker.release).collect();
            assert_eq!(tags, ["simee-2027.02.01", "simee-2027.01.05", "simee-2026.12.31.1"]);
            let gone: Vec<String> = expired_with(sdk.root(), Some("simee-2027.02.01")).into_iter().map(|i| i.marker.release).collect();
            assert_eq!(gone, ["simee-2026.12.31.1"]);
            // The pinned release is kept even when older, so pinning back to it still loads.
            assert!(expired_with(sdk.root(), Some("simee-2026.12.31.1")).is_empty());
            // `prune` follows the compiled-in pin, which is simee-2026.12.31.
            sdk.prune(SystemTime::now());
            assert_eq!(installed(sdk.root()).len(), 3, "the pinned tag is never pruned");
            let _ = std::fs::remove_dir_all(work);
        }

        /// Where Google ships nothing (arm64 Linux), the install is the backend alone and wins by default.
        #[test]
        fn installs_the_backend_alone_without_a_google_package() {
            if !have_tools("installs_the_backend_alone_without_a_google_package", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("alone");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let (tar, size, sha) = archive(&work, "simee-2026.12.12", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.12", &tar);
            let p = pin_for("simee-2026.12.12", tar.file_name().and_then(|n| n.to_str()).expect("name"), size, &sha);
            let inst = sdk.install_renderer_fork(&p, None, MAC, &base).expect("install");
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
            if !have_tools("an_archive_that_differs_from_the_pin_installs_nothing", &["tar", "gzip", "curl"]) {
                return;
            }
            let work = scratch("tamper");
            let sdk = sdk_with_google(&work);
            let (tar, size, sha) = archive(&work, "simee-2026.12.12", b"fork backend");
            let base = serve(&work.join("srv"), "simee-2026.12.12", &tar);
            let file = tar.file_name().and_then(|n| n.to_str()).expect("name");
            let wrong_sha = "00".repeat(32);
            let err =
                sdk.install_renderer_fork(&pin_for("simee-2026.12.12", file, size, &wrong_sha), None, MAC, &base).expect_err("sha256");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            let err = sdk.install_renderer_fork(&pin_for("simee-2026.12.12", file, size + 1, &sha), None, MAC, &base).expect_err("size");
            assert!(matches!(err, Error::Verify { what: "size", .. }), "{err}");
            assert!(installed(sdk.root()).is_empty());
            assert!(!sdk.downloads().join(format!("{file}.part")).exists(), "the bad archive is deleted");
            let p = pin_for("simee-2026.12.12", file, size, &sha);
            let err = sdk.install_renderer_fork(&p, None, Host { os: "windows", arch: "x64" }, &base).expect_err("no asset");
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
        let m = Marker { release: tag.clone(), asset: "a".into(), sha256: "0".repeat(64), base: "none".into(), lavapipe: None };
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
            let m = Marker { release: tag.into(), asset: "a".into(), sha256: "0".repeat(64), base: "none".into(), lavapipe: None };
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

    /// A source named by `SIMEE_RENDERER_SOURCE` that another would replace is an error; the host's
    /// default (nothing named, or an invalid value) falls back as before.
    #[test]
    fn a_named_source_is_never_replaced_by_the_other() {
        let names = [None, Some(""), Some("both"), Some("fork"), Some("prebuilt")].map(named_in);
        assert_eq!(names, [None, None, None, Some(Preference::Fork), Some(Preference::Prebuilt)]);
        let work = scratch("named");
        let sdk = work.join("sdk");
        let google = sdk.join("emulator/lib64");
        std::fs::create_dir_all(&google).expect("mkdir");
        std::fs::write(google.join(BACKEND), b"").expect("backend");
        let check = |named: Option<Preference>, dir: Option<&Path>| {
            let c = renderer::choose_with(&sdk, dir, named.unwrap_or(Preference::Fork)).expect("ok");
            renderer::check_named_source(named, c.as_ref())
        };
        // Only Google's is installed.
        assert_eq!(check(None, None), Ok(()));
        assert_eq!(check(Some(Preference::Prebuilt), None), Ok(()));
        let why = check(Some(Preference::Fork), None).expect_err("no fork");
        assert!(why.contains("SIMEE_RENDERER_SOURCE=fork") && why.contains("not installed"), "{why}");
        assert!(why.contains(&google.display().to_string()), "names the one that would run: {why}");
        // An override wins over the name.
        assert_eq!(check(Some(Preference::Fork), Some(&google)), Ok(()));
        // Only the fork's is installed.
        let tag = pin().expect("pin").release;
        let fork = dir(&sdk, &tag);
        std::fs::create_dir_all(fork.join("lib64")).expect("mkdir");
        std::fs::write(fork.join("lib64").join(BACKEND), b"").expect("backend");
        let m = Marker { release: tag, asset: "a".into(), sha256: "0".repeat(64), base: "none".into(), lavapipe: None };
        std::fs::write(fork.join(MARKER), m.to_string()).expect("marker");
        std::fs::remove_dir_all(sdk.join("emulator")).expect("rm");
        assert_eq!(check(Some(Preference::Fork), None), Ok(()));
        assert!(check(Some(Preference::Prebuilt), None).is_err());
        assert_eq!(renderer::check_named_source(Some(Preference::Fork), None), Ok(()), "no renderer at all is refused elsewhere");
    }
}
