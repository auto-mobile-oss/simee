//! A device's baseline for `reset` (#2464): what a farm device held when it was handed out (its
//! apps and, on Android, its settings provider's tables), and the plan that returns it there
//! between sessions in place, without a clone or a boot. Pure data: `sim-api` reads the device,
//! keeps the record in `<simee state>/baselines/<platform>/<device>.json` and carries out the plan.
//!
//! The plan: an app installed since the capture is uninstalled, a baseline app still installed has
//! its data cleared (unless `keep` names it), a baseline app that is gone is reported (a reset
//! can't reinstall it), and each settings row that changed is put back, one added since is deleted.
//! Only the namespaces the baseline holds are compared.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The settings provider's tables an Android baseline holds.
pub const ANDROID_NAMESPACES: [&str; 3] = ["system", "secure", "global"];

/// Android settings rows the system rewrites on its own on a settled device, seen changing with no
/// session between a capture and a reset (API 36 `google_apis`, #2464): a reset leaves them as
/// they are and reports them as ignored. A restore scoped to what a session changed comes with the
/// mutation journal (#2462).
pub const ANDROID_SYSTEM_MANAGED: &[(&str, &str)] = &[
    // Do not disturb's config version, bumped whenever the notification service rewrites it.
    ("global", "zen_mode_config_etag"),
    // Credential Manager's provider, set by Play services after boot.
    ("secure", "credential_service"),
    ("secure", "credential_service_primary"),
    // The locale list, written by the system once it settles.
    ("system", "system_locales"),
];

/// Whether `reset` leaves this row alone ([`ANDROID_SYSTEM_MANAGED`]).
pub fn system_managed(namespace: &str, key: &str) -> bool {
    ANDROID_SYSTEM_MANAGED.iter().any(|(n, k)| *n == namespace && *k == key)
}

/// One namespace's rows: key to value (`None`: a row whose value is null).
pub type Rows = BTreeMap<String, Option<String>>;

/// What the device held at the capture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    /// `android` or `ios`.
    pub platform: String,
    /// The device's id (an AVD name, a UDID).
    pub device: String,
    pub captured_unix: u64,
    /// Android: the third-party packages; iOS: every installed app.
    pub apps: BTreeSet<String>,
    /// Android: each settings namespace's rows; empty on iOS.
    #[serde(default)]
    pub settings: BTreeMap<String, Rows>,
}

/// What the device holds now, read the way the baseline was.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub apps: BTreeSet<String>,
    pub settings: BTreeMap<String, Rows>,
}

/// A row to put back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Put {
    pub namespace: String,
    pub key: String,
    pub value: String,
}

/// A row to delete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Delete {
    pub namespace: String,
    pub key: String,
}

/// The steps that return the device to its baseline, each list sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Installed since the capture.
    pub uninstall: Vec<String>,
    /// In the baseline and still installed, less `keep`.
    pub clear: Vec<String>,
    /// In the baseline but gone: a reset can't bring these back.
    pub missing: Vec<String>,
    pub put: Vec<Put>,
    pub delete: Vec<Delete>,
    /// System-managed rows that differ, left alone (`namespace/key`).
    pub ignored: Vec<String>,
}

impl Plan {
    /// Whether the device already matches the baseline but for app data.
    pub fn settings_and_apps_match(&self) -> bool {
        self.uninstall.is_empty() && self.missing.is_empty() && self.put.is_empty() && self.delete.is_empty()
    }
}

/// The plan from `baseline` to `now`. `keep` names apps left alone: never uninstalled, their data
/// never cleared (a test driver's own app).
pub fn plan(baseline: &Baseline, now: &State, keep: &BTreeSet<String>) -> Plan {
    let mut plan = Plan {
        uninstall: now.apps.difference(&baseline.apps).filter(|a| !keep.contains(*a)).cloned().collect(),
        clear: baseline.apps.intersection(&now.apps).filter(|a| !keep.contains(*a)).cloned().collect(),
        missing: baseline.apps.difference(&now.apps).cloned().collect(),
        ..Plan::default()
    };
    let empty = Rows::new();
    for (namespace, was) in &baseline.settings {
        let is = now.settings.get(namespace).unwrap_or(&empty);
        for (key, value) in was {
            if system_managed(namespace, key) {
                if is.get(key) != Some(value) && !(value.is_none() && !is.contains_key(key)) {
                    plan.ignored.push(format!("{namespace}/{key}"));
                }
                continue;
            }
            match (value, is.get(key)) {
                // The same row, or a null row that is now absent (the provider can't put null).
                (v, Some(n)) if v == n => {}
                (None, None) => {}
                (Some(v), _) => plan.put.push(Put { namespace: namespace.clone(), key: key.clone(), value: v.clone() }),
                (None, Some(_)) => plan.delete.push(Delete { namespace: namespace.clone(), key: key.clone() }),
            }
        }
        for key in is.keys().filter(|k| !was.contains_key(*k)) {
            if system_managed(namespace, key) {
                plan.ignored.push(format!("{namespace}/{key}"));
                continue;
            }
            plan.delete.push(Delete { namespace: namespace.clone(), key: key.clone() });
        }
    }
    plan.delete.sort_by(|a, b| (&a.namespace, &a.key).cmp(&(&b.namespace, &b.key)));
    plan.ignored.sort();
    plan
}

