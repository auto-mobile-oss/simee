//! `users` and `getprop` on Android (#2474), and what `exec {root: true}` needs. Two backends
//! (#2428): stock is adb (`pm list users`, `am get-current-user`, `getprop`); native, emu's guest
//! channel, isn't built, so `backend::DECLARED` says missing and `auto` runs stock. Both reads
//! take no caller text into the guest's shell: `getprop` lists every property and the caller's
//! keys are picked here.

use serde_json::Value;

/// Why Android has no native path yet: what `backend: native` answers.
pub(crate) const NATIVE_MISSING: &str =
    "this has no native path yet (emu's guest channel for users and properties); use backend stock or auto";

/// The device's adb for a stock path: always the binary, never simee's own client.
pub(crate) fn stock_adb(d: &sim_android::Device, android: &sim_android::Android) -> Result<sim_android::apps::Adb, String> {
    d.adb_stock(android)
}

/// `users`' stock path.
pub(crate) fn users_stock(adb: &sim_android::apps::Adb) -> Result<Value, String> {
    let (users, current) = adb.users()?;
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

/// `getprop`'s stock path.
pub(crate) fn getprop_stock(adb: &sim_android::apps::Adb, keys: Option<&[String]>) -> Result<Value, String> {
    Ok(sim_core::getprop::to_json(&adb.properties()?, keys))
}
