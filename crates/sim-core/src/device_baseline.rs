//! A device's baseline for `reset` (#2464): what a farm device held when it was handed out (its
//! apps and its settings: on Android the settings provider's tables, on iOS simee's own rows, `ios/rows.rs`), and the plan that returns it there
//! between sessions in place, without a clone or a boot. Pure data: `sim-api` reads the device,
//! keeps the record in `<simee state>/baselines/<platform>/<device>.json` and carries out the plan.
//!
//! The plan: an app installed since the capture is uninstalled, a baseline app still installed has
//! its data cleared, a baseline app that is gone is reported (a reset can't reinstall it), and each
//! settings row that changed is put back, one added since is deleted. Only the namespaces the
//! baseline holds are compared. [`Keep`]'s apps (the AutoMobile driver by default, #3097) are left
//! alone, and so are the settings rows they changed since: their entries added to a component list
//! such as `enabled_accessibility_services`, a single component row naming one of them now, and the
//! rows that go with those. A row that named a kept app's component only at the capture goes back
//! to the baseline's, as every other row does.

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

/// The command that applies an Android settings row whose service keeps its own copy, so that
/// writing the row alone changes nothing (or is written over), for `value` (`None`: the row is being
/// deleted, so its default). `None` for a row its service watches, or a value with no command.
/// On API 36 (#2464) dark mode, Do Not Disturb and Bluetooth stayed as they were when only their
/// rows were written, and followed these commands.
pub fn android_apply(namespace: &str, key: &str, value: Option<&str>) -> Option<String> {
    let on = |yes: &str, no: &str| match value {
        Some("0") => Some(no.to_owned()),
        Some("1") => Some(yes.to_owned()),
        _ => None,
    };
    match (namespace, key) {
        ("secure", "ui_night_mode") => match value {
            Some("0") => Some("cmd uimode night auto".into()),
            Some("2") => Some("cmd uimode night yes".into()),
            None | Some("1") => Some("cmd uimode night no".into()),
            _ => None,
        },
        ("global", "zen_mode") => {
            crate::device_system::Dnd::from_zen(value.unwrap_or("0")).map(|dnd| format!("cmd notification set_dnd {}", dnd.name()))
        }
        ("global", "airplane_mode_on") => on("cmd connectivity airplane-mode enable", "cmd connectivity airplane-mode disable"),
        ("global", "wifi_on") => on("svc wifi enable", "svc wifi disable"),
        ("global", "bluetooth_on") => on("svc bluetooth enable", "svc bluetooth disable"),
        ("global", "mobile_data") => on("svc data enable", "svc data disable"),
        _ => None,
    }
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
    /// Each settings namespace's rows; empty in an iOS record from before simee captured any there.
    #[serde(default)]
    pub settings: BTreeMap<String, Rows>,
    /// Android: the files in shared storage ([`crate::shared_files`]). `None` where they weren't read (iOS, a record
    /// from before #5585): a reset then removes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<BTreeSet<String>>,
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
    /// Installed apps `keep` left alone (the AutoMobile driver among them by default).
    pub kept_apps: Vec<String>,
    /// Rows that differ but are a kept app's, left as they are (`namespace/key`).
    pub kept_rows: Vec<String>,
}

impl Plan {
    /// Whether the device already matches the baseline but for app data.
    pub fn settings_and_apps_match(&self) -> bool {
        self.uninstall.is_empty() && self.missing.is_empty() && self.put.is_empty() && self.delete.is_empty()
    }
}

/// The AutoMobile driver (CtrlProxy): its Android APK's package (an accessibility service, input
/// method and device admin in one), and on iOS its host app, whose XCTest runners (one per form
/// factor, `<id>.uitests.xctrunner`, `<id>.tv.uitests.xctrunner`, ...) carry it as a prefix.
pub const AUTOMOBILE_DRIVER: &str = "dev.jasonpearson.automobile.ctrlproxy";

/// The driver's ids before its rename to CtrlProxy: the Android package and the iOS host app.
pub const AUTOMOBILE_DRIVER_LEGACY: [&str; 2] =
    ["dev.jasonpearson.automobile.accessibilityservice", "dev.jasonpearson.automobile.XCTestServiceApp"];

