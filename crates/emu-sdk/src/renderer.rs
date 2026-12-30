//! The host renderer (gfxstream), fetched on demand from the SDK's `emulator` package.
//!
//! Only the renderer's `lib64` is unpacked (minus the stock emulator's Qt UI libraries), into
//! `<sdk>/simee/renderer/<revision>/lib64`, never `<sdk>/emulator`: sdkmanager keeps tracking
//! its own packages, and a later real emulator install doesn't collide with this one. A marker
//! file records what was installed; `current` links to the newest revision so a build-time rpath
//! (`apps/emu/build.rs`) can name a stable path. Installing a revision keeps the others: the one
//! `current` named before is the rollback copy ([`PREVIOUS`]) and [`crate::Sdk::prune`] removes
//! superseded revisions past retention.
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{Error, Host, Revision};

/// The repository package that carries the renderer.
pub const PACKAGE: &str = "emulator";
/// The renderer library; a `lib64` without it isn't a renderer. The macOS package carries a
/// `.dylib`, the Linux one a `.so`, the Windows one (and the fork's) a `.dll`.
pub const BACKEND: &str = if cfg!(target_os = "macos") {
    "libgfxstream_backend.dylib"
} else if cfg!(windows) {
    "libgfxstream_backend.dll"
} else {
    "libgfxstream_backend.so"
};

/// The host whose `emulator` package carries a renderer this one can load: Apple silicon's on
/// macOS, the host's own elsewhere. Google publishes the package for macOS (arm64, x64), Linux x64
/// and Windows x64 (37.x), so on arm64 Linux and Windows this resolves to nothing and provisioning says so.
pub fn host() -> Host {
    if cfg!(target_os = "macos") { Host::MACOS_ARM64 } else { Host::current() }
}
/// Archive members unpacked: the renderer's `lib64` (backend, its `@rpath` dependencies, the
/// shader translator it `dlopen`s by name, `gles_angle`/`gles_swiftshader` and the Vulkan
/// loader, ICDs and layers it finds relative to the launcher directory), plus the license files.
pub const INCLUDE: &[&str] = &["emulator/lib64/*", "emulator/LICENSE", "emulator/NOTICE.txt"];
/// Members skipped: the stock emulator's Qt window (about half of `lib64`), which the renderer
/// never loads.
pub const EXCLUDE: &[&str] = &["emulator/lib64/qt/*"];
/// Written into each install: revision, sha1 and URL of the archive it came from.
pub const MARKER: &str = "renderer.properties";
/// Symlink to the newest installed revision.
pub const CURRENT: &str = "current";
/// In the renderer root: the revision `current` named before the last install, and when it was
/// replaced ([`PreviousMeta`]). That revision is kept until the next install or
/// [`crate::stage::RETENTION_DAYS`] days, whichever comes first.
pub const PREVIOUS: &str = "previous.json";
/// The package name renderer installs are recorded under in the history: not [`PACKAGE`], which
/// is the SDK's own emulator package (sdkmanager's to manage, not simee's).
pub const HISTORY_PACKAGE: &str = "simee;renderer";

/// `<sdk>/simee/renderer`.
pub fn root(sdk_root: &Path) -> PathBuf {
    sdk_root.join("simee/renderer")
}

/// `<sdk>/simee/renderer/<revision>`.
pub fn dir(sdk_root: &Path, revision: Revision) -> PathBuf {
    root(sdk_root).join(revision.to_string())
}

/// The SDK's own emulator package's `lib64`, if it holds the renderer.
pub fn sdk_emulator_lib64(sdk_root: &Path) -> Option<PathBuf> {
    let p = sdk_root.join("emulator/lib64");
    p.join(BACKEND).is_file().then_some(p)
}

/// Why the SDK's `emulator/lib64` can't be this host's renderer: built for another architecture.
pub fn sdk_arch_mismatch(sdk_root: &Path) -> Option<String> {
    let p = sdk_emulator_lib64(sdk_root)?;
    let (have, host) = (file_arch(&p.join(BACKEND))?, host_arch()?);
    (have != host).then(|| format!("the SDK's emulator/lib64 is built for {have}, this host runs {host}"))
}

/// Whether the archive member `name` is part of the renderer: it matches one of [`INCLUDE`] and
/// none of [`EXCLUDE`] (`unzip`-style wildcards, a `*` crossing directories).
pub fn wanted(name: &str) -> bool {
    use crate::archive::wildcard;
    INCLUDE.iter().any(|p| wildcard(p, name)) && !EXCLUDE.iter().any(|p| wildcard(p, name))
}

