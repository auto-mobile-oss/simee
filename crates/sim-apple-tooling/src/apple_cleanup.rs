//! `tooling_cleanup` on iOS (#864): what an Apple cleanup may offer, judged from the Apple
//! inventory (`apple_tooling::inventory`'s items) and nothing else. Pure: `sim-api` reads the
//! device directories and runs `simctl runtime delete`.
//!
//! Two things are offered, never a device and never an app's own data: the **caches** of a
//! device that is not running (`Library/Caches` and `tmp` in each app, plugin and app-group
//! container: what the app rebuilds), and **runtimes** no device uses and no installed Xcode's
//! SDK is paired with. Anything the inventory can't settle is kept, with the reason.

use serde_json::Value;

/// The container directories under a device's `data/`, each holding one directory per container.
pub const CONTAINER_ROOTS: &[&str] = &["Containers/Data/Application", "Containers/Data/PluginKitPlugin", "Containers/Shared/AppGroup"];

/// What is emptied inside each container: the cache and temp directories.
pub const CLEARED: &[&str] = &["Library/Caches", "tmp"];

/// What `sim-api` reads of the whole inventory before it judges a runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// Installed Xcodes: with none, nothing says which runtimes an SDK needs.
    pub xcodes: usize,
    /// The inventory reported an error (a pairing or a device set couldn't be read).
    pub unreadable: bool,
}

impl Context {
    pub fn of(inventory: &Value) -> Context {
        let items = inventory["items"].as_array().map_or(&[][..], Vec::as_slice);
        Context {
            xcodes: items.iter().filter(|i| i["kind"] == "xcode").count(),
            unreadable: inventory["errors"].as_array().is_some_and(|e| !e.is_empty()),
        }
    }
}

fn who(item: &Value, key: &str) -> Vec<String> {
    item[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// Why a `sim_device` item's caches stay: `None` when they may be cleared. A golden's never do
/// (`ios_golden`, or a device carrying its `golden` record): its clones start from them.
pub fn device_kept(item: &Value) -> Option<String> {
    if item["kind"] == "ios_golden" || item.get("golden").is_some_and(Value::is_object) {
        return sim_core::tooling_cleanup::never_planned_why("ios_golden").map(str::to_owned);
    }
    match item["in_use"].as_bool() {
        Some(false) => None,
        Some(true) => Some("the device is booted: its apps are using their caches".into()),
        None => Some("can't tell whether the device is running".into()),
    }
}

/// Why a `sim_runtime` item stays: `None` when nothing uses or needs it and `simctl` may delete it.
pub fn runtime_kept(item: &Value, ctx: Context) -> Option<String> {
    if item["managed"].as_bool() != Some(true) {
        return Some("simctl won't delete it (bundled with an Xcode, or in use by the system)".into());
    }
    match item["in_use"].as_bool() {
        Some(false) => {}
        Some(true) => return Some(format!("a booted device runs it ({})", who(item, "in_use_by").join(", "))),
        None => return Some("can't tell whether a device uses it: a device set couldn't be listed".into()),
    }
    let refs: Vec<String> = item["referenced_by"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| match r["kind"].as_str() {
            Some("sdk") => format!("{} of {}", r["id"].as_str().unwrap_or("an SDK"), r["xcode"].as_str().unwrap_or("an Xcode")),
            _ => format!("device {}", r["id"].as_str().unwrap_or("?")),
        })
        .collect();
    if !refs.is_empty() {
        return Some(format!("needed by {}", refs.join(", ")));
    }
    if ctx.xcodes == 0 {
        return Some("no Xcode is installed to say which runtimes it needs".into());
    }
    if ctx.unreadable {
        return Some("the inventory has errors (see `errors`): what needs it isn't certain".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const OK: Context = Context { xcodes: 1, unreadable: false };

    fn runtime() -> Value {
        json!({"kind": "sim_runtime", "id": "rt", "managed": true, "in_use": false, "in_use_by": [], "referenced_by": []})
    }

    #[test]
    fn a_goldens_caches_stay() {
        let idle = json!({"kind": "sim_device", "id": "U1", "in_use": false});
        assert_eq!(device_kept(&idle), None);
        let golden = json!({"kind": "ios_golden", "id": "G1", "in_use": false, "golden": {"runtime_build": "1"}});
        assert!(device_kept(&golden).is_some_and(|w| w.contains("golden")));
    }

    #[test]
    fn an_unused_runtime_may_go() {
        assert_eq!(runtime_kept(&runtime(), OK), None);
    }

    #[test]
    fn a_runtime_a_device_or_an_sdk_needs_stays() {
        let mut r = runtime();
        r["referenced_by"] = json!([{"kind": "sim_device", "id": "U1", "set": "/s"}]);
        assert_eq!(runtime_kept(&r, OK).as_deref(), Some("needed by device U1"));
        r["referenced_by"] = json!([{"kind": "sdk", "id": "iphoneos27.2", "xcode": "Xcode 27.2.0"}]);
        assert!(runtime_kept(&r, OK).expect("kept").contains("iphoneos27.2 of Xcode 27.2.0"));
    }

    #[test]
    fn what_cannot_be_settled_stays() {
        let mut r = runtime();
        r["in_use"] = Value::Null;
        assert!(runtime_kept(&r, OK).expect("kept").contains("can't tell"));
        let mut r = runtime();
        r["managed"] = json!(false);
        assert!(runtime_kept(&r, OK).expect("kept").contains("won't delete"));
        r = runtime();
        r["in_use"] = json!(true);
        r["in_use_by"] = json!(["U9"]);
        assert!(runtime_kept(&r, OK).expect("kept").contains("U9"));
        assert!(runtime_kept(&runtime(), Context { xcodes: 0, unreadable: false }).is_some());
        assert!(runtime_kept(&runtime(), Context { xcodes: 1, unreadable: true }).is_some());
    }

    #[test]
    fn a_booted_device_keeps_its_caches() {
        assert_eq!(device_kept(&json!({"in_use": false})), None);
        assert!(device_kept(&json!({"in_use": true})).is_some());
        assert!(device_kept(&json!({"in_use": null})).is_some());
    }

    #[test]
    fn the_context_reads_xcodes_and_errors() {
        let inv = json!({"items": [{"kind": "xcode"}, {"kind": "sim_runtime"}], "errors": ["x"]});
        assert_eq!(Context::of(&inv), Context { xcodes: 1, unreadable: true });
        assert_eq!(Context::of(&json!({"items": []})), Context::default());
    }
}
