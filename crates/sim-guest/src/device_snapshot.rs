//! Device snapshots as data (#2511, #3352): the manifest saved as
//! `<state dir>/snapshots/<platform>/<device>/<name>/manifest.json`, the names a snapshot may have,
//! and the settings a restore never writes. What to write is `device_baseline::plan`'s, the same
//! plan `reset` carries out. Pure.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::device_baseline::{self, Baseline, Keep, Plan, Rows, State};

/// The manifest version this build writes and reads.
pub const MANIFEST_VERSION: u32 = 1;

/// Keys never restored: they identify the device, pair it, or guard it, so writing a saved value
/// back would break the device it's restored onto.
pub const DENYLIST: &[&str] =
    &["android_id", "bluetooth_address", "bluetooth_name", "lock_screen_lock_after_timeout", "device_provisioned", "user_setup_complete"];

/// Key prefixes never restored (the keyguard's settings, the ADB switch and trust keys).
pub const DENY_PREFIXES: &[&str] = &["lock_pattern_", "lockscreen.", "adb_", "keyguard_"];

/// Whether a settings key is never restored.
pub fn is_denied(key: &str) -> bool {
    DENYLIST.contains(&key) || DENY_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// What a snapshot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The apps' binaries and data, and the settings, each saved and put back on its own.
    Data,
    /// The whole machine (memory, disks, devices), saved by the stock emulator in the AVD.
    Vm,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Data => "data",
            Kind::Vm => "vm",
        }
    }
}

/// One saved app: its identity and its archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The archive's path, relative to the snapshot directory.
    pub archive: String,
    /// The archive's digest (`blake3:<hex>`).
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub v: u32,
    pub name: String,
    pub device: String,
    pub platform: String,
    /// Android's API level, iOS's version.
    pub os: String,
    pub kind: Kind,
    /// Unix milliseconds the snapshot was taken.
    pub time_ms: u64,
    #[serde(default)]
    pub apps: Vec<AppEntry>,
    /// Every user app the device had, saved or not, so a restore can say what was added since.
    #[serde(default)]
    pub installed: Vec<String>,
    /// Settings by namespace (Android: `system`, `secure`, `global`; iOS: `ui`, `accessibility`,
    /// `locale`); empty when the capture left them out.
    #[serde(default)]
    pub settings: BTreeMap<String, Rows>,
    /// The app in front, started again after a restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<String>,
}

impl Manifest {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a manifest serializes")
    }

    /// What returns a device holding `now` to this snapshot: `reset`'s plan (the AutoMobile driver
    /// left alone), less the settings a restore never writes ([`is_denied`]).
    pub fn restore_plan(&self, now: &State) -> Plan {
        let was = Baseline {
            platform: self.platform.clone(),
            device: self.device.clone(),
            captured_unix: self.time_ms / 1000,
            apps: self.installed.iter().cloned().collect(),
            settings: self.settings.clone(),
            files: None,
        };
        let mut plan = device_baseline::plan(&was, now, &Keep { apps: BTreeSet::new(), driver: true });
        plan.put.retain(|r| !is_denied(&r.key));
        plan.delete.retain(|r| !is_denied(&r.key));
        plan
    }

    /// Reads a manifest; a newer version is refused with the reason.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let raw: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("manifest isn't JSON: {e}"))?;
        let v = raw.get("v").and_then(|v| v.as_u64()).ok_or("manifest has no version `v`")?;
        if v > u64::from(MANIFEST_VERSION) {
            return Err(format!("manifest version {v} is newer than this build reads (version {MANIFEST_VERSION}); update simee"));
        }
        if v == 0 {
            return Err("manifest version 0 is invalid".to_owned());
        }
        serde_json::from_value(raw).map_err(|e| format!("manifest is malformed: {e}"))
    }
}

/// `name` when it may name a snapshot: it becomes a directory and a word of a console command.
pub fn check_name(name: &str) -> Result<&str, String> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(['.', '-'])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then_some(name).ok_or_else(|| {
        format!("`{name}` can't name a snapshot: use up to 100 letters, digits, `.`, `_` and `-`, not starting with `.` or `-`")
    })
}