/// The contents of [`MARKER`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub revision: Revision,
    pub sha1: String,
    pub url: String,
}

impl fmt::Display for Marker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "# The gfxstream renderer from the SDK emulator package, installed by emu -provision-renderer.")?;
        writeln!(f, "Pkg.Path={PACKAGE}")?;
        writeln!(f, "Pkg.Revision={}", self.revision)?;
        writeln!(f, "Archive.Sha1={}", self.sha1)?;
        writeln!(f, "Archive.Url={}", self.url)
    }
}

impl FromStr for Marker {
    type Err = Error;

    fn from_str(s: &str) -> Result<Marker, Error> {
        let get = |key: &str| {
            s.lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_string())
                .ok_or_else(|| Error::Manifest(format!("{MARKER}: no {key}")))
        };
        Ok(Marker { revision: get("Pkg.Revision")?.parse()?, sha1: get("Archive.Sha1")?, url: get("Archive.Url")? })
    }
}

/// A renderer installed under `<sdk>/simee/renderer`.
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

/// Complete renderer installs, newest first: directories named after their revision, holding
/// a marker for that revision and the backend library. Partial unpacks never qualify (an install
/// is moved into place whole, marker included).
pub fn installed(sdk_root: &Path) -> Vec<Installed> {
    let Ok(entries) = std::fs::read_dir(root(sdk_root)) else { return Vec::new() };
    let mut out: Vec<Installed> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let revision: Revision = e.file_name().to_str()?.parse().ok()?;
            let dir = e.path();
            let marker: Marker = std::fs::read_to_string(dir.join(MARKER)).ok()?.parse().ok()?;
            (marker.revision == revision && dir.join("lib64").join(BACKEND).is_file()).then_some(Installed { dir, marker })
        })
        .collect();
    out.sort_by_key(|i| std::cmp::Reverse(i.marker.revision));
    out
}

/// The environment variable (or `emu -renderer <dir>`) that names a `lib64` to use as the renderer, whatever else is installed.
pub const OVERRIDE_ENV: &str = "SIMEE_RENDERER";

/// The CPU a native library is built for, read from its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "arm64",
        })
    }
}

/// The architecture this host runs, when it is one a renderer exists for.
pub fn host_arch() -> Option<Arch> {
    match std::env::consts::ARCH {
        "x86_64" => Some(Arch::X86_64),
        "aarch64" => Some(Arch::Aarch64),
        _ => None,
    }
}

/// The architecture an ELF or thin Mach-O file is built for, from its first bytes. `None` for
/// anything else (a fat Mach-O, a PE, an empty or unreadable file): not known, so not refused.
pub fn file_arch(path: &Path) -> Option<Arch> {
    use std::io::Read;
    let mut head = [0u8; 20];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if head.starts_with(b"\x7fELF") {
        let machine = if head[5] == 2 { u16::from_be_bytes([head[18], head[19]]) } else { u16::from_le_bytes([head[18], head[19]]) };
        return match machine {
            0x3e => Some(Arch::X86_64),
            0xb7 => Some(Arch::Aarch64),
            _ => None,
        };
    }
    if head.starts_with(b"MZ") {
        return pe_arch(path);
    }
    if head[..4] == [0xcf, 0xfa, 0xed, 0xfe] {
        return match u32::from_le_bytes([head[4], head[5], head[6], head[7]]) {
            0x0100_0007 => Some(Arch::X86_64),
            0x0100_000c => Some(Arch::Aarch64),
            _ => None,
        };
    }
    None
}

/// The architecture a PE file (a Windows `.dll`) is built for: the COFF machine field after the
/// `PE\0\0` signature the DOS header's `e_lfanew` (at 0x3c) points to.
fn pe_arch(path: &Path) -> Option<Arch> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut off = [0u8; 4];
    f.seek(SeekFrom::Start(0x3c)).ok()?;
    f.read_exact(&mut off).ok()?;
    let mut sig = [0u8; 6];
    f.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(off)))).ok()?;
    f.read_exact(&mut sig).ok()?;
    if &sig[..4] != b"PE\0\0" {
        return None;
    }
    match u16::from_le_bytes([sig[4], sig[5]]) {
        0x8664 => Some(Arch::X86_64),
        0xaa64 => Some(Arch::Aarch64),
        _ => None,
    }
}

