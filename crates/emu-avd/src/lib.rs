//! Android Virtual Device discovery and configuration.
//!
//! Reads the same files the SDK tools write (`~/.android/avd/<name>.ini`,
//! `<name>.avd/config.ini`, the system image directory) so existing AVDs boot unchanged.

pub mod adbkey;
pub mod app_key;
pub mod balloon_driver;
mod bootconfig;
pub mod bundle;
mod cache;
#[cfg(unix)]
pub mod clone;
#[cfg(not(unix))]
#[path = "clone_copy.rs"]
pub mod clone;
pub mod debug_boot;
pub mod display_link;
pub mod golden;
pub mod golden_clone;
pub mod gpu;
mod ini;
pub mod init_wait;
pub mod java_heap;
pub mod log_port;
pub mod pick;
pub mod private;
pub mod ramdisk_props;
pub mod recommend;
pub mod relocate;
pub mod sdk_device;
pub mod slow_guest;
pub mod soft_trim;
pub mod stock_scan;
pub mod suspend;
pub mod system_ca;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod unmodified;
pub mod vendor_fix;
pub mod volume;
pub mod watch_adb;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use bootconfig::BootConfig;
pub use ini::parse_ini;
use sim_core::exe::{self, Os};
use sim_core::form_factor::{ANDROID_GLASSES_SCREEN, Density, FormFactor, Profile, Shape, android_profile};
use sim_core::sdk_setting::{self, SdkSetting};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unknown AVD '{0}' (looked in {1})")]
    UnknownAvd(String, PathBuf),
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("{0}")]
    Config(String),
    /// The AVD's `config.ini` names no system image the SDK has; the text says what was tried.
    #[error("{0}")]
    MissingImage(String),
    #[error(transparent)]
    Bundle(#[from] sim_bundle::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(path.to_path_buf(), e))
}

/// Where the SDK and AVDs live, resolved like the SDK tools do.
#[derive(Clone, Debug)]
pub struct Env {
    pub sdk_root: Option<PathBuf>,
    pub avd_home: PathBuf,
}

/// Where Android Studio puts the SDK on unix, relative to the home directory (on Windows it is
/// `%LOCALAPPDATA%\Android\Sdk`: [`default_sdk`]).
pub const DEFAULT_SDK: &str = if cfg!(target_os = "macos") { "Library/Android/sdk" } else { "Android/Sdk" };

/// The user's home directory as the SDK tools find it: `HOME` on unix; on Windows
/// `USERPROFILE`, then `HOME` (a shell like Git Bash sets it). `None` when neither is set.
pub fn home_dir(var: &dyn Fn(&str) -> Option<PathBuf>, os: Os) -> Option<PathBuf> {
    match os {
        Os::Unix => var("HOME"),
        Os::Windows => var("USERPROFILE").or_else(|| var("HOME")),
    }
}

/// Where Android Studio installs the SDK: `~/Library/Android/sdk` on macOS, `~/Android/Sdk` on
/// Linux, `%LOCALAPPDATA%\Android\Sdk` on Windows (`<home>\AppData\Local\Android\Sdk` when
/// `LOCALAPPDATA` isn't set).
pub fn default_sdk(var: &dyn Fn(&str) -> Option<PathBuf>, home: &Path, os: Os) -> PathBuf {
    match os {
        Os::Unix => home.join(DEFAULT_SDK),
        Os::Windows => var("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local")).join("Android").join("Sdk"),
    }
}

/// Which setting chose the SDK root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkSource {
    /// simee's own `SIMEE_ANDROID_SDK_DIR` (#5612), over the platform's variables.
    Simee,
    AndroidHome,
    AndroidSdkRoot,
    /// An [`Env`] built with an explicit root, not read from the variables.
    Given,
    /// The folder saved in simee's own config ([`sim_core::sdk_setting`]), used when neither
    /// variable is set.
    Setting,
    /// The platform's standard location ([`default_sdk`]), installed.
    Default,
    /// Nothing set and no SDK at the standard location.
    None,
}

impl SdkSource {
    /// What chose the root, as `doctor` and `tooling_sdk` name it.
    pub fn label(self) -> &'static str {
        match self {
            SdkSource::Simee => sim_core::dirs::SDK_ENV,
            SdkSource::AndroidHome => "ANDROID_HOME",
            SdkSource::AndroidSdkRoot => "ANDROID_SDK_ROOT",
            SdkSource::Given => "an explicit root",
            SdkSource::Setting => "simee's SDK location setting",
            SdkSource::Default | SdkSource::None => "the standard location",
        }
    }
}

/// The SDK root and why: the variable (or default) that chose it, and warnings about the
/// variables (both set and different, one naming a directory that doesn't exist).
///
/// Stock tools prefer `ANDROID_HOME` (`ANDROID_SDK_ROOT` is deprecated), so it wins here too; a
/// variable naming a missing directory loses to one naming an existing directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkChoice {
    pub root: Option<PathBuf>,
    pub source: SdkSource,
    pub warnings: Vec<String>,
}

impl SdkChoice {
    /// The choice for the process's environment.
    pub fn from_env() -> SdkChoice {
        SdkChoice::from_env_with(&sdk_setting::read_current())
    }

    /// [`SdkChoice::from_env`] with the saved SDK location `setting` given, not read from the
    /// process's state directory.
    pub fn from_env_with(setting: &SdkSetting) -> SdkChoice {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = home_dir(&var, Os::HOST).or_else(std::env::home_dir).unwrap_or_else(|| PathBuf::from("."));
        SdkChoice::resolve(&var, &home, Os::HOST, &|p: &Path| p.is_dir(), setting)
    }

    /// The choice over the variables `var` reads, with `is_dir` saying what exists. `setting` is
    /// the saved SDK location, weighed after both variables and before the standard location; it
    /// is an argument so tests never read the user's file.
    pub fn resolve(
        var: &dyn Fn(&str) -> Option<PathBuf>,
        home: &Path,
        os: Os,
        is_dir: &dyn Fn(&Path) -> bool,
        setting: &SdkSetting,
    ) -> SdkChoice {
        if let Some(p) = named(var, sim_core::dirs::SDK_ENV) {
            let missing = (!is_dir(&p)).then(|| format!("{} is {}, which isn't a directory", sim_core::dirs::SDK_ENV, p.display()));
            return SdkChoice { root: Some(p), source: SdkSource::Simee, warnings: missing.into_iter().collect() };
        }
        let set: Vec<(&'static str, SdkSource, PathBuf)> =
            [("ANDROID_HOME", SdkSource::AndroidHome), ("ANDROID_SDK_ROOT", SdkSource::AndroidSdkRoot)]
                .into_iter()
                .filter_map(|(k, src)| var(k).map(|p| (k, src, p)))
                .collect();
        let mut warnings = Vec::new();
        for (k, _, p) in &set {
            if !is_dir(p) {
                warnings.push(format!("{k} is {}, which isn't a directory", p.display()));
            }
        }
        if let [(k1, _, p1), (_, _, p2)] = set.as_slice()
            && p1 != p2
        {
            warnings.push(format!("ANDROID_HOME ({}) and ANDROID_SDK_ROOT ({}) differ; using {k1}'s", p1.display(), p2.display()));
        }
        let pick = set.iter().find(|(_, _, p)| is_dir(p)).or_else(|| set.first());
        if let Some((k, src, p)) = pick {
            if set.len() == 2 && !is_dir(&set[0].2) && is_dir(&set[1].2) {
                warnings.retain(|w| !w.contains("differ;"));
                warnings.push(format!("{} isn't a directory, so {k} ({}) is used", set[0].0, p.display()));
            }
            return SdkChoice { root: Some(p.clone()), source: *src, warnings };
        }
        match setting {
            SdkSetting::Unset => {}
            SdkSetting::Unreadable(why) => warnings.push(format!("the SDK location setting couldn't be read: {why}")),
            SdkSetting::Folder(p) if is_dir(p) => return SdkChoice { root: Some(p.clone()), source: SdkSource::Setting, warnings },
            SdkSetting::Folder(p) => {
                warnings.push(format!("the SDK location setting is {}, which isn't a directory; using the standard location", p.display()))
            }
        }
        let p = default_sdk(var, home, os);
        if is_dir(&p) {
            SdkChoice { root: Some(p), source: SdkSource::Default, warnings }
        } else {
            SdkChoice { root: None, source: SdkSource::None, warnings }
        }
    }

    /// What chose the root, in words: `ANDROID_HOME=/sdk`, `the default location /sdk`, or that
    /// nothing did.
    pub fn describe(&self) -> String {
        match (&self.root, self.source) {
            (Some(r), SdkSource::Simee) => format!("SDK root {} (from {})", r.display(), sim_core::dirs::SDK_ENV),
            (Some(r), SdkSource::AndroidHome) => format!("SDK root {} (from ANDROID_HOME)", r.display()),
            (Some(r), SdkSource::AndroidSdkRoot) => format!("SDK root {} (from ANDROID_SDK_ROOT)", r.display()),
            (Some(r), SdkSource::Given) => format!("SDK root {} (given)", r.display()),
            (Some(r), SdkSource::Setting) => format!("SDK root {} (from simee's SDK location setting)", r.display()),
            (Some(r), _) => format!("SDK root {} (the default location)", r.display()),
            (None, _) => "no SDK root (ANDROID_HOME and ANDROID_SDK_ROOT are unset, no SDK location is saved and the default location isn't installed)".to_owned(),
        }
    }
}

/// The variables that place the AVDs, the one that wins first.
const AVD_HOMES: [&str; 4] = [sim_core::dirs::AVD_ENV, "ANDROID_AVD_HOME", "ANDROID_EMULATOR_HOME", "ANDROID_USER_HOME"];

/// The AVD home variable `key` of [`AVD_HOMES`] names, if it is set.
fn avd_home_by(var: &dyn Fn(&str) -> Option<PathBuf>, key: &str) -> Option<PathBuf> {
    match key {
        sim_core::dirs::AVD_ENV => named(var, key),
        "ANDROID_AVD_HOME" => var(key),
        _ => var(key).map(|p| p.join("avd")),
    }
}

/// One of simee's own directory variables, made absolute against the working directory.
fn named(var: &dyn Fn(&str) -> Option<PathBuf>, key: &str) -> Option<PathBuf> {
    var(key).map(|p| std::path::absolute(&p).unwrap_or(p))
}

/// The message for an AVD whose system image `config.ini` names but the SDK doesn't have:
/// the relative sysdirs wanted, the root tried and what chose it, and the command that fixes it.
/// `elsewhere` is a standard SDK location that does have the image.
fn missing_image_message(name: &str, wanted: &[&str], choice: &SdkChoice, elsewhere: Option<&Path>) -> String {
    let mut m = if wanted.is_empty() {
        format!("{name}: config.ini has no image.sysdir.N entry, so there is no system image to boot")
    } else {
        format!("{name}: no system image at {} (image.sysdir.N in config.ini); tried {}", wanted.join(", "), choice.describe())
    };
    for w in &choice.warnings {
        m.push_str(&format!("; warning: {w}"));
    }
    if let Some(sdk) = elsewhere {
        m.push_str(&format!(". That image is in {}: `export ANDROID_HOME={}`", sdk.display(), sdk.display()));
    } else if let Some(rel) = wanted.first() {
        let parts: Vec<&str> = rel.trim_end_matches('/').split('/').collect();
        if let [.., api, tag, abi] = parts.as_slice() {
            let level = api.strip_prefix("android-").unwrap_or(api);
            m.push_str(&format!(". Install it with `emu -provision {level} -tag {tag} -abi {abi}`"));
        } else {
            m.push_str(". Install the image with `emu -provision <api> -tag <tag> -abi <abi>`");
        }
    }
    m
}

impl Env {
    /// `SIMEE_ANDROID_SDK_DIR`, `ANDROID_HOME` / `ANDROID_SDK_ROOT` (then the platform default) for the SDK ([`SdkChoice`]);
    /// `SIMEE_AVD_DIR`, then `ANDROID_AVD_HOME`, then `ANDROID_EMULATOR_HOME/avd`, then `ANDROID_USER_HOME/avd`,
    /// then `~/.android/avd` for AVDs. The home is [`home_dir`]'s, else the account's home as
    /// the OS reports it; only a host that has neither falls back to the current directory.
    pub fn from_env() -> Env {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Env::resolve(&var, Os::HOST, std::env::home_dir(), &|p: &Path| p.is_dir(), &sdk_setting::read_current())
    }

    /// [`Env::from_env`] over the variables `var` reads, for `os`'s rules: `fallback_home` is the
    /// home when the variables name none, `is_dir` says whether the default SDK is installed.
    pub fn resolve(
        var: &dyn Fn(&str) -> Option<PathBuf>,
        os: Os,
        fallback_home: Option<PathBuf>,
        is_dir: &dyn Fn(&Path) -> bool,
        setting: &SdkSetting,
    ) -> Env {
        let home = home_dir(var, os).or(fallback_home).unwrap_or_else(|| PathBuf::from("."));
        let sdk_root = SdkChoice::resolve(var, &home, os, is_dir, setting).root;
        let avd_home = AVD_HOMES.iter().find_map(|k| avd_home_by(var, k)).unwrap_or_else(|| home.join(".android").join("avd"));
        Env { sdk_root, avd_home }
    }

    /// The variable that chose this process's AVD home; `None` when it is the default.
    pub fn avd_home_set_by() -> Option<&'static str> {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        AVD_HOMES.into_iter().find(|k| var(k).is_some())
    }

    /// Where the AVDs would be had nobody named a directory for them (`SIMEE_AVD_DIR` and
    /// `ANDROID_AVD_HOME` unset): where the ones made before are.
    pub fn usual_avd_home() -> PathBuf {
        let named = [sim_core::dirs::AVD_ENV, "ANDROID_AVD_HOME"];
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty() && !named.contains(&k)).map(PathBuf::from);
        Env::resolve(&var, Os::HOST, std::env::home_dir(), &|_| false, &SdkSetting::Unset).avd_home
    }

    /// Where the SDK is, or where it would be installed: the resolved root, else the platform
    /// default ([`default_sdk`]).
    pub fn sdk_or_default(&self) -> PathBuf {
        self.sdk_root.clone().unwrap_or_else(|| {
            let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
            let home = home_dir(&var, Os::HOST).or_else(std::env::home_dir).unwrap_or_else(|| PathBuf::from("."));
            default_sdk(&var, &home, Os::HOST)
        })
    }

    /// The SDK's `adb` (`platform-tools/adb`, `adb.exe` on Windows), when it is installed and
    /// this host can run it: an ELF built for another architecture (Google's Linux platform-tools
    /// are x86_64) is passed over, so callers fall back to the `adb` on the PATH.
    pub fn sdk_adb(&self) -> Option<PathBuf> {
        let adb = exe::in_dir(&self.sdk_root.as_ref()?.join("platform-tools"), "adb", Os::HOST);
        if !adb.is_file() {
            return None;
        }
        let mut head = [0u8; 20];
        let n = std::fs::File::open(&adb).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
        elf_runs_on(&head[..n], std::env::consts::ARCH).then_some(adb)
    }

    /// AVD names, sorted, as `emulator -list-avds` prints them.
    pub fn list_avds(&self) -> Vec<String> {
        cache::listing(&self.avd_home, || self.read_avds())
    }

    /// The names [`Env::list_avds`] lists, read from the home, and whether that answer can be
    /// remembered: not when any read failed (running out of file handles must not become "no
    /// AVDs" until the directory changes), nor when a pointer is a link, because the directory's
    /// stamp doesn't change when a link's target comes or goes.
    fn read_avds(&self) -> (Vec<String>, bool) {
        let mut cacheable = true;
        let mut names = Vec::new();
        match std::fs::read_dir(&self.avd_home) {
            Err(_) => cacheable = false,
            Ok(entries) => {
                for e in entries {
                    let Ok(e) = e else {
                        cacheable = false;
                        continue;
                    };
                    let Ok(name) = e.file_name().into_string() else { continue };
                    let Some(stem) = name.strip_suffix(".ini") else { continue };
                    // The entry's own type (no stat); only a link needs following.
                    let file = match e.file_type() {
                        Ok(t) if t.is_file() => true,
                        Ok(t) if t.is_dir() => false,
                        Ok(_) => {
                            cacheable = false;
                            e.path().is_file()
                        }
                        Err(_) => {
                            cacheable = false;
                            e.path().is_file()
                        }
                    };
                    if file {
                        names.push(stem.to_string());
                    }
                }
            }
        }
        names.sort();
        (names, cacheable)
    }

    /// Whether [`Env::list_avds`] lists `name`, from one stat of its pointer `<name>.ini` instead
    /// of listing (and stating) the whole home: a UDID that names no AVD, what every iOS call
    /// asks, costs a failed stat. Exact case, as the listing compares: on a case-insensitive
    /// filesystem (APFS) `Pixel.ini` opens `pixel.ini`, so a found pointer must be stored under
    /// that very name; one that isn't (another case, a link to another name) is settled by the
    /// listing.
    pub fn has_avd(&self, name: &str) -> bool {
        if name.is_empty() || name.contains('/') {
            return false;
        }
        let file = format!("{name}.ini");
        let pointer = self.avd_home.join(&file);
        if !pointer.is_file() {
            return false;
        }
        match std::fs::canonicalize(&pointer) {
            Ok(stored) if stored.file_name() == Some(file.as_ref()) => true,
            _ => self.list_avds().iter().any(|n| n == name),
        }
    }

    pub fn load(&self, name: &str) -> Result<Avd> {
        let dir = self.content_dir(name)?;
        if !dir.is_dir()
            && let Some(m) = sim_core::mounts::missing(&dir)
        {
            return Err(Error::Config(m.error(&format!("AVD `{name}`"))));
        }
        self.load_in(name, dir)
    }

    /// [`Env::load`] for a boot that doesn't read the AVD's system image (a container): one that isn't installed is
    /// no error, and [`Avd::sysdir`] is then where `config.ini` says it would be.
    pub fn load_imageless(&self, name: &str) -> Result<Avd> {
        let dir = self.content_dir(name)?;
        match self.load_in(name, dir.clone()) {
            Err(Error::MissingImage(_)) => {
                let path = dir.join("config.ini");
                let config = cache::ini(&path)?.ok_or_else(|| Error::Io(path, std::io::ErrorKind::NotFound.into()))?;
                let sysdir = sysdirs(&config, self.sdk_root.as_deref()).next().unwrap_or_default();
                Ok(Avd { name: name.into(), dir, config, sysdir, sdk_root: self.sdk_root.clone(), features: Arc::default() })
            }
            loaded => loaded,
        }
    }

    /// [`Env::load`] for an AVD whose directory the caller resolved ([`Env::content_dir`]).
    pub fn load_in(&self, name: &str, content_dir: PathBuf) -> Result<Avd> {
        let path = content_dir.join("config.ini");
        let config = cache::ini(&path)?.ok_or_else(|| Error::Io(path, std::io::ErrorKind::NotFound.into()))?;
        Avd::new(name, content_dir, config.clone(), self.sdk_root.as_deref()).map_err(|e| match e {
            Error::MissingImage(_) => Error::MissingImage(self.explain_missing_image(name, &config)),
            e => e,
        })
    }

    /// [`missing_image_message`] for `config`, judged against this env and the process's variables.
    fn explain_missing_image(&self, name: &str, config: &BTreeMap<String, String>) -> String {
        let home =
            home_dir(&|k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from), Os::HOST).or_else(std::env::home_dir);
        let standard = home.map(|h| default_sdk(&|k: &str| std::env::var_os(k).map(PathBuf::from), &h, Os::HOST));
        self.explain_missing_image_with(name, config, standard)
    }

    /// [`Env::explain_missing_image`] with the host's standard SDK location given, so a test
    /// isn't at the mercy of the SDK installed on the machine running it.
    fn explain_missing_image_with(&self, name: &str, config: &BTreeMap<String, String>, standard: Option<PathBuf>) -> String {
        let wanted: Vec<&str> = (1..=3).filter_map(|i| config.get(&format!("image.sysdir.{i}")).map(String::as_str)).collect();
        let mut choice = SdkChoice::from_env();
        if choice.root != self.sdk_root {
            choice = SdkChoice { root: self.sdk_root.clone(), source: SdkSource::Given, warnings: Vec::new() };
        }
        let elsewhere = standard
            .filter(|s| Some(s) != self.sdk_root.as_ref())
            .filter(|s| wanted.iter().any(|w| Path::new(w).is_relative() && has_image(&s.join(w))));
        missing_image_message(name, &wanted, &choice, elsewhere.as_deref())
    }

    /// AVD `name`'s directory: its pointer's `path=` (or `path.rel=`), else `<name>.avd`.
    pub fn content_dir(&self, name: &str) -> Result<PathBuf> {
        let pointer = self.avd_home.join(format!("{name}.ini"));
        Ok(if let Some(p) = cache::ini(&pointer)? {
            // The one rule: `storage` judges a dangling `.ini` by it too.
            sim_core::storage::avd_content_dir(
                p.get("path").map(String::as_str),
                p.get("path.rel").map(String::as_str),
                &self.avd_home,
                name,
                &|d| d.is_dir(),
            )
        } else {
            let d = self.avd_home.join(format!("{name}.avd"));
            if !d.is_dir() {
                return Err(Error::UnknownAvd(name.to_string(), self.avd_home.clone()));
            }
            d
        })
    }
}

/// Whether `name` is an AVD name `create_avd` accepts: letters, digits, `.`, `_`, `-`, and not
/// `.` or `..` (so `<avd home>/<name>.avd` and `<name>.ini` stay inside the AVD home).
fn valid_avd_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Console port claims: simee holds `<dir>/<port>.lock` locked for its process's life, taken
/// before it probes or binds the port (`$SIMEE_RUN_DIR/ports`, else `$HOME/Library/Caches/simee/ports`).
pub fn port_lock_dir() -> Option<PathBuf> {
    sim_core::dirs::locks_dir().map(|d| d.join("ports"))
}

/// Whether some process holds console port `port`'s claim in `dir`. The probe takes the lock
/// for an instant when it's free, so an emu claiming that port at the same moment may see it
/// taken: launchers that pass `-port` retry on another pair when emu exits with [`PORT_TAKEN`].
pub fn port_claimed(dir: &Path, port: u16) -> bool {
    std::fs::File::open(dir.join(format!("{port}.lock"))).is_ok_and(lock_held)
}

