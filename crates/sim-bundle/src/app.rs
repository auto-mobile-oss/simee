//! One app as a portable bundle (#174): its binary, data and preferences, without the rest of the
//! device it ran on. It is the device bundle's format (a manifest, content-addressed chunks, one
//! tar or a directory) with [`Manifest::app`] set and the parts a platform's app has:
//!
//! - Android: each part is a tar of the guest's own files, `parts/data.tar`, `parts/external.tar`,
//!   with owner ids and modes in its headers ([`apptar`](crate::apptar) is the gate every one
//!   passes, on the way out and on the way in), and the APK set as `parts/apk/<name>.apk`.
//! - iOS: the containers as the device lays them out, a file tree (`data/Containers/...`) with its
//!   directories, symlinks and modes in the manifest's tree, which [`app_ios`](crate::app_ios)
//!   puts into the destination's own containers.
//!
//! This module is the platform-neutral half: what to include, what the manifest records, and
//! what an import may take.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sim_core::platform::Platform;

use crate::{Captures, Contents, Device, Entry, Error, FORMAT, GuestIdentity, Identity, Manifest, Options, Result, Secret, Summary};

pub use crate::apptar::{Filtered, Listed, MAX_DROPPED, Policy, filter, link_stays_inside, list};

/// Top-level names an Android app's tar leaves out: the caches the app rebuilds, and the `lib`
/// link into the APK's directory (which an import must never write through).
pub const ANDROID_SKIP: &[&str] = &["cache", "code_cache", "lib"];

/// The most bytes one part holds: Android's parts cross adb in memory.
pub const MAX_PART_BYTES: u64 = 512 << 20;

/// What `include` accepts, in the order the messages list them.
pub const INCLUDE_NAMES: &[&str] = &["binary", "data", "prefs", "external", "keychain"];

/// What an app bundle's parts are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    /// The APK set, or the `.app`.
    Binary,
    /// The app's data directory or container, preferences and databases included.
    Data,
    /// Only the preferences (Android's `shared_prefs`, iOS's `Library/Preferences`).
    Prefs,
    /// Android's external app directory (`/sdcard/Android/data/<package>`).
    External,
    /// An iOS app group's container.
    Group,
}

/// How a part is stored in the bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// One tar file at the part's `path`.
    Tar,
    /// Files and directories in the manifest's tree, under the part's `path`.
    Tree,
    /// Files in a directory at the part's `path` (the APK set).
    Files,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub kind: PartKind,
    /// Where it is in the bundle.
    pub path: String,
    pub layout: Layout,
    /// What it is when the kind alone doesn't say (an iOS group's identifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub files: u64,
    pub bytes: u64,
}

/// Which app a bundle holds and what is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    /// The package name or bundle identifier.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub parts: Vec<Part>,
    /// How the export reached the files: `run-as`, `root`, `su` (Android) or `host files` (iOS).
    pub access: String,
    /// The app's uid where it was exported (Android): an import gives its files the destination's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
}

impl AppInfo {
    pub fn part(&self, kind: PartKind) -> Option<&Part> {
        self.parts.iter().find(|p| p.kind == kind)
    }
}

/// What an export puts in (`include`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Include {
    pub binary: bool,
    /// The whole data directory (which has the preferences).
    pub data: bool,
    /// The preferences alone: `data` already has them.
    pub prefs: bool,
    pub external: bool,
}

/// Why keychain items aren't an app part.
pub fn keychain_refusal(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => {
            "keychain items aren't per-app files: they are rows in the device's keychain database, which only a whole-device \
             `export` carries (its secrets inventory says so); an app export has none"
        }
        Platform::Android => {
            "an Android app has no keychain: its sign-in state is in its data directory (`data`), and the \
             device's accounts only come with a whole-device `export`"
        }
    }
}