/// Where the chosen renderer came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// [`OVERRIDE_ENV`].
    Override,
    /// The SDK's own `emulator/lib64`.
    SdkPackage,
    /// `<sdk>/simee/renderer/<revision>`, installed by `emu -provision-renderer`.
    Simee,
    /// `<sdk>/simee/renderer-fork/<release>`: simee's fork of gfxstream over Google's `lib64` ([`crate::fork`]).
    Fork,
}

/// The renderer to load and why: [`Choice::reason`] is what emu's plan line and the API print.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub lib64: PathBuf,
    pub source: Source,
    pub reason: String,
    /// Candidates passed over for a fault (wrong architecture, no renderer in the override).
    pub skipped: Vec<String>,
}

fn rev_text(r: Option<Revision>) -> String {
    r.map_or_else(|| "of unknown revision".into(), |r| format!("r{r}"))
}

/// Picks the renderer: `override_dir` when it holds one; else the SDK's `emulator/lib64`, unless
/// it is built for another architecture than this host's or simee's own copy is newer; else
/// simee's own ([`CURRENT`], or the newest complete install). An SDK package of unknown revision
/// wins over simee's copy: nothing shows it older.
pub fn choose(sdk_root: &Path, override_dir: Option<&Path>) -> Result<Option<Choice>, String> {
    choose_for_source(sdk_root, override_dir, crate::fork::source_text().as_deref())
}

/// [`choose`] with `source` as the text of [`crate::fork::SOURCE_ENV`].
pub fn choose_for_source(sdk_root: &Path, override_dir: Option<&Path>, source: Option<&str>) -> Result<Option<Choice>, String> {
    let (prefer, invalid) = crate::fork::preference_from(source, Host::current());
    let mut choice = choose_with(sdk_root, override_dir, prefer)?;
    // An invalid value falls back to the host's default, and the choice says it was ignored.
    if let Some(c) = choice.as_mut().filter(|c| c.source != Source::Override) {
        c.skipped.extend(invalid.map(|e| format!("{e}; ignored, using {prefer}")));
    }
    Ok(choice)
}

/// [`choose`] with `prefer` naming the source that wins when both Google's prebuilt and the fork's
/// release ([`crate::fork`]) are installed. A source that is preferred but absent (or built for
/// another architecture) falls back to the other, and says so in [`Choice::skipped`].
pub fn choose_with(sdk_root: &Path, override_dir: Option<&Path>, prefer: crate::fork::Preference) -> Result<Option<Choice>, String> {
    let pinned = crate::fork::pin().ok().map(|p| p.release);
    choose_pinned(sdk_root, override_dir, prefer, pinned.as_deref())
}

