//! `users` and `getprop` on Android (#2474), and what `exec {root: true}` needs. Two backends
//! (#2428). `users`: stock is adb (`pm list users`, `am get-current-user`); native is simee's
//! guest agent (`sim_android::settings_agent`, the app_process server `settings`, `content` and
//! `ime` use) calling IUserManager and ActivityManager, from API 30 (the agent's floor). `getprop`:
//! stock is the `adb` binary's `getprop`; native is the same read over simee's own adb client
//! (devices simee's emu runs; Java has no call that lists every property). Each path reads into one
//! result (`sim_core::android_users::to_json`, `sim_core::getprop::to_json`). Neither read takes
//! caller text into the guest's shell: `getprop` lists every property and the caller's keys are
//! picked here.

use serde_json::Value;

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

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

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
