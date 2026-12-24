//! `users` and `getprop` on Android (#2474), and what `exec {root: true}` needs. Two backends
//! (#2428). `users`: stock is adb (`pm list users`, `am get-current-user`); native is simee's
//! guest agent (`sim_android::settings_agent`, the app_process server `settings`, `content` and
//! `ime` use) calling IUserManager and ActivityManager, from API 30 (the agent's floor). `getprop`:
//! stock is the `adb` binary's `getprop`; native is the same read over simee's own adb client
//! (devices simee's emu runs; Java has no call that lists every property). Each path reads into one
//! result (`sim_core::android_users::to_json`, `sim_core::getprop::to_json`). Neither read takes
//! caller text into the guest's shell: `getprop` lists every property and the caller's keys are
//! picked here. `setprop` (#4779) sets one property the same two ways, as root where the shell may not.

use serde_json::{Value, json};

use crate::android_fault::Shell;
use crate::android_ime::{Agent, DeviceAgent};

/// The device's adb for a stock path: always the binary, never simee's own client.
pub(crate) fn stock_adb(d: &sim_android::Device, android: &sim_android::Android) -> Result<sim_android::apps::Adb, String> {
    d.adb_stock(android)
}

/// `users`' stock path.
pub(crate) fn users_stock(adb: &sim_android::apps::Adb) -> Result<Value, String> {
    let (users, current) = adb.users()?;
    Ok(sim_core::android_users::to_json(&users, current))
}

/// `users`' native check: the device has adb and this host can supply the agent. Touches no
/// device.
pub(crate) fn users_native_check<'a>(d: &sim_android::Device, android: &'a sim_android::Android) -> Result<DeviceAgent<'a>, String> {
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok(DeviceAgent { adb, android })
}

/// `users`' native path: the agent's IUserManager read, as the same result as stock's.
pub(crate) fn users_native(agent: &impl Agent) -> Result<Value, String> {
    // The agent's own refusal already names the call (`users: java.lang...`).
    let reply = agent.request(&sim_core::android_users::agent_request())?;
    let (users, current) = sim_core::android_users::from_agent(&reply)?;
    Ok(sim_core::android_users::to_json(&users, current))
}