/// [`choose_with`] with the fork release the pin names given. Only that tag loads as the fork:
/// moving the pin back to an older installed tag rolls a bad release back, and a newer install
/// the pin doesn't name is passed over. When the pinned tag isn't installed the fork is treated as
/// absent (Google's loads, and [`Choice::skipped`] names what was passed over); only with no
/// Google renderer at all does the newest installed tag load, as better than none.
pub fn choose_pinned(
    sdk_root: &Path,
    override_dir: Option<&Path>,
    prefer: crate::fork::Preference,
    pinned: Option<&str>,
) -> Result<Option<Choice>, String> {
    use crate::fork::{self, Preference};
    let mut skipped = Vec::new();
    if let Some(dir) = override_dir {
        check_override(dir)?;
        let reason = "named by the renderer override".to_string();
        return Ok(Some(Choice { lib64: dir.to_path_buf(), source: Source::Override, reason, skipped }));
    }
    let mut sdk = sdk_emulator_lib64(sdk_root).map(|p| {
        let rev = crate::local::package(&sdk_root.join("emulator")).and_then(|l| l.revision);
        (p, rev)
    });
    if let Some(why) = sdk_arch_mismatch(sdk_root) {
        skipped.push(why);
        sdk = None;
    }
    let all = installed(sdk_root);
    let current = current_revision(sdk_root);
    let own = all.iter().find(|i| Some(i.marker.revision) == current).or(all.first());
    let (lib64, source, reason) = match (sdk, own) {
        (Some((_, srev)), Some(o)) if srev.is_some_and(|s| o.marker.revision > s) => {
            (o.lib64(), Source::Simee, format!("simee's r{} is newer than the SDK's {}", o.marker.revision, rev_text(srev)))
        }
        (Some((p, srev)), _) => (p, Source::SdkPackage, format!("the SDK's emulator package, {}", rev_text(srev))),
        (None, Some(o)) => {
            let why = if skipped.is_empty() { "the SDK has none" } else { "the SDK's can't be used" };
            (o.lib64(), Source::Simee, format!("simee's r{}: {why}", o.marker.revision))
        }
        (None, None) => (PathBuf::new(), Source::Fork, String::new()),
    };
    let forks = fork::installed(sdk_root);
    let found = source != Source::Fork;
    let mut pick = forks.iter().find(|f| Some(f.marker.release.as_str()) == pinned).cloned();
    if pick.is_none()
        && let Some(newest) = forks.first()
    {
        let have: Vec<&str> = forks.iter().map(|f| f.marker.release.as_str()).collect();
        let pin = pinned.unwrap_or("none");
        if found {
            let is = if prefer == Preference::Fork { "is preferred but not installed" } else { "is not installed" };
            skipped.push(format!("the pinned gfxstream release {pin} {is} (installed: {}); emu -provision-renderer", have.join(", ")));
        } else {
            skipped.push(format!(
                "the pinned gfxstream release {pin} is not installed; using the newest installed, {}",
                newest.marker.release
            ));
            pick = Some(newest.clone());
        }
    }
    let own_fork = pick.filter(|f| match (file_arch(&f.lib64().join(BACKEND)), host_arch()) {
        (Some(have), Some(host)) if have != host => {
            skipped.push(format!("the fork's {} is built for {have}, this host runs {host}", f.marker.release));
            false
        }
        _ => true,
    });
    match own_fork {
        Some(f) if prefer == Preference::Fork || !found => {
            let why = if prefer == Preference::Fork { "preferred".to_owned() } else { "no Google renderer is usable".to_owned() };
            let reason = format!("simee's gfxstream release {} ({why}; rest of lib64 from {})", f.marker.release, f.marker.base);
            return Ok(Some(Choice { lib64: f.lib64(), source: Source::Fork, reason, skipped }));
        }
        None if prefer == Preference::Fork && found && forks.is_empty() => {
            skipped.push("the gfxstream fork release is preferred but not installed (emu -provision-renderer)".to_owned());
        }
        _ => {}
    }
    if !found {
        return Ok(None);
    }
    Ok(Some(Choice { lib64, source, reason, skipped }))
}