/// Whether another descriptor holds `file`'s lock. A free probe is unlocked before `file` is
/// dropped (`Unlocking`), not left to the close: a forked copy of the descriptor would keep the lock held and make emu's
/// single-try claim of a free port answer [`PORT_TAKEN`] (#3260).
fn lock_held(file: std::fs::File) -> bool {
    matches!(Unlocking(file).try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// The environment variable that narrows the console ports simee's own boots pick from:
/// `SIMEE_EMU_PORTS=5700-5798` (an even first port; each emulator takes a console and an adb
/// port, so the pair is `p` and `p + 1`).
pub const PORTS_VAR: &str = "SIMEE_EMU_PORTS";

/// The environment variable that turns on `emu`'s gRPC service (off by default, as stock's):
/// `SIMEE_EMU_GRPC=1` serves on the first free port from 8554, a number on that port. `-grpc
/// <port>` does the same per launch. Launchers pass it through: an `emu` started by a caller
/// that set it inherits it.
pub const GRPC_VAR: &str = "SIMEE_EMU_GRPC";

/// The console ports stock's `emulator` picks from, and simee's default: 5554 to 5682.
pub const STOCK_PORTS: std::ops::RangeInclusive<u16> = 5554..=5682;

static PORTS_OVERRIDE: std::sync::OnceLock<std::ops::RangeInclusive<u16>> = std::sync::OnceLock::new();

/// Parses a console-port range, `<first>-<last>` (`5700-5798`): `first` even, `last` at least
/// `first` and at most 65534, so every pair's adb port fits.
pub fn parse_ports(text: &str) -> std::result::Result<std::ops::RangeInclusive<u16>, String> {
    let bad = |why: &str| format!("{PORTS_VAR}={text:?}: {why}; it should look like 5700-5798");
    let (a, b) = text.trim().split_once('-').ok_or_else(|| bad("not a range"))?;
    let first: u16 = a.trim().parse().map_err(|_| bad("the first port isn't a number"))?;
    let last: u16 = b.trim().parse().map_err(|_| bad("the last port isn't a number"))?;
    if !first.is_multiple_of(2) {
        return Err(bad("the first port must be even, since each emulator takes a console and an adb port"));
    }
    if last < first {
        return Err(bad("the last port is below the first"));
    }
    if last > 65534 {
        return Err(bad("the last port must be at most 65534"));
    }
    Ok(first..=last)
}

/// Makes `range` the configured one for this process (a desktop setting), unless one was set
/// already. The environment variable still wins over it.
pub fn set_ports_override(range: std::ops::RangeInclusive<u16>) {
    let _ = PORTS_OVERRIDE.set(range);
}

/// The configured range: `$SIMEE_EMU_PORTS`, else the one set with [`set_ports_override`], else
/// none. A variable that is set but isn't a range is an error, never silently the default.
pub fn configured_ports() -> std::result::Result<Option<std::ops::RangeInclusive<u16>>, String> {
    configured_ports_from(std::env::var_os(PORTS_VAR).as_deref(), PORTS_OVERRIDE.get())
}

/// [`configured_ports`] over a given variable value and override, not the process's.
pub fn configured_ports_from(
    var: Option<&std::ffi::OsStr>,
    ovr: Option<&std::ops::RangeInclusive<u16>>,
) -> std::result::Result<Option<std::ops::RangeInclusive<u16>>, String> {
    match var {
        Some(v) => parse_ports(v.to_str().ok_or_else(|| format!("{PORTS_VAR} is not valid text"))?).map(Some),
        None => Ok(ovr.cloned()),
    }
}

/// The console ports simee's boots pick from: the configured range, else [`STOCK_PORTS`].
pub fn emu_ports() -> std::result::Result<std::ops::RangeInclusive<u16>, String> {
    Ok(configured_ports()?.unwrap_or(STOCK_PORTS))
}

/// What emu says (in its exit error) when `-port N`'s claim is held by another instance.
pub const PORT_TAKEN: &str = "is taken by another simee instance";

/// How long a lock is waited for while a forked child that hasn't yet `exec`ed may hold a copy of it.
/// Tests shorten it: a phantom holder in them lets go after 100 ms.
const SETTLE: std::time::Duration = if cfg!(test) { std::time::Duration::from_millis(300) } else { std::time::Duration::from_secs(2) };

pub use sim_core::hostfs::Unlocking;

/// Takes `lock`, waiting out a phantom holder for a moment. A child another thread of this process
/// forked and hasn't yet `exec`ed holds a copy of every open descriptor, and the lock lives with
/// the open file: it looks taken for the few milliseconds until that `exec`, though its owner
/// has closed it. A real holder (a running emulator) keeps it, so this is bounded.
pub fn try_lock_settled(lock: &std::fs::File) -> bool {
    try_lock_within(lock, SETTLE)
}

/// [`try_lock_settled`] waiting `wait` instead of the settle, for a caller whose tests can't pay it.
pub fn try_lock_within(lock: &std::fs::File, wait: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        if lock.try_lock().is_ok() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Whether `lock` stays held by another open file for the settle of [`try_lock_settled`]. When it
/// is free, it is taken by `lock` on return (the caller unlocks it).
fn held_settled(lock: &std::fs::File, wait: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => {}
            _ => return false,
        }
        if std::time::Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Lock files the stock emulator keeps in an AVD directory while it runs it: `multiinstance.lock`
/// (a file lock) and `hardware-qemu.ini.lock` (holds its PID). Also simee's own. `args` gives a
/// process's command line.
fn held_lock(dir: &Path, wait: std::time::Duration, args: &dyn Fn(i32) -> Option<String>) -> Option<PathBuf> {
    let candidates = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "lock"))
        .chain(std::iter::once(state_dir(dir).join("instance.lock")));
    for path in candidates {
        let Ok(f) = std::fs::File::open(&path) else { continue };
        // Waits out a phantom holder (see `try_lock_settled`): a real one costs the wait.
        if held_settled(&f, wait) {
            return Some(path);
        }
        // Held by us now if the lock was free: Windows' locks are mandatory, so reading the file
        // below by another handle fails until it is let go (unix's are advisory).
        let _ = f.unlock();
        // A PID lock (stock's filelock: the PID, then NUL) whose process is alive. A stale one from
        // a crash names a dead PID or, after a reboot or with the disk moved to another host
        // (#5617), any program's: only one known not to be an emulator is passed over.
        let pid = std::fs::read(&path).ok().and_then(|b| {
            let digits: String = b.iter().take_while(|c| c.is_ascii_digit()).map(|&c| c as char).collect();
            digits.parse::<i32>().ok()
        });
        if pid.is_some_and(|pid| pid_alive(pid) && args(pid).is_none_or(|a| may_be_emulator(&a))) {
            return Some(path);
        }
    }
    None
}

/// Whether the command line `args` can be an emulator's, simee's or stock's, whichever AVD it runs.
fn may_be_emulator(args: &str) -> bool {
    let args = args.to_ascii_lowercase();
    ["qemu", "emulator", "emu "].iter().any(|w| args.contains(w)) || args.ends_with("emu")
}

/// Why an AVD counts as running, from [`running_blocker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Busy {
    /// An emulator advertised in the running directory for it.
    Advertised(Running),
    /// A lock file in its directory that is held.
    Locked(PathBuf),
}

impl std::fmt::Display for Busy {
    /// `is running (emulator-5554, PID 7)` or `is running (<lock file> is held)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Busy::Advertised(r) => write!(f, "is running ({}, PID {})", r.serial(), r.pid),
            Busy::Locked(path) => write!(f, "is running ({} is held)", path.display()),
        }
    }
}

/// Whether any emulator, simee's or stock's, runs the AVD `name` whose directory is `dir`: one
/// advertised in `running` (when given) for that directory (by path, or once both are canonical)
/// whatever name it carries, or under that name when it advertises no directory (a same-named
/// AVD in another home isn't the one running), or a lock file in `dir` that is held
/// (`held_lock`). The check every operation that rewrites an AVD's files makes (delete, erase):
/// a `-read-only` emu skips `simee/instance.lock`, so that lock alone misses it.
pub fn running_blocker(name: &str, dir: &Path, running: Option<&Path>) -> Option<Busy> {
    running_blocker_with(name, dir, running, &host_probe_args)
}

/// [`running_blocker`] with the command line of a process given by `args` (`None` when it has
/// gone) instead of asked of the host. A stock advertisement counts only when [`advertised_live`].
pub fn running_blocker_with(name: &str, dir: &Path, running: Option<&Path>, args: &dyn Fn(i32) -> Option<String>) -> Option<Busy> {
    running_blocker_within(name, dir, running, args, SETTLE)
}

/// [`running_blocker_with`] waiting out a phantom lock holder for `settle` instead of `SETTLE`.
pub fn running_blocker_within(
    name: &str,
    dir: &Path,
    running: Option<&Path>,
    args: &dyn Fn(i32) -> Option<String>,
    settle: std::time::Duration,
) -> Option<Busy> {
    blocker(name, dir, running, args, settle)
}

/// [`running_blocker_with`] for a listing: a held lock is reported as it is seen, without waiting out
/// a phantom holder (a forked child's copy), so a listing never pays `SETTLE` per running AVD.
/// Erase, delete and export use the settled one.
pub fn running_blocker_now_with(name: &str, dir: &Path, running: Option<&Path>, args: &dyn Fn(i32) -> Option<String>) -> Option<Busy> {
    blocker(name, dir, running, args, std::time::Duration::ZERO)
}

fn blocker(
    name: &str,
    dir: &Path,
    running: Option<&Path>,
    args: &dyn Fn(i32) -> Option<String>,
    settle: std::time::Duration,
) -> Option<Busy> {
    let real = dir.canonicalize().ok();
    let advertised = running.map(running_instances_in).unwrap_or_default().into_iter().find(|r| {
        let this_avd = match r.avd_dir.as_deref() {
            Some(d) => d == dir || (real.is_some() && d.canonicalize().ok() == real),
            None => r.avd_name == name,
        };
        this_avd && advertised_live(r, args)
    });
    if let Some(r) = advertised {
        return Some(Busy::Advertised(r));
    }
    held_lock(dir, settle, args).map(Busy::Locked)
}

/// Whether the advertisement `r` still names its emulator: simee's `emu` removes its own on exit,
/// so a live PID is enough; a stock emulator may leave one behind after a crash, so its PID must
/// be a qemu whose command line has the exact pair `-avd <name>` (a reused PID is another program).
pub fn advertised_live(r: &Running, args: &dyn Fn(i32) -> Option<String>) -> bool {
    r.simee || (r.alive() && args(r.pid).is_some_and(|a| qemu_args_run_avd(&a, &r.avd_name)))
}

/// The command line of process `pid` as the host says it, `None` when it has gone or the host can't say.
pub fn process_args(pid: i32) -> Option<String> {
    host_probe_args(pid)
}

/// A resolved AVD: its directory, config and system image.
#[derive(Clone, Debug)]
pub struct Avd {
    pub name: String,
    pub dir: PathBuf,
    /// `config.ini`'s keys, shared with the remembered parse (`Arc::make_mut` to edit a copy).
    pub config: Arc<BTreeMap<String, String>>,
    pub sysdir: PathBuf,
    /// The SDK the image came from (holds the gfxstream renderer in `emulator/lib64` or
    /// `simee/renderer/<revision>/lib64`).
    pub sdk_root: Option<PathBuf>,
    /// Image features a launch turned on or off ([`Avd::with_features`]).
    pub features: Arc<BTreeMap<String, bool>>,
}

/// Whether `sysdir` holds a system image `Avd::new` accepts.
fn has_image(sysdir: &Path) -> bool {
    sysdir.join("kernel-ranchu").is_file() || sysdir.join("system.img").is_file()
}

/// The system image directories `config.ini` names, in order.
fn sysdirs<'a>(config: &'a BTreeMap<String, String>, sdk_root: Option<&'a Path>) -> impl Iterator<Item = PathBuf> + 'a {
    (1..=3).filter_map(|i| config.get(&format!("image.sysdir.{i}"))).map(move |rel| match sdk_root {
        Some(root) if Path::new(rel).is_relative() => root.join(rel),
        _ => PathBuf::from(rel),
    })
}

impl Avd {
    fn new(name: &str, dir: PathBuf, config: Arc<BTreeMap<String, String>>, sdk_root: Option<&Path>) -> Result<Avd> {
        let sysdir = sysdirs(&config, sdk_root).find(|p| has_image(p)).ok_or_else(|| {
            Error::MissingImage(format!("{name}: no system image found (image.sysdir.N in config.ini, SDK root {sdk_root:?})"))
        })?;
        Ok(Avd { name: name.to_string(), dir, config, sysdir, sdk_root: sdk_root.map(Path::to_path_buf), features: Arc::default() })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.config.get(key).map(String::as_str)
    }

    fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some("yes" | "true"))
    }

    /// Whether the guest is x86_64: `abi.type` or `hw.cpu.arch` in `config.ini`, else the system
    /// image's directory (`.../x86_64`). x86_64 guests run only on x86_64 Linux (#55), on stock's
    /// x86 board; everything else is arm64.
    pub fn is_x86_64(&self) -> bool {
        match self.get("abi.type").or_else(|| self.get("hw.cpu.arch")) {
            Some(abi) => abi == "x86_64",
            None => self.sysdir.file_name().is_some_and(|n| n == "x86_64"),
        }
    }

    pub fn cpus(&self) -> u32 {
        self.get("hw.cpu.ncore").and_then(|v| v.parse().ok()).unwrap_or(2).clamp(1, 16)
    }

    /// Guest RAM in bytes (`hw.ramSize`, which accepts `2048`, `2048M` or `2G`).
    ///
    /// Below 1 GB the stock launcher's 512 MB of padding is added: current Wear images are
    /// configured with 512 MB and the OOM killer takes `system_server` and adbd without it.
    /// Guest RAM is committed lazily, so the padding costs host memory only if it's used.
    pub fn ram_bytes(&self) -> u64 {
        let bytes = self.configured_ram_bytes();
        if bytes < 1 << 30 { bytes + (512 << 20) } else { bytes }
    }

    /// `hw.ramSize` as it is, with nothing added: what `-lowram` boots with.
    pub fn configured_ram_bytes(&self) -> u64 {
        self.get("hw.ramSize").and_then(parse_size_mb).unwrap_or(2048) * 1024 * 1024
    }

    /// `disk.dataPartition.size`, a disk size: `6G`, `2048M`, or plain bytes (`6442450944`, as
    /// Android Studio and the stock emulator write it).
    pub fn data_partition_bytes(&self) -> u64 {
        self.get("disk.dataPartition.size").and_then(parse_disk_size).unwrap_or(6 << 30)
    }

    /// Whether the user chose this AVD's screen (`-create-avd -lcd`: [`NewAvd::with_lcd`]), so a
    /// screen equal to the created default is still theirs. AVDs without the marker are unknown.
    pub fn lcd_chosen(&self) -> bool {
        self.flag(LCD_CHOSEN_KEY)
    }

    pub fn lcd(&self) -> (u32, u32, u32) {
        let n = |k: &str, d: u32| self.get(k).and_then(|v| v.parse().ok()).unwrap_or(d);
        (n("hw.lcd.width", 1080), n("hw.lcd.height", 2400), n("hw.lcd.density", 420))
    }

    /// The display's refresh rate in Hz (`hw.lcd.vsync`, as stock reads it), 60 when unset or
    /// outside 1..=240. The guest's composer paces vsync by it. On an emulated CPU, every
    /// vsync callback is translated work: 30 Hz settled 0.12 cores lower than 60 (docs/benchmarks.md).
    pub fn vsync_hz(&self) -> u32 {
        self.get("hw.lcd.vsync").and_then(|v| v.parse().ok()).filter(|hz| VSYNC_HZ.contains(hz)).unwrap_or(60)
    }

    /// Whether the AVD is a phone (a screen simee may shrink; [`check_profile`]).
    pub fn is_phone(&self) -> bool {
        self.profile().kind.form_factor == FormFactor::Phone
    }

    pub fn has_sdcard(&self) -> bool {
        self.flag("hw.sdCard")
    }

    pub fn kernel(&self) -> PathBuf {
        self.sysdir.join("kernel-ranchu")
    }

    pub fn ramdisk(&self) -> PathBuf {
        self.sysdir.join("ramdisk.img")
    }

    pub fn system_image(&self) -> PathBuf {
        self.sysdir.join("system.img")
    }

    pub fn vendor_image(&self) -> PathBuf {
        self.sysdir.join("vendor.img")
    }

    /// What the device is (phone, tablet, foldable, Wear OS watch, TV, Automotive head unit) and
    /// its screen, shape, fold and inputs, inferred from `config.ini`. The system image tag is
    /// read from the image's `source.properties` when the config doesn't name it.
    pub fn profile(&self) -> Profile {
        let image_tag = || {
            let props = std::fs::read_to_string(self.sysdir.join("source.properties")).ok()?;
            parse_ini(&props).get("SystemImage.TagId").cloned()
        };
        android_profile(|k| match (self.get(k), k) {
            (Some(v), _) => Some(v.to_owned()),
            (None, "tag.id") => image_tag(),
            (None, _) => None,
        })
    }

    /// Whether the device has hardware Back/Home keys (`hw.mainKeys`, stock's default yes). The
    /// guest hides its navigation bar when it does (`qemu.hw.mainkeys=1`).
    pub fn main_keys(&self) -> bool {
        self.get("hw.mainKeys").is_none_or(|v| matches!(v.trim(), "yes" | "true"))
    }

    /// The properties stock forwards to the guest at boot from `boot.prop`: the AVD's own, else
    /// the system image's (avdmanager writes `ro.emulator.circular=true` for round watches).
    pub fn boot_properties(&self) -> Vec<(String, String)> {
        [self.dir.join("boot.prop"), self.sysdir.join("boot.prop")]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
            .map(|text| parse_properties(&text))
            .unwrap_or_default()
    }

    /// The properties the stock host hands the guest's `qemu-props` for this AVD: `boot.prop`'s
    /// lines, then the LCD density and whether there are hardware keys (set last, as in stock).
    pub fn qemu_props(&self) -> Vec<(String, String)> {
        let mut props = self.boot_properties();
        props.push(("qemu.sf.lcd_density".to_owned(), self.lcd().2.to_string()));
        props.push(("qemu.hw.mainkeys".to_owned(), if self.main_keys() { "1" } else { "0" }.to_owned()));
        props
    }

    /// Whether the screen is round: `ro.emulator.circular` in `boot.prop` (what stock checks;
    /// `1`, `y`, `on`, `yes`, `true` and their prefixes count), or `hw.lcd.circular`.
    /// The touchpad's width and height in units (`hw.touchpad0`: the SDK's display glasses).
    pub fn touchpad(&self) -> Option<(u32, u32)> {
        let flag = self.get("hw.touchpad0").is_some_and(|v| matches!(v.trim(), "yes" | "true"));
        let num = |k: &str| self.get(k).and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0);
        flag.then(|| Some((num("hw.touchpad0.width")?, num("hw.touchpad0.height")?))).flatten()
    }

    /// Whether the AVD asks for a stylus device (`hw.stylus=yes`): the pen's own virtio-input
    /// device, with the eraser and barrel button keys the touch screen leaves off (#4182).
    pub fn stylus(&self) -> bool {
        self.get("hw.stylus").is_some_and(|v| matches!(v.trim(), "yes" | "true"))
    }

    /// Whether the screen takes touch: everything but `hw.screen=no-touch` (the SDK's TVs).
    pub fn touch_screen(&self) -> bool {
        self.get("hw.screen").map(str::trim) != Some("no-touch")
    }

    pub fn circular(&self) -> bool {
        let truthy = |v: &str| ["1", "y", "on", "yes", "true"].iter().any(|t| v.starts_with(t));
        self.boot_properties().iter().any(|(k, v)| k == "ro.emulator.circular" && truthy(v)) || self.flag("hw.lcd.circular")
    }

    /// The sensors the guest's HAL is told about (`list-sensors`), decided like stock: by the
    /// `hw.sensor*` flags, plus heart rate and wrist tilt on Wear OS at API 28 and later.
    pub fn sensor_mask(&self) -> u32 {
        sim_core::goldfish::sensor_mask(|k| self.get(k).map(str::to_owned), self.profile().kind.form_factor, self.api_level())
    }

    /// The system image's `build.prop` (SDK images ship it beside `system.img`); empty if absent.
    pub fn build_props(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.sysdir.join("build.prop")).map(|t| parse_ini(&t)).unwrap_or_default()
    }

    /// The system image's `vendor-build.prop` (newer SDK images ship it beside `vendor.img`);
    /// empty if absent.
    pub fn vendor_build_props(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.sysdir.join("vendor-build.prop")).map(|t| parse_ini(&t)).unwrap_or_default()
    }

    /// Whether the `uwb` port is a plain named port rather than a console, decided as stock
    /// does: from `vendor-build.prop` ([`uwb_serial_port`]). An image that ships none (the API
    /// 37.2 watch, #5676) is asked itself: its init script says which device the UWB service opens.
    pub fn uwb_serial_port(&self) -> bool {
        if self.sysdir.join("vendor-build.prop").is_file() {
            return uwb_serial_port(&self.vendor_build_props());
        }
        self.image_feature("Uwb") == Some(true)
            && vendor_fix::vendor_text(&self.system_image(), RANCHU_RC).is_some_and(|rc| uwb_service_opens_uwb0(&rc))
    }

    /// Whether the image is Android Automotive, decided as stock does: from `build.prop`. An
    /// image without one falls back to its tag (`android-automotive*`).
    pub fn is_car(&self) -> bool {
        let props = self.build_props();
        if props.is_empty() { self.image_tags().contains("automotive") } else { is_car_build(&props) }
    }

    /// This AVD with image features turned on or off for one launch (`-feature`): what
    /// [`Avd::image_feature`] says of each; the last of a name wins.
    pub fn with_features(mut self, features: impl IntoIterator<Item = (String, bool)>) -> Avd {
        Arc::make_mut(&mut self.features).extend(features);
        self
    }

    /// Whether this launch turned the feature `name` on or off itself; None leaves it to the image.
    pub fn feature_override(&self, name: &str) -> Option<bool> {
        self.features.get(name).copied()
    }

    /// Whether the image's `advancedFeatures.ini` turns `name` on (`VirtioSndCard = on`); a
    /// feature it doesn't list is off, as stock reads it. None when the image has no such file.
    /// A launch's own answer ([`Avd::with_features`]) wins over the image's.
    pub fn image_feature(&self, name: &str) -> Option<bool> {
        if let Some(on) = self.feature_override(name) {
            return Some(on);
        }
        let text = std::fs::read_to_string(self.sysdir.join("advancedFeatures.ini")).ok()?;
        Some(text.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == name && v.trim().eq_ignore_ascii_case("on"))))
    }

    /// The system image tags (`tag.id`, `tag.ids` in `config.ini`, else the image's
    /// `source.properties`), lowercase and comma-separated.
    pub fn image_tags(&self) -> String {
        let configured = [self.get("tag.id"), self.get("tag.ids")].into_iter().flatten().collect::<Vec<_>>().join(",");
        let tags = if configured.is_empty() {
            let props = std::fs::read_to_string(self.sysdir.join("source.properties")).unwrap_or_default();
            parse_ini(&props).get("SystemImage.TagId").cloned().unwrap_or_default()
        } else {
            configured
        };
        tags.to_ascii_lowercase()
    }

    /// API level from the system image's `source.properties`, if present: the major one, 36 for a
    /// minor release's `36.1` ([`major_api`]), as the image's own `ro.build.version.sdk` says it.
    pub fn api_level(&self) -> Option<u32> {
        let props = std::fs::read_to_string(self.sysdir.join("source.properties")).ok()?;
        major_api(parse_ini(&props).get("AndroidVersion.ApiLevel")?)
    }

    /// The major API level the image's directory is named by (`system-images/android-35/...`), for an image that
    /// isn't installed ([`Env::load_imageless`]).
    pub fn named_api_level(&self) -> Option<u32> {
        let mut parts = self.sysdir.components().map(|c| c.as_os_str().to_string_lossy());
        parts.find(|p| p == "system-images")?;
        major_api(parts.next()?.strip_prefix("android-")?)
    }

    /// Extra kernel command line the image ships (`kernel_cmdline.txt`).
    pub fn image_cmdline(&self) -> String {
        std::fs::read_to_string(self.sysdir.join("kernel_cmdline.txt")).map(|s| s.trim().to_string()).unwrap_or_default()
    }

    /// `androidboot.vbmeta.*` parameters from `VerifiedBootParams.textproto`.
    pub fn vbmeta_params(&self) -> Vec<(String, String)> {
        let Ok(text) = std::fs::read_to_string(self.sysdir.join("VerifiedBootParams.textproto")) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| l.trim().strip_prefix("param:"))
            .filter_map(|v| {
                let v = v.trim().trim_matches('"');
                let (k, val) = v.split_once('=')?;
                Some((k.to_string(), val.to_string()))
            })
            .collect()
    }
}