/// The record's file name for a device id: `None` for an id that isn't a plain name (a path).
pub fn file_name(device: &str) -> Option<String> {
    let ok = !device.is_empty()
        && !device.starts_with('.')
        && device.len() <= 128
        && device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then(|| format!("{device}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn rows(items: &[(&str, Option<&str>)]) -> Rows {
        items.iter().map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned))).collect()
    }

    fn baseline() -> Baseline {
        Baseline {
            platform: "android".into(),
            device: "phone".into(),
            captured_unix: 1,
            apps: set(&["com.base.a", "com.base.b", "com.driver"]),
            settings: BTreeMap::from([
                ("system".to_owned(), rows(&[("font_scale", Some("1.0")), ("nulled", None), ("same", Some("x"))])),
                ("global".to_owned(), rows(&[("airplane_mode_on", Some("0"))])),
            ]),
        }
    }

    #[test]
    fn apps_installed_since_are_uninstalled_baseline_apps_cleared_and_gone_ones_reported() {
        let now = State { apps: set(&["com.base.a", "com.driver", "com.new.x", "com.new.y"]), settings: baseline().settings };
        let p = plan(&baseline(), &now, &set(&["com.driver"]));
        assert_eq!(p.uninstall, ["com.new.x", "com.new.y"]);
        assert_eq!(p.clear, ["com.base.a"], "the kept driver's data is left alone");
        assert_eq!(p.missing, ["com.base.b"]);
        assert!(p.put.is_empty() && p.delete.is_empty(), "{p:?}");
        assert!(!p.settings_and_apps_match());
    }

    #[test]
    fn a_kept_app_installed_since_stays() {
        let now = State { apps: set(&["com.base.a", "com.base.b", "com.driver", "com.tool"]), settings: baseline().settings };
        let p = plan(&baseline(), &now, &set(&["com.tool"]));
        assert!(p.uninstall.is_empty(), "{p:?}");
        assert_eq!(p.clear, ["com.base.a", "com.base.b", "com.driver"]);
        assert!(p.settings_and_apps_match());
    }

    #[test]
    fn changed_rows_are_put_back_and_added_rows_deleted() {
        let mut settings = baseline().settings;
        settings.get_mut("system").expect("system").insert("font_scale".into(), Some("1.3".into()));
        settings.get_mut("system").expect("system").insert("added".into(), Some("1".into()));
        settings.get_mut("system").expect("system").insert("nulled".into(), Some("now set".into()));
        settings.get_mut("global").expect("global").remove("airplane_mode_on");
        // A namespace the baseline doesn't hold isn't compared.
        settings.insert("secure".into(), rows(&[("anything", Some("1"))]));
        let now = State { apps: baseline().apps, settings };
        let p = plan(&baseline(), &now, &BTreeSet::new());
        let put: Vec<_> = p.put.iter().map(|r| (r.namespace.as_str(), r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(put, [("global", "airplane_mode_on", "0"), ("system", "font_scale", "1.0")]);
        let delete: Vec<_> = p.delete.iter().map(|r| (r.namespace.as_str(), r.key.as_str())).collect();
        assert_eq!(delete, [("system", "added"), ("system", "nulled")]);
    }

    #[test]
    fn system_managed_rows_are_ignored_not_restored() {
        let mut b = baseline();
        b.settings.insert("secure".into(), rows(&[("credential_service", Some("a")), ("kept", Some("1"))]));
        b.settings.get_mut("global").expect("global").insert("zen_mode_config_etag".into(), Some("1".into()));
        let mut settings = b.settings.clone();
        settings.get_mut("secure").expect("secure").insert("credential_service".into(), Some("b".into()));
        settings.get_mut("global").expect("global").insert("zen_mode_config_etag".into(), Some("2".into()));
        // Added since the capture, by the system.
        settings.get_mut("system").expect("system").insert("system_locales".into(), Some("en-US".into()));
        let p = plan(&b, &State { apps: b.apps.clone(), settings }, &BTreeSet::new());
        assert!(p.put.is_empty() && p.delete.is_empty(), "{p:?}");
        assert_eq!(p.ignored, ["global/zen_mode_config_etag", "secure/credential_service", "system/system_locales"]);
        assert!(p.settings_and_apps_match());
        assert!(system_managed("secure", "credential_service_primary") && !system_managed("system", "credential_service"));
    }

    #[test]
    fn a_device_at_its_baseline_plans_only_the_data_clear() {
        let b = baseline();
        let now = State { apps: b.apps.clone(), settings: b.settings.clone() };
        let p = plan(&b, &now, &BTreeSet::new());
        assert!(p.settings_and_apps_match(), "{p:?}");
        assert_eq!(p.clear.len(), 3);
        // A null row that has gone stays gone: nothing to put back.
        let mut settings = b.settings.clone();
        settings.get_mut("system").expect("system").remove("nulled");
        assert!(plan(&b, &State { apps: b.apps.clone(), settings }, &BTreeSet::new()).settings_and_apps_match());
    }

    #[test]
    fn a_record_round_trips_and_only_plain_ids_name_a_file() {
        let b = baseline();
        let text = serde_json::to_string(&b).expect("json");
        assert_eq!(serde_json::from_str::<Baseline>(&text).expect("parse"), b);
        let ios: Baseline = serde_json::from_str(r#"{"platform":"ios","device":"U","captured_unix":2,"apps":["com.apple.Preferences"]}"#)
            .expect("no settings");
        assert!(ios.settings.is_empty());
        assert_eq!(file_name("Pixel_9-API_36"), Some("Pixel_9-API_36.json".into()));
        assert_eq!(file_name("8A1C0F2E-0000-4000-8000-000000000001").as_deref(), Some("8A1C0F2E-0000-4000-8000-000000000001.json"));
        for bad in ["", ".hidden", "../x", "a/b", "a b"] {
            assert_eq!(file_name(bad), None, "{bad}");
        }
    }
}