/// Whether `app` is the AutoMobile driver or one of its runners: `reset` keeps it by default, as
/// uninstalling it or clearing its data ends the session it serves.
pub fn is_automobile_driver(app: &str) -> bool {
    app.strip_prefix(AUTOMOBILE_DRIVER).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        || AUTOMOBILE_DRIVER_LEGACY.contains(&app)
}

/// The apps a reset leaves alone: never uninstalled, their data never cleared, and their settings
/// rows ([`ANDROID_COMPONENT_LISTS`], [`ANDROID_COMPONENT_ROWS`], [`ANDROID_COMPONENT_PEERS`]) left as
/// they are now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keep {
    /// Named by the caller (a test driver's own app).
    pub apps: BTreeSet<String>,
    /// The AutoMobile driver too ([`is_automobile_driver`]); the default.
    pub driver: bool,
}

impl Keep {
    pub fn contains(&self, app: &str) -> bool {
        self.apps.contains(app) || (self.driver && is_automobile_driver(app))
    }

    /// Whether `component` (`package/class`, an input method's with `;subtype` after it) is a kept app's.
    fn owns(&self, component: &str) -> bool {
        component.split_once('/').is_some_and(|(package, _)| self.contains(package))
    }
}

/// Android settings rows holding a `:`-separated list of components: a kept app's entries added
/// since the capture stay, and the rest of the row goes back to the baseline's (a kept app's
/// entries in it among them, so a driver enabled at the capture is enabled again).
pub const ANDROID_COMPONENT_LISTS: &[(&str, &str)] = &[
    ("secure", "enabled_accessibility_services"),
    ("secure", "touch_exploration_granted_accessibility_services"),
    ("secure", "accessibility_button_targets"),
    ("secure", "accessibility_shortcut_target_service"),
    ("secure", "enabled_input_methods"),
];

/// Android settings rows naming one component: one naming a kept app's now is left as it is; one
/// that named a kept app's only at the capture goes back to the baseline's like any row.
pub const ANDROID_COMPONENT_ROWS: &[(&str, &str)] = &[("secure", "default_input_method")];

/// Rows that go with a component row (`namespace`, the component row, its peer): a peer is left as
/// it is while its component row names a kept app's component the baseline's didn't (the
/// accessibility switch with the enabled services, the input method's subtype with the input
/// method); otherwise it goes back to the baseline's with its row.
pub const ANDROID_COMPONENT_PEERS: &[(&str, &str, &str)] = &[
    ("secure", "enabled_accessibility_services", "accessibility_enabled"),
    ("secure", "default_input_method", "selected_input_method_subtype"),
];

fn is_component_list(namespace: &str, key: &str) -> bool {
    ANDROID_COMPONENT_LISTS.iter().any(|(n, k)| *n == namespace && *k == key)
}

/// The components of a `:`-separated list row's value, empty ones left out.
pub fn split_components(value: &str) -> Vec<&str> {
    value.split(':').filter(|c| !c.is_empty()).collect()
}

/// A row's components, empty for a missing or null row.
fn components(value: Option<&Option<String>>) -> Vec<&str> {
    value.and_then(Option::as_deref).map(split_components).unwrap_or_default()
}

/// A row's kept apps' components now (`is`) that it didn't hold at the capture (`was`).
fn kept_since<'a>(keep: &Keep, was: Option<&Option<String>>, is: Option<&'a Option<String>>) -> Vec<&'a str> {
    let before = components(was);
    components(is).into_iter().filter(|c| keep.owns(c) && !before.contains(c)).collect()
}

/// Whether the row `key` is a kept app's own, left as it is: a single component row naming a kept
/// app's component now, or a peer of a component row that gained one since the capture. A row that
/// named a kept app's only at the capture goes back to the baseline's, so it never names an app the
/// reset uninstalls.
fn kept_row(keep: &Keep, namespace: &str, key: &str, was: &Rows, is: &Rows) -> bool {
    let single = ANDROID_COMPONENT_ROWS.iter().any(|(n, k)| *n == namespace && *k == key);
    if single && components(is.get(key)).into_iter().any(|c| keep.owns(c)) {
        return true;
    }
    ANDROID_COMPONENT_PEERS
        .iter()
        .filter(|(n, _, peer)| *n == namespace && *peer == key)
        .any(|(_, row, _)| !kept_since(keep, was.get(*row), is.get(*row)).is_empty())
}