/// The major API level of what Google names a release by: 36 for `36`, `36.1` and `36-ext17`; None
/// for a preview's codename (`CANARY`).
pub fn major_api(name: &str) -> Option<u32> {
    name.split(['.', '-']).next()?.parse().ok()
}

/// The `config.ini` key recording that the user chose the screen size ([`Avd::lcd_chosen`]).
pub const LCD_CHOSEN_KEY: &str = "simee.lcd.chosen";

/// The named AVD profiles `emu -create-avd -profile NAME` takes ([`NewAvd::with_profile`]).
pub const PROFILES: [&str; 1] = ["software-lite"];

/// The software-lite profile's screen: 540x960 at 240 dpi, 56% of the default 720x1280's pixels.
pub const SOFTWARE_LITE_LCD: (u32, u32, u32) = (540, 960, 240);

/// The refresh rates (`hw.lcd.vsync`, `-vsync-rate`) a display takes, in Hz.
pub const VSYNC_HZ: std::ops::RangeInclusive<u32> = 1..=240;

/// The software-lite profile's refresh rate, `hw.lcd.vsync`.
pub const SOFTWARE_LITE_VSYNC_HZ: u32 = 30;

/// Whether profile `name` ([`PROFILES`]) can shape an AVD of an image with tag `tag` (`default`,
/// `google_apis`, `android-tv`, ...), with the reason when it can't. It needs no image, so
/// `emu -provision` asks before it downloads one.
pub fn check_profile(name: &str, tag: &str) -> Result<()> {
    match name {
        "software-lite" => {
            let kind = android_profile(|k| (k == "tag.id").then(|| tag.to_owned())).kind;
            if kind.form_factor == FormFactor::Phone {
                Ok(())
            } else {
                Err(Error::Config(format!(
                    "profile software-lite shrinks a phone's screen; '{tag}' images are a {:?} with a screen of their own",
                    kind.form_factor
                )))
            }
        }
        other => Err(Error::Config(format!("unknown AVD profile '{other}' (profiles: {})", PROFILES.join(", ")))),
    }
}

/// What `create_avd` writes. Defaults favor cheap, fast boots: a small screen boots markedly
/// faster than a large one, and more than 2 GB of RAM makes cold boots slower, not faster.
#[derive(Clone, Debug)]
pub struct NewAvd {
    pub name: String,
    /// Relative to the SDK root, e.g. `system-images/android-36/google_apis/arm64-v8a/`.
    pub sysdir: String,
    pub lcd: (u32, u32, u32),
    pub ram_mb: u64,
    pub cores: u32,
    pub data_gb: u32,
    /// Hardware Back/Home keys (`hw.mainKeys`): the guest then shows no navigation bar.
    pub main_keys: bool,
    /// A D-pad (`hw.dPad`).
    pub dpad: bool,
    /// More `config.ini` lines (a foldable's hinge sensor, for one).
    pub extra: Vec<(String, String)>,
    /// `<avd>/boot.prop` lines, forwarded to the guest at boot (a round watch's
    /// `ro.emulator.circular`). None writes no file.
    pub boot_props: Vec<(String, String)>,
}

impl NewAvd {
    /// A phone: on-screen navigation, no D-pad, a hardware keyboard.
    pub fn new(name: &str, sysdir: &str) -> NewAvd {
        NewAvd {
            name: name.to_string(),
            // `image.sysdir.N` always has `/`, whatever joined the path (a `\` on Windows).
            sysdir: sysdir.replace('\\', "/").trim_end_matches('/').to_string() + "/",
            lcd: (720, 1280, 320),
            ram_mb: 2048,
            cores: 4,
            data_gb: 4,
            main_keys: false,
            dpad: false,
            extra: Vec::new(),
            boot_props: Vec::new(),
        }
    }

    /// The AVD with the screen the user asked for, recorded as theirs ([`Avd::lcd_chosen`]) so
    /// software mode's headless default doesn't shrink it, even if it equals the created default.
    pub fn with_lcd(mut self, lcd: (u32, u32, u32)) -> NewAvd {
        self.lcd = lcd;
        self.extra.retain(|(k, _)| k != LCD_CHOSEN_KEY);
        self.extra.push((LCD_CHOSEN_KEY.to_owned(), "yes".to_owned()));
        self
    }

    /// The AVD with profile `name` applied ([`PROFILES`]).
    ///
    /// `software-lite` is for software mode (x86_64 Linux without KVM), where the guest's CPU and
    /// the frames SwiftShader draws share the host's cores: a 540x960 screen at 240 dpi and a 30 Hz
    /// display (`hw.lcd.vsync=30`). It takes the screen, so apps see a smaller, slower display;
    /// RAM and vCPUs stay as they were (docs/android.md "Software mode" has what it saves). Only
    /// phone images have a screen to shrink: the other form factors are refused.
    pub fn with_profile(mut self, name: &str) -> Result<NewAvd> {
        let tag = self.sysdir.trim_matches('/').split('/').nth(2).unwrap_or_default().to_owned();
        check_profile(name, &tag)?;
        match name {
            "software-lite" => {
                self.lcd = SOFTWARE_LITE_LCD;
                self.extra.retain(|(k, _)| k != "hw.lcd.vsync");
                self.extra.push(("hw.lcd.vsync".to_owned(), SOFTWARE_LITE_VSYNC_HZ.to_string()));
                Ok(self)
            }
            other => unreachable!("check_profile accepts only PROFILES, not '{other}'"),
        }
    }

    /// An AVD shaped like its system image's own kind, from the tag in `sysdir`
    /// (`system-images/android-34/android-wear/arm64-v8a`): a round watch for Wear OS, a TV with a
    /// D-pad, a headset for Android XR, a phone for mobile images.
    pub fn for_image(name: &str, sysdir: &str) -> NewAvd {
        let tag = sysdir.replace('\\', "/").trim_matches('/').split('/').nth(2).unwrap_or_default().to_owned();
        let profile = sim_core::form_factor::android_profile(|k| (k == "tag.id").then(|| tag.clone()));
        NewAvd::for_profile(name, sysdir, &profile.kind.image_profile(&tag))
    }

    /// An AVD shaped like `profile`: its screen, and the hardware the SDK's device profiles give
    /// its form factor.
    pub fn for_profile(name: &str, sysdir: &str, profile: &Profile) -> NewAvd {
        let mut spec = NewAvd::new(name, sysdir);
        if let Density::Dpi(dpi) = profile.density {
            spec.lcd = (profile.width, profile.height, dpi);
        }
        let kv = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        // The SDK device definition the form factor follows; its hardware keys go in as
        // avdmanager writes them.
        let device = match profile.kind.form_factor {
            FormFactor::Watch => Some(sdk_device::WEAR_LARGE_ROUND),
            FormFactor::Tv => Some(sdk_device::TV_1080P),
            FormFactor::Auto => Some(sdk_device::AUTOMOTIVE_1024P_LANDSCAPE),
            FormFactor::Vision if spec.lcd == ANDROID_GLASSES_SCREEN => Some(sdk_device::AI_GLASSES),
            FormFactor::Vision => Some(sdk_device::XR_HEADSET),
            FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable => None,
        };
        if let Some(device) = device {
            spec.ram_mb = device.ram_mb;
            spec.main_keys = device.hard_buttons;
            spec.dpad = device.nav == sdk_device::Nav::Dpad;
            spec.extra = device.config();
        }
        match profile.kind.form_factor {
            // The foldable definition the screen is (the Pixel Fold unless it is the
            // dual-screen's), with the hinge keys avdmanager writes for it.
            FormFactor::Foldable => {
                if let Some(fold) = profile.fold {
                    let mut device = sim_core::fold::devices()
                        .into_iter()
                        .find(|d| (d.lcd.0, d.lcd.1) == (profile.width, profile.height))
                        .unwrap_or_else(sim_core::fold::pixel_fold);
                    device.hinge.default = fold.angle.clamp(device.hinge.range.0, device.hinge.range.1);
                    spec.extra = device.config();
                }
            }
            // Wear OS: 512 MB, booted with stock's 512 MB of padding (see `Avd::ram_bytes`);
            // avdmanager marks a round screen in boot.prop.
            FormFactor::Watch => {
                if profile.shape == Shape::Round {
                    spec.boot_props.push(kv("ro.emulator.circular", "true"));
                }
            }
            // Automotive images' own hardware defaults (device/generic/car/common/config.ini)
            // also turn off the sensors the SDK definition doesn't mention.
            FormFactor::Auto => spec.extra.extend([kv("hw.sensors.temperature", "no"), kv("hw.sensors.humidity", "no")]),
            // Android XR: both SDK devices are landscape.
            FormFactor::Vision => spec.extra.push(kv("hw.initialOrientation", "landscape")),
            FormFactor::Phone | FormFactor::Tablet | FormFactor::Tv => {}
        }
        spec
    }
}

/// What an AVD records about its system image: the pointer's `target`, `tag.id` and `abi.type`.
struct AvdImageIds {
    target: String,
    tag: String,
    /// The full `SystemImage.TagId` list when the image has several tags (`tag.ids`).
    tag_ids: Option<String>,
    abi: String,
}

impl Env {
    /// The identity of the system image at `sysdir` (relative to the SDK root, or absolute). The
    /// image's own `source.properties` (`SystemImage.Abi`, `SystemImage.TagId`,
    /// `AndroidVersion.ApiLevel`) is read first, then its `build.prop` (`ro.product.cpu.abi`,
    /// `ro.build.version.sdk`); the path's `<target>/<tag>/<abi>` ending is the last resort and
    /// counts only under a `system-images` directory, so an image kept anywhere else is never
    /// named after its folders.
    fn avd_image_ids(&self, sysdir: &str) -> Result<AvdImageIds> {
        let dir = match &self.sdk_root {
            Some(root) if Path::new(sysdir).is_relative() => root.join(sysdir),
            _ => PathBuf::from(sysdir),
        };
        let read_props = |name: &str| std::fs::read_to_string(dir.join(name)).map(|t| parse_ini(&t)).unwrap_or_default();
        let (source, build) = (read_props("source.properties"), read_props("build.prop"));
        let from_path = match sysdir.trim_end_matches('/').split('/').collect::<Vec<_>>().as_slice() {
            [.., "system-images", target, tag, abi] => Some((target.to_string(), tag.to_string(), abi.to_string())),
            _ => None,
        };
        // Inside the SDK layout the path is what avdmanager names the AVD from (the canary's
        // `google_apis_ps16k`, an `-ext<N>` target): it wins over the image's own metadata.
        if let Some((target, tag, abi)) = from_path {
            return Ok(AvdImageIds { target, tag, tag_ids: None, abi });
        }
        let pick = |vals: [Option<&String>; 2]| vals.into_iter().flatten().find(|v| !v.is_empty()).cloned();
        let abi = pick([source.get("SystemImage.Abi"), build.get("ro.product.cpu.abi")]);
        let api = pick([source.get("AndroidVersion.ApiLevel"), build.get("ro.build.version.sdk")]);
        let ext = source
            .get("AndroidVersion.ExtensionLevel")
            .filter(|e| !e.is_empty() && source.get("AndroidVersion.IsBaseSdk").is_none_or(|b| b == "false"));
        let target = api.map(|a| format!("android-{a}{}", ext.map(|e| format!("-ext{e}")).unwrap_or_default()));
        let tag_list = source.get("SystemImage.TagId").filter(|t| !t.is_empty());
        let tag = tag_list.and_then(|t| t.split(',').map(str::trim).find(|t| !t.is_empty())).map(str::to_owned);
        let tag_ids = tag_list.filter(|t| t.contains(',')).cloned();
        // build.prop carries no tag: an image with an ABI but no tag is a plain one, as the SDK's
        // own `default` images.
        let tag = tag.or_else(|| abi.is_some().then(|| "default".to_owned()));
        match (target, tag, abi) {
            (Some(target), Some(tag), Some(abi)) => Ok(AvdImageIds { target, tag, tag_ids, abi }),
            _ => Err(Error::Config(format!(
                "system image dir '{sysdir}' has no source.properties or build.prop naming its ABI and is not under system-images/<target>/<tag>/<abi>"
            ))),
        }
    }

    /// [`NewAvd::for_image`], with the form factor read from the image's own tag
    /// (`Env::avd_image_ids`) rather than from the path, so an image kept outside the SDK's
    /// layout still gets its watch, TV or headset shape.
    pub fn new_avd_for_image(&self, name: &str, sysdir: &str) -> NewAvd {
        let Ok(image) = self.avd_image_ids(sysdir) else {
            return NewAvd::for_image(name, sysdir);
        };
        let profile = android_profile(|k| (k == "tag.id").then(|| image.tag.clone()));
        NewAvd::for_profile(name, sysdir, &profile.kind.image_profile(&image.tag))
    }

    /// Creates an AVD the way the SDK's avdmanager lays it out (`<name>.ini` pointer and
    /// `<name>.avd/config.ini`), with no Java involved. Refuses to overwrite an existing AVD.
    /// It writes no `fastboot.*` keys: emu has no snapshots and ignores them, and the stock
    /// emulator then quick-boots the AVD as it would one avdmanager made (with
    /// `fastboot.forceColdBoot=yes` its quick boots took 15 s instead of 2.8 s).
    pub fn create_avd(&self, spec: &NewAvd) -> Result<PathBuf> {
        if !valid_avd_name(&spec.name) {
            return Err(Error::Config(format!("invalid AVD name '{}' (letters, digits, . _ -)", spec.name)));
        }
        let dir = self.avd_home.join(format!("{}.avd", spec.name));
        let pointer = self.avd_home.join(format!("{}.ini", spec.name));
        if dir.exists() || pointer.exists() {
            return Err(Error::Config(format!("AVD '{}' already exists", spec.name)));
        }
        let image = self.avd_image_ids(&spec.sysdir)?;
        let (target, tag, abi) = (image.target.as_str(), image.tag.as_str(), image.abi.as_str());
        let tag_ids = image.tag_ids.as_deref().map(|t| format!("tag.ids={t}\n")).unwrap_or_default();
        let arch = if abi == "arm64-v8a" { "arm64" } else { abi };
        let io = |p: &Path, e| Error::Io(p.to_path_buf(), e);
        std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        let (w, h, dpi) = spec.lcd;
        let yes_no = |b: bool| if b { "yes" } else { "no" };
        let config = format!(
            "AvdId={name}\navd.ini.displayname={name}\nabi.type={abi}\nhw.cpu.arch={arch}\nhw.cpu.ncore={cores}\n\
             hw.ramSize={ram}\nhw.lcd.width={w}\nhw.lcd.height={h}\nhw.lcd.density={dpi}\nhw.gpu.enabled=yes\n\
             hw.gpu.mode=auto\nhw.keyboard=yes\nhw.mainKeys={main_keys}\nhw.dPad={dpad}\nhw.trackBall=no\n\
             hw.sdCard=no\nimage.sysdir.1={sysdir}\ntag.id={tag}\n{tag_ids}disk.dataPartition.size={data}G\n",
            name = spec.name,
            cores = spec.cores,
            ram = spec.ram_mb,
            main_keys = yes_no(spec.main_keys),
            dpad = yes_no(spec.dpad),
            sysdir = spec.sysdir,
            data = spec.data_gb,
        );
        let lines = |kv: &[(String, String)]| kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>();
        // `extra` keys replace the defaults above rather than repeat them.
        let base: String =
            config.lines().filter(|l| !spec.extra.iter().any(|(k, _)| l.split('=').next() == Some(k))).map(|l| format!("{l}\n")).collect();
        let cfg = dir.join("config.ini");
        write_synced(&cfg, &(base + &lines(&spec.extra)))?;
        if !spec.boot_props.is_empty() {
            write_synced(&dir.join("boot.prop"), &lines(&spec.boot_props))?;
        }
        relocate::sync_dir(&dir);
        // The pointer last: a device that is listed after a power cut has its config (#3273).
        let pointer_body = format!("avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{}.avd\ntarget={target}\n", dir.display(), spec.name);
        write_synced(&pointer, &pointer_body)?;
        relocate::sync_dir(&self.avd_home);
        Ok(dir)
    }

    /// Creates AVD `name` as a copy of `golden` whose simee disks (`<golden>/simee/`: userdata,
    /// cache, metadata) are copy-on-write clones ([`clone::clone_file`]: `clonefile` on APFS, a `FICLONE`
    /// reflink on Linux file systems that have them, else a copy that keeps the image's holes), so a
    /// clone takes no space until either side writes, and it boots warm
    /// (no first-boot formatting, encryption or dexopt) from the state the golden was settled in.
    /// The clone runs persistent, with its own state from then on.
    ///
    /// Only the golden's `config.ini`, `boot.prop` and `simee/` files are read; its stock
    /// emulator files (qcow2 overlays, snapshots) are never touched or copied. The golden must be
    /// stopped (its instance lock is held for the copy) and must have booted under simee once.
    ///
    /// What tells clones apart: the AVD name (`androidboot.qemu.avd_name`, the console's
    /// `avd name`) and the adb serial `emulator-<console port>`, which is per launch. Like the
    /// stock emulator's `-read-only` instances, clones keep the golden's guest identity
    /// (`ro.serialno`, Settings' android_id and per-app SSAIDs live in the cloned userdata).
    pub fn clone_avd(&self, golden: &str, name: &str) -> Result<PathBuf> {
        let src = self.load(golden)?;
        let src_disks = state_dir(&src.dir);
        if !golden_clone::has_user_data(&src_disks) {
            return Err(Error::Config(format!("{golden} has no simee user data yet (boot it once with emu, then stop it)")));
        }
        let io = |p: &Path, e| Error::Io(p.to_path_buf(), e);
        // Held while copying, so the golden can't start (or is refused if it's running).
        let lock_path = src_disks.join("instance.lock");
        let lock = std::fs::File::create(&lock_path).map(Unlocking).map_err(|e| io(&lock_path, e))?;
        if !try_lock_settled(&lock) {
            return Err(Error::Config(format!("{golden} is running; stop it before cloning it")));
        }
        self.finish_clone(&src)?;
        let sysdir = src.get("image.sysdir.1").unwrap_or_default().to_owned();
        self.create_avd(&NewAvd::new(name, &sysdir))?;
        let dir = self.avd_home.join(format!("{name}.avd"));
        let made = (|| {
            // The golden's config, renamed: same hardware and image.
            let config: String = read(&src.dir.join("config.ini"))?
                .lines()
                .map(|l| match l.split_once('=').map(|(k, _)| k.trim()) {
                    Some("AvdId") => format!("AvdId={name}\n"),
                    Some("avd.ini.displayname") => format!("avd.ini.displayname={name}\n"),
                    // Who made the template isn't who made this copy (#1495): the caller tags it.
                    Some(sim_core::storage::CREATED_BY_KEY) => String::new(),
                    _ => format!("{l}\n"),
                })
                .collect();
            write_synced(&dir.join("config.ini"), &config)?;
            let boot = src.dir.join("boot.prop");
            if boot.is_file() {
                clone::clone_file(&boot, &dir.join("boot.prop"))?;
            }
            let disks = state_dir(&dir);
            private::private_dir(&disks).map_err(|e| io(&disks, e))?;
            // Each lands whole or not at all (#431), the user data last: with it in place the others are (#3273).
            for f in CLONED_DISKS.into_iter().rev() {
                let from = src_disks.join(f);
                if from.is_file() {
                    clone::clone_file_atomic(&from, &disks.join(f))?;
                }
            }
            relocate::sync_dir(&disks);
            relocate::sync_dir(&dir);
            Ok(())
        })();
        drop(lock);
        if let Err(e) = made {
            let _ = self.delete_avd(name);
            return Err(e);
        }
        Ok(dir)
    }

    /// Sets AVD `name`'s display name (`avd.ini.displayname` in its `config.ini`, what Android
    /// Studio and the stock tools show), adding the line when the config has none. Its id
    /// (`AvdId`, the `<name>.ini` pointer and the `<name>.avd` directory) stays as it is. Allowed
    /// while the AVD runs: the display name is read at boot and nothing else depends on it.
    /// Returns the previous display name (the id when there was none).
    pub fn set_display_name(&self, name: &str, display: &str) -> Result<String> {
        if display.is_empty() || display.chars().any(sim_core::device::invisible) {
            return Err(Error::Config("a display name is non-empty and has no control, format or invisible characters".into()));
        }
        let previous = self.set_config(name, "avd.ini.displayname", display)?;
        Ok(previous.unwrap_or_else(|| name.to_owned()))
    }

