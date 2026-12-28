//! `apps` with details (#4770, `sim_core::app_list`): asked for with `type`, `search` or `backend`;
//! without them `apps` answers the ids alone, as it always has. Android: simee's guest
//! agent (native, from API 30), or `pm`, `cmd package` and `dumpsys package` in one shell (stock,
//! which has no names). iOS: CoreSimulator's records (native) or `simctl listapps`' (stock), each
//! bundle's `Info.plist` read on the host.

use serde_json::Value;
use sim_core::app_list::{self as list, App, Kind, Query};

use crate::android_ime::Agent;
use crate::params::{opt_bool, str_param};

/// Whether the call asks for more than the ids.
pub(crate) fn wanted(p: &Value) -> bool {
    ["type", "search", "backend"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null()))
}

/// The apps asked for; `all: true` is `type: all`.
pub(crate) fn query(p: &Value) -> Result<Query, String> {
    let all = opt_bool(p, "all")?.unwrap_or(false);
    let kind = match str_param(p, "type") {
        Some(_) if all => return Err("give `all` or `type`, not both".into()),
        Some(t) => Kind::parse(t)?,
        None if all => Kind::All,
        None => Kind::default(),
    };
    Ok(Query { kind, search: str_param(p, "search").map(str::to_owned) })
}

pub(crate) fn android_native(agent: &impl Agent, q: &Query) -> Result<Value, String> {
    Ok(list::to_json(list::from_agent(&agent.request(&list::agent_request())?)?, q))
}

pub(crate) fn android_stock(adb: &sim_android::apps::Adb, q: &Query) -> Result<Value, String> {
    let (_, out) = adb.shell_output(list::SHELL, adb.deadlines.query)?;
    Ok(list::to_json(list::from_shell(&out)?, q))
}

/// `records` are the installed apps as either iOS path lists them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios(records: &[Value], q: &Query) -> Value {
    let apps: Vec<App> = records
        .iter()
        .filter_map(|r| {
            let info = r["Path"].as_str().and_then(|path| std::fs::read(std::path::Path::new(path).join("Info.plist")).ok());
            list::ios_app(r, info.and_then(|b| crate::app_info::info_plist(&b).ok()).as_ref())
        })
        .collect();
    list::to_json(apps, q)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Fake;

    impl Agent for Fake {
        fn request(&self, req: &Value) -> Result<Value, String> {
            assert_eq!(req, &json!({"op": "apps"}));
            Ok(
                json!({"ok": true, "apps": [{"id": "a.b", "label": "Notes", "system": false, "launchable": true, "version": "1", "code": 1}]}),
            )
        }
    }

    #[test]
    fn only_the_new_parameters_change_the_answer() {
        for ids in [json!({}), json!({"all": true}), json!({"search": null})] {
            assert!(!wanted(&ids), "{ids}");
        }
        for rows in [json!({"type": "user"}), json!({"search": "a"}), json!({"backend": "stock"})] {
            assert!(wanted(&rows), "{rows}");
        }
        assert_eq!(query(&json!({"backend": "native"})), Ok(Query::default()), "launchable, as listApps");
        assert_eq!(query(&json!({"search": "a", "all": true})).map(|q| q.kind), Ok(Kind::All));
        assert!(query(&json!({"all": true, "type": "user"})).is_err());
    }

    #[test]
    fn the_agents_apps_are_filtered() {
        let found = |search: &str| {
            let q = query(&json!({"search": search})).expect("a query");
            android_native(&Fake, &q).expect("apps")["apps"].as_array().map(Vec::len)
        };
        assert_eq!((found("note"), found("mail")), (Some(1), Some(0)));
    }

    #[test]
    fn an_ios_bundles_own_plist_says_whether_it_has_an_icon() {
        let dir = sim_core::scratch::Scratch::new("simee-app-list");
        std::fs::write(dir.join("Info.plist"), "<plist><dict><key>CFBundleIconName</key><string>AppIcon</string></dict></plist>")
            .expect("plist");
        let record = |path: &std::path::Path| json!({"CFBundleIdentifier": "com.apple.news", "ApplicationType": "System", "Path": path});
        let q = Query::default();
        assert_eq!(ios(&[record(&dir)], &q)["apps"].as_array().map(Vec::len), Some(1));
    }
}