/// Whether a row differs between the capture and now (a null row that is now absent doesn't).
fn differs(was: Option<&Option<String>>, is: Option<&Option<String>>) -> bool {
    !(was == is || (matches!(was, Some(None)) && is.is_none()))
}

/// The plan from `baseline` to `now`, leaving `keep`'s apps and their settings rows alone.
pub fn plan(baseline: &Baseline, now: &State, keep: &Keep) -> Plan {
    let mut plan = Plan {
        uninstall: now.apps.difference(&baseline.apps).filter(|a| !keep.contains(a)).cloned().collect(),
        clear: baseline.apps.intersection(&now.apps).filter(|a| !keep.contains(a)).cloned().collect(),
        missing: baseline.apps.difference(&now.apps).cloned().collect(),
        kept_apps: now.apps.iter().filter(|a| keep.contains(a)).cloned().collect(),
        ..Plan::default()
    };
    let empty = Rows::new();
    for (namespace, was_rows) in &baseline.settings {
        let is_rows = now.settings.get(namespace).unwrap_or(&empty);
        let keys: BTreeSet<&String> = was_rows.keys().chain(is_rows.keys()).collect();
        for key in keys {
            let (was, is) = (was_rows.get(key), is_rows.get(key));
            let row = || format!("{namespace}/{key}");
            if system_managed(namespace, key) {
                if differs(was, is) {
                    plan.ignored.push(row());
                }
                continue;
            }
            if kept_row(keep, namespace, key, was_rows, is_rows) {
                if differs(was, is) {
                    plan.kept_rows.push(row());
                }
                continue;
            }
            let added = if is_component_list(namespace, key) { kept_since(keep, was, is) } else { Vec::new() };
            let target = if added.is_empty() {
                // No kept app's entry since the capture: the baseline's row, whole.
                was.cloned()
            } else {
                // The baseline's entries (a kept app's among them) and the kept apps' entries added since.
                let mut list = components(was);
                list.extend(added);
                if list.iter().collect::<BTreeSet<_>>() == components(is).iter().collect::<BTreeSet<_>>() {
                    // As it is now only because of a kept app's entries.
                    plan.kept_rows.push(row());
                    continue;
                }
                Some(Some(list.join(":")))
            };
            match (target, is) {
                (Some(v), Some(n)) if v == *n => {}
                (Some(None) | None, None) => {}
                (Some(Some(v)), _) => plan.put.push(Put { namespace: namespace.clone(), key: key.clone(), value: v }),
                (Some(None) | None, Some(_)) => plan.delete.push(Delete { namespace: namespace.clone(), key: key.clone() }),
            }
        }
    }
    plan.put.sort_by(|a, b| (&a.namespace, &a.key).cmp(&(&b.namespace, &b.key)));
    plan.delete.sort_by(|a, b| (&a.namespace, &a.key).cmp(&(&b.namespace, &b.key)));
    plan.ignored.sort();
    plan.kept_rows.sort();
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

    /// `apps` kept, and the driver too.
    fn keep(apps: &[&str]) -> Keep {
        Keep { apps: set(apps), driver: true }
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
            files: None,
        }
    }

    #[test]
    fn apps_installed_since_are_uninstalled_baseline_apps_cleared_and_gone_ones_reported() {
        let now = State { apps: set(&["com.base.a", "com.driver", "com.new.x", "com.new.y"]), settings: baseline().settings };
        let p = plan(&baseline(), &now, &keep(&["com.driver"]));
        assert_eq!(p.uninstall, ["com.new.x", "com.new.y"]);
        assert_eq!(p.clear, ["com.base.a"], "the kept driver's data is left alone");
        assert_eq!(p.missing, ["com.base.b"]);
        assert!(p.put.is_empty() && p.delete.is_empty(), "{p:?}");
        assert!(!p.settings_and_apps_match());
    }

    #[test]
    fn a_kept_app_installed_since_stays() {
        let now = State { apps: set(&["com.base.a", "com.base.b", "com.driver", "com.tool"]), settings: baseline().settings };
        let p = plan(&baseline(), &now, &keep(&["com.tool"]));
        assert!(p.uninstall.is_empty(), "{p:?}");
        assert_eq!(p.clear, ["com.base.a", "com.base.b", "com.driver"]);
        assert!(p.settings_and_apps_match());
    }

    #[test]
    fn rows_a_service_keeps_a_copy_of_are_applied_by_command() {
        let cmd = |ns: &str, key: &str, value| android_apply(ns, key, value);
        for (value, says) in [(None, "no"), (Some("1"), "no"), (Some("2"), "yes"), (Some("0"), "auto")] {
            assert_eq!(cmd("secure", "ui_night_mode", value), Some(format!("cmd uimode night {says}")), "{value:?}");
        }
        assert_eq!(cmd("secure", "ui_night_mode", Some("3")), None, "a custom schedule has no command");
        assert_eq!(cmd("global", "zen_mode", None).as_deref(), Some("cmd notification set_dnd off"));
        assert_eq!(cmd("global", "zen_mode", Some("2")).as_deref(), Some("cmd notification set_dnd none"));
        assert_eq!(cmd("global", "airplane_mode_on", Some("0")).as_deref(), Some("cmd connectivity airplane-mode disable"));
        assert_eq!(cmd("global", "wifi_on", Some("1")).as_deref(), Some("svc wifi enable"));
        assert_eq!(cmd("global", "wifi_on", Some("2")), None, "on in airplane mode");
        assert_eq!((cmd("system", "font_scale", Some("1.3")), cmd("system", "zen_mode", Some("1"))), (None, None));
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
        let p = plan(&baseline(), &now, &keep(&[]));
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
        let p = plan(&b, &State { apps: b.apps.clone(), settings }, &keep(&[]));
        assert!(p.put.is_empty() && p.delete.is_empty(), "{p:?}");
        assert_eq!(p.ignored, ["global/zen_mode_config_etag", "secure/credential_service", "system/system_locales"]);
        assert!(p.settings_and_apps_match());
        assert!(system_managed("secure", "credential_service_primary") && !system_managed("system", "credential_service"));
    }

    #[test]
    fn a_device_at_its_baseline_plans_only_the_data_clear() {
        let b = baseline();
        let now = State { apps: b.apps.clone(), settings: b.settings.clone() };
        let p = plan(&b, &now, &keep(&[]));
        assert!(p.settings_and_apps_match(), "{p:?}");
        assert_eq!(p.clear.len(), 3);
        // A null row that has gone stays gone: nothing to put back.
        let mut settings = b.settings.clone();
        settings.get_mut("system").expect("system").remove("nulled");
        assert!(plan(&b, &State { apps: b.apps.clone(), settings }, &keep(&[])).settings_and_apps_match());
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

    const DRIVER: &str = "dev.jasonpearson.automobile.ctrlproxy";
    const DRIVER_SERVICE: &str = "dev.jasonpearson.automobile.ctrlproxy/dev.jasonpearson.automobile.ctrlproxy.CtrlProxy";

    #[test]
    fn the_automobile_driver_is_recognized_on_both_platforms() {
        for id in [
            DRIVER,
            "dev.jasonpearson.automobile.ctrlproxy.uitests.xctrunner",
            "dev.jasonpearson.automobile.ctrlproxy.tv.uitests.xctrunner",
            "dev.jasonpearson.automobile.accessibilityservice",
            "dev.jasonpearson.automobile.XCTestServiceApp",
        ] {
            assert!(is_automobile_driver(id), "{id}");
        }
        for id in ["dev.jasonpearson.automobile.ctrlproxyx", "dev.jasonpearson.automobile.playground", "com.example.ctrlproxy", ""] {
            assert!(!is_automobile_driver(id), "{id}");
        }
    }

    #[test]
    fn the_driver_is_kept_by_default_whether_installed_since_or_in_the_baseline() {
        // Installed after the capture: not uninstalled.
        let b = baseline();
        let now = State { apps: set(&["com.base.a", "com.base.b", "com.driver", DRIVER]), settings: b.settings.clone() };
        let p = plan(&b, &now, &keep(&[]));
        assert!(p.uninstall.is_empty(), "{p:?}");
        assert_eq!(p.kept_apps, [DRIVER]);
        assert!(p.settings_and_apps_match(), "a kept driver is not a difference");
        // In the baseline: its data isn't cleared (that would end the session).
        let mut b2 = b.clone();
        b2.apps.insert(DRIVER.into());
        let p = plan(&b2, &now, &keep(&[]));
        assert_eq!(p.clear, ["com.base.a", "com.base.b", "com.driver"], "{p:?}");
        // Opted out, it is reset like any other app.
        let p = plan(&b, &now, &Keep { apps: BTreeSet::new(), driver: false });
        assert_eq!(p.uninstall, [DRIVER]);
        assert!(p.kept_apps.is_empty());
    }

    #[test]
    fn a_kept_apps_accessibility_service_and_its_peer_stay_enabled() {
        let mut b = baseline();
        b.settings.insert(
            "secure".into(),
            rows(&[("enabled_accessibility_services", Some("com.base.a/.Reader")), ("accessibility_enabled", Some("1"))]),
        );
        let mut settings = b.settings.clone();
        // The session's driver enabled its service; a session app enabled another and dropped the baseline one.
        let services = format!("{DRIVER_SERVICE}:com.session/.Spy");
        settings
            .insert("secure".into(), rows(&[("enabled_accessibility_services", Some(&services)), ("accessibility_enabled", Some("1"))]));
        let now = State { apps: b.apps.iter().cloned().chain([DRIVER.to_owned()]).collect(), settings };
        let p = plan(&b, &now, &keep(&[]));
        let put: Vec<_> = p.put.iter().map(|r| (r.namespace.as_str(), r.key.as_str(), r.value.as_str())).collect();
        let merged = format!("com.base.a/.Reader:{DRIVER_SERVICE}");
        assert_eq!(put, [("secure", "enabled_accessibility_services", merged.as_str())], "{p:?}");
        assert!(p.delete.is_empty(), "{p:?}");

        // Captured with accessibility off and no services: the driver's row and its master switch stay as they are.
        let mut b = baseline();
        b.settings.insert("secure".into(), rows(&[("accessibility_enabled", Some("0"))]));
        let mut settings = b.settings.clone();
        settings.insert(
            "secure".into(),
            rows(&[("enabled_accessibility_services", Some(DRIVER_SERVICE)), ("accessibility_enabled", Some("1"))]),
        );
        let now = State { apps: b.apps.iter().cloned().chain([DRIVER.to_owned()]).collect(), settings };
        let p = plan(&b, &now, &keep(&[]));
        assert!(p.put.is_empty() && p.delete.is_empty(), "{p:?}");
        assert_eq!(p.kept_rows, ["secure/accessibility_enabled", "secure/enabled_accessibility_services"]);
        assert!(p.settings_and_apps_match());

        // Not kept, the same rows go back to the baseline.
        let p = plan(&b, &now, &Keep { apps: BTreeSet::new(), driver: false });
        let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(put, [("accessibility_enabled", "0")]);
        let delete: Vec<_> = p.delete.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(delete, ["enabled_accessibility_services"]);
    }

    #[test]
    fn any_kept_apps_input_method_rows_stay() {
        let mut b = baseline();
        b.settings.insert(
            "secure".into(),
            rows(&[
                ("default_input_method", Some("com.latin/.Ime")),
                ("enabled_input_methods", Some("com.latin/.Ime")),
                ("selected_input_method_subtype", Some("-1")),
            ]),
        );
        let mut settings = b.settings.clone();
        settings.insert(
            "secure".into(),
            rows(&[
                ("default_input_method", Some("com.tool/.ToolIme")),
                ("enabled_input_methods", Some("com.latin/.Ime;123:com.tool/.ToolIme:com.session/.Ime")),
                ("selected_input_method_subtype", Some("0")),
            ]),
        );
        let now = State { apps: b.apps.iter().cloned().chain(["com.tool".to_owned(), "com.session".to_owned()]).collect(), settings };
        let p = plan(&b, &now, &keep(&["com.tool"]));
        assert_eq!(p.uninstall, ["com.session"]);
        let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(put, [("enabled_input_methods", "com.latin/.Ime:com.tool/.ToolIme")], "{p:?}");
        assert_eq!(p.kept_rows, ["secure/default_input_method", "secure/selected_input_method_subtype"]);
    }

    const DRIVER_IME: &str = "dev.jasonpearson.automobile.ctrlproxy/dev.jasonpearson.automobile.ctrlproxy.ime.CtrlProxyIme";

    /// #3107 review: the driver's input method was the default at the capture and a session switched
    /// to its own: the baseline's goes back, so the default never names the app the reset uninstalls.
    #[test]
    fn a_kept_apps_input_method_in_the_baseline_comes_back_from_a_session_ones() {
        let mut b = baseline();
        b.apps.insert(DRIVER.into());
        b.settings.insert(
            "secure".into(),
            rows(&[
                ("default_input_method", Some(DRIVER_IME)),
                ("enabled_input_methods", Some(DRIVER_IME)),
                ("selected_input_method_subtype", Some("-1")),
            ]),
        );
        let mut settings = b.settings.clone();
        let enabled = format!("{DRIVER_IME}:com.session/.Ime");
        settings.insert(
            "secure".into(),
            rows(&[
                ("default_input_method", Some("com.session/.Ime")),
                ("enabled_input_methods", Some(&enabled)),
                ("selected_input_method_subtype", Some("7")),
            ]),
        );
        let now = State { apps: b.apps.iter().cloned().chain(["com.session".to_owned()]).collect(), settings };
        let p = plan(&b, &now, &keep(&[]));
        assert_eq!(p.uninstall, ["com.session"]);
        let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(
            put,
            [("default_input_method", DRIVER_IME), ("enabled_input_methods", DRIVER_IME), ("selected_input_method_subtype", "-1")],
            "{p:?}"
        );
        assert!(p.kept_rows.is_empty(), "nothing is held at the session's value: {p:?}");
        assert!(
            p.put.iter().all(|r| p.uninstall.iter().all(|a| !r.value.starts_with(&format!("{a}/")))),
            "no row names an app the reset uninstalls: {p:?}"
        );
    }

    /// #3107 review: the driver's service was on at the capture; the session turned accessibility off,
    /// or dropped the service too: both go back, as before keep (#3097).
    #[test]
    fn a_kept_apps_service_in_the_baseline_is_turned_back_on() {
        let mut b = baseline();
        b.apps.insert(DRIVER.into());
        b.settings.insert(
            "secure".into(),
            rows(&[("enabled_accessibility_services", Some(DRIVER_SERVICE)), ("accessibility_enabled", Some("1"))]),
        );
        let now_with = |services: Option<&str>| {
            let mut settings = b.settings.clone();
            settings.insert("secure".into(), rows(&[("enabled_accessibility_services", services), ("accessibility_enabled", Some("0"))]));
            State { apps: b.apps.clone(), settings }
        };
        // The switch off, the service still listed.
        let p = plan(&b, &now_with(Some(DRIVER_SERVICE)), &keep(&[]));
        let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(put, [("accessibility_enabled", "1")], "{p:?}");
        assert!(p.kept_rows.is_empty(), "{p:?}");
        // The service dropped too: the baseline's list and switch come back.
        let p = plan(&b, &now_with(Some("")), &keep(&[]));
        let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
        assert_eq!(put, [("accessibility_enabled", "1"), ("enabled_accessibility_services", DRIVER_SERVICE)], "{p:?}");
        assert!(p.kept_rows.is_empty(), "{p:?}");
    }

    /// #3107 review: a component list that differs with no kept app's entry in it (a new order, a
    /// trailing `:`, an empty row now gone) is put back like any row, not reported as kept.
    #[test]
    fn a_component_list_that_differs_without_a_kept_app_goes_back() {
        for (was, is) in [(Some("com.a/.A:com.b/.B"), Some("com.b/.B:com.a/.A")), (Some("com.a/.A:"), Some("com.a/.A")), (Some(""), None)] {
            let mut b = baseline();
            b.settings.insert("secure".into(), rows(&[("enabled_accessibility_services", was)]));
            let mut settings = b.settings.clone();
            settings.insert("secure".into(), rows(&[("enabled_accessibility_services", is)]));
            let now = State { apps: b.apps.clone(), settings };
            for k in [keep(&[]), Keep { apps: BTreeSet::new(), driver: false }] {
                let p = plan(&b, &now, &k);
                assert!(p.kept_rows.is_empty(), "{was:?} -> {is:?}: {p:?}");
                let put: Vec<_> = p.put.iter().map(|r| (r.key.as_str(), r.value.as_str())).collect();
                assert_eq!(put, [("enabled_accessibility_services", was.unwrap_or_default())], "{was:?} -> {is:?}: {p:?}");
            }
        }
    }
}