impl Include {
    /// `items` (`binary`, `data`, `prefs`, `external`; `keychain` is refused), or the default,
    /// the binary and the data.
    pub fn parse(items: Option<&[String]>, platform: Platform) -> std::result::Result<Include, String> {
        let Some(items) = items else { return Ok(Include { binary: true, data: true, ..Include::default() }) };
        let mut inc = Include::default();
        for item in items {
            match item.as_str() {
                "binary" => inc.binary = true,
                "data" => inc.data = true,
                "prefs" => inc.prefs = true,
                "external" if platform == Platform::Android => inc.external = true,
                "external" => return Err("`external` is Android's (an external app directory); iOS has none".into()),
                "keychain" => return Err(keychain_refusal(platform).into()),
                other => return Err(format!("unknown part `{other}` in `include`: it takes {}", INCLUDE_NAMES.join(", "))),
            }
        }
        if !(inc.binary || inc.data || inc.prefs || inc.external) {
            return Err("`include` names nothing to export".into());
        }
        // The data directory has the preferences: one part, not two.
        inc.prefs &= !inc.data;
        Ok(inc)
    }
}

/// What a bundle may hold of a secret: each part that can hold sign-in state, and whether
/// leaving it out of `include` is how it stays out.
pub fn secrets(parts: &[Part]) -> Vec<Secret> {
    let what = |k: PartKind| match k {
        PartKind::Data | PartKind::Group => Some("the app's files: may hold sign-in tokens, sessions, cached accounts and personal data"),
        PartKind::Prefs => Some("the app's preferences: may hold sign-in tokens and account identifiers"),
        PartKind::External => Some("the app's external files: may hold downloads and personal data"),
        PartKind::Binary => None,
    };
    parts.iter().filter_map(|p| Some(Secret { item: p.path.clone(), what: what(p.kind)?.to_owned(), excludable: true })).collect()
}

/// What an app bundle's manifest says for `platform`: `info` and the secrets inventory over the
/// device's identity (what an import checks the destination against). The chunk fields, disks and
/// files are filled in by [`export`].
pub fn manifest(platform: Platform, device: Device, identity: Identity, info: AppInfo, dropped: Vec<String>, tree: Vec<Entry>) -> Manifest {
    Manifest {
        format: FORMAT,
        simee_version: env!("CARGO_PKG_VERSION").into(),
        platform,
        device,
        identity,
        captures: Captures { disks: false, ram: false },
        resume: crate::COLD_BOOT.into(),
        secrets: secrets(&info.parts),
        guest_identity: GuestIdentity { on_import: "app only".into(), identifiers: Vec::new() },
        dropped,
        chunk_size: 0,
        compression: String::new(),
        disks: Vec::new(),
        files: Vec::new(),
        tree,
        links: Vec::new(),
        app: Some(info),
    }
}

/// Writes the app bundle at `to` (a `.tar` file, else a new directory): `contents` are the parts'
/// files, each at the path its part names.
pub fn export(manifest: Manifest, contents: &Contents, to: &Path, opts: &Options) -> Result<(Manifest, Summary)> {
    let Some(info) = &manifest.app else { return Err(Error::Manifest("an app bundle's manifest has no `app`".into())) };
    for part in &info.parts {
        let have = contents.disks.iter().map(|d| &d.0).chain(contents.files.iter().map(|f| &f.0));
        let found = have.into_iter().any(|p| match part.layout {
            Layout::Files => p.strip_prefix(part.path.as_str()).is_some_and(|r| r.starts_with('/')),
            Layout::Tar | Layout::Tree => p == &part.path || p.starts_with(&format!("{}/", part.path)),
        });
        if !found && part.files > 0 {
            return Err(Error::Manifest(format!("the {:?} part names `{}`, which the bundle doesn't hold", part.kind, part.path)));
        }
    }
    crate::export(manifest, contents, to, opts)
}

/// The app's info if `m` is an app bundle of `platform`, else why not.
pub fn app_of(m: &Manifest, platform: Platform) -> Result<&AppInfo> {
    let Some(info) = &m.app else {
        return Err(Error::Refused(
            "the bundle is a whole device's, not one app's: import it with `import`, which makes a new device".into(),
        ));
    };
    if m.platform != platform {
        return Err(Error::Refused(format!(
            "the bundle is an {} app's, and this device is {}: an app only goes to a device of its own platform",
            m.platform.label(),
            platform.label()
        )));
    }
    if info.id.is_empty() || info.parts.is_empty() {
        return Err(Error::Manifest("the app bundle names no app or holds no part".into()));
    }
    Ok(info)
}

