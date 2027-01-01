//! The app-file methods (`containers`, `ls`, `read`, `write`, `rm`, `du`, `clear_container`) on
//! Android devices, with iOS's parameters and results: `sim_android::files` does the work, over
//! adb (`run-as` for a debuggable app, root otherwise, `adb root` only with `root: true`; paths
//! confined to one app's container, relative to the device's `/` as iOS's are to its data dir).

use base64::Engine;
use serde_json::{Value, json};
use sim_android::files::Allow;
use sim_android::{Android, Device};

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module answers.
pub const METHODS: &[&str] = &["containers", "ls", "read", "write", "rm", "du", "clear_container"];

/// What a file call reads from its parameters, as the handler needs it.
struct Request<'a> {
    allow: Allow,
    /// `ls` and `du` without a path mean the root, as iOS's do: here the device's `/` is in no
    /// app's container, so an empty path lists (and sizes) the app data dirs that can be read.
    path: &'a str,
    /// What `write` writes.
    bytes: Vec<u8>,
}

/// `method`'s parameters, checked before anything reaches the device: the flags, the path (a place
/// in an app's container the method may change, where it changes) and what `write` writes.
/// [`early`] reads it before a parked device is unparked.
fn request<'a>(method: &str, p: &'a Value) -> Result<Request<'a>, String> {
    // `root: true` lets a call run `adb root` (it restarts adbd, dropping the device's forwards);
    // `pm_clear: true` lets clear_container run `pm clear`. Neither is done unasked.
    let allow = Allow {
        adb_root: opt_bool(p, "root")?.unwrap_or(false),
        pm_clear: method == "clear_container" && opt_bool(p, "pm_clear")?.unwrap_or(false),
        offer_adb_root: true,
    };
    let mut req = Request { allow, path: str_param(p, "path").unwrap_or(""), bytes: Vec::new() };
    match method {
        "containers" => crate::backend::refuse_on_bypass(method, p, "on Android")?,
        "ls" | "du" => {
            if !req.path.is_empty() {
                sim_android::files::locate(req.path)?;
            }
        }
        "read" => {
            req.path = need_str(p, "path")?;
            sim_android::files::locate(req.path)?;
        }
        "write" => {
            req.path = need_str(p, "path")?;
            req.bytes = crate::refuse_early::file_bytes(p)?;
            sim_android::files::writable_file(req.path)?;
        }
        "rm" => {
            req.path = need_str(p, "path")?;
            sim_android::files::removable(req.path)?;
        }
        _ => {
            req.path = need_str(p, "path")?;
            sim_android::files::clearable(req.path, allow.pm_clear)?;
        }
    }
    Ok(req)
}

/// What a file call is refused for by its parameters alone ([`crate::android::EARLY`]).
pub fn early(method: &str, p: &Value) -> Result<(), String> {
    request(method, p).map(drop)
}

/// Answers one of [`METHODS`] for the running device `d`. Parameters are read before adb runs.
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let b64 = &base64::engine::general_purpose::STANDARD;
    let null = |r: Result<(), String>| r.map(|()| Value::Null);
    let Request { allow, path, bytes } = request(method, p)?;
    match method {
        "containers" => {
            let sizes = opt_bool(p, "sizes")?.unwrap_or(false);
            let apps = d.adb(android)?.containers(sizes, allow)?;
            Ok(Value::Array(
                apps.into_iter()
                    .map(|a| {
                        json!({"bundle_id": a.package, "data": a.data, "bundle": a.bundle, "data_bytes": a.data_bytes,
                            "bundle_bytes": a.bundle_bytes})
                    })
                    .collect(),
            ))
        }
        "ls" => {
            let entries = d.adb(android)?.ls(path, allow)?;
            Ok(Value::Array(entries.into_iter().map(|e| json!({"name": e.name, "dir": e.dir, "bytes": e.bytes})).collect()))
        }
        "read" => {
            let bytes = d.adb(android)?.read_file(path, allow)?;
            Ok(json!({"bytes": bytes.len(), "base64": b64.encode(&bytes), "text": String::from_utf8(bytes).ok()}))
        }
        "write" => null(d.adb(android)?.write_file(path, &bytes, allow)),
        "rm" => null(d.adb(android)?.remove(path, allow)),
        "du" => Ok(json!({"bytes": d.adb(android)?.du(path, allow)?})),
        _ => null(d.adb(android)?.clear_container(path, allow)),
    }
}