/// The name the stock emulator keeps a snapshot under: prefixed, so a save never replaces a
/// snapshot the user made themselves.
pub fn vm_name(name: &str) -> String {
    format!("simee.{name}")
}

/// An archive's path under the snapshot directory, refused when it isn't a plain relative path.
pub fn archive_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    if rel.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("the manifest names an archive at `{rel}`, which isn't inside the snapshot"));
    }
    Ok(dir.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            v: MANIFEST_VERSION,
            name: "clean".into(),
            device: "phone".into(),
            platform: "android".into(),
            os: "36".into(),
            kind: Kind::Data,
            time_ms: 1_700_000_000_000,
            apps: vec![AppEntry {
                bundle_id: "com.example".into(),
                version: Some("4.2".into()),
                archive: "apps/com.example.tar".into(),
                digest: "blake3:ab".into(),
            }],
            installed: vec!["com.example".into(), "com.other".into()],
            settings: BTreeMap::from([("secure".to_owned(), Rows::from([("a".to_owned(), Some("1".to_owned())), ("b".to_owned(), None)]))]),
            foreground: Some("com.example".into()),
        }
    }

    #[test]
    fn manifest_round_trips() {
        let m = manifest();
        assert_eq!(Manifest::parse(&m.to_json()).expect("parses"), m);
        assert!(m.to_json().contains("\"kind\": \"data\""));
    }

    #[test]
    fn a_restore_plan_never_writes_a_denied_setting() {
        let mut m = manifest();
        m.settings.insert("global".into(), Rows::from([("adb_enabled".to_owned(), Some("0".to_owned()))]));
        let rows = |rows: &[(&str, &str)]| -> Rows { rows.iter().map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned()))).collect() };
        let now = State {
            apps: BTreeSet::from(["com.example".to_owned(), "com.new".to_owned()]),
            settings: BTreeMap::from([
                ("secure".to_owned(), rows(&[("a", "2"), ("added", "1"), ("lockscreen.disabled", "1")])),
                ("global".to_owned(), rows(&[("adb_enabled", "1")])),
            ]),
        };
        let plan = m.restore_plan(&now);
        assert_eq!(plan.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect::<Vec<_>>(), [("a", "1")]);
        assert_eq!(plan.delete.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["added"]);
        assert_eq!((plan.uninstall, plan.missing), (vec!["com.new".to_owned()], vec!["com.other".to_owned()]));
    }

    #[test]
    fn newer_version_is_refused() {
        let text = manifest().to_json().replace("\"v\": 1", "\"v\": 2");
        let err = Manifest::parse(&text).expect_err("refused");
        assert!(err.contains("version 2") && err.contains("newer"), "{err}");
        assert!(Manifest::parse(r#"{"v":0}"#).expect_err("zero").contains("version 0"));
        assert!(Manifest::parse(r#"{"name":"n"}"#).is_err());
        assert!(Manifest::parse(r#"{"v":1,"name":"n"}"#).is_err());
        assert!(Manifest::parse("nope").is_err());
    }

    #[test]
    fn names_stay_one_plain_word() {
        for good in ["clean", "after-login.2", "A_1"] {
            assert_eq!(check_name(good), Ok(good));
        }
        for bad in ["", ".", "..", ".tmp", "-x", "a/b", "a b", "a\nkill", "é", &"x".repeat(101)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(vm_name("clean"), "simee.clean");
    }

    #[test]
    fn archives_stay_inside_the_snapshot() {
        let dir = Path::new("/s");
        assert_eq!(archive_path(dir, "apps/a.tar"), Ok(PathBuf::from("/s/apps/a.tar")));
        for bad in ["", "/etc/passwd", "../a.tar", "apps/../../a", "./a"] {
            assert!(archive_path(dir, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn identity_lock_and_adb_keys_are_denied() {
        for key in ["android_id", "adb_enabled", "adb_wifi_enabled", "lockscreen.disabled", "device_provisioned"] {
            assert!(is_denied(key), "{key}");
        }
        assert!(!is_denied("font_scale") && !is_denied("ui_night_mode"));
    }
}