/// Whether the Android API `dest` can run what API `source` exported: not an older one (an app's
/// files can use what a newer platform wrote; an older platform may not read them).
pub fn check_api(source: &Identity, dest: u32) -> Result<()> {
    if let Identity::Android(image) = source
        && let Ok(api) = image.api.parse::<u32>()
        && dest < api
    {
        return Err(Error::Refused(format!(
            "the app was exported on Android API {api} and this device is API {dest}: its files may not read on an older platform; \
             import into a device of API {api} or newer"
        )));
    }
    Ok(())
}

/// Where a part's file or files go on the host when a bundle is extracted into `staging`.
pub fn staged(staging: &Path, part: &Part) -> PathBuf {
    staging.join(&part.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn include_defaults_to_binary_and_data() {
        let inc = Include::parse(None, Platform::Android).expect("default");
        assert_eq!(inc, Include { binary: true, data: true, prefs: false, external: false });
    }

    #[test]
    fn data_covers_prefs_and_prefs_alone_is_its_own_part() {
        let both = Include::parse(Some(&strings(&["data", "prefs"])), Platform::Ios).expect("both");
        assert!(both.data && !both.prefs, "one part, not two");
        let alone = Include::parse(Some(&strings(&["prefs"])), Platform::Ios).expect("prefs");
        assert!(alone.prefs && !alone.data && !alone.binary);
    }

    #[test]
    fn keychain_is_refused_with_the_platforms_reason() {
        let ios = Include::parse(Some(&strings(&["data", "keychain"])), Platform::Ios).expect_err("ios keychain");
        assert!(ios.contains("rows in the device's keychain database"), "{ios}");
        let android = Include::parse(Some(&strings(&["keychain"])), Platform::Android).expect_err("android keychain");
        assert!(android.contains("no keychain"), "{android}");
    }

    #[test]
    fn unknown_empty_and_foreign_parts_are_refused() {
        assert!(Include::parse(Some(&strings(&["everything"])), Platform::Android).expect_err("unknown").contains("binary, data"));
        assert!(Include::parse(Some(&[]), Platform::Android).expect_err("empty").contains("names nothing"));
        assert!(Include::parse(Some(&strings(&["external"])), Platform::Ios).expect_err("ios").contains("Android's"));
        assert!(Include::parse(Some(&strings(&["external"])), Platform::Android).expect("android").external);
    }

    #[test]
    fn only_parts_that_can_hold_state_are_listed_as_secrets() {
        let part = |kind, path: &str| Part { kind, path: path.into(), layout: Layout::Tar, name: None, files: 1, bytes: 1 };
        let s = secrets(&[
            part(PartKind::Binary, "parts/apk"),
            part(PartKind::Data, "parts/data.tar"),
            part(PartKind::Prefs, "parts/prefs.tar"),
        ]);
        assert_eq!(s.iter().map(|s| s.item.as_str()).collect::<Vec<_>>(), vec!["parts/data.tar", "parts/prefs.tar"]);
        assert!(s.iter().all(|s| s.excludable), "leaving the part out of `include` keeps it out");
    }

    #[test]
    fn an_import_checks_the_platform_and_the_api() {
        let info = AppInfo { id: "com.example".into(), version: None, build: None, parts: Vec::new(), access: "root".into(), uid: None };
        let m = manifest(
            Platform::Android,
            Device { name: "pixel".into(), form_factor: None },
            Identity::Android(crate::AndroidImage {
                api: "35".into(),
                tag: String::new(),
                abi: "arm64-v8a".into(),
                revision: String::new(),
                package: String::new(),
                files: Default::default(),
                fingerprint: String::new(),
            }),
            info,
            Vec::new(),
            Vec::new(),
        );
        assert!(app_of(&m, Platform::Android).expect_err("no parts").to_string().contains("no part"));
        assert!(app_of(&m, Platform::Ios).expect_err("platform").to_string().contains("only goes to a device of its own platform"));
        assert!(check_api(&m.identity, 36).is_ok());
        assert!(check_api(&m.identity, 35).is_ok());
        assert!(check_api(&m.identity, 34).expect_err("older").to_string().contains("API 35 or newer"));
        let mut device = m.clone();
        device.app = None;
        assert!(app_of(&device, Platform::Android).expect_err("device bundle").to_string().contains("whole device's"));
    }
}
