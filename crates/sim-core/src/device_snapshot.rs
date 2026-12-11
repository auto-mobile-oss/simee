//! Device snapshots as data (#3352): the manifest saved under
//! `<state dir>/snapshots/<device>/<name>/manifest.json`, the settings restore plan, and the iOS
//! defaults domains. Pure: the plan returns ops, never commands, so the mutation journal can run
//! them later.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::settings_provider::{self, Namespace};

/// The manifest version this build writes and reads.
pub const MANIFEST_VERSION: u32 = 1;

/// Keys never restored: they identify the device, pair it, or guard it, so writing a saved value
/// back would break the device it's restored onto.
pub const DENYLIST: &[&str] = &[
    "android_id",
    "bluetooth_address",
    "bluetooth_name",
    "adb_keys",
    "adb_enabled",
    "lockscreen.password_type",
    "lock_screen_lock_after_timeout",
    "lockscreen.disabled",
    "device_provisioned",
    "user_setup_complete",
];

/// Key prefixes never restored (the keyguard's settings, the ADB trust keys).
pub const DENY_PREFIXES: &[&str] = &["lock_pattern_", "lockscreen.", "adb_", "keyguard_"];

/// iOS defaults domains a snapshot captures.
pub const IOS_DEFAULTS_DOMAINS: &[&str] =
    &["NSGlobalDomain", "com.apple.Preferences", "com.apple.springboard", "com.apple.mobilesafari", "com.apple.keyboard"];

/// Whether a settings key is never restored.
pub fn is_denied(key: &str) -> bool {
    DENYLIST.contains(&key) || DENY_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// One saved app: its identity and the container archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<String>,
    /// The container archive's path, relative to the snapshot directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
    /// The archive's digest (`blake3:<hex>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub v: u32,
    pub name: String,
    pub device: String,
    pub platform: String,
    pub os: String,
    /// Unix milliseconds the snapshot was taken.
    pub time_ms: u64,
    #[serde(default)]
    pub apps: Vec<AppEntry>,
    /// Android settings by namespace (`system`, `secure`, `global`), key to value.
    #[serde(default)]
    pub settings: BTreeMap<String, BTreeMap<String, String>>,
    /// iOS defaults domains captured.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults_domains: Vec<String>,
}