    /// Sets `key` to `value` in AVD `name`'s `config.ini`, replacing its first line and dropping
    /// any others, or adding it when the config has none; every other line stays as it is.
    /// Returns the value it had. The caller checks `value` (no line break; a key the stock tools
    /// don't own).
    pub fn set_config(&self, name: &str, key: &str, value: &str) -> Result<Option<String>> {
        if value.contains(['\n', '\r']) {
            return Err(Error::Config(format!("{key}'s value is one line")));
        }
        let path = self.content_dir(name)?.join("config.ini");
        let text = read(&path)?;
        // A CRLF config (written on Windows) stays CRLF.
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut previous = None;
        let mut out = String::with_capacity(text.len() + key.len() + value.len() + 4);
        for line in text.lines() {
            if line.split_once('=').map(|(k, _)| k.trim()) == Some(key) {
                if previous.is_none() {
                    previous = line.split_once('=').map(|(_, v)| v.trim().to_owned());
                    out.push_str(&format!("{key}={value}{eol}"));
                }
            } else {
                out.push_str(line);
                out.push_str(eol);
            }
        }
        if previous.is_none() {
            out.push_str(&format!("{key}={value}{eol}"));
        }
        // A new file of this call's own (pid and a counter: concurrent writers, here or in another
        // process, never share one) renamed over the config: a reader sees the old or the new,
        // never half. A failure leaves no temporary file behind.
        static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("ini.{}.{n}.tmp", std::process::id()));
        let written = write_synced(&tmp, &out).and_then(|()| {
            // The new file keeps the config's mode.
            if let Ok(meta) = std::fs::metadata(&path) {
                let _ = std::fs::set_permissions(&tmp, meta.permissions());
            }
            std::fs::rename(&tmp, &path).map_err(|e| Error::Io(path.clone(), e))
        });
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(previous)
    }

    /// Deletes AVD `name`: its directory (where its `<name>.ini` points, as [`Env::load`] finds
    /// it) and that pointer, nothing else. Refused while any emulator runs it, simee or stock:
    /// one advertised in [`running_dir`] for it, or a lock file in its directory that is held
    /// (simee's `simee/instance.lock`, stock's `multiinstance.lock`, `hardware-qemu.ini.lock`).
    pub fn delete_avd(&self, name: &str) -> Result<()> {
        self.delete_avd_in(name, running_dir().as_deref())
    }

    /// [`Env::delete_avd`] with running emulators advertised in `running`.
    pub fn delete_avd_in(&self, name: &str, running: Option<&Path>) -> Result<()> {
        self.delete_avd_with(name, running, &host_probe_args)
    }

    /// [`Env::delete_avd_in`] with process command lines given by `args`, as [`running_blocker_with`].
    pub fn delete_avd_with(&self, name: &str, running: Option<&Path>, args: &dyn Fn(i32) -> Option<String>) -> Result<()> {
        if !valid_avd_name(name) {
            return Err(Error::Config(format!("invalid AVD name '{name}' (letters, digits, . _ -)")));
        }
        let pointer = self.avd_home.join(format!("{name}.ini"));
        let dir = self.content_dir(name)?;
        if dir.exists() && !dir.join("config.ini").is_file() {
            return Err(Error::Config(format!("{} has no config.ini; not deleting a directory that isn't an AVD", dir.display())));
        }
        if let Some(busy) = running_blocker_with(name, &dir, running, args) {
            return Err(Error::Config(format!("{name} {busy}; stop it before deleting it")));
        }
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| Error::Io(dir.clone(), e))?;
        }
        if pointer.exists() {
            std::fs::remove_file(&pointer).map_err(|e| Error::Io(pointer.clone(), e))?;
        }
        Ok(())
    }
}

/// emu's own state under an AVD or SDK directory: `<avd>/simee/` (disks, logs, display socket,
/// frame rings) and `<sdk>/simee/renderer/`.
pub const STATE_DIR: &str = "simee";

/// `<avd>/simee`: an AVD's emu state.
pub fn state_dir(avd_dir: &Path) -> PathBuf {
    avd_dir.join(STATE_DIR)
}

/// The SDK channel's native endpoint (`<avd>/simee/sdk.sock`): emu sends the guest's connections to
/// `10.0.2.2:41000` there (docs/design/sdk-channel.md "Arming and discovery").
pub fn sdk_socket(avd_dir: &Path) -> PathBuf {
    state_dir(avd_dir).join("sdk.sock")
}

/// The simee disks a clone gets from its golden AVD (`<avd>/simee/`): user data, the cache
/// partition and the metadata partition that holds user data's encryption key, so the three stay
/// consistent.
pub const CLONED_DISKS: [&str; 3] = ["userdata.img", "cache.img", "encryptionkey.img"];

/// Writes `text` to `path` and waits until the drive has it, so a power cut right after a device is made
/// doesn't leave it with an empty config (#3273).
fn write_synced(path: &Path, text: &str) -> Result<()> {
    use std::io::Write as _;
    std::fs::File::create(path)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .map_err(|e| Error::Io(path.to_path_buf(), e))
}

/// Where running emulators advertise themselves (`pid_<pid>.ini`), as the SDK tools look for them:
/// `~/Library/Caches/TemporaryItems/avd/running`. Stock emulator 37.2.13 writes there too, when its
/// gRPC service runs (#927), and keeps writing there with `ANDROID_EMULATOR_DISCOVERY_DIR` set (its
/// console's `avd discoverypath` agrees), so that variable moves nothing here either.
pub fn running_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Caches/TemporaryItems/avd/running"))
}

/// Where the stock emulator advertises itself on Linux, which is where other tools look there
/// (measured on 37.3.10, #5050): `avd/running` in `$XDG_RUNTIME_DIR`, or in `/run/user/<uid>` when
/// that is unset or empty. A host with neither (a container) gets `/tmp/android-<user>`, where
/// AutoMobile looks then. emu writes there as well as to [`running_dir`]: that one doesn't depend
/// on a login session's variables, so simee finds an emu that a service or another session started.
#[cfg(target_os = "linux")]
pub fn linux_discovery_dir(var: &dyn Fn(&str) -> Option<PathBuf>, run_user: &Path) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.as_os_str().is_empty());
    let root = set("XDG_RUNTIME_DIR")
        .or_else(|| run_user.is_dir().then(|| run_user.to_path_buf()))
        .or_else(|| Some(Path::new("/tmp").join(format!("android-{}", set("USER")?.display()))))?;
    Some(root.join("avd").join("running"))
}

/// This user's `/run/user/<uid>`, which a login session makes.
#[cfg(target_os = "linux")]
pub fn run_user_dir() -> PathBuf {
    Path::new("/run/user").join(rustix::process::getuid().as_raw().to_string())
}

/// A running emulator, from its advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub pid: i32,
    pub avd_name: String,
    pub console_port: u16,
    pub adb_port: u16,
    pub avd_dir: Option<PathBuf>,
    /// simee's `emu` runs it (it advertised itself with `emulator=simee`); `false` for the stock
    /// emulator: its own `pid_<pid>.ini` (37.x with gRPC), checked by
    /// [`Env::stock_instances_among_with`], which also finds the ones that wrote none.
    pub simee: bool,
}

/// Where emu process `pid` says that it is writing its disks out: beside its advertisement, whose
/// readers look at `pid_*.ini` only.
fn writing_mark(dir: &Path, pid: i32) -> PathBuf {
    dir.join(format!("pid_{pid}.writing"))
}

/// Says that this emu, whose machine has stopped, is taking it down and writing its disks out, or that it is done (#5616). Best
/// effort: without the mark a client waits its usual time.
pub fn mark_writing_out(writing: bool) {
    if let (Some(dir), Ok(pid)) = (running_dir(), i32::try_from(std::process::id())) {
        set_writing_out(&dir, pid, writing);
    }
}

fn set_writing_out(dir: &Path, pid: i32, writing: bool) {
    let mark = writing_mark(dir, pid);
    let _ = if writing { std::fs::write(mark, "") } else { std::fs::remove_file(mark) };
}

impl Running {
    /// Whether it has stopped and has its disks to write out, or is writing them, which a slow drive may take
    /// minutes for.
    pub fn writing_out(&self) -> bool {
        self.simee && self.alive() && running_dir().is_some_and(|dir| writing_mark(&dir, self.pid).exists())
    }

    /// Which emulator runs it: `simee` or `stock`.
    pub fn emulator(&self) -> &'static str {
        if self.simee { "simee" } else { "stock" }
    }

    /// The adb serial, `emulator-<console port>`.
    pub fn serial(&self) -> String {
        format!("emulator-{}", self.console_port)
    }

    /// Parses `pid_<pid>.ini` named `file_name`.
    pub fn parse(file_name: &str, text: &str) -> Option<Running> {
        let pid = file_name.strip_prefix("pid_")?.strip_suffix(".ini")?.parse().ok()?;
        let kv = parse_ini(text);
        let console_port: u16 = kv.get("port.serial")?.parse().ok()?;
        Some(Running {
            pid,
            avd_name: kv.get("avd.name")?.clone(),
            console_port,
            adb_port: kv.get("port.adb").and_then(|p| p.parse().ok()).unwrap_or_else(|| console_port.saturating_add(1)),
            avd_dir: kv.get("avd.dir").map(PathBuf::from),
            simee: kv.get("emulator").is_some_and(|e| e == "simee"),
        })
    }

    /// [`parse`](Self::parse), and whether the process that wrote it still runs: its PID exists and,
    /// when the advertisement says which process that was, is still that one.
    pub fn parse_live(file_name: &str, text: &str) -> Option<(Running, bool)> {
        Self::parse_live_with(file_name, text, &process_identity)
    }

    fn parse_live_with(file_name: &str, text: &str, identity: &dyn Fn(i32) -> Option<String>) -> Option<(Running, bool)> {
        let r = Self::parse(file_name, text)?;
        // An older emu's says nothing, and neither does a host that can't tell.
        let same = match (parse_ini(text).get(PROCESS_KEY), identity(r.pid)) {
            (Some(wrote), Some(now)) => *wrote == now,
            _ => true,
        };
        let live = same && r.alive();
        Some((r, live))
    }

    /// Whether its process still exists.
    pub fn alive(&self) -> bool {
        pid_alive(self.pid)
    }
}

/// The key of simee's advertisement that says which process its PID meant ([`process_identity`]).
pub const PROCESS_KEY: &str = "process.start";

/// What tells process `pid` from a later one with the same PID, also after a reboot, in another
/// container or on another host: the kernel's boot ID and the process's start in clock ticks since
/// that boot. `None` where the host doesn't say (only Linux does), or the process has gone.
pub fn process_identity(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        static BOOT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let boot = BOOT.get_or_init(|| Some(std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?.trim().to_owned()));
        let start = start_ticks(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?;
        Some(format!("{}:{start}", boot.as_deref()?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Field 22 of `/proc/<pid>/stat`, the start time. The name before it is in parentheses and may
/// hold spaces and parentheses, so fields are counted from the last `)`.
#[cfg(any(target_os = "linux", test))]
fn start_ticks(stat: &str) -> Option<u64> {
    stat.get(stat.rfind(')')? + 1..)?.split_ascii_whitespace().nth(22 - 3)?.parse().ok()
}

/// Whether process `pid` exists (`kill(pid, 0)`; a process of another user counts).
#[cfg(unix)]
pub fn pid_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid).is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

/// Whether process `pid` exists and hasn't exited.
#[cfg(windows)]
pub fn pid_alive(pid: i32) -> bool {
    u32::try_from(pid).is_ok_and(emu_hvf::host::process_alive)
}

/// What the host says about a process, for [`Env::stock_instances_among_with`].
pub struct Probe<'a> {
    /// The process's command line; `None` when it has gone.
    pub args: &'a dyn Fn(i32) -> Option<String>,
    /// The TCP ports the process listens on.
    pub listening: &'a dyn Fn(i32) -> Vec<u16>,
    /// Every PID on the host; asked only when an AVD that has run has no live PID lock (a stock
    /// emulator run with `-read-only`, #822).
    pub pids: &'a dyn Fn() -> Vec<i32>,
}

/// The console and adb ports a stock emulator was started with: `-port N` (adb is `N + 1`) or
/// `-ports N,M` (console, adb) in its command line (the launcher execs the qemu binary with the
/// same arguments).
pub fn ports_from_args(args: &str) -> Option<(u16, u16)> {
    let words: Vec<&str> = args.split_whitespace().collect();
    words.windows(2).find_map(|w| match w[0] {
        "-port" => w[1].parse::<u16>().ok().and_then(|c| Some((c, c.checked_add(1)?))),
        "-ports" => {
            let (c, a) = w[1].split_once(',')?;
            Some((c.parse().ok()?, a.parse().ok()?))
        }
        _ => None,
    })
}

/// Whether `args` is a qemu command line started for AVD `name`: the exact pair `-avd <name>`
/// (adjacent words), not just any word equal to the name.
pub fn qemu_args_run_avd(args: &str, name: &str) -> bool {
    args.contains("qemu") && args.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w[0] == "-avd" && w[1] == name)
}

/// Whether process `pid` is, right now, a qemu running AVD `name` (asks `ps`).
pub fn process_runs_avd(pid: i32, name: &str) -> bool {
    host_probe_args(pid).is_some_and(|a| qemu_args_run_avd(&a, name))
}

/// The console port among the listening `ports` of an emulator started without `-port`: the
/// lowest even port in the emulator range (5554..=5682, or the configured one) whose adb port (next) listens too.
pub fn console_port_from_listening(ports: &[u16]) -> Option<u16> {
    console_port_from_listening_in(ports, configured_ports().ok().flatten().as_ref())
}

/// [`console_port_from_listening`] with the configured range given, not read from the process.
pub fn console_port_from_listening_in(ports: &[u16], configured: Option<&std::ops::RangeInclusive<u16>>) -> Option<u16> {
    let in_range = |p: &u16| STOCK_PORTS.contains(p) || configured.is_some_and(|r| r.contains(p));
    ports.iter().copied().filter(|p| in_range(p) && p % 2 == 0 && ports.contains(&(p + 1))).min()
}

fn host_probe_args(pid: i32) -> Option<String> {
    let out = std::process::Command::new("ps").args(["-o", "args=", "-p", &pid.to_string()]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

impl Env {
    /// AVDs the stock emulator is running. Stock 36.x writes no `pid_<pid>.ini` (macOS:
    /// `<tmp>/avd/running` stays empty). Stock 37.x (checked on 37.2.13, macOS) writes one to
    /// [`running_dir`] only while its gRPC service runs (`-grpc <port>`): a plain `-no-window` run, with or without `-grpc-use-jwt`, writes none. Every stock run
    /// holds `<avd>/multiinstance.lock` and, unless `-read-only`, writes the qemu PID into
    /// `<avd>/hardware-qemu.ini.lock`.
    ///
    /// `advertised` is what [`running_instances_in`] read. An AVD a simee `emu` advertised is left
    /// out, so it is never listed twice. A stock advertisement (no `emulator=simee`) for an AVD is
    /// tried first, with its ports; then the PID lock; then, for an AVD with no live PID lock, the
    /// host's qemu processes. Each PID must be a live qemu whose command line has `-avd <name>`; the
    /// ports come from the advertisement, else `-port N` / `-ports C,A`, else the emulator-range
    /// port the process listens on.
    ///
    /// Only the AVDs `names` are looked at (each one's lock), and `probe` is asked only about a
    /// process an advertisement or lock names as live.
    pub fn stock_instances_among_with(&self, names: &[String], advertised: &[Running], probe: &Probe) -> Vec<Running> {
        let avds: Vec<(String, PathBuf)> = names.iter().filter_map(|name| Some((name.clone(), self.content_dir(name).ok()?))).collect();
        Self::stock_instances_in_with(avds.iter().map(|(n, d)| (n.as_str(), d.as_path())), advertised, probe)
    }

    /// [`Env::stock_instances_among_with`] for AVDs whose directories the caller resolved
    /// ([`Env::content_dir`]), so listing and looking at them resolves each once.
    pub fn stock_instances_in_with<'a>(
        avds: impl IntoIterator<Item = (&'a str, &'a Path)>,
        advertised: &[Running],
        probe: &Probe,
    ) -> Vec<Running> {
        // The host's qemu processes, listed once and only if an AVD needs them.
        let qemus = std::cell::OnceCell::new();
        avds.into_iter()
            .filter(|(name, _)| !advertised.iter().any(|r| r.simee && r.avd_name == *name))
            .filter_map(|(name, dir)| {
                // A stock advertisement or PID lock whose process is a live qemu for this AVD is
                // the answer; a stale one (a crashed run, a reused PID) says nothing about a run
                // since.
                stock_advertised_instance(name, dir, advertised, probe)
                    .or_else(|| stock_pid_lock(dir).and_then(|pid| stock_instance(name, dir, pid, probe)))
                    .or_else(|| stock_read_only_instance(name, dir, probe, &qemus))
            })
            .collect()
    }
}

/// The stock instance of AVD `name` from its own advertisement in `advertised` (lowest console
/// port first, as for read-only runs), once its PID is a live qemu for the AVD. The advertised
/// ports are kept: stock wrote the ones it listens on, so no listening probe is needed.
fn stock_advertised_instance(name: &str, dir: &Path, advertised: &[Running], probe: &Probe) -> Option<Running> {
    // Same AVD as `running_blocker` decides it: the advertised directory is this one (as written or
    // canonicalized); an advertisement with no directory falls through to the PID lock.
    let real = dir.canonicalize().ok();
    let same_dir = |d: &Path| d == dir || (real.is_some() && d.canonicalize().ok() == real);
    let mut ads: Vec<&Running> =
        advertised.iter().filter(|r| !r.simee && r.avd_name == name && r.avd_dir.as_deref().is_some_and(same_dir)).collect();
    ads.sort_by_key(|r| r.console_port);
    ads.into_iter().find_map(|ad| {
        if !ad.alive() || !qemu_args_run_avd(&(probe.args)(ad.pid)?, name) {
            return None;
        }
        Some(Running { avd_dir: Some(dir.to_path_buf()), ..ad.clone() })
    })
}

/// The PID in `<avd>/hardware-qemu.ini.lock`, if the file is there and holds one.
fn stock_pid_lock(dir: &Path) -> Option<i32> {
    let bytes = std::fs::read(dir.join("hardware-qemu.ini.lock")).ok()?;
    let digits: String = bytes.iter().take_while(|c| c.is_ascii_digit()).map(|&c| c as char).collect();
    digits.parse().ok()
}

/// A stock instance of AVD `name` still to be checked against process `pid`.
fn stock_candidate(name: &str, dir: &Path, pid: i32) -> Running {
    Running { pid, avd_name: name.to_owned(), console_port: 0, adb_port: 0, avd_dir: Some(dir.to_path_buf()), simee: false }
}

/// The stock instance of AVD `name` that process `pid` is, if it is alive and a qemu for it.
fn stock_instance(name: &str, dir: &Path, pid: i32, probe: &Probe) -> Option<Running> {
    let r = stock_candidate(name, dir, pid);
    if !r.alive() {
        return None;
    }
    // A reused PID is some other program: it must be a qemu started for this AVD.
    let args = (probe.args)(pid)?;
    stock_instance_ports(r, &args, probe)
}

/// `r` with the ports from `args`, its process's command line, when that is a qemu for its AVD.
fn stock_instance_ports(r: Running, args: &str, probe: &Probe) -> Option<Running> {
    if !qemu_args_run_avd(args, &r.avd_name) {
        return None;
    }
    let (console_port, adb_port) =
        ports_from_args(args).or_else(|| console_port_from_listening(&(probe.listening)(r.pid)).map(|c| (c, c + 1)))?;
    Some(Running { console_port, adb_port, ..r })
}

/// Stock emulators run with `-read-only` write no `hardware-qemu.ini.lock` (nor a `pid_<pid>.ini`,
/// unless stock 37's gRPC service runs); all they leave is `multiinstance.lock`, a file lock that is only held while
/// they run. Taking it to test it could fail an emulator starting at that moment, so it isn't
/// tried: an AVD that has the file (it has run) is looked for among the host's qemu processes,
/// which name it with `-avd <name>`. Read-only runs of one AVD may be several; the one with the
/// lowest console port is the AVD's instance, in every listing and lookup.
fn stock_read_only_instance(name: &str, dir: &Path, probe: &Probe, qemus: &std::cell::OnceCell<Vec<(i32, String)>>) -> Option<Running> {
    if !dir.join("multiinstance.lock").is_file() {
        return None;
    }
    let qemus = qemus.get_or_init(|| {
        let mut all: Vec<(i32, String)> = (probe.pids)().into_iter().filter_map(|pid| Some((pid, (probe.args)(pid)?))).collect();
        all.retain(|(_, args)| args.contains("qemu"));
        all
    });
    qemus
        .iter()
        .filter_map(|(pid, args)| stock_instance_ports(stock_candidate(name, dir, *pid), args, probe))
        .min_by_key(|r| r.console_port)
}

/// Every advertised emulator whose process is still alive: simee's `emu` (`emulator=simee`) and
/// stock 37.x run with gRPC. A stock one is only a candidate until
/// [`Env::stock_instances_among_with`] checks that its PID is still a qemu for its AVD.
pub fn running_instances() -> Vec<Running> {
    running_dir().map(|d| running_instances_in(&d)).unwrap_or_default()
}

/// Every emulator advertised in `dir` whose process is still alive.
pub fn running_instances_in(dir: &Path) -> Vec<Running> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Running::parse_live(e.file_name().to_str()?, &std::fs::read_to_string(e.path()).ok()?))
        .filter_map(|(r, live)| live.then_some(r))
        .collect()
}

