//! `apps` with details (#4770): each installed app's name, whether it is a system app, whether it can
//! be launched, and its version, with AutoMobile's `listApps` filters. Android: simee's guest agent's
//! reply ([`from_agent`]), or the text of `pm`, `cmd package` and `dumpsys package` ([`from_shell`],
//! which has no names: no shell command prints one). iOS: CoreSimulator's records of the installed apps, or
//! `simctl listapps`', and each bundle's `Info.plist` ([`ios_app`]).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    pub id: String,
    /// The name its icon has; `None` where the path can't read one.
    pub label: Option<String>,
    pub system: bool,
    /// Whether the home screen or the app drawer has an icon for it.
    pub launchable: bool,
    pub version: Option<String>,
    /// Android's version code; iOS's `CFBundleVersion`.
    pub build: Option<String>,
}

/// Which apps are asked for: AutoMobile's `type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Launchable,
    User,
    System,
    All,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Kind, String> {
        Ok(match s {
            "launchable" => Kind::Launchable,
            "user" => Kind::User,
            "system" => Kind::System,
            "all" => Kind::All,
            other => return Err(format!("`type` is launchable, user, system or all, not `{other}`")),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub kind: Kind,
    /// Part of the id or the name, in any case.
    pub search: Option<String>,
}

impl Query {
    fn takes(&self, app: &App) -> bool {
        let kind = match self.kind {
            Kind::Launchable => app.launchable,
            Kind::User => !app.system,
            Kind::System => app.system,
            Kind::All => true,
        };
        let has = |s: &str, part: &str| s.to_lowercase().contains(part);
        kind && self
            .search
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .is_none_or(|part| has(&app.id, &part) || app.label.as_deref().is_some_and(|l| has(l, &part)))
    }
}

/// The answer: the apps `q` takes, by id, and how many are installed.
pub fn to_json(mut apps: Vec<App>, q: &Query) -> Value {
    apps.sort_by(|a, b| a.id.cmp(&b.id));
    apps.dedup_by(|a, b| a.id == b.id);
    let installed = apps.len();
    let rows: Vec<Value> = apps
        .iter()
        .filter(|a| q.takes(a))
        .map(|a| {
            let kind = if a.system { "system" } else { "user" };
            json!({"bundle_id": a.id, "label": a.label, "type": kind, "launchable": a.launchable, "version": a.version, "build": a.build})
        })
        .collect();
    json!({"apps": rows, "installed": installed})
}

pub fn agent_request() -> Value {
    json!({"op": "apps"})
}

/// The guest agent's reply to [`agent_request`].
pub fn from_agent(reply: &Value) -> Result<Vec<App>, String> {
    let rows = reply["apps"].as_array().ok_or_else(|| format!("the guest agent's reply lists no apps: {reply}"))?;
    let text = |v: &Value| v.as_str().map(str::to_owned);
    rows.iter()
        .map(|r| {
            Ok(App {
                id: text(&r["id"]).ok_or_else(|| format!("an app of the guest agent's has no id: {r}"))?,
                label: text(&r["label"]),
                system: r["system"] == json!(true),
                launchable: r["launchable"] == json!(true),
                version: text(&r["version"]),
                build: r["code"].as_i64().map(|c| c.to_string()),
            })
        })
        .collect()
}

/// Between the parts of [`SHELL`]'s output.
const NEXT: &str = "==simee==";

/// The stock read, in one shell: the current user's third-party packages, all of them, the
/// packages with a launcher activity (a phone's or a TV's), and every package's version.
pub const SHELL: &str = "u=$(am get-current-user); pm list packages -3 --user $u; echo ==simee==; pm list packages --user $u; echo ==simee==; \
     for c in LAUNCHER LEANBACK_LAUNCHER; do cmd package query-activities --brief --components --user $u \
     -a android.intent.action.MAIN -c android.intent.category.$c; done; echo ==simee==; \
     dumpsys package packages | grep -E '^ +(Package \\[|versionCode=|versionName=)'";

/// [`SHELL`]'s output.
pub fn from_shell(out: &str) -> Result<Vec<App>, String> {
    let parts: Vec<&str> = out.split(NEXT).collect();
    let [third, all, starts, versions] = parts[..] else {
        return Err(format!("the device's app list came back in {} parts, not 4", parts.len()));
    };
    fn ids(part: &str) -> BTreeSet<&str> {
        part.lines().filter_map(|l| l.trim().strip_prefix("package:")).collect()
    }
    let (third, all) = (ids(third), ids(all));
    if all.is_empty() {
        return Err("`pm list packages` listed no package".into());
    }
    let starts: BTreeSet<&str> = starts.lines().filter_map(|l| l.trim().split_once('/')).map(|(p, _)| p).collect();
    // An updated system app is listed again under "Hidden system packages": the first is the one installed.
    let mut found: BTreeMap<&str, (Option<&str>, Option<&str>)> = BTreeMap::new();
    let mut at = None;
    for l in versions.lines().map(str::trim) {
        if let Some(name) = l.strip_prefix("Package [").and_then(|r| r.split(']').next()) {
            at = (!found.contains_key(name)).then_some(name);
            found.entry(name).or_default();
        } else if let Some(row) = at.and_then(|name| found.get_mut(name)) {
            if let Some(v) = l.strip_prefix("versionName=") {
                row.0.get_or_insert(v);
            } else if let Some(v) = l.strip_prefix("versionCode=") {
                row.1.get_or_insert(v.split_whitespace().next().unwrap_or(v));
            }
        }
    }
    Ok(all
        .iter()
        .map(|id| {
            let (version, build) = found.get(id).copied().unwrap_or_default();
            App {
                id: (*id).to_owned(),
                label: None,
                system: !third.contains(id),
                launchable: starts.contains(id),
                version: version.filter(|v| *v != "null").map(str::to_owned),
                build: build.map(str::to_owned),
            }
        })
        .collect())
}

/// One iOS app: `record` is what CoreSimulator and `simctl listapps` say of it, `info` its bundle's
/// `Info.plist`. A system app that declares no icon (`SystemIntents`, a wallpaper's) has none on the
/// home screen, nor has one SpringBoard's `hidden` tag marks.
pub fn ios_app(record: &Value, info: Option<&Value>) -> Option<App> {
    let text = |key: &str| record[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let id = text("CFBundleIdentifier")?;
    let kind = text("ApplicationType");
    let system = match kind.as_deref() {
        Some("User") => false,
        Some(_) => true,
        None => id.starts_with("com.apple."),
    };
    let tagged = |v: &Value| {
        v["SBAppTags"].as_array().is_some_and(|t| t.iter().any(|t| t.as_str().is_some_and(|t| t.eq_ignore_ascii_case("hidden"))))
    };
    let hidden = kind.as_deref() == Some("Hidden") || tagged(record) || info.is_some_and(tagged);
    let icon = |i: &Value| i.as_object().is_some_and(|o| o.keys().any(|k| k.starts_with("CFBundleIcon")));
    Some(App {
        label: text("CFBundleDisplayName").or_else(|| text("CFBundleName")),
        launchable: !hidden && (!system || info.is_none_or(icon)),
        version: text("CFBundleShortVersionString"),
        build: text("CFBundleVersion"),
        system,
        id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, label: &str, system: bool, launchable: bool) -> App {
        App { id: id.into(), label: Some(label.into()), system, launchable, ..App::default() }
    }

    #[test]
    fn filters_as_list_apps_does() {
        let apps = vec![
            app("com.android.settings", "Settings", true, true),
            app("com.android.providers.media", "Media", true, false),
            app("com.example.notes", "Notes", false, true),
            app("com.example.service", "Helper", false, false),
        ];
        let ids = |kind, search: Option<&str>| -> Vec<String> {
            let out = to_json(apps.clone(), &Query { kind, search: search.map(str::to_owned) });
            assert_eq!(out["installed"], 4);
            out["apps"].as_array().expect("apps").iter().map(|a| a["bundle_id"].as_str().expect("id").to_owned()).collect()
        };
        assert_eq!(ids(Kind::Launchable, None), ["com.android.settings", "com.example.notes"]);
        assert_eq!(ids(Kind::User, None), ["com.example.notes", "com.example.service"]);
        assert_eq!(ids(Kind::System, None), ["com.android.providers.media", "com.android.settings"]);
        assert_eq!(ids(Kind::All, Some(" SETTING ")), ["com.android.settings"], "the id or the name, trimmed, in any case");
        assert_eq!(ids(Kind::All, Some("helper")), ["com.example.service"]);
        assert!(Kind::parse("apps").is_err() && Kind::parse("all") == Ok(Kind::All));
    }

    #[test]
    fn reads_the_agents_reply() {
        let reply = json!({"ok": true, "apps": [
            {"id": "a.b", "label": "B", "system": false, "launchable": true, "version": "1.2", "code": 12},
            {"id": "a.c", "label": null, "system": true, "launchable": false, "version": null, "code": 1}]});
        let apps = from_agent(&reply).expect("apps");
        assert_eq!(apps[0], App { version: Some("1.2".into()), build: Some("12".into()), ..app("a.b", "B", false, true) });
        assert_eq!((apps[1].label.as_deref(), apps[1].version.as_deref()), (None, None));
        assert!(from_agent(&json!({"ok": true})).is_err());
    }

    #[test]
    fn reads_the_shells_lists() {
        let out = "package:com.example.app\n==simee==\npackage:com.android.chrome\npackage:com.example.app\npackage:com.android.shell\n==simee==\n\
            com.android.chrome/com.google.android.apps.chrome.Main\ncom.example.app/.Main\nNo activities found\n==simee==\n\
            \x20 Package [com.android.chrome] (d0a2e18):\n    versionCode=700 minSdk=29 targetSdk=35\n    versionName=133.0\n\
            \x20 Package [com.android.shell] (1):\n    versionCode=36 minSdk=36 targetSdk=36\n    versionName=null\n\
            \x20 Package [com.android.chrome] (2):\n    versionCode=600 minSdk=29 targetSdk=35\n    versionName=120.0\n";
        let apps = from_shell(out).expect("apps");
        let ids: Vec<&str> = apps.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["com.android.chrome", "com.android.shell", "com.example.app"]);
        let chrome =
            App { label: None, version: Some("133.0".into()), build: Some("700".into()), ..app("com.android.chrome", "", true, true) };
        assert_eq!(apps[0], chrome, "an updated system app's installed version, not the hidden one's");
        assert_eq!((apps[1].version.as_deref(), apps[1].launchable), (None, false));
        assert_eq!((apps[2].system, apps[2].launchable, apps[2].version.as_deref()), (false, true, None));
        assert!(from_shell("package:a").is_err() && from_shell("==simee====simee====simee==").is_err());
    }

    #[test]
    fn an_ios_app_without_an_icon_isnt_launchable() {
        let rec = |id: &str, kind: &str| json!({"CFBundleIdentifier": id, "ApplicationType": kind, "CFBundleDisplayName": "Name", "CFBundleVersion": "7"});
        let icon = json!({"CFBundleIcons": {"CFBundlePrimaryIcon": {}}});
        let launchable = |r: Value, info: Option<&Value>| ios_app(&r, info).expect("an app").launchable;
        assert!(launchable(rec("com.apple.news", "System"), Some(&icon)));
        assert!(!launchable(rec("com.apple.SystemIntents", "System"), Some(&json!({}))));
        assert!(launchable(rec("dev.example.app", "User"), Some(&json!({}))), "a user's app has an icon, its own or the blank one");
        assert!(!launchable(rec("com.apple.x", "Hidden"), Some(&icon)));
        assert!(!launchable(rec("dev.example.app", "User"), Some(&json!({"SBAppTags": ["hidden"]}))));
        let news = ios_app(&rec("com.apple.news", "System"), None).expect("an app");
        assert_eq!((news.label.as_deref(), news.build.as_deref(), news.system), (Some("Name"), Some("7"), true));
        assert_eq!(ios_app(&json!({}), None), None);
    }
}