/// `getprop`'s `keys`, checked before anything reaches the device.
pub(crate) fn keys(p: &Value) -> Result<Option<Vec<String>>, String> {
    let keys = match p.get("keys") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v
            .as_array()
            .and_then(|a| a.iter().map(|k| k.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
            .ok_or("`keys` must be a list of property names (strings)")?,
    };
    if let Some(bad) = keys.iter().find(|k| k.is_empty() || k.chars().any(char::is_whitespace)) {
        return Err(format!("`keys` takes property names (like ro.build.type), not `{bad}`"));
    }
    Ok(Some(keys))
}

/// `getprop` over `adb`: the binary (stock) or simee's own client (native), the same read.
pub(crate) fn getprop(adb: &sim_android::apps::Adb, keys: Option<&[String]>) -> Result<Value, String> {
    Ok(sim_core::getprop::to_json(&adb.properties()?, keys))
}

/// `setprop`'s name and value.
pub(crate) fn assignment(p: &Value) -> Result<(String, String), String> {
    sim_core::getprop::assignment(crate::params::need_str(p, "key")?, p.get("value").unwrap_or(&Value::Null))
}

/// Sets `key` and reads it back: `{key, value, prior, commands}`, `prior` null when the device had none.
pub(crate) fn setprop(sh: &impl Shell, key: &str, value: &str) -> Result<Value, String> {
    let read = || sh.run(&["getprop".to_owned()]).map(|(out, _)| sim_core::getprop::parse(&out).remove(key));
    let prior = read()?;
    let argv = ["setprop".to_owned(), key.to_owned(), value.to_owned()];
    let shown = |prefix: &[String]| [prefix, &argv[..2], &[format!("'{value}'")]].concat().join(" ");
    let mut commands = vec![shown(&[])];
    let mut said = sh.run(&argv)?.0;
    let mut now = read()?;
    if now.as_deref().unwrap_or_default() != value {
        // SELinux keeps most of them from the shell; root may set them.
        let denied = |why: String| format!("`setprop {key}` was refused ({}), and as root: {why}", said.trim());
        let prefix = sh.root_prefix().map_err(|why| denied(format!("{why}; use a google_apis or userdebug image")))?;
        if !prefix.is_empty() {
            commands.push(shown(&prefix));
            said = sh.run(&[&prefix[..], &argv[..]].concat())?.0;
            now = read()?;
        }
    }
    let now = now.unwrap_or_default();
    if now != value {
        return Err(format!("`{key}` reads `{now}` after setting `{value}`: {}", said.trim()));
    }
    Ok(json!({"key": key, "value": now, "prior": prior, "commands": commands}))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    /// A guest whose shell may set `debug.` names, and root any but `persist.locked`.
    struct Props(RefCell<BTreeMap<String, String>>);

    impl Shell for Props {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            let mut set = |key: &str, value: &str, may: bool| {
                if may {
                    self.0.borrow_mut().insert(key.into(), value.into());
                    (String::new(), Some(0))
                } else {
                    (format!("Failed to set property '{key}'\n"), Some(1))
                }
            };
            Ok(match w.as_slice() {
                ["getprop"] => (self.0.borrow().iter().map(|(k, v)| format!("[{k}]: [{v}]\n")).collect(), Some(0)),
                ["setprop", key, value] => set(key, value, key.starts_with("debug.")),
                ["su", "0", "setprop", key, value] => set(key, value, *key != "persist.locked"),
                other => return Err(format!("{other:?}")),
            })
        }
        fn root_prefix(&self) -> Result<Vec<String>, String> {
            Ok(vec!["su".into(), "0".into()])
        }
    }

    #[test]
    fn setprop_reads_back_and_goes_to_root_where_the_shell_may_not() {
        let g = Props(RefCell::new(BTreeMap::from([("persist.sys.x".to_owned(), "1".to_owned())])));
        assert_eq!(
            setprop(&g, "debug.layout", "true").expect("shell"),
            json!({"key": "debug.layout", "value": "true", "prior": null, "commands": ["setprop debug.layout 'true'"]})
        );
        let root = setprop(&g, "persist.sys.x", "2").expect("root");
        assert_eq!((&root["prior"], &root["commands"][1]), (&json!("1"), &json!("su 0 setprop persist.sys.x '2'")));
        assert_eq!(setprop(&g, "debug.layout", "").expect("cleared")["value"], "");
        let e = setprop(&g, "persist.locked", "1").expect_err("refused");
        assert!(e.contains("reads `` after setting `1`") && e.contains("Failed to set"), "{e}");
    }

    struct Fake(Result<Value, String>);

    impl Agent for Fake {
        fn request(&self, req: &Value) -> Result<Value, String> {
            assert_eq!(req, &json!({"op": "users"}));
            self.0.clone()
        }
    }

    #[test]
    fn the_native_users_result_is_stocks_shape() {
        let reply = json!({"ok": true, "current": 0, "users": [{"id": 0, "name": "Owner", "flags": 0xc13, "running": true}]});
        let v = users_native(&Fake(Ok(reply))).expect("users");
        assert_eq!(v["count"], 1);
        assert_eq!(
            v["users"][0],
            json!({"id": 0, "name": "Owner", "kind": "full", "flags": 0xc13,
            "flag_names": ["primary", "admin", "initialized", "full", "system"], "running": true, "current": true})
        );
        let e = users_native(&Fake(Err("users: java.lang.SecurityException: no".into()))).expect_err("refused");
        assert_eq!(e, "users: java.lang.SecurityException: no");
    }
}