/// Parses an Android property file (`name=value` lines; blank lines, `#` comments and lines
/// without `=` skipped), in order.
pub fn parse_properties(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

/// Parses `2048`, `2048M`, `2048MB`, `2G`, `2GB` into megabytes.
pub fn parse_size_mb(v: &str) -> Option<u64> {
    let v = v.trim();
    let upper = v.to_ascii_uppercase();
    let (num, mult) = if let Some(n) = upper.strip_suffix("GB").or_else(|| upper.strip_suffix('G')) {
        (n.to_string(), 1024)
    } else if let Some(n) = upper.strip_suffix("MB").or_else(|| upper.strip_suffix('M')) {
        (n.to_string(), 1)
    } else if let Some(n) = upper.strip_suffix("KB").or_else(|| upper.strip_suffix('K')) {
        return n.trim().parse::<u64>().ok().map(|k| k.div_ceil(1024));
    } else {
        (upper.clone(), 1)
    };
    num.trim().parse::<u64>().ok().map(|n| n * mult)
}

/// Parses a disk size the way stock's `diskSize` properties take it into bytes: a `K`, `M` or
/// `G` suffix (with or without `B`, any case), or plain bytes. Unlike `hw.ramSize`, whose plain
/// number is megabytes.
pub fn parse_disk_size(v: &str) -> Option<u64> {
    let upper = v.trim().to_ascii_uppercase();
    let upper = upper.strip_suffix('B').unwrap_or(&upper);
    let (num, shift) = match upper.as_bytes().last()? {
        b'G' => (&upper[..upper.len() - 1], 30),
        b'M' => (&upper[..upper.len() - 1], 20),
        b'K' => (&upper[..upper.len() - 1], 10),
        _ => (upper, 0),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// Stock's car-image test (`qemu-setup.cpp`, `avd/util.c`): the product name, the system
/// product name or the build flavor contains `car` (`sdk_car_arm64`, `gcar_emu_arm64-userdebug`).
/// Stock registers the `qemud:car` service only for these images.
pub fn is_car_build(props: &BTreeMap<String, String>) -> bool {
    ["ro.product.name", "ro.product.system.name", "ro.build.flavor"].iter().any(|k| props.get(*k).is_some_and(|v| v.contains("car")))
}

/// Stock's UWB port choice (`emulator` 37.2 reads `ro.vendor.uwb.dev` from the image's
/// `vendor-build.prop`): the canary images set it to `/dev/uwb0`, which `init.ranchu.rc` links to
/// the port's `/dev/vportNpM`, so the port must be a `virtserialport` (the kernel won't open a
/// console port's vport: ENXIO, and the HAL aborts every 5 s). Images without it (API 37 and
/// older) open `/dev/hvc2`, a `virtconsole`.
pub fn uwb_serial_port(vendor_props: &BTreeMap<String, String>) -> bool {
    vendor_props.get("ro.vendor.uwb.dev").is_some_and(|d| d == "/dev/uwb0")
}

/// The emulator's own init script, in the vendor partition.
const RANCHU_RC: &str = "/etc/init/hw/init.ranchu.rc";

/// Whether an init script starts the UWB service on `/dev/uwb0`:
/// `service vendor.uwb_hal /vendor/bin/hw/android.hardware.uwb-service /dev/uwb0`.
fn uwb_service_opens_uwb0(rc: &str) -> bool {
    rc.lines().any(|l| {
        let mut words = l.split_whitespace();
        words.next() == Some("service") && words.next() == Some("vendor.uwb_hal") && words.any(|w| w == "/dev/uwb0")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_avd_loads_without_its_image_only_for_a_boot_that_reads_none() {
        let root = std::env::temp_dir().join(format!("emu-avd-imageless-{}", std::process::id()));
        let env = Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        env.create_avd(&NewAvd::for_image("box", "system-images/android-35/default/x86_64")).expect("create");
        assert!(matches!(env.load("box"), Err(Error::MissingImage(_))));
        let avd = env.load_imageless("box").expect("load");
        assert_eq!(avd.sysdir, root.join("sdk/system-images/android-35/default/x86_64"));
        assert_eq!((avd.api_level(), avd.named_api_level(), avd.get("abi.type")), (None, Some(35), Some("x86_64")));
        // An installed one is read as ever.
        std::fs::create_dir_all(&avd.sysdir).expect("dir");
        std::fs::write(avd.sysdir.join("system.img"), "").expect("write");
        assert_eq!(env.load("box").expect("load").sysdir, env.load_imageless("box").expect("load").sysdir);
        for (dir, want) in
            [("/x/system-images/android-36-ext17/t/a", Some(36)), ("/x/system-images/android-CANARY/t/a", None), ("/img", None)]
        {
            assert_eq!(Avd { sysdir: dir.into(), ..avd.clone() }.named_api_level(), want, "{dir}");
        }
        assert!(matches!(env.load_imageless("none"), Err(Error::UnknownAvd(..))));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// A variable reader over `pairs`, as `from_env` reads the process's.
    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> {
        let pairs: Vec<(String, PathBuf)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), PathBuf::from(v))).collect();
        move |k: &str| pairs.iter().find(|(name, _)| name == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn an_emu_that_writes_its_disks_out_says_so_beside_its_advertisement() {
        let dir = std::env::temp_dir().join(format!("emu-avd-writing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        set_writing_out(&dir, 7, true);
        assert!(writing_mark(&dir, 7).exists());
        assert!(Running::parse("pid_7.writing", "").is_none(), "not an advertisement");
        set_writing_out(&dir, 7, false);
        assert!(!writing_mark(&dir, 7).exists());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn an_unlocking_guard_frees_the_lock_though_a_forked_copy_of_the_descriptor_lives() {
        let path = std::env::temp_dir().join(format!("emu-avd-unlocking-{}.lock", std::process::id()));
        let guard = Unlocking(std::fs::File::create(&path).expect("create"));
        guard.try_lock().expect("taken");
        // What a child forked and not yet exec'd holds: another descriptor of the same open file.
        let forked = guard.try_clone().expect("copy");
        drop(guard);
        let next = std::fs::File::create(&path).expect("open");
        assert!(next.try_lock().is_ok(), "freed by the guard, not by the copy's close");
        drop(forked);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_free_port_probe_leaves_no_lock_though_a_forked_copy_of_the_descriptor_lives() {
        let path = std::env::temp_dir().join(format!("emu-avd-probe-{}.lock", std::process::id()));
        let probe = std::fs::File::create(&path).expect("create");
        // What a child forked during the probe holds: another descriptor of the same open file.
        let forked = probe.try_clone().expect("copy");
        assert!(!lock_held(probe), "free");
        let next = std::fs::File::create(&path).expect("open");
        assert!(next.try_lock().is_ok(), "the probe left a phantom holder");
        drop(forked);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_lock_a_forked_child_copy_still_holds_is_taken_once_it_is_gone() {
        let path = std::env::temp_dir().join(format!("emu-avd-settle-{}.lock", std::process::id()));
        let phantom = std::fs::File::create(&path).expect("create");
        phantom.lock().expect("hold");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(phantom);
        });
        let ours = std::fs::File::create(&path).expect("open");
        assert!(try_lock_within(&ours, std::time::Duration::from_secs(10)), "taken after the phantom's end");
        releaser.join().expect("join");
        // A holder that never lets go is still refused, once the wait is over.
        let other = std::fs::File::create(&path).expect("open");
        assert!(!try_lock_within(&other, std::time::Duration::from_millis(50)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_lock_file_a_forked_child_copy_holds_for_a_moment_is_not_a_running_emulator() {
        let dir = std::env::temp_dir().join(format!("emu-avd-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("multiinstance.lock");
        let phantom = std::fs::File::create(&path).expect("create");
        phantom.lock().expect("hold");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(phantom);
        });
        // Longer than `SETTLE`: a loaded machine may start or wake the releaser late.
        assert_eq!(held_lock(&dir, std::time::Duration::from_secs(10), &|_| None), None, "free once the phantom is gone");
        releaser.join().expect("join");
        // A lock that is held stays a refusal after the wait.
        let holder = std::fs::File::create(&path).expect("open");
        holder.lock().expect("hold");
        assert_eq!(held_lock(&dir, std::time::Duration::ZERO, &|_| None), Some(path.clone()), "a listing doesn't wait");
        assert_eq!(held_lock(&dir, SETTLE, &|_| None), Some(path));
        drop(holder);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_avd_reads_the_image_not_its_path_outside_the_sdk_layout() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ident-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let avd_home = tmp.join("avd");
        let env = Env { sdk_root: Some(tmp.join("sdk")), avd_home: avd_home.clone() };
        let config = |name: &str| std::fs::read_to_string(avd_home.join(format!("{name}.avd/config.ini"))).expect("config");
        let pointer = |name: &str| std::fs::read_to_string(avd_home.join(format!("{name}.ini"))).expect("pointer");

        // An image outside system-images/<target>/<tag>/<abi>: source.properties names it.
        let img = tmp.join("builds/out/image");
        std::fs::create_dir_all(&img).expect("mkdir");
        std::fs::write(
            img.join("source.properties"),
            "SystemImage.Abi=arm64-v8a\nSystemImage.TagId=android-tv\nAndroidVersion.ApiLevel=34\n",
        )
        .expect("props");
        let sysdir = img.to_string_lossy().into_owned();
        env.create_avd(&env.new_avd_for_image("out", &sysdir)).expect("create");
        let cfg = parse_ini(&config("out"));
        assert_eq!(cfg.get("abi.type").map(String::as_str), Some("arm64-v8a"));
        assert_eq!(cfg.get("hw.cpu.arch").map(String::as_str), Some("arm64"));
        assert_eq!(cfg.get("tag.id").map(String::as_str), Some("android-tv"));
        assert_eq!(cfg.get("hw.dPad").map(String::as_str), Some("yes"), "the TV shape comes from the image's tag");
        assert!(pointer("out").contains("target=android-34"));

        // No source.properties: build.prop's ABI.
        let bp = tmp.join("elsewhere");
        std::fs::create_dir_all(&bp).expect("mkdir");
        std::fs::write(bp.join("build.prop"), "ro.product.cpu.abi=x86_64\nro.build.version.sdk=35\n").expect("build.prop");
        env.create_avd(&NewAvd::new("bp", &bp.to_string_lossy())).expect("create from build.prop");
        let cfg = parse_ini(&config("bp"));
        assert_eq!((cfg.get("abi.type").map(String::as_str), cfg.get("hw.cpu.arch").map(String::as_str)), (Some("x86_64"), Some("x86_64")));

        // Nothing names the ABI and the path isn't the SDK layout: refused, not "package".
        let bare = tmp.join("a/b/package");
        std::fs::create_dir_all(&bare).expect("mkdir");
        assert!(env.create_avd(&NewAvd::new("bare", &bare.to_string_lossy())).is_err());
        assert!(!avd_home.join("bare.avd").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_avd_takes_the_sdk_layout_path_when_the_image_is_absent() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ident-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: Some(tmp.join("sdk")), avd_home: tmp.join("avd") };
        env.create_avd(&NewAvd::new("p", "system-images/android-36/google_apis/arm64-v8a")).expect("create");
        let cfg = parse_ini(&std::fs::read_to_string(tmp.join("avd/p.avd/config.ini")).expect("config"));
        assert_eq!(cfg.get("abi.type").map(String::as_str), Some("arm64-v8a"));
        assert_eq!(cfg.get("hw.cpu.arch").map(String::as_str), Some("arm64"));
        assert_eq!(cfg.get("tag.id").map(String::as_str), Some("google_apis"));
        assert!(std::fs::read_to_string(tmp.join("avd/p.ini")).expect("pointer").contains("target=android-36"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_avd_names_an_in_layout_image_from_its_path_not_its_metadata() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ident-lay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: Some(tmp.join("sdk")), avd_home: tmp.join("avd") };
        let rel = "system-images/android-34-ext9/android-automotive/arm64-v8a";
        std::fs::create_dir_all(tmp.join("sdk").join(rel)).expect("mkdir");
        std::fs::write(
            tmp.join("sdk").join(rel).join("source.properties"),
            "SystemImage.Abi=arm64-v8a\nSystemImage.TagId=android-automotive,google_apis\nAndroidVersion.ApiLevel=34\nAndroidVersion.ExtensionLevel=9\nAndroidVersion.IsBaseSdk=false\n",
        )
        .expect("props");
        env.create_avd(&NewAvd::new("lay", rel)).expect("create");
        let cfg = parse_ini(&std::fs::read_to_string(tmp.join("avd/lay.avd/config.ini")).expect("config"));
        assert_eq!(cfg.get("tag.id").map(String::as_str), Some("android-automotive"));
        assert_eq!(cfg.get("tag.ids"), None);
        assert!(std::fs::read_to_string(tmp.join("avd/lay.ini")).expect("pointer").contains("target=android-34-ext9\n"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_avd_outside_the_layout_keeps_the_first_tag_the_list_and_the_extension() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ident-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: Some(tmp.join("sdk")), avd_home: tmp.join("avd") };
        let img = tmp.join("out/image");
        std::fs::create_dir_all(&img).expect("mkdir");
        std::fs::write(
            img.join("source.properties"),
            "SystemImage.Abi=x86_64\nSystemImage.TagId=android-automotive,google_apis\nAndroidVersion.ApiLevel=34\nAndroidVersion.ExtensionLevel=9\nAndroidVersion.IsBaseSdk=false\n",
        )
        .expect("props");
        env.create_avd(&NewAvd::new("ext", &img.to_string_lossy())).expect("create");
        let cfg = parse_ini(&std::fs::read_to_string(tmp.join("avd/ext.avd/config.ini")).expect("config"));
        assert_eq!(cfg.get("tag.id").map(String::as_str), Some("android-automotive"));
        assert_eq!(cfg.get("tag.ids").map(String::as_str), Some("android-automotive,google_apis"));
        assert!(std::fs::read_to_string(tmp.join("avd/ext.ini")).expect("pointer").contains("target=android-34-ext9\n"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_tools_look_in_the_runtime_dir_then_in_tmp() {
        let run_user = std::env::temp_dir();
        let dir = |pairs: &[(&str, &str)], run_user: &Path| linux_discovery_dir(&vars(pairs), run_user);
        let in_session = [("XDG_RUNTIME_DIR", "/run/user/1000"), ("USER", "u")];
        assert_eq!(dir(&in_session, &run_user), Some(PathBuf::from("/run/user/1000/avd/running")));
        assert_eq!(dir(&[("USER", "u")], &run_user), Some(run_user.join("avd/running")), "unset");
        assert_eq!(dir(&[("XDG_RUNTIME_DIR", ""), ("USER", "u")], &run_user), Some(run_user.join("avd/running")), "empty is unset");
        let none = Path::new("/nonexistent");
        assert_eq!(dir(&[("USER", "u")], none), Some(PathBuf::from("/tmp/android-u/avd/running")));
        assert_eq!(dir(&[], none), None);
    }

    #[test]
    fn windows_finds_the_sdk_and_avds_where_android_studio_puts_them() {
        let installed = |p: &Path| p == Path::new(r"C:\Users\u\AppData\Local").join("Android").join("Sdk");
        let v = vars(&[("USERPROFILE", r"C:\Users\u"), ("LOCALAPPDATA", r"C:\Users\u\AppData\Local")]);
        let env = Env::resolve(&v, Os::Windows, None, &installed, &SdkSetting::Unset);
        assert_eq!(env.sdk_root, Some(Path::new(r"C:\Users\u\AppData\Local").join("Android").join("Sdk")));
        assert_eq!(env.avd_home, Path::new(r"C:\Users\u").join(".android").join("avd"));

        // No LOCALAPPDATA: under the profile's AppData\Local, where it points by default.
        let v = vars(&[("USERPROFILE", r"C:\Users\u")]);
        let want = Path::new(r"C:\Users\u").join("AppData").join("Local").join("Android").join("Sdk");
        assert_eq!(default_sdk(&v, Path::new(r"C:\Users\u"), Os::Windows), want);
        // Not installed: no SDK, and HOME (unset here) is not what Windows reads.
        assert_eq!(Env::resolve(&v, Os::Windows, None, &|_| false, &SdkSetting::Unset).sdk_root, None);
        let git_bash = vars(&[("HOME", "/c/Users/u")]);
        assert_eq!(home_dir(&git_bash, Os::Windows), Some(PathBuf::from("/c/Users/u")), "HOME when USERPROFILE is unset");
        assert_eq!(home_dir(&vars(&[("USERPROFILE", "p"), ("HOME", "h")]), Os::Windows), Some(PathBuf::from("p")));
        assert_eq!(home_dir(&vars(&[("USERPROFILE", "p")]), Os::Unix), None, "unix reads HOME only");
    }

    /// #5612: simee's own variables win over the platform's.
    #[cfg(unix)]
    #[test]
    fn simees_variables_place_the_avds_and_the_sdk() {
        let platform = [("ANDROID_AVD_HOME", "/a"), ("ANDROID_HOME", "/s"), ("ANDROID_SDK_ROOT", "/s"), ("HOME", "/h")];
        let ours = [("SIMEE_AVD_DIR", "/ours/avd"), ("SIMEE_ANDROID_SDK_DIR", "/ours/sdk")];
        let all: Vec<_> = platform.into_iter().chain(ours).collect();
        let env = Env::resolve(&vars(&all), Os::Unix, None, &|_| true, &SdkSetting::Unset);
        assert_eq!((env.avd_home, env.sdk_root), ("/ours/avd".into(), Some("/ours/sdk".into())));
        // One that isn't there yet is where the SDK will be installed, not a reason to use another.
        let c = choice(&all, &["/s"]);
        assert_eq!((c.root, c.source), (Some("/ours/sdk".into()), SdkSource::Simee));
        assert!(c.warnings[0].contains("SIMEE_ANDROID_SDK_DIR is /ours/sdk"), "{:?}", c.warnings);
        let env = Env::resolve(&vars(&platform), Os::Unix, None, &|_| true, &SdkSetting::Unset);
        assert_eq!(env.avd_home, PathBuf::from("/a"));
    }

    #[test]
    fn avd_home_variables_win_over_the_profile_in_stock_order() {
        let base = [("USERPROFILE", r"C:\Users\u")];
        let with = |extra: &[(&str, &str)]| {
            let all: Vec<(&str, &str)> = base.iter().chain(extra).copied().collect();
            Env::resolve(&vars(&all), Os::Windows, None, &|_| false, &SdkSetting::Unset).avd_home
        };
        assert_eq!(with(&[("ANDROID_USER_HOME", r"D:\android")]), Path::new(r"D:\android").join("avd"));
        assert_eq!(with(&[("ANDROID_USER_HOME", r"D:\android"), ("ANDROID_EMULATOR_HOME", r"E:\emu")]), Path::new(r"E:\emu").join("avd"));
        assert_eq!(with(&[("ANDROID_EMULATOR_HOME", r"E:\emu"), ("ANDROID_AVD_HOME", r"F:\avds")]), PathBuf::from(r"F:\avds"));
        let env = Env::resolve(
            &vars(&[("ANDROID_SDK_ROOT", r"S:\sdk"), ("ANDROID_HOME", r"T:\sdk")]),
            Os::Windows,
            None,
            &|_| true,
            &SdkSetting::Unset,
        );
        assert_eq!(env.sdk_root, Some(PathBuf::from(r"T:\sdk")), "ANDROID_HOME (stock's preference), then ANDROID_SDK_ROOT");
    }

    fn choice(vars_: &[(&str, &str)], exist: &'static [&str]) -> SdkChoice {
        SdkChoice::resolve(&vars(vars_), Path::new("/home/u"), Os::Unix, &|p| exist.iter().any(|e| Path::new(e) == p), &SdkSetting::Unset)
    }

    fn with_setting(vars_: &[(&str, &str)], exist: &'static [&str], setting: &SdkSetting) -> SdkChoice {
        SdkChoice::resolve(&vars(vars_), Path::new("/home/u"), Os::Unix, &|p| exist.iter().any(|e| Path::new(e) == p), setting)
    }

    #[test]
    fn the_setting_comes_after_both_variables_and_before_the_standard_location() {
        let std_sdk = Path::new("/home/u").join(DEFAULT_SDK).display().to_string();
        let std_sdk: &'static str = Box::leak(std_sdk.into_boxed_str());
        let set = SdkSetting::Folder(PathBuf::from("/saved"));
        let exist: &'static [&str] = Box::leak(vec!["/saved", "/home-var", "/root-var", std_sdk].into_boxed_slice());
        let c = with_setting(&[("ANDROID_HOME", "/home-var"), ("ANDROID_SDK_ROOT", "/root-var")], exist, &set);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/home-var")), SdkSource::AndroidHome));
        let c = with_setting(&[("ANDROID_SDK_ROOT", "/root-var")], exist, &set);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/root-var")), SdkSource::AndroidSdkRoot));
        let c = with_setting(&[], exist, &set);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/saved")), SdkSource::Setting));
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        assert!(c.describe().contains("/saved") && c.describe().contains("setting"), "{}", c.describe());
        let c = with_setting(&[], exist, &SdkSetting::Unset);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new(std_sdk)), SdkSource::Default));
        // A variable still wins when it names a missing directory (the stock tools' rule; its warning says so).
        let c = with_setting(&[("ANDROID_HOME", "/gone")], exist, &set);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/gone")), SdkSource::AndroidHome));
        assert!(c.warnings.iter().any(|w| w.contains("ANDROID_HOME is /gone")), "{:?}", c.warnings);
    }

    #[test]
    fn a_saved_folder_that_is_gone_warns_and_falls_to_the_standard_location() {
        let std_sdk = Path::new("/home/u").join(DEFAULT_SDK).display().to_string();
        let std_sdk: &'static str = Box::leak(std_sdk.into_boxed_str());
        let exist: &'static [&str] = Box::leak(vec![std_sdk].into_boxed_slice());
        let c = with_setting(&[], exist, &SdkSetting::Folder(PathBuf::from("/saved")));
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new(std_sdk)), SdkSource::Default));
        assert!(c.warnings.iter().any(|w| w.contains("/saved") && w.contains("isn't a directory")), "{:?}", c.warnings);
        let c = with_setting(&[], &[], &SdkSetting::Folder(PathBuf::from("/saved")));
        assert_eq!((c.root, c.source), (None, SdkSource::None));
        assert_eq!(c.warnings.len(), 1);
    }

    #[test]
    fn an_unreadable_setting_is_a_warning_not_a_failure() {
        let c = with_setting(&[("ANDROID_HOME", "/sdk")], &["/sdk"], &SdkSetting::Unreadable("android-sdk.json: not valid JSON".into()));
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/sdk")), SdkSource::AndroidHome));
        assert!(c.warnings.is_empty(), "a variable chose: the setting wasn't consulted {:?}", c.warnings);
        let c = with_setting(&[], &[], &SdkSetting::Unreadable("android-sdk.json: not valid JSON".into()));
        assert_eq!(c.source, SdkSource::None);
        assert!(c.warnings.iter().any(|w| w.contains("couldn't be read") && w.contains("not valid JSON")), "{:?}", c.warnings);
    }

    #[test]
    fn an_unset_sdk_says_nothing_chose_it() {
        let c = choice(&[], &[]);
        assert_eq!((c.root.clone(), c.source), (None, SdkSource::None));
        assert!(c.describe().contains("ANDROID_HOME and ANDROID_SDK_ROOT are unset"), "{}", c.describe());
        let msg = missing_image_message("pix", &["system-images/android-35/google_apis/arm64-v8a/"], &c, None);
        assert!(msg.contains("system-images/android-35/google_apis/arm64-v8a/") && msg.contains("unset"), "{msg}");
        assert!(msg.contains("`emu -provision 35 -tag google_apis -abi arm64-v8a`"), "{msg}");
    }

    #[test]
    fn a_wrong_sdk_is_named_with_its_variable_and_a_warning() {
        let c = choice(&[("ANDROID_HOME", "/nonexistent")], &[]);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/nonexistent")), SdkSource::AndroidHome));
        assert!(
            c.warnings.iter().any(|w| w.contains("ANDROID_HOME is /nonexistent") && w.contains("isn't a directory")),
            "{:?}",
            c.warnings
        );
        let msg =
            missing_image_message("pix", &["system-images/android-35/google_apis/arm64-v8a"], &c, Some(Path::new("/home/u/Android/Sdk")));
        assert!(msg.contains("from ANDROID_HOME") && msg.contains("/nonexistent"), "{msg}");
        assert!(msg.contains("`export ANDROID_HOME=/home/u/Android/Sdk`"), "{msg}");
    }

    #[test]
    fn both_variables_set_and_differing_say_which_won() {
        let c = choice(&[("ANDROID_SDK_ROOT", "/old"), ("ANDROID_HOME", "/new")], &["/old", "/new"]);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/new")), SdkSource::AndroidHome));
        assert!(
            c.warnings.iter().any(|w| w.contains("differ") && w.contains("/old") && w.contains("/new") && w.contains("ANDROID_HOME")),
            "{:?}",
            c.warnings
        );
        let same = choice(&[("ANDROID_SDK_ROOT", "/sdk"), ("ANDROID_HOME", "/sdk")], &["/sdk"]);
        assert!(same.warnings.is_empty(), "{:?}", same.warnings);
        let c = choice(&[("ANDROID_SDK_ROOT", "/old"), ("ANDROID_HOME", "/gone")], &["/old"]);
        assert_eq!((c.root.as_deref(), c.source), (Some(Path::new("/old")), SdkSource::AndroidSdkRoot));
        assert!(
            c.warnings.iter().any(|w| w.contains("ANDROID_HOME isn't a directory, so ANDROID_SDK_ROOT (/old) is used")),
            "{:?}",
            c.warnings
        );
    }

    #[test]
    fn a_missing_image_load_names_the_sysdir_root_and_command() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-missing-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (sdk, avd_home) = (tmp.join("sdk"), tmp.join("avd"));
        std::fs::create_dir_all(&sdk).expect("fixture");
        std::fs::create_dir_all(avd_home.join("p.avd")).expect("fixture");
        std::fs::write(avd_home.join("p.avd/config.ini"), "image.sysdir.1=system-images/android-34/google_apis/arm64-v8a/\n")
            .expect("fixture");
        std::fs::write(avd_home.join("p.ini"), format!("path={}\n", avd_home.join("p.avd").display())).expect("fixture");
        let env = Env { sdk_root: Some(sdk.clone()), avd_home };
        // The host's own SDK must not matter: judge against a standard location with no image.
        let config = cache::ini(&env.content_dir("p").expect("dir").join("config.ini")).expect("read").expect("config");
        let err = env.explain_missing_image_with("p", &config, Some(tmp.join("no-standard-sdk")));
        assert!(err.contains("system-images/android-34/google_apis/arm64-v8a/"), "{err}");
        assert!(err.contains(&sdk.display().to_string()), "{err}");
        assert!(err.contains("(given)") && !err.contains("default location"), "an explicit root isn't the default: {err}");
        assert!(err.contains("emu -provision 34 -tag google_apis -abi arm64-v8a"), "{err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn no_home_variable_falls_back_to_the_accounts_home_not_the_working_directory() {
        let env = Env::resolve(&vars(&[]), Os::Windows, Some(PathBuf::from(r"C:\Users\u")), &|_| false, &SdkSetting::Unset);
        assert_eq!(env.avd_home, Path::new(r"C:\Users\u").join(".android").join("avd"));
        let env = Env::resolve(&vars(&[]), Os::Unix, Some(PathBuf::from("/home/u")), &|_| false, &SdkSetting::Unset);
        assert_eq!(env.avd_home, Path::new("/home/u/.android/avd"));
        let mac_or_linux = Env::resolve(
            &vars(&[("HOME", "/home/u")]),
            Os::Unix,
            None,
            &|p| p == Path::new("/home/u").join(DEFAULT_SDK),
            &SdkSetting::Unset,
        );
        assert_eq!(mac_or_linux.sdk_root, Some(Path::new("/home/u").join(DEFAULT_SDK)));
    }

    #[test]
    fn stock_ports_come_from_args_then_listening_sockets() {
        let args = "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd lane -port 5750 -no-window";
        assert_eq!(ports_from_args(args), Some((5750, 5751)));
        assert_eq!(ports_from_args("qemu -avd lane -ports 5600,5601"), Some((5600, 5601)));
        assert_eq!(ports_from_args("qemu -avd lane -ports 5600,5700"), Some((5600, 5700)), "the adb port is the second value");
        assert_eq!(ports_from_args("qemu -avd lane -ports 5600"), None);
        assert_eq!(ports_from_args("qemu -avd lane -no-window"), None);
        // The AVD name must follow `-avd`, not merely appear.
        assert!(qemu_args_run_avd(args, "lane"));
        assert!(!qemu_args_run_avd("qemu -avd other -writable-system lane", "lane"));
        assert!(!qemu_args_run_avd("qemu -avd lane2 -no-window", "lane"));
        assert!(!qemu_args_run_avd("vim -avd lane", "lane"), "not a qemu");
        assert_eq!(console_port_from_listening_in(&[51686, 5555, 5554, 5555, 8080], None), Some(5554));
        assert_eq!(console_port_from_listening_in(&[5554], None), None, "an adb port must listen too");
    }

    #[test]
    fn the_configured_range_comes_from_the_variable_then_the_override() {
        use std::ffi::OsStr;
        let ovr = 5900..=5998;
        assert_eq!(configured_ports_from(None, None), Ok(None));
        assert_eq!(configured_ports_from(None, Some(&ovr)), Ok(Some(5900..=5998)));
        assert_eq!(configured_ports_from(Some(OsStr::new("5700-5798")), Some(&ovr)), Ok(Some(5700..=5798)), "the variable wins");
        assert!(configured_ports_from(Some(OsStr::new("nope")), Some(&ovr)).is_err(), "a bad variable is never the default");
    }

    #[test]
    fn a_configured_range_adds_to_the_stock_one_when_finding_a_console_port() {
        let range = 5700..=5798;
        assert_eq!(console_port_from_listening_in(&[5700, 5701], Some(&range)), Some(5700));
        assert_eq!(console_port_from_listening_in(&[5700, 5701], None), None, "outside the stock range");
        assert_eq!(console_port_from_listening_in(&[5700, 5701, 5554, 5555], Some(&range)), Some(5554));
    }

    #[test]
    fn a_port_range_parses_or_is_refused_with_a_message() {
        assert_eq!(parse_ports("5700-5798"), Ok(5700..=5798));
        assert_eq!(parse_ports(" 5700 - 5702 "), Ok(5700..=5702));
        assert_eq!(parse_ports("5700-5700"), Ok(5700..=5700));
        for bad in ["", "5700", "a-b", "5700-", "-5798", "5701-5798", "5798-5700", "5700-65535", "5700..5798"] {
            let e = parse_ports(bad).expect_err(bad);
            assert!(e.contains(PORTS_VAR) && e.contains("5700-5798"), "{bad}: {e}");
        }
        assert!(parse_ports("5701-5798").expect_err("odd").contains("even"));
    }

    #[test]
    fn stock_instances_are_read_from_lock_files_and_checked_for_life() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-stock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: None, avd_home: tmp.clone() };
        let me = std::process::id();
        // Fixtures as stock writes them: the PID, then a NUL, in `hardware-qemu.ini.lock`.
        for (name, lock) in [
            ("live", Some(format!("{me}\0"))),
            ("noport", Some(format!("{me}\0"))),
            ("dead", Some("999999999\0".to_owned())),
            ("reused", Some(format!("{me}\0"))),
            ("idle", None),
            ("simee", Some(format!("{me}\0"))),
        ] {
            let dir = tmp.join(format!("{name}.avd"));
            std::fs::create_dir_all(&dir).expect("avd dir");
            std::fs::write(tmp.join(format!("{name}.ini")), format!("path={}\n", dir.display())).expect("pointer");
            if let Some(lock) = lock {
                std::fs::write(dir.join("hardware-qemu.ini.lock"), lock).expect("lock");
            }
        }
        let args = |_pid: i32| Some("/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd X -port 5750".to_owned());
        let probe = Probe { args: &|pid| args(pid).map(|a| a.replace(" X ", " live ")), listening: &|_| vec![], pids: &Vec::new };
        let skip = [Running { pid: 1, avd_name: "simee".into(), console_port: 5600, adb_port: 5601, avd_dir: None, simee: true }];
        let found = env.stock_instances_among_with(&env.list_avds(), &skip, &probe);
        let names: Vec<&str> = found.iter().map(|r| r.avd_name.as_str()).collect();
        // `noport`/`reused` lack `-avd <their name>` in the fixture args; `dead` has no process;
        // `idle` has no lock; `simee` is already listed by its advertisement.
        assert_eq!(names, ["live"]);
        let r = &found[0];
        assert_eq!((r.console_port, r.adb_port, r.pid, r.simee, r.emulator()), (5750, 5751, me as i32, false, "stock"));
        assert_eq!(r.serial(), "emulator-5750");
        // Started without `-port`: the listening sockets say.
        let probe = Probe {
            args: &|_| Some("qemu-system-aarch64-headless -avd noport -no-window".to_owned()),
            listening: &|_| vec![5557, 5556, 51686],
            pids: &Vec::new,
        };
        let found = env.stock_instances_among_with(&env.list_avds(), &skip, &probe);
        let noport = found.iter().find(|r| r.avd_name == "noport").expect("noport");
        assert_eq!(noport.console_port, 5556);
        // A PID that now belongs to another program is not an emulator.
        let probe = Probe { args: &|_| Some("/usr/bin/vim notes.txt".to_owned()), listening: &|_| vec![], pids: &Vec::new };
        assert!(env.stock_instances_among_with(&env.list_avds(), &skip, &probe).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// `pid_<pid>.ini` as stock emulator 37.2.13 wrote it with `-grpc 8760` (#927).
    fn stock_37_advertisement(avd: &str, avd_dir: &Path, port: u16) -> String {
        format!(
            "emulator.build=16740729\navd.id={avd}\nemulator.version=37.2.13.0\nport.serial={port}\n\
             launcher.dir=/sdk/emulator\nport.adb={}\navd.name={avd}\navd.dir={}\n\
             cmdline=\"/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless\" \"-avd\" \"{avd}\" \"-port\" \"{port}\" \
             \"-no-window\" \"-grpc\" \"8760\"\ngrpc.port=8760\ngrpc.allowlist=/sdk/emulator/lib/emulator_access.json\n",
            port + 1,
            avd_dir.display()
        )
    }

    #[test]
    fn a_stock_37_advertisement_finds_its_emulator_and_a_36_layout_still_reads_the_lock() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ad37-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: None, avd_home: tmp.join("avd") };
        let running = tmp.join("running");
        std::fs::create_dir_all(&running).expect("running dir");
        let me = std::process::id() as i32;
        let dir = |name: &str| {
            let d = tmp.join("avd").join(format!("{name}.avd"));
            std::fs::create_dir_all(&d).expect("avd dir");
            std::fs::write(tmp.join("avd").join(format!("{name}.ini")), format!("path={}\n", d.display())).expect("pointer");
            std::fs::write(d.join("multiinstance.lock"), b"").expect("multiinstance");
            d
        };
        let new = dir("new");
        // 37 layout: the advertisement, no PID lock (a `-read-only` run), and a qemu started
        // without `-port` that listens on nothing yet: only the advertisement gives the ports.
        std::fs::write(running.join(format!("pid_{me}.ini")), stock_37_advertisement("new", &new, 5760)).expect("ad");
        let advertised = running_instances_in(&running);
        assert_eq!(advertised.len(), 1);
        assert!(!advertised[0].simee, "no emulator=simee: stock");
        let qemu = |avd: &'static str| move |_pid: i32| Some(format!("qemu-system-aarch64-headless -avd {avd} -no-window -grpc 8760"));
        let none = Probe { args: &qemu("new"), listening: &|_| vec![], pids: &Vec::new };
        let found = env.stock_instances_among_with(&["new".to_owned()], &advertised, &none);
        assert_eq!(found.len(), 1);
        let r = &found[0];
        assert_eq!((r.pid, r.console_port, r.adb_port, r.simee), (me, 5760, 5761, false));
        assert_eq!(r.avd_dir.as_deref(), Some(new.as_path()));

        // The advertised PID now runs something else: it isn't listed, and nothing else runs it.
        let vim = Probe { args: &|_| Some("/usr/bin/vim notes".to_owned()), listening: &|_| vec![], pids: &Vec::new };
        assert!(env.stock_instances_among_with(&["new".to_owned()], &advertised, &vim).is_empty());

        // 36 layout: no advertisement, only the PID lock.
        let old = dir("old");
        std::fs::write(old.join("hardware-qemu.ini.lock"), format!("{me}\0")).expect("pid lock");
        let lock = Probe { args: &|_| Some("qemu-system-aarch64 -avd old -port 5770".to_owned()), listening: &|_| vec![], pids: &Vec::new };
        let found = env.stock_instances_among_with(&["old".to_owned()], &[], &lock);
        assert_eq!(found.iter().map(|r| (r.avd_name.as_str(), r.console_port)).collect::<Vec<_>>(), [("old", 5770)]);

        // A stale advertisement (its PID gone) falls back to the AVD's live PID lock.
        let stale = Running { pid: 999_999_999, ..advertised[0].clone() };
        std::fs::write(new.join("hardware-qemu.ini.lock"), format!("{me}\0")).expect("pid lock");
        let lock = Probe { args: &|_| Some("qemu-system-aarch64 -avd new -port 5780".to_owned()), listening: &|_| vec![], pids: &Vec::new };
        let found = env.stock_instances_among_with(&["new".to_owned()], &[stale], &lock);
        assert_eq!(found.iter().map(|r| r.console_port).collect::<Vec<_>>(), [5780]);

        // A same-named AVD in another AVD home is not this one; no directory falls to the PID lock.
        let other = Running { avd_dir: Some(tmp.join("elsewhere/new.avd")), ..advertised[0].clone() };
        assert!(env.stock_instances_among_with(&["new".to_owned()], &[other], &none).is_empty());
        std::fs::remove_file(new.join("hardware-qemu.ini.lock")).expect("unlock");
        let bare = Running { avd_dir: None, ..advertised[0].clone() };
        assert!(env.stock_instances_among_with(&["new".to_owned()], &[bare], &none).is_empty());

        // An AVD simee's emu advertised is left to that advertisement.
        let simee = Running { simee: true, ..advertised[0].clone() };
        assert!(env.stock_instances_among_with(&["new".to_owned()], &[simee], &none).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_read_only_stock_instance_is_found_among_the_hosts_qemus() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: None, avd_home: tmp.clone() };
        // `ro` and `twin` run read-only (no PID lock); `stale` has a crashed writable run's lock
        // and a read-only run since; `idle` ran once and runs nothing; `fresh` never ran.
        for name in ["ro", "twin", "stale", "idle", "fresh"] {
            let dir = tmp.join(format!("{name}.avd"));
            std::fs::create_dir_all(&dir).expect("avd dir");
            std::fs::write(tmp.join(format!("{name}.ini")), format!("path={}\n", dir.display())).expect("pointer");
            if name != "fresh" {
                std::fs::write(dir.join("multiinstance.lock"), b"").expect("lock");
            }
        }
        std::fs::write(tmp.join("stale.avd/hardware-qemu.ini.lock"), b"999999999\0").expect("stale pid lock");
        let table = [
            // Two read-only runs of `ro`, the higher port first: the lower one is its instance.
            (4002, "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd ro -port 5558 -read-only"),
            (4001, "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd ro -port 5556 -read-only -no-window"),
            (4003, "/usr/bin/vim -avd ro"),
            (4005, "qemu-system-aarch64-headless -avd twin -no-window -read-only"),
            (4006, "qemu-system-aarch64-headless -avd stale -port 5570 -read-only"),
            (4007, "qemu-system-aarch64-headless -avd fresh -port 5572"),
        ];
        let probe = Probe {
            args: &|pid| table.iter().find(|(p, _)| *p == pid).map(|(_, a)| (*a).to_owned()),
            listening: &|pid| if pid == 4005 { vec![5563, 5562] } else { vec![] },
            pids: &|| table.iter().map(|(p, _)| *p).collect(),
        };
        let found = env.stock_instances_among_with(&env.list_avds(), &[], &probe);
        let mut got: Vec<(&str, i32, u16, u16)> = found.iter().map(|r| (r.avd_name.as_str(), r.pid, r.console_port, r.adb_port)).collect();
        got.sort();
        // `fresh` has never run (no `multiinstance.lock`); `idle` has no qemu; `vim` isn't one.
        assert_eq!(got, [("ro", 4001, 5556, 5557), ("stale", 4006, 5570, 5571), ("twin", 4005, 5562, 5563)]);
        assert!(found.iter().all(|r| !r.simee && r.emulator() == "stock"));
        // One AVD alone chooses the same instance as the whole listing.
        let one = env.stock_instances_among_with(&["ro".to_owned()], &[], &probe);
        assert_eq!(one.iter().map(|r| r.pid).collect::<Vec<_>>(), [4001]);
        // A live PID lock keeps the old path: the process table isn't scanned.
        std::fs::write(tmp.join("ro.avd/hardware-qemu.ini.lock"), format!("{}\0", std::process::id())).expect("pid lock");
        let probe = Probe {
            args: &|_| Some("qemu-system-aarch64 -avd ro -port 5600".to_owned()),
            listening: &|_| vec![],
            pids: &|| panic!("a PID lock names the process"),
        };
        let found = env.stock_instances_among_with(&["ro".to_owned()], &[], &probe);
        assert_eq!((found.len(), found[0].pid), (1, std::process::id() as i32));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn one_avd_is_probed_alone_and_ports_flags_give_the_adb_port() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = Env { sdk_root: None, avd_home: tmp.clone() };
        for name in ["a", "b"] {
            let dir = tmp.join(format!("{name}.avd"));
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(tmp.join(format!("{name}.ini")), format!("path={}\n", dir.display())).expect("ini");
            std::fs::write(dir.join("hardware-qemu.ini.lock"), format!("{}\0", std::process::id())).expect("lock");
        }
        let asked = std::cell::Cell::new(0);
        let probe = Probe {
            args: &|_| {
                asked.set(asked.get() + 1);
                Some("qemu-system-aarch64 -avd a -ports 5600,5700".to_owned())
            },
            listening: &|_| panic!("ports are in the args: no lsof"),
            pids: &Vec::new,
        };
        let found = env.stock_instances_among_with(&["a".to_owned()], &[], &probe);
        assert_eq!(asked.get(), 1, "only the named AVD's process is asked about");
        assert_eq!((found[0].console_port, found[0].adb_port), (5600, 5700));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_uwb_port_is_serial_only_where_vendor_build_prop_names_uwb0() {
        let props = |t: &str| parse_ini(t);
        // android-canary-20261104's vendor-build.prop.
        assert!(uwb_serial_port(&props("ro.vendor.uwb.dev=/dev/uwb0\nro.vendor.build.id=CP2A\n")));
        // API 37 and older ship no vendor-build.prop: hvc2, a console port, as before.
        assert!(!uwb_serial_port(&BTreeMap::new()));
        assert!(!uwb_serial_port(&props("ro.vendor.build.id=BP4A\n")));
        assert!(!uwb_serial_port(&props("ro.vendor.uwb.dev=/dev/hvc2\n")));
    }

    #[test]
    fn an_init_script_says_which_device_the_uwb_service_opens() {
        // The API 37.2 watch's init.ranchu.rc.
        let rc = "on property:vendor.qemu.vport.uwb=*\n    symlink ${vendor.qemu.vport.uwb} /dev/uwb0\n    start vendor.uwb_hal\n\nservice vendor.uwb_hal /vendor/bin/hw/android.hardware.uwb-service /dev/uwb0\n    class hal\n";
        assert!(uwb_service_opens_uwb0(rc));
        assert!(!uwb_service_opens_uwb0(&rc.replace("uwb-service /dev/uwb0", "uwb-service /dev/hvc2")), "the link alone doesn't count");
        assert!(!uwb_service_opens_uwb0(&rc.replace("service vendor.uwb_hal", "# service vendor.uwb_hal")));
        assert!(!uwb_service_opens_uwb0(""));
    }

    #[test]
    fn car_images_are_found_from_build_prop() {
        let props = |text: &str| parse_ini(text);
        assert!(is_car_build(&props("ro.product.name=sdk_car_arm64\n")));
        assert!(is_car_build(&props("ro.product.system.name=gcar_emu_arm64\n")));
        assert!(is_car_build(&props("ro.build.flavor=sdk_car_md_arm64-userdebug\n")));
        assert!(!is_car_build(&props("ro.product.name=sdk_gphone64_arm64\nro.build.flavor=sdk_gphone64_arm64-userdebug\n")));
        assert!(!is_car_build(&BTreeMap::new()));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size_mb("2048"), Some(2048));
        assert_eq!(parse_size_mb("2G"), Some(2048));
        assert_eq!(parse_size_mb("10G"), Some(10240));
        assert_eq!(parse_size_mb("66MB"), Some(66));
        assert_eq!(parse_size_mb("512M"), Some(512));
        assert_eq!(parse_size_mb("bogus"), None);
        // Disk sizes: a plain number is bytes there (a 6 GB partition was read as 6 PB).
        assert_eq!(parse_disk_size("6442450944"), Some(6 << 30));
        assert_eq!(parse_disk_size("6g"), Some(6 << 30));
        assert_eq!(parse_disk_size("10G"), Some(10 << 30));
        assert_eq!(parse_disk_size("800MB"), Some(800 << 20));
        assert_eq!(parse_disk_size("66m"), Some(66 << 20));
        assert_eq!(parse_disk_size("512k"), Some(512 << 10));
        assert_eq!(parse_disk_size(""), None);
        assert_eq!(parse_disk_size("bogus"), None);
    }

    #[test]
    fn running_advertisements_parse() {
        let text = "port.serial=5554\nport.adb=5555\navd.name=pixel\navd.dir=/a/pixel.avd\nemulator=simee\n";
        let r = Running::parse("pid_42.ini", text).expect("parsed");
        assert_eq!((r.pid, r.avd_name.as_str(), r.console_port, r.adb_port, r.simee), (42, "pixel", 5554, 5555, true));
        assert_eq!(r.serial(), "emulator-5554");
        assert_eq!(r.avd_dir.as_deref(), Some(Path::new("/a/pixel.avd")));
        let stock = Running::parse("pid_7.ini", "port.serial=5556\navd.name=other\n").expect("stock");
        assert_eq!((stock.adb_port, stock.simee), (5557, false));
        assert_eq!(Running::parse("notes.txt", text), None);
        assert_eq!(Running::parse("pid_1.ini", "avd.name=x\n"), None);
        let me = Running { pid: std::process::id() as i32, ..r };
        assert!(me.alive());
    }

    // Unix mode bits decide what can be listed or searched.
    #[cfg(unix)]
    #[test]
    fn has_avd_stats_one_pointer_instead_of_listing_the_home() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("emu-avd-has-{}", std::process::id()));
        std::fs::create_dir_all(home.join("pixel.avd")).expect("mkdir");
        std::fs::write(home.join("pixel.ini"), "path.rel=avd/pixel.avd\n").expect("write");
        std::fs::create_dir_all(home.join("dir.ini")).expect("a directory, not a pointer");
        let env = Env { sdk_root: None, avd_home: home.clone() };
        let names = env.list_avds();
        assert_eq!(names, ["pixel"]);
        for name in ["pixel", "Pixel", "pix", "", "dir", "../avd/pixel", "pixel/", "/pixel", "C45634B5-6C9D-4C35-89BE-586942279DFA"] {
            assert_eq!(env.has_avd(name), names.iter().any(|n| n == name), "{name:?} as list_avds says");
        }
        // A home that can be searched but not read: a listing finds nothing, one stat still works.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o300)).expect("chmod");
        // Root (or a filesystem that ignores modes) can still list it: the permission isn't enforced.
        let enforced = std::fs::read_dir(&home).is_err();
        let unlisted = env.list_avds();
        let (found, not) = (env.has_avd("pixel"), env.has_avd("pix"));
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).expect("chmod back");
        if !enforced {
            println!("SKIPPED: has_avd without listing: mode 0300 does not block listing here (running as root?)");
            let _ = std::fs::remove_dir_all(&home);
            return;
        }
        assert!(unlisted.is_empty(), "the home can't be listed: {unlisted:?}");
        assert!(found, "found by its pointer alone");
        assert!(!not);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_listing_with_a_link_or_a_failed_read_is_not_cacheable() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-readavds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("home");
        let env = Env { sdk_root: None, avd_home: tmp.clone() };
        std::fs::write(tmp.join("a.ini"), "").expect("a");
        std::fs::create_dir(tmp.join("d.ini")).expect("a directory named like a pointer");
        assert_eq!(env.read_avds(), (vec!["a".to_owned()], true));
        // A link: its target coming or going doesn't touch the home's stamp.
        std::fs::write(tmp.join("target"), "").expect("target");
        std::os::unix::fs::symlink(tmp.join("target"), tmp.join("b.ini")).expect("link");
        assert_eq!(env.read_avds(), (vec!["a".to_owned(), "b".to_owned()], false));
        std::fs::remove_file(tmp.join("target")).expect("dangling");
        assert_eq!(env.read_avds(), (vec!["a".to_owned()], false), "a dangling link isn't an AVD");
        // A home that can't be read is no AVDs this time, not for good.
        let missing = Env { sdk_root: None, avd_home: tmp.join("missing") };
        assert_eq!(missing.read_avds(), (Vec::new(), false));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn loads_avd_from_dir() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-test-{}", std::process::id()));
        let avd_home = tmp.join("avd");
        let sdk = tmp.join("sdk");
        let sys = sdk.join("system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(avd_home.join("pixel.avd")).expect("mkdir");
        std::fs::create_dir_all(&sys).expect("mkdir");
        std::fs::write(sys.join("kernel-ranchu"), b"k").expect("write");
        std::fs::write(sys.join("source.properties"), "AndroidVersion.ApiLevel=36\n").expect("write");
        std::fs::write(
            avd_home.join("pixel.avd/config.ini"),
            "hw.cpu.ncore=4\nhw.ramSize=2G\nimage.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\nhw.lcd.width=1080\n",
        )
        .expect("write");
        std::fs::write(avd_home.join("pixel.ini"), format!("path={}\n", avd_home.join("pixel.avd").display())).expect("write");
        let env = Env { sdk_root: Some(sdk.clone()), avd_home };
        assert_eq!(env.list_avds(), vec!["pixel".to_string()]);
        let avd = env.load("pixel").expect("load");
        assert_eq!(avd.cpus(), 4);
        assert_eq!(avd.ram_bytes(), 2 << 30);
        let mut small = avd.clone();
        Arc::make_mut(&mut small.config).insert("hw.ramSize".into(), "512".into());
        assert_eq!(small.ram_bytes(), 1 << 30, "stock pads small devices by 512 MB");
        assert_eq!(avd.api_level(), Some(36));
        for (level, major) in [("36.1", Some(36)), ("37.0", Some(37)), ("37.2", Some(37)), ("CANARY", None), ("", None)] {
            std::fs::write(sys.join("source.properties"), format!("AndroidVersion.ApiLevel={level}\n")).expect("write");
            assert_eq!(avd.api_level(), major, "{level}");
        }
        std::fs::write(sys.join("source.properties"), "AndroidVersion.ApiLevel=36\n").expect("write");
        assert!(!avd.is_x86_64());
        assert_eq!(avd.vsync_hz(), 60, "stock's default refresh rate");
        let mut slow = avd.clone();
        Arc::make_mut(&mut slow.config).insert("hw.lcd.vsync".into(), "30".into());
        assert_eq!(slow.vsync_hz(), 30);
        for bad in ["0", "1000", "sixty"] {
            Arc::make_mut(&mut slow.config).insert("hw.lcd.vsync".into(), bad.into());
            assert_eq!(slow.vsync_hz(), 60, "{bad} falls back to 60");
        }
        let mut x86 = avd.clone();
        Arc::make_mut(&mut x86.config).insert("abi.type".into(), "x86_64".into());
        assert!(x86.is_x86_64(), "abi.type says so");
        Arc::make_mut(&mut x86.config).clear();
        x86.sysdir = sdk.join("system-images/android-36/default/x86_64");
        assert!(x86.is_x86_64(), "an AVD with neither key takes its image's ABI");
        assert!(env.load("nope").is_err());

        // A created AVD loads back with the requested hardware, and can't be created twice.
        let mut spec = NewAvd::new("small", "system-images/android-36/google_apis/arm64-v8a");
        spec.lcd = (480, 800, 240);
        env.create_avd(&spec).expect("create");
        let made = env.load("small").expect("load created");
        assert_eq!((made.lcd(), made.cpus(), made.ram_bytes()), ((480, 800, 240), 4, 2 << 30));
        assert!(env.create_avd(&spec).is_err());
        assert!(env.create_avd(&NewAvd::new("../evil", "a/b/c")).is_err());
        assert_eq!(made.profile().kind.form_factor, FormFactor::Phone);
        // No `fastboot.*` keys: emu has no snapshots and ignores them, and the stock emulator
        // keeps its own default (quick boot) on an AVD emu made, as on one avdmanager made.
        assert!(made.config.keys().all(|k| !k.starts_with("fastboot.")), "{:?}", made.config.keys().collect::<Vec<_>>());

        // Form factors come back from what was written: a foldable's hinge, a Wear image's tag.
        let fold = sim_core::form_factor::Kind::new(sim_core::platform::Platform::Android, FormFactor::Foldable).expect("fold").profile();
        env.create_avd(&NewAvd::for_profile("fold", "system-images/android-36/google_apis/arm64-v8a", &fold)).expect("create fold");
        let made = env.load("fold").expect("load fold");
        assert_eq!(made.lcd(), (2208, 1840, 420));
        let p = made.profile();
        assert_eq!((p.kind.form_factor, p.fold.map(|f| f.posture())), (FormFactor::Foldable, Some(sim_core::form_factor::Posture::Opened)));
        // The Pixel Fold's keys as avdmanager writes them, so stock folds it to its outer screen.
        assert_eq!((made.get("hw.device.name"), made.get("hw.sensor.hinge.type")), (Some("pixel_fold"), Some("1")));
        assert_eq!((made.get("hw.displayRegion.0.1.width"), made.get("hw.displayRegion.0.1.height")), (Some("1080"), Some("2092")));
        let duo = fold.clone().with_screen(2784, 1800, sim_core::form_factor::Density::Dpi(401));
        env.create_avd(&NewAvd::for_profile("duo", "system-images/android-36/google_apis/arm64-v8a", &duo)).expect("create duo");
        let duo = env.load("duo").expect("load duo");
        assert_eq!((duo.get("hw.device.name"), duo.get("hw.sensor.hinge.ranges")), (Some("surface_duo"), Some("0-360")));
        assert_eq!(duo.profile().kind.form_factor, FormFactor::Foldable);
        let wear_sys = sdk.join("system-images/android-34/android-wear/arm64-v8a");
        std::fs::create_dir_all(&wear_sys).expect("mkdir");
        std::fs::write(wear_sys.join("system.img"), b"s").expect("write");
        std::fs::write(wear_sys.join("source.properties"), "SystemImage.TagId=android-wear\n").expect("write");
        let mut watch = NewAvd::new("watch", "system-images/android-34/android-wear/arm64-v8a");
        watch.lcd = (454, 454, 320);
        env.create_avd(&watch).expect("create watch");
        let w = env.load("watch").expect("load watch").profile();
        assert_eq!((w.kind.sub_platform.as_str(), w.shape), ("wearos", sim_core::form_factor::Shape::Round));
        assert!(!env.load("watch").expect("load watch").is_car());

        // Automotive: build.prop decides; without one, the image tag does.
        let car_sys = sdk.join("system-images/android-34/android-automotive/arm64-v8a");
        std::fs::create_dir_all(&car_sys).expect("mkdir");
        std::fs::write(car_sys.join("system.img"), b"s").expect("write");
        std::fs::write(car_sys.join("source.properties"), "SystemImage.TagId=android-automotive\n").expect("write");
        env.create_avd(&NewAvd::new("car", "system-images/android-34/android-automotive/arm64-v8a")).expect("create car");
        let car = env.load("car").expect("load car");
        assert!(car.image_tags().contains("android-automotive"));
        assert!(car.is_car(), "from the tag");
        std::fs::write(car_sys.join("build.prop"), "ro.product.name=sdk_gphone64_arm64\n").expect("write");
        assert!(!car.is_car(), "build.prop wins");
        std::fs::write(car_sys.join("build.prop"), "# begin build properties\nro.build.flavor=sdk_car_arm64-userdebug\n").expect("write");
        assert!(car.is_car());
        // The UWB port: a console unless the image's vendor-build.prop names /dev/uwb0.
        assert!(!car.uwb_serial_port(), "no vendor-build.prop");
        std::fs::write(car_sys.join("vendor-build.prop"), "ro.vendor.uwb.dev=/dev/uwb0\n").expect("write");
        assert!(car.uwb_serial_port());

        // Android XR: the headset's screen, 4 GiB and landscape; glasses get theirs and 2 GiB.
        let xr_sys = sdk.join("system-images/android-34/google-xr/arm64-v8a");
        std::fs::create_dir_all(&xr_sys).expect("mkdir");
        std::fs::write(xr_sys.join("system.img"), b"s").expect("write");
        let xr = sim_core::form_factor::Kind::new(sim_core::platform::Platform::Android, FormFactor::Vision).expect("Android XR");
        let spec = NewAvd::for_profile("headset", "system-images/android-34/google-xr/arm64-v8a", &xr.profile());
        assert_eq!((spec.lcd, spec.ram_mb), ((2560, 2558, 240), 4096));
        env.create_avd(&spec).expect("create headset");
        let made = env.load("headset").expect("load headset");
        assert_eq!((made.get("hw.initialOrientation"), made.ram_bytes()), (Some("landscape"), 4 << 30));
        assert_eq!(made.profile().kind.label(), "Android XR · Vision");
        let glasses = NewAvd::for_profile("glasses", "system-images/android-36/ai-glasses/arm64-v8a", &xr.image_profile("ai-glasses"));
        assert_eq!((glasses.lcd, glasses.ram_mb), ((450, 450, 160), 2048));
        assert_eq!(made.touchpad(), None);
        assert!(!made.stylus(), "no stylus device unless hw.stylus asks for one");
        let glasses_sys = sdk.join("system-images/android-36/ai-glasses/arm64-v8a");
        std::fs::create_dir_all(&glasses_sys).expect("mkdir");
        std::fs::write(glasses_sys.join("system.img"), b"s").expect("write");
        env.create_avd(&glasses).expect("create glasses");
        assert_eq!(env.load("glasses").expect("load glasses").touchpad(), Some((1542, 297)), "the temple touchpad");
        assert_eq!(made.image_feature("VirtioDualModeMouse"), None, "no advancedFeatures.ini");
        let launched = made.clone().with_features([("VirtioDualModeMouse".to_owned(), true), ("GuestAngle".to_owned(), false)]);
        assert_eq!((launched.image_feature("VirtioDualModeMouse"), launched.image_feature("GuestAngle")), (Some(true), Some(false)));
        assert_eq!((launched.feature_override("GuestAngle"), made.feature_override("GuestAngle")), (Some(false), None));
        assert_eq!(launched.image_feature("VirtioSndCard"), None, "left to the image");
        std::fs::write(xr_sys.join("advancedFeatures.ini"), "GuestAngle = on\nVirtioDualModeMouse = on\nXrModeUI=off\n").expect("write");
        assert_eq!(
            ["VirtioDualModeMouse", "XrModeUI", "VirtioMouse"].map(|f| made.image_feature(f)),
            [Some(true), Some(false), Some(false)]
        );
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn a_chosen_screen_is_recorded_and_survives_a_load() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-chosen-{}", std::process::id()));
        let sdk = tmp.join("sdk");
        let sys = "system-images/android-36/default/x86_64";
        std::fs::create_dir_all(sdk.join(sys)).expect("mkdir");
        std::fs::write(sdk.join(sys).join("kernel-ranchu"), b"k").expect("write");
        let env = Env { sdk_root: Some(sdk), avd_home: tmp.join("avd") };
        env.create_avd(&NewAvd::for_image("plain", sys)).expect("create plain");
        env.create_avd(&NewAvd::for_image("chosen", sys).with_lcd((720, 1280, 320))).expect("create chosen");
        let (plain, chosen) = (env.load("plain").expect("plain"), env.load("chosen").expect("chosen"));
        assert_eq!((plain.lcd(), chosen.lcd()), ((720, 1280, 320), (720, 1280, 320)));
        assert!(!plain.lcd_chosen(), "no -lcd: nothing recorded");
        assert!(chosen.lcd_chosen());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn software_lite_is_a_smaller_screen_at_30_hz_and_nothing_else() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-lite-{}", std::process::id()));
        let sdk = tmp.join("sdk");
        let sys = "system-images/android-36/default/x86_64";
        std::fs::create_dir_all(sdk.join(sys)).expect("mkdir");
        std::fs::write(sdk.join(sys).join("kernel-ranchu"), b"k").expect("write");
        let env = Env { sdk_root: Some(sdk), avd_home: tmp.join("avd") };
        let plain = NewAvd::for_image("plain", sys);
        env.create_avd(&plain).expect("create plain");
        env.create_avd(&NewAvd::for_image("lite", sys).with_profile("software-lite").expect("phone image")).expect("create lite");
        let (plain, lite) = (env.load("plain").expect("plain"), env.load("lite").expect("lite"));
        assert_eq!((plain.lcd(), plain.vsync_hz()), ((720, 1280, 320), 60), "the default profile is unchanged");
        assert_eq!((lite.lcd(), lite.vsync_hz()), ((540, 960, 240), 30));
        let text = std::fs::read_to_string(lite.dir.join("config.ini")).expect("config");
        assert_eq!(text.lines().filter(|l| l.starts_with("hw.lcd.vsync=")).count(), 1, "one vsync line: {text}");
        assert!(text.contains("hw.lcd.vsync=30\n"));
        // Nothing but the screen and the refresh rate differs from a plain phone AVD.
        let keys = |a: &Avd| {
            let mut kv: Vec<(String, String)> = a.config.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            kv.retain(|(k, _)| !k.starts_with("hw.lcd.") && !k.starts_with("AvdId") && !k.starts_with("avd.ini"));
            kv
        };
        assert_eq!(keys(&plain), keys(&lite), "RAM, vCPUs and the rest stay as they were");
        assert_eq!((lite.cpus(), lite.ram_bytes()), (4, 2 << 30));
        // The settled user data depends on the screen, not the refresh rate: lite gets its own golden.
        let shape = |a: &Avd| golden::SHAPE_KEYS.map(|k| a.get(k).map(str::to_owned));
        assert_ne!(shape(&plain), shape(&lite));
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn a_profile_is_checked_against_the_tag_alone() {
        assert!(check_profile("software-lite", "default").is_ok());
        assert!(check_profile("software-lite", "google_apis_playstore").is_ok());
        let err = check_profile("software-lite", "android-tv").expect_err("tv").to_string();
        assert!(err.contains("android-tv") && err.contains("software-lite"), "{err}");
        assert!(check_profile("fast", "default").expect_err("unknown").to_string().contains("software-lite"));
    }

    #[test]
    fn software_lite_replaces_a_vsync_and_refuses_other_form_factors() {
        let mut spec = NewAvd::for_image("x", "system-images/android-36/google_apis/x86_64");
        spec.extra.push(("hw.lcd.vsync".into(), "120".into()));
        let spec = spec.with_profile("software-lite").expect("phone");
        assert_eq!(
            spec.extra.iter().filter(|(k, _)| k == "hw.lcd.vsync").collect::<Vec<_>>(),
            [&("hw.lcd.vsync".to_string(), "30".to_string())]
        );
        assert_eq!(spec.lcd, SOFTWARE_LITE_LCD);
        for tag in ["android-wear", "android-tv", "android-automotive"] {
            let err =
                NewAvd::for_image("x", &format!("system-images/android-34/{tag}/x86_64")).with_profile("software-lite").expect_err(tag);
            assert!(err.to_string().contains(tag) && err.to_string().contains("software-lite"), "{err}");
        }
        let err = NewAvd::for_image("x", "system-images/android-36/default/x86_64").with_profile("fast").expect_err("unknown");
        assert!(err.to_string().contains("software-lite"), "the error lists the profiles: {err}");
    }

    #[test]
    fn a_display_name_is_set_without_touching_the_id_or_the_layout() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-display-{}", std::process::id()));
        let sdk = tmp.join("sdk");
        let sys = sdk.join("system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sys).expect("mkdir");
        std::fs::write(sys.join("kernel-ranchu"), b"k").expect("write");
        let env = Env { sdk_root: Some(sdk), avd_home: tmp.join("avd") };
        env.create_avd(&NewAvd::new("pixel", "system-images/android-36/google_apis/arm64-v8a")).expect("create");
        assert_eq!(env.set_display_name("pixel", "Work phone").expect("set"), "pixel");
        let avd = env.load("pixel").expect("load");
        assert_eq!((avd.get("AvdId"), avd.get("avd.ini.displayname")), (Some("pixel"), Some("Work phone")));
        assert_eq!(env.set_display_name("pixel", "Home").expect("again"), "Work phone");
        // A config without the line gets one.
        let cfg = env.content_dir("pixel").expect("dir").join("config.ini");
        let text: String = std::fs::read_to_string(&cfg)
            .expect("read")
            .lines()
            .filter(|l| !l.starts_with("avd.ini.displayname"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&cfg, text).expect("write");
        assert_eq!(env.set_display_name("pixel", "Back").expect("added"), "pixel");
        assert_eq!(env.load("pixel").expect("load").get("avd.ini.displayname"), Some("Back"));
        assert!(env.set_display_name("pixel", "a\nb").is_err() && env.set_display_name("pixel", "").is_err());
        for bad in ["a\u{200b}b", "a\u{202e}b", "a\u{2028}b"] {
            assert!(env.set_display_name("pixel", bad).is_err(), "{bad:?}");
        }
        // A CRLF config stays CRLF, line for line.
        let crlf = std::fs::read_to_string(&cfg).expect("read").lines().map(|l| format!("{l}\r\n")).collect::<String>();
        std::fs::write(&cfg, &crlf).expect("write");
        env.set_display_name("pixel", "Crlf").expect("crlf");
        let after = std::fs::read_to_string(&cfg).expect("read");
        assert!(after.contains("avd.ini.displayname=Crlf\r\n"), "{after:?}");
        assert!(after.lines().count() == after.matches("\r\n").count() && !after.replace("\r\n", "").contains('\n'), "{after:?}");
        // No temporary file is left next to it.
        let strays = std::fs::read_dir(cfg.parent().expect("dir"))
            .expect("ls")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(strays, 0);
        assert!(env.avd_home.join("pixel.ini").is_file() && env.avd_home.join("pixel.avd").is_dir());
        std::fs::remove_dir_all(tmp).ok();
    }

    #[test]
    fn clones_copy_the_goldens_simee_disks_and_nothing_else() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-clone-{}", std::process::id()));
        let sdk = tmp.join("sdk");
        let sys = sdk.join("system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sys).expect("mkdir");
        std::fs::write(sys.join("kernel-ranchu"), b"k").expect("write");
        let env = Env { sdk_root: Some(sdk), avd_home: tmp.join("avd") };
        let mut spec = NewAvd::new("golden", "system-images/android-36/google_apis/arm64-v8a");
        spec.lcd = (480, 800, 240);
        spec.boot_props = vec![("qemu.hw.mainkeys".into(), "1".into())];
        let gdir = env.create_avd(&spec).expect("create golden");
        assert!(env.clone_avd("golden", "c1").is_err(), "a golden that never booted under simee has no user data");
        assert!(!env.avd_home.join("c1.avd").exists() && !env.avd_home.join("c1.ini").exists(), "nothing left behind");

        std::fs::create_dir_all(state_dir(&gdir)).expect("mkdir");
        for (f, body) in [("userdata.img", "data"), ("cache.img", "cache"), ("encryptionkey.img", "key"), ("console.log", "log")] {
            std::fs::write(state_dir(&gdir).join(f), body).expect("write");
        }
        std::fs::write(gdir.join("userdata-qemu.img.qcow2"), b"stock").expect("stock overlay");
        let cdir = env.clone_avd("golden", "c1").expect("clone");
        let c = env.load("c1").expect("load clone");
        assert_eq!((c.lcd(), c.get("AvdId"), c.get("avd.ini.displayname")), ((480, 800, 240), Some("c1"), Some("c1")));
        assert_eq!(c.boot_properties(), vec![("qemu.hw.mainkeys".to_string(), "1".to_string())]);
        for (f, body) in [("userdata.img", "data"), ("cache.img", "cache"), ("encryptionkey.img", "key")] {
            assert_eq!(std::fs::read_to_string(state_dir(&cdir).join(f)).expect("cloned"), body);
        }
        assert!(!state_dir(&cdir).join("console.log").exists() && !cdir.join("userdata-qemu.img.qcow2").exists(), "only the disks");
        // Copy-on-write: the clone's writes don't reach the golden.
        std::fs::write(state_dir(&cdir).join("userdata.img"), "changed").expect("write");
        assert_eq!(std::fs::read_to_string(state_dir(&gdir).join("userdata.img")).expect("golden"), "data");
        assert!(env.clone_avd("golden", "c1").is_err(), "names are unique");

        // A running golden (its instance lock held) is refused, and so is deleting a running clone.
        let held = std::fs::File::create(state_dir(&gdir).join("instance.lock")).expect("lock");
        held.lock().expect("lock");
        assert!(env.clone_avd("golden", "c2").expect_err("running").to_string().contains("running"));
        assert!(!env.avd_home.join("c2.avd").exists());
        drop(held);
        let held = std::fs::File::create(state_dir(&cdir).join("instance.lock")).expect("lock");
        held.lock().expect("lock");
        assert!(env.delete_avd("c1").is_err());
        drop(held);
        env.delete_avd("c1").expect("delete");
        assert!(!cdir.exists() && !env.avd_home.join("c1.ini").exists());
        assert!(env.delete_avd("c1").is_err(), "already gone");
        assert!(state_dir(&gdir).join("userdata.img").is_file(), "the golden is untouched");
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn delete_avd_follows_the_pointer_and_refuses_running_ones() {
        let tmp = std::env::temp_dir().join(format!("emu-avd-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let sdk = tmp.join("sdk");
        let sys = sdk.join("system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&sys).expect("mkdir");
        std::fs::write(sys.join("kernel-ranchu"), b"k").expect("write");
        let env = Env { sdk_root: Some(sdk), avd_home: tmp.join("avd") };
        let running = tmp.join("running");
        std::fs::create_dir_all(&running).expect("mkdir");
        let make = |name: &str| env.create_avd(&NewAvd::new(name, "system-images/android-36/google_apis/arm64-v8a")).expect("create");

        // Names are validated as create_avd does: nothing outside the AVD home is reached.
        std::fs::create_dir_all(tmp.join("outside.avd")).expect("mkdir");
        std::fs::write(tmp.join("outside.avd/config.ini"), "").expect("write");
        std::fs::write(tmp.join("outside.ini"), "path=x\n").expect("write");
        for bad in ["../outside", "a/b", "..", ""] {
            assert!(env.delete_avd_in(bad, Some(&running)).expect_err(bad).to_string().contains("invalid AVD name"), "{bad}");
        }
        assert!(tmp.join("outside.avd/config.ini").is_file() && tmp.join("outside.ini").is_file());

        // The pointer's path= is where the AVD lives: that directory goes, and the pointer.
        let moved = make("moved");
        let elsewhere = tmp.join("store/moved.avd");
        std::fs::create_dir_all(tmp.join("store")).expect("mkdir");
        std::fs::rename(&moved, &elsewhere).expect("move");
        std::fs::write(env.avd_home.join("moved.ini"), format!("path={}\n", elsewhere.display())).expect("pointer");
        std::fs::create_dir_all(env.avd_home.join("moved.avd")).expect("decoy");
        env.delete_avd_in("moved", Some(&running)).expect("delete");
        assert!(!elsewhere.exists() && !env.avd_home.join("moved.ini").exists());
        assert!(env.avd_home.join("moved.avd").is_dir(), "only the directory the pointer names");

        // A held stock lock refuses (multiinstance.lock is a file lock), and so does a live PID
        // in hardware-qemu.ini.lock; a stale PID doesn't.
        let dir = make("stock");
        let held = std::fs::File::create(dir.join("multiinstance.lock")).expect("lock");
        held.lock().expect("lock");
        assert!(env.delete_avd_in("stock", Some(&running)).expect_err("held").to_string().contains("multiinstance.lock"));
        drop(held);
        std::fs::write(dir.join("hardware-qemu.ini.lock"), format!("{}\0", std::process::id())).expect("pid lock");
        let live = env.delete_avd_with("stock", Some(&running), &|_| Some("qemu-system-aarch64 @stock".into()));
        assert!(live.expect_err("live pid").to_string().contains("hardware-qemu.ini.lock"));
        std::fs::write(dir.join("hardware-qemu.ini.lock"), b"999999999\0").expect("stale pid lock");
        // An advertised instance of it (stock writes the same running file) refuses too.
        std::fs::write(running.join(format!("pid_{}.ini", std::process::id())), "port.serial=5600\navd.name=stock\n").expect("ad");
        let qemu = |_: i32| Some("qemu-system-aarch64 -avd stock -port 5600".to_owned());
        assert!(env.delete_avd_with("stock", Some(&running), &qemu).expect_err("advertised").to_string().contains("emulator-5600"));
        std::fs::remove_file(running.join(format!("pid_{}.ini", std::process::id()))).expect("rm ad");
        env.delete_avd_in("stock", Some(&running)).expect("stopped: deleted");
        assert!(!dir.exists() && !env.avd_home.join("stock.ini").exists());

        // A pointer naming a directory that isn't an AVD is not deleted.
        std::fs::create_dir_all(tmp.join("notavd")).expect("mkdir");
        std::fs::write(env.avd_home.join("odd.ini"), format!("path={}\n", tmp.join("notavd").display())).expect("pointer");
        assert!(env.delete_avd_in("odd", Some(&running)).is_err());
        assert!(tmp.join("notavd").is_dir());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn running_blocker_matches_the_directory_when_one_is_advertised() {
        let tmp = std::env::temp_dir().join(format!("simee-blocker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (running, here, there) = (tmp.join("running"), tmp.join("a/pixel.avd"), tmp.join("b/pixel.avd"));
        for d in [&running, &here, &there] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let ad = running.join(format!("pid_{}.ini", std::process::id()));
        std::fs::write(&ad, format!("port.serial=5600\navd.name=pixel\navd.dir={}\n", here.display())).expect("ad");
        let qemu = |_: i32| Some("qemu-system-aarch64 -avd pixel".to_owned());
        let blocker = |dir: &Path| running_blocker_with("pixel", dir, Some(&running), &qemu);
        assert!(matches!(blocker(&here), Some(Busy::Advertised(_))));
        assert!(blocker(&there).is_none(), "same name, another directory: not running");
        // Without a directory (stock's file) the name is all there is to go by.
        std::fs::write(&ad, "port.serial=5600\navd.name=pixel\n").expect("ad");
        assert!(matches!(blocker(&there), Some(Busy::Advertised(_))));
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn a_stale_stock_advertisement_blocks_nothing() {
        let tmp = std::env::temp_dir().join(format!("simee-blocker-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (running, dir) = (tmp.join("running"), tmp.join("a/pixel.avd"));
        for d in [&running, &dir] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let ad = running.join(format!("pid_{}.ini", std::process::id()));
        let stock = format!("port.serial=5600\navd.name=pixel\navd.dir={}\n", dir.display());
        std::fs::write(&ad, &stock).expect("ad");
        let blocked = |args: &dyn Fn(i32) -> Option<String>| running_blocker_with("pixel", &dir, Some(&running), args).is_some();
        assert!(blocked(&|_| Some("qemu-system-aarch64 -avd pixel -no-window".into())), "a live qemu for it");
        assert!(!blocked(&|_| Some("/usr/bin/vim pixel".into())), "a reused pid, not a qemu");
        assert!(!blocked(&|_| Some("qemu-system-aarch64 -avd pixel2".into())), "a qemu for another AVD");
        assert!(!blocked(&|_| Some("qemu-system-aarch64 -name pixel -avd".into())), "no exact -avd pair");
        assert!(!blocked(&|_| None), "the process has gone");
        // The same without a directory (stock 36's shape): the name is checked the same way.
        std::fs::write(&ad, "port.serial=5600\navd.name=pixel\n").expect("ad");
        assert!(!blocked(&|_| Some("/usr/bin/vim pixel".into())));
        // simee's own advertisement is removed by emu on exit: a live PID is enough.
        std::fs::write(&ad, format!("{stock}emulator=simee\n")).expect("ad");
        assert!(blocked(&|_| None));
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// #5617: a volume from another host, or a reboot after a power cut, brings PID files whose
    /// numbers belong to something else now.
    #[test]
    fn a_pid_lock_counts_unless_its_process_is_known_to_be_no_emulator() {
        let dir = std::env::temp_dir().join(format!("emu-avd-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let lock = dir.join("hardware-qemu.ini.lock");
        std::fs::write(&lock, format!("{}\0", std::process::id())).expect("lock");
        let held = |args: Option<&str>| held_lock(&dir, SETTLE, &|_| args.map(str::to_owned)).is_some();
        assert!(!held(Some("/usr/lib/systemd/systemd-logind")), "another program has the PID");
        for emulator in ["/sdk/emulator/qemu/linux-x86_64/qemu-system-x86_64 @phone", "/sdk/emulator/emulator -avd phone", "emu -avd phone"]
        {
            assert!(held(Some(emulator)), "{emulator}");
        }
        assert!(held(None), "a process the host says nothing about");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_advertisement_counts_only_while_its_own_process_runs() {
        let me = std::process::id();
        let name = format!("pid_{me}.ini");
        let live = |says: &str, now: Option<&str>| {
            let text = format!("port.serial=5554\navd.name=phone\nemulator=simee\n{says}");
            Running::parse_live_with(&name, &text, &|_| now.map(str::to_owned)).expect("parses").1
        };
        assert!(live("process.start=boot-a:100\n", Some("boot-a:100")));
        assert!(!live("process.start=boot-a:100\n", Some("boot-b:100")), "another boot or host");
        assert!(!live("process.start=boot-a:100\n", Some("boot-a:900")), "the PID was used again");
        assert!(live("", Some("boot-a:900")), "an older emu didn't say");
        assert!(live("process.start=boot-a:100\n", None), "this host can't tell");
        let ours = process_identity(i32::try_from(me).expect("pid"));
        assert_eq!(ours.is_some(), cfg!(target_os = "linux"));
        assert_eq!(ours, process_identity(i32::try_from(me).expect("pid")), "it stays the same");
    }

    #[test]
    fn a_process_start_is_read_past_a_name_with_spaces_and_parentheses() {
        let stat = "42 (a (b) c) S 1 42 42 0 -1 4194304 1 0 0 0 5 6 0 0 20 0 1 0 987654 1000 2 18446744073709551615";
        assert_eq!(start_ticks(stat), Some(987_654));
        assert_eq!(start_ticks("42 (cut"), None);
    }

    #[test]
    fn port_claims_are_seen_while_held() {
        let dir = std::env::temp_dir().join(format!("emu-avd-ports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(!port_claimed(&dir, 5600), "no lock file");
        let f = std::fs::File::create(dir.join("5600.lock")).expect("lock");
        assert!(!port_claimed(&dir, 5600), "a file nobody holds");
        f.lock().expect("lock");
        assert!(port_claimed(&dir, 5600));
        drop(f);
        assert!(!port_claimed(&dir, 5600), "released");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_system_image_dir_joined_with_backslashes_is_written_with_slashes() {
        let sysdir = "system-images/android-34/android-tv/arm64-v8a/";
        assert_eq!(NewAvd::new("x", r"system-images\android-34\android-tv\arm64-v8a/").sysdir, sysdir);
        assert_eq!(NewAvd::new("x", sysdir).sysdir, sysdir, "slashes are left alone");
        let tv = NewAvd::for_image("x", r"system-images\android-34\android-tv\arm64-v8a/");
        assert_eq!(tv.sysdir, sysdir);
        assert_ne!(tv.lcd, NewAvd::new("x", sysdir).lcd, "the tag was read through the backslashes: a TV, not a phone");
    }

    #[test]
    fn new_avds_take_their_image_form_factor() {
        let shape = |sysdir: &str| {
            let s = NewAvd::for_image("x", sysdir);
            (s.lcd, s.ram_mb, s.main_keys, s.dpad)
        };
        assert_eq!(shape("system-images/android-36/google_apis/arm64-v8a"), ((720, 1280, 320), 2048, false, false));
        assert_eq!(shape("system-images/android-34/android-wear/arm64-v8a/"), ((454, 454, 320), 512, true, false));
        assert_eq!(shape("system-images/android-34/android-tv/arm64-v8a"), ((1920, 1080, 320), 2048, true, true));
        assert_eq!(shape("system-images/android-34-ext9/android-automotive/arm64-v8a"), ((1024, 768, 160), 3686, false, false));
        assert_eq!(shape("system-images/android-34/google-xr/arm64-v8a"), ((2560, 2558, 240), 4096, false, false));
        assert_eq!(shape("system-images/android-36/ai-glasses/arm64-v8a"), ((450, 450, 160), 2048, false, false));
        let wear = NewAvd::for_image("w", "system-images/android-34/android-wear/arm64-v8a");
        assert_eq!(wear.boot_props, [("ro.emulator.circular".to_owned(), "true".to_owned())]);
        let get = |spec: &NewAvd, key: &str| spec.extra.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let headset = NewAvd::for_image("h", "system-images/android-34/google-xr/arm64-v8a");
        assert_eq!(get(&headset, "hw.trackBall").as_deref(), Some("yes"), "xr_headset_device navigates by trackball");
        let glasses = NewAvd::for_image("g", "system-images/android-36/ai-glasses/arm64-v8a");
        assert_eq!(get(&glasses, "hw.device.name").as_deref(), Some("ai_glasses_device"));
        assert_eq!((get(&glasses, "hw.touchpad0").as_deref(), get(&glasses, "hw.gps").as_deref()), (Some("yes"), Some("no")));
    }

    #[test]
    fn properties_parse_in_order() {
        let text = "# avdmanager\nro.emulator.circular = true\n\n  qemu.x=a=b\nnot a property\n=v\n";
        let expect = [("ro.emulator.circular", "true"), ("qemu.x", "a=b")].map(|(k, v)| (k.to_string(), v.to_string()));
        assert_eq!(parse_properties(text), expect);
    }

    /// Creates each form factor's AVD from its profile and loads it back.
    #[test]
    fn new_avds_get_their_form_factors_hardware() {
        use sim_core::form_factor::Kind;
        use sim_core::platform::Platform;
        let tmp = std::env::temp_dir().join(format!("emu-avd-kinds-{}", std::process::id()));
        let sdk = tmp.join("sdk");
        let env = Env { sdk_root: Some(sdk.clone()), avd_home: tmp.join("avd") };
        let image = |tag: &str, api: u32| {
            let rel = format!("system-images/android-{api}/{tag}/arm64-v8a");
            let dir = sdk.join(&rel);
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(dir.join("system.img"), b"s").expect("write");
            std::fs::write(dir.join("source.properties"), format!("AndroidVersion.ApiLevel={api}\n")).expect("write");
            rel
        };
        let create = |name: &str, form_factor: FormFactor, sysdir: &str| {
            let profile = Kind::new(Platform::Android, form_factor).expect("kind").profile();
            env.create_avd(&NewAvd::for_profile(name, sysdir, &profile)).expect("create");
            env.load(name).expect("load")
        };
        let hw =
            |avd: &Avd| ["hw.mainKeys", "hw.dPad", "hw.keyboard", "hw.trackBall"].map(|k| avd.get(k).unwrap_or("-").to_string()).join(" ");
        let phone_mask = 0x7ff | (1 << 17);

        let phone = create("phone", FormFactor::Phone, &image("google_apis", 36));
        assert_eq!(hw(&phone), "no no yes no");
        assert_eq!((phone.main_keys(), phone.circular(), phone.ram_bytes()), (false, false, 2 << 30));
        assert_eq!(phone.qemu_props().last(), Some(&("qemu.hw.mainkeys".to_string(), "0".to_string())), "a navigation bar");
        assert!(!phone.dir.join("boot.prop").exists());
        assert_eq!(phone.sensor_mask(), phone_mask);

        // Wear: 512 MB (booted as 1 GB), hardware keys, round, heart rate and wrist tilt.
        let watch = create("watch", FormFactor::Watch, &image("android-wear", 34));
        assert_eq!(hw(&watch), "yes no yes no");
        assert_eq!((watch.get("hw.ramSize"), watch.ram_bytes()), (Some("512"), 1 << 30));
        assert_eq!(watch.boot_properties(), [("ro.emulator.circular".to_string(), "true".to_string())]);
        assert!(watch.main_keys() && watch.circular());
        let props: Vec<String> = watch.qemu_props().iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(props, ["ro.emulator.circular=true", "qemu.sf.lcd_density=320", "qemu.hw.mainkeys=1"]);
        assert_eq!(watch.sensor_mask(), phone_mask | (1 << 14) | (1 << 16));
        std::fs::write(watch.sysdir.join("source.properties"), "AndroidVersion.ApiLevel=37.0\n").expect("write");
        assert_eq!(watch.sensor_mask(), phone_mask | (1 << 14) | (1 << 16), "a minor release (#5199)");
        assert_eq!(watch.get("hw.device.name"), Some("wearos_large_round"));

        // TV (the SDK's tv_1080p): no touch screen, light and GPS only, mains power.
        let tv = create("tv", FormFactor::Tv, &image("google-tv", 34));
        assert_eq!(hw(&tv), "yes yes yes no");
        assert_eq!((tv.profile().kind.form_factor, tv.ram_bytes(), tv.circular()), (FormFactor::Tv, 2 << 30, false));
        assert_eq!([tv.get("hw.device.name"), tv.get("hw.screen"), tv.get("hw.battery")], [Some("tv_1080p"), Some("no-touch"), Some("no")]);
        let sensors = |avd: &Avd| {
            let mask = avd.sensor_mask();
            sim_core::goldfish::SENSORS.iter().enumerate().filter(|(h, _)| mask & (1 << h) != 0).map(|(_, n)| *n).collect::<Vec<_>>()
        };
        let calibrated = |avd: &Avd| sensors(avd).into_iter().filter(|n| !n.ends_with("-uncalibrated")).collect::<Vec<_>>();
        assert_eq!(calibrated(&tv), ["temperature", "light", "humidity"], "no motion sensors");

        // Automotive (automotive_1024p_landscape): its 3686 MB, light and GPS, on-screen navigation.
        let car = create("car", FormFactor::Auto, &image("android-automotive", 34));
        assert_eq!(hw(&car), "no no yes no");
        assert_eq!((car.profile().kind.form_factor, car.ram_bytes()), (FormFactor::Auto, 3686 << 20));
        assert_eq!(calibrated(&car), ["light"]);
        assert_eq!(car.get("hw.gps"), Some("yes"));

        // Each key once: the device's values replace the phone defaults.
        let config = std::fs::read_to_string(car.dir.join("config.ini")).expect("config");
        assert_eq!(config.lines().filter(|l| l.starts_with("hw.mainKeys=")).count(), 1, "{config}");

        let fold = create("fold", FormFactor::Foldable, &image("google_apis", 36));
        assert_eq!(fold.sensor_mask(), phone_mask | (1 << 11), "the hinge reaches the HAL");
        assert_eq!(hw(&fold), "no no yes no");

        // An AVD without boot.prop falls back to the image's; `hw.mainKeys` defaults to yes.
        let mut bare = phone.clone();
        Arc::make_mut(&mut bare.config).remove("hw.mainKeys");
        assert!(bare.main_keys(), "stock's default");
        std::fs::write(bare.sysdir.join("boot.prop"), "ro.emulator.circular=1\n").expect("write");
        assert!(bare.circular());
        std::fs::write(bare.dir.join("boot.prop"), "ro.emulator.circular=no\n").expect("write");
        assert!(!bare.circular(), "the AVD's boot.prop wins");
        Arc::make_mut(&mut bare.config).insert("hw.lcd.circular".into(), "yes".into());
        assert!(bare.circular());
        let _ = std::fs::remove_dir_all(tmp);
    }
}

/// Whether a binary starting with `head` can run on `arch` (`std::env::consts::ARCH`): false only
/// for an ELF whose `e_machine` is a different architecture. Anything else (a script, Mach-O,
/// PE, an architecture this doesn't know) is assumed runnable.
pub fn elf_runs_on(head: &[u8], arch: &str) -> bool {
    if head.len() < 20 || head[..4] != *b"\x7fELF" {
        return true;
    }
    let raw = [head[18], head[19]];
    let machine = if head[5] == 2 { u16::from_be_bytes(raw) } else { u16::from_le_bytes(raw) };
    match arch {
        "x86_64" => machine == 62,
        "aarch64" => machine == 183,
        "x86" => machine == 3,
        "riscv64" => machine == 243,
        _ => true,
    }
}

#[cfg(test)]
mod elf_tests {
    use super::*;

    fn elf(machine: u16) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[..4].copy_from_slice(b"\x7fELF");
        h[4] = 2;
        h[5] = 1;
        h[18..20].copy_from_slice(&machine.to_le_bytes());
        h
    }

    #[test]
    fn elf_machine_must_match_the_host() {
        assert!(elf_runs_on(&elf(62), "x86_64"));
        assert!(!elf_runs_on(&elf(62), "aarch64"), "an x86_64 adb on arm64");
        assert!(elf_runs_on(&elf(183), "aarch64"));
        assert!(!elf_runs_on(&elf(183), "x86_64"));
        assert!(elf_runs_on(&elf(62), "s390x"), "unknown hosts are not second-guessed");
    }

    #[test]
    fn non_elf_files_are_assumed_runnable() {
        assert!(elf_runs_on(b"#!/bin/sh\necho fake adb\n", "aarch64"));
        assert!(elf_runs_on(&[0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "aarch64"));
        assert!(elf_runs_on(b"", "aarch64"));
    }

    #[cfg(unix)]
    #[test]
    fn sdk_adb_skips_a_foreign_elf() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("emu-avd-sdk-adb-{}", std::process::id()));
        let tools = dir.join("platform-tools");
        std::fs::create_dir_all(&tools).expect("fixture io");
        let env = Env { sdk_root: Some(dir.clone()), avd_home: dir.join("avd") };
        let write = |bytes: &[u8]| {
            std::fs::write(tools.join("adb"), bytes).expect("fixture io");
            std::fs::set_permissions(tools.join("adb"), std::fs::Permissions::from_mode(0o755)).expect("fixture io");
        };
        let foreign = if std::env::consts::ARCH == "x86_64" { 183 } else { 62 };
        write(&elf(foreign));
        assert_eq!(env.sdk_adb(), None, "a foreign ELF falls back to the PATH");
        write(b"#!/bin/sh\n");
        assert_eq!(env.sdk_adb(), Some(tools.join("adb")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