/// An override must be a directory holding the backend library, and (when its header says) one
/// built for this host: a bad one is an error, never a quiet fall back to another renderer. A
/// fat (universal) Mach-O or a big-endian one reads as unknown architecture and passes.
pub fn check_override(dir: &Path) -> Result<(), String> {
    let backend = dir.join(BACKEND);
    if !dir.is_dir() {
        return Err(format!("the renderer override {} is not a directory", dir.display()));
    }
    if !backend.is_file() {
        return Err(format!("the renderer override {} has no {BACKEND}", dir.display()));
    }
    match (file_arch(&backend), host_arch()) {
        (Some(have), Some(host)) if have != host => {
            Err(format!("the renderer override {} is built for {have}, this host runs {host}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// A source asked for by name (`named`, [`crate::fork::named`]) must be the one `choice` loads: like a
/// bad override, one that can't is an error, never a quiet other renderer. An override wins over the
/// name, and no choice at all is for the caller to refuse.
pub fn check_named_source(named: Option<crate::fork::Preference>, choice: Option<&Choice>) -> Result<(), String> {
    named.map_or(Ok(()), |want| check_source(want, &crate::fork::asked_by(want), choice))
}

/// [`check_named_source`] for the source `want`, `by` being what names it.
pub fn check_source(want: crate::fork::Preference, by: &str, choice: Option<&Choice>) -> Result<(), String> {
    use crate::fork::Preference;
    let Some(c) = choice else { return Ok(()) };
    let loads = match c.source {
        Source::Override => return Ok(()),
        Source::Fork => Preference::Fork,
        Source::SdkPackage | Source::Simee => Preference::Prebuilt,
    };
    if loads == want {
        return Ok(());
    }
    let why = if c.skipped.is_empty() { "it is not installed".to_owned() } else { c.skipped.join("; ") };
    Err(format!(
        "{by} names a renderer that can't be used: {why}. emu -provision-renderer installs what this host has; without it the one in {} \
         runs",
        c.lib64.display()
    ))
}

static FLAG_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Records `emu -renderer <dir>`, which wins over [`OVERRIDE_ENV`]. Doesn't validate it: a mode
/// that never loads the renderer (`-help`, `-provision-renderer`) must not fail on a bad one;
/// [`check_env_override`] runs where a boot is about to pick a renderer.
pub fn set_override(dir: &Path) {
    // A second call keeps the first: `emu` parses one `-renderer`.
    let _ = FLAG_OVERRIDE.set(dir.to_path_buf());
}

/// The override in force and where it came from: `-renderer`, else [`OVERRIDE_ENV`].
pub fn override_source() -> Option<(PathBuf, &'static str)> {
    if let Some(dir) = FLAG_OVERRIDE.get() {
        return Some((dir.clone(), "-renderer"));
    }
    std::env::var_os(OVERRIDE_ENV).filter(|v| !v.is_empty()).map(|v| (PathBuf::from(v), OVERRIDE_ENV))
}

/// The override in force: `-renderer`, else [`OVERRIDE_ENV`].
pub fn override_dir() -> Option<PathBuf> {
    override_source().map(|(dir, _)| dir)
}

/// Validates the override in force, if any ([`check_override`]); the error names where it came from.
pub fn check_env_override() -> Result<(), String> {
    match override_source() {
        Some((dir, from)) => check_override(&dir).map_err(|e| format!("{e} (named by {from})")),
        None => Ok(()),
    }
}

/// [`choose`] with the override in force ([`override_source`]) as the override.
pub fn choose_from_env(sdk_root: &Path) -> Result<Option<Choice>, String> {
    choose_named(sdk_root, override_source())
}

/// [`choose`] with `source` (a directory and what named it) as the override.
pub fn choose_named(sdk_root: &Path, source: Option<(PathBuf, &str)>) -> Result<Option<Choice>, String> {
    let mut choice = choose(sdk_root, source.as_ref().map(|(d, _)| d.as_path())).map_err(|e| match &source {
        Some((_, from)) => format!("{e} (named by {from})"),
        None => e,
    })?;
    if let (Some(c), Some((_, from))) = (choice.as_mut(), &source)
        && c.source == Source::Override
    {
        c.reason = format!("named by {from}");
    }
    Ok(choice)
}

/// What would load for an inventory or a warm-up that must not stop at a bad override: the
/// override's choice, else (invalid override) the choice without one.
pub fn choose_lenient(sdk_root: &Path) -> Option<Choice> {
    choose_lenient_named(sdk_root, override_source())
}

/// [`choose_lenient`] with `source` as the override.
pub fn choose_lenient_named(sdk_root: &Path, source: Option<(PathBuf, &str)>) -> Option<Choice> {
    choose_named(sdk_root, source).or_else(|_| choose(sdk_root, None)).ok().flatten()
}

/// The `lib64` to load the renderer from ([`choose_lenient`]): an invalid override falls back.
pub fn find_lib64(sdk_root: &Path) -> Option<PathBuf> {
    choose_lenient(sdk_root).map(|c| c.lib64)
}

/// Bytes on disk under `path`, symlinks counted as themselves.
pub fn disk_usage(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path).map(|rd| rd.flatten().map(|e| disk_usage(&e.path())).sum()).unwrap_or(0)
}

/// The revision [`CURRENT`] links to, when it names one.
pub fn current_revision(sdk_root: &Path) -> Option<Revision> {
    std::fs::read_link(root(sdk_root).join(CURRENT)).ok()?.to_str()?.parse().ok()
}

/// The contents of [`PREVIOUS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousMeta {
    pub revision: String,
    /// Seconds since the Unix epoch.
    pub replaced_at: u64,
}

/// The renderer's rollback copy record, if one was written.
pub fn previous(sdk_root: &Path) -> Option<PreviousMeta> {
    serde_json::from_slice(&std::fs::read(root(sdk_root).join(PREVIOUS)).ok()?).ok()
}

pub(crate) fn write_previous(sdk_root: &Path, meta: &PreviousMeta) -> Result<(), Error> {
    crate::stage::write_json(&root(sdk_root).join(PREVIOUS), meta)
}

/// Installed revisions retention lets go of at `now`: every one but [`CURRENT`]'s and, until
/// [`crate::stage::RETENTION_DAYS`] days after it was replaced, the [`PREVIOUS`] one. Nothing
/// when `current` names no revision: then which one is in use isn't known.
pub fn expired(sdk_root: &Path, now: std::time::SystemTime) -> Vec<Installed> {
    let Some(current) = current_revision(sdk_root) else { return Vec::new() };
    let kept =
        previous(sdk_root).filter(|p| !crate::stage::past_retention(p.replaced_at, now)).and_then(|p| p.revision.parse::<Revision>().ok());
    installed(sdk_root).into_iter().filter(|i| i.marker.revision != current && Some(i.marker.revision) != kept).collect()
}