impl Manifest {
    pub fn new(name: &str, device: &str, platform: &str, os: &str, time_ms: u64) -> Manifest {
        Manifest {
            v: MANIFEST_VERSION,
            name: name.to_owned(),
            device: device.to_owned(),
            platform: platform.to_owned(),
            os: os.to_owned(),
            time_ms,
            apps: Vec::new(),
            settings: BTreeMap::new(),
            defaults_domains: Vec::new(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a manifest serializes")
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

    /// Records one namespace from `settings list <ns>` output; null rows are not saved.
    pub fn capture_settings(&mut self, ns: Namespace, list_output: &str) {
        self.settings.insert(ns.as_str().to_owned(), parse_settings(list_output));
    }
}

/// `settings list` output as key to value, null rows dropped.
pub fn parse_settings(out: &str) -> BTreeMap<String, String> {
    settings_provider::parse_list(out).into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

/// One step of a settings restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingOp {
    Put { namespace: Namespace, key: String, value: String },
    Delete { namespace: Namespace, key: String },
}

/// What to do to make `current` match `saved`, per namespace: puts for changed or missing keys,
/// deletes for keys added since. Denied keys never appear. Ops are ordered by namespace, then key.
pub fn restore_plan(
    saved: &BTreeMap<String, BTreeMap<String, String>>,
    current: &BTreeMap<String, BTreeMap<String, String>>,
) -> Vec<SettingOp> {
    let empty = BTreeMap::new();
    let mut ops = Vec::new();
    for ns in [Namespace::System, Namespace::Secure, Namespace::Global] {
        let want = saved.get(ns.as_str()).unwrap_or(&empty);
        // A namespace the snapshot never captured isn't touched.
        if !saved.contains_key(ns.as_str()) {
            continue;
        }
        let have = current.get(ns.as_str()).unwrap_or(&empty);
        for (key, value) in want {
            if !is_denied(key) && have.get(key) != Some(value) {
                ops.push(SettingOp::Put { namespace: ns, key: key.clone(), value: value.clone() });
            }
        }
        for key in have.keys() {
            if !is_denied(key) && !want.contains_key(key) {
                ops.push(SettingOp::Delete { namespace: ns, key: key.clone() });
            }
        }
    }
    ops
}

/// One iOS restore step: import a saved defaults plist into a domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultsImport {
    pub domain: String,
    /// The plist's path relative to the snapshot directory.
    pub file: String,
}

/// The `defaults import` steps for the domains a manifest captured.
pub fn ios_restore_plan(manifest: &Manifest) -> Vec<DefaultsImport> {
    manifest.defaults_domains.iter().map(|d| DefaultsImport { domain: d.clone(), file: format!("defaults/{d}.plist") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(rows: &[(&str, &str)]) -> BTreeMap<String, String> {
        rows.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn ns(rows: &[(&str, &str)]) -> BTreeMap<String, BTreeMap<String, String>> {
        BTreeMap::from([("system".to_owned(), map(rows))])
    }

    #[test]
    fn manifest_round_trips() {
        let mut m = Manifest::new("clean", "emulator-5554", "android", "36", 1_700_000_000_000);
        m.apps.push(AppEntry {
            bundle_id: "com.example".into(),
            version_code: Some("42".into()),
            archive: Some("apps/com.example.tar".into()),
            digest: Some("blake3:ab".into()),
        });
        m.capture_settings(Namespace::Secure, "a=1\nb=\n");
        m.defaults_domains.push("NSGlobalDomain".into());
        assert_eq!(Manifest::parse(&m.to_json()).expect("parses"), m);
    }

    #[test]
    fn newer_version_is_refused() {
        let err = Manifest::parse(r#"{"v":2,"name":"n","device":"d","platform":"android","os":"36","time_ms":0}"#).expect_err("refused");
        assert!(err.contains("version 2") && err.contains("newer"), "{err}");
        assert!(Manifest::parse(r#"{"name":"n"}"#).is_err());
        assert!(Manifest::parse("nope").is_err());
    }

    #[test]
    fn settings_list_parses_equals_and_empty_values() {
        let s = parse_settings("url=http://x/?a=b=c\nempty=\nnone=null\nplain=7\n");
        assert_eq!(s, map(&[("url", "http://x/?a=b=c"), ("empty", ""), ("plain", "7")]));
    }

    #[test]
    fn plan_puts_deletes_and_skips_equal() {
        let saved = ns(&[("same", "1"), ("changed", "old"), ("missing", "m")]);
        let current = ns(&[("same", "1"), ("changed", "new"), ("added", "a")]);
        assert_eq!(
            restore_plan(&saved, &current),
            vec![
                SettingOp::Put { namespace: Namespace::System, key: "changed".into(), value: "old".into() },
                SettingOp::Put { namespace: Namespace::System, key: "missing".into(), value: "m".into() },
                SettingOp::Delete { namespace: Namespace::System, key: "added".into() },
            ]
        );
        assert!(restore_plan(&saved, &saved).is_empty());
    }

    #[test]
    fn denied_keys_never_appear() {
        let saved = ns(&[("android_id", "a"), ("bluetooth_address", "b"), ("adb_keys", "k"), ("lock_pattern_autolock", "1"), ("ok", "1")]);
        let current = ns(&[("android_id", "z"), ("lockscreen.password_type", "9"), ("adb_wifi_enabled", "1")]);
        let ops = restore_plan(&saved, &current);
        assert_eq!(ops, vec![SettingOp::Put { namespace: Namespace::System, key: "ok".into(), value: "1".into() }]);
    }

    #[test]
    fn uncaptured_namespace_is_untouched() {
        let current = BTreeMap::from([("global".to_owned(), map(&[("x", "1")]))]);
        assert!(restore_plan(&ns(&[]), &current).is_empty());
    }

    #[test]
    fn ios_plan_imports_each_domain() {
        let mut m = Manifest::new("n", "udid", "ios", "26", 0);
        m.defaults_domains = vec!["NSGlobalDomain".into()];
        assert_eq!(
            ios_restore_plan(&m),
            vec![DefaultsImport { domain: "NSGlobalDomain".into(), file: "defaults/NSGlobalDomain.plist".into() }]
        );
    }
}
