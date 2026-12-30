//! Simulator runtimes through `tooling_stage` and `tooling_apply` (#867), as pure decisions: which
//! runtime builds a call names or the check wants, the commands that stage and add them, where a
//! stage lives, and whether a running device stands in the way. sim-api's `tooling/apple_change.rs`
//! runs the commands behind an injectable runner; nothing here touches the host.
//!
//! - **Stage**: `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath <dir>`
//!   downloads the runtime's disk image without installing it (no Apple ID needed). On Apple
//!   silicon a failure is retried once with `-architectureVariant arm64`, which Apple's forums
//!   report works where the universal download is "not available".
//! - **Apply**: `simctl runtime add <dmg> --move` ("staged, verified and mounted", cloned when it
//!   can be), then, unless declined, `simctl runtime dyld_shared_cache update <runtime id>` to build
//!   the first boot's shared cache ahead of time (it takes the runtime identifier, never the image's
//!   UUID or a build). An SDK made with the new build that a `match set` still pairs elsewhere gets
//!   the `simctl runtime match set <sdk> <build>` that fixes it, reported, never run.
//!
//! Xcode itself is never staged or applied here: it needs an Apple ID, which simee never handles
//! (`xcodes` in the user's own terminal, as `tooling_setup` prints it).

use serde_json::Value;
use sim_core::apple_runtime::Runtime;
use sim_core::platform::AppleOs;

use super::SimDevice;
use crate::tooling_apply::Use;

/// Where stages live under the state directory: `<state>/apple-staged/<os>-<build>/`.
pub const DIR: &str = "apple-staged";

/// The manifest beside a stage's disk image, written once the download finished.
pub const MANIFEST: &str = "staged.json";

/// The OSes a runtime item may name, as the inventory's `platform` names them.
pub const OSES: &[AppleOs] = &[AppleOs::Ios, AppleOs::TvOs, AppleOs::WatchOs, AppleOs::VisionOs];

/// An OS as items, `os` and the inventory's `platform` name it: `ios`, `tvOS`, `xros`.
pub fn parse_os(text: &str) -> Option<AppleOs> {
    match text.to_ascii_lowercase().as_str() {
        "xros" => Some(AppleOs::VisionOs),
        lower => OSES.iter().copied().find(|o| o.as_str() == lower),
    }
}

/// One runtime build: `ios:24B8118`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub os: AppleOs,
    pub build: String,
}

impl Item {
    /// `ios:24B8118`: how calls name it and results report it.
    pub fn id(&self) -> String {
        format!("{}:{}", self.os.as_str(), self.build)
    }

    /// `ios-24B8118`: its stage directory's name.
    pub fn dir_name(&self) -> String {
        format!("{}-{}", self.os.as_str(), self.build)
    }

    /// The name `xcodebuild -downloadPlatform` takes.
    pub fn download_name(&self) -> &'static str {
        super::download_name(self.os)
    }
}

/// A build as Apple writes them (`24K122`, `24B91016s`, `23F81a`): letters and digits, starting
/// with a digit. Checked because it becomes an argument and a directory name.
fn is_build(text: &str) -> bool {
    (3..=16).contains(&text.len()) && text.as_bytes()[0].is_ascii_digit() && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `ios:24B8118` (also `iOS:24B8118`, `xros:...`): an OS the inventory names and a build.
pub fn parse_item(text: &str) -> Result<Item, String> {
    let bad = || {
        format!(
            "'{text}' isn't a runtime build: name one as `<os>:<build>` (ios, tvos, watchos or visionos, then a build such as 24K122; \
             `tooling_check {{platform: ios}}` names the missing ones)"
        )
    };
    let (os, build) = text.trim().split_once(':').ok_or_else(bad)?;
    let os = parse_os(os).ok_or_else(bad)?;
    if !is_build(build) {
        return Err(bad());
    }
    Ok(Item { os, build: build.to_owned() })
}

/// What a stage needs to know of a wanted runtime beyond its build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub item: Item,
    /// `27.2`, when known (the SDK's version): which installed runtime the new one sits beside.
    pub version: Option<String>,
    /// Why the check wants it.
    pub reason: Option<String>,
}

/// Whether pairing `m` is missing its runtime and a download is the fix.
pub(super) fn is_download(m: &Value) -> bool {
    m["status"] == "missing" && m["fix"].as_str().is_some_and(|f| f.starts_with("xcodebuild -downloadPlatform"))
}

/// The runtimes `tooling_stage {platform: ios}` stages when no `items` are named: each SDK pairing
/// the inventory calls `missing` whose fix is a download (a mismatch an installed runtime of the
/// same version can serve is a `match set`, not a download, and is left alone).
pub fn wanted(inventory: &Value) -> Vec<Wanted> {
    let mut out: Vec<Wanted> = Vec::new();
    for m in inventory["mismatches"].as_array().into_iter().flatten() {
        if !is_download(m) {
            continue;
        }
        let Some(os) = m["platform"].as_str().and_then(|p| OSES.iter().find(|o| o.as_str() == p)) else { continue };
        let Some(build) = m["sdk_build"].as_str().filter(|b| is_build(b)) else { continue };
        let item = Item { os: *os, build: build.to_owned() };
        if out.iter().any(|w| w.item == item) {
            continue;
        }
        let version = sdk_version(m["sdk"].as_str().unwrap_or_default());
        out.push(Wanted { item, version, reason: m["reason"].as_str().map(str::to_owned) });
    }
    out.sort_by_key(|w| w.item.id());
    out
}

/// `27.2` from an SDK's canonical name (`appletvos27.2`).
fn sdk_version(sdk: &str) -> Option<String> {
    let start = sdk.find(|c: char| c.is_ascii_digit())?;
    let v = &sdk[start..];
    v.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| v.to_owned())
}

/// `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath <dir>`, with
/// `-architectureVariant arm64` for the retry. Run through `xcrun`, so simee's Xcode answers.
pub fn download_argv(item: &Item, dir: &str, arm64: bool) -> Vec<String> {
    let mut argv: Vec<String> = ["xcodebuild", "-downloadPlatform", item.download_name(), "-buildVersion", &item.build, "-exportPath", dir]
        .map(str::to_owned)
        .to_vec();
    if arm64 {
        argv.extend(["-architectureVariant".to_owned(), "arm64".to_owned()]);
    }
    argv
}

/// `simctl runtime add <dmg> --move`: the image moves (or is cloned) into CoreSimulator's store.
pub fn add_argv(dmg: &str) -> Vec<String> {
    ["simctl", "runtime", "add", dmg, "--move"].map(str::to_owned).to_vec()
}

/// `simctl runtime dyld_shared_cache update <runtime id>` (a no-op when the cache exists).
pub fn prewarm_argv(runtime_id: &str) -> Vec<String> {
    ["simctl", "runtime", "dyld_shared_cache", "update", runtime_id].map(str::to_owned).to_vec()
}

/// `simctl runtime match set <sdk> <build>`: pairs an SDK (`iphoneos27.2`) with an installed
/// runtime build, kept by CoreSimulator until changed again.
pub fn match_set_argv(sdk: &str, build: &str) -> Vec<String> {
    ["simctl", "runtime", "match", "set", sdk, build].map(str::to_owned).to_vec()
}

/// After `item` was added: each SDK made with that build that the inventory still pairs with
/// another runtime (a `match set` made earlier outlives the add), with the `match set` that pairs
/// it with the new one. Nothing when the build isn't installed. simee reports these and doesn't
/// run them: a pairing is CoreSimulator's setting for every tool, which the user chose to change.
pub fn match_after_add(inventory: &Value, item: &Item) -> Vec<Value> {
    let Some(added) = installed(inventory, item) else { return Vec::new() };
    // A runtime for one device model is never what every build of an SDK should run on (#6022).
    let general = match added["device_specific"].as_bool() {
        Some(true) => return Vec::new(),
        general => general.is_some(),
    };
    let mut out: Vec<Value> = Vec::new();
    for m in inventory["mismatches"].as_array().into_iter().flatten() {
        if m["platform"] != item.os.as_str() || m["sdk_build"].as_str() != Some(item.build.as_str()) || m["status"] == "match" {
            continue;
        }
        let Some(sdk) = m["sdk"].as_str() else { continue };
        // Only a real override: the chosen build differs from the SDK's own default. With no
        // chosen build (`uses` null) or no known default, nothing was set by the user.
        let (Some(uses), Some(default)) = (m["runtime"].as_str(), m["default_build"].as_str()) else { continue };
        if uses == default {
            continue;
        }
        if out.iter().any(|o| o["sdk"] == sdk) {
            continue;
        }
        let mut row = serde_json::json!({"sdk": sdk, "xcode": m["xcode"], "uses": m["runtime"]});
        if general {
            row["fix"] = command(&match_set_argv(sdk, &item.build)).into();
        } else {
            row["no_fix"] =
                "which devices the new runtime runs couldn't be read, so pairing every build of the SDK with it isn't offered".into();
        }
        out.push(row);
    }
    out
}

/// The command line a person would type, `xcrun` first.
pub fn command(argv: &[String]) -> String {
    let mut parts = vec!["xcrun".to_owned()];
    parts.extend(argv.iter().map(|a| sim_core::shell::quote(a)));
    parts.join(" ")
}

/// The one disk image a finished download left in its export directory, among `entries` (name,
/// bytes). None, or more than one, is an error: simee adds only what it can name.
pub fn pick_dmg(entries: &[(String, u64)]) -> Result<(String, u64), String> {
    let dmgs: Vec<&(String, u64)> =
        entries.iter().filter(|(n, _)| n.to_ascii_lowercase().ends_with(".dmg") && !n.starts_with('.')).collect();
    match dmgs.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err("the download finished but left no .dmg in its export directory".into()),
        many => Err(format!(
            "the export directory holds {} disk images ({}), so which one to add can't be told",
            many.len(),
            many.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// A version in an exported image's name (`iphonesimulator_26.5_23F77.dmg` gives `26.5`), when it
/// carries one. A hint only: the name isn't a documented format.
pub fn version_in_name(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".dmg").unwrap_or(name);
    stem.split(['_', '-', ' '])
        .find(|p| p.contains('.') && p.split('.').all(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit())))
        .map(str::to_owned)
}

/// The inventory's runtime item for `item`, when that build is installed.
pub fn installed<'a>(inventory: &'a Value, item: &Item) -> Option<&'a Value> {
    inventory["items"]
        .as_array()?
        .iter()
        .find(|i| i["kind"] == "sim_runtime" && i["platform"] == item.os.as_str() && i["revision"].as_str() == Some(item.build.as_str()))
}

/// Whether a running device uses what adding `item` could replace: installed runtimes of the same
/// OS and `version` (a general runtime, not a device-specific one). With no version known, every
/// runtime of that OS counts: simee can't show the add leaves them alone, so it doesn't assume so.
pub fn replaced_use(inventory: &Value, item: &Item, version: Option<&str>) -> Use {
    let mut busy: Vec<String> = Vec::new();
    let mut unknown = false;
    for i in inventory["items"].as_array().into_iter().flatten() {
        if i["kind"] != "sim_runtime" || i["platform"] != item.os.as_str() {
            continue;
        }
        if version.is_some_and(|v| i["version"].as_str() != Some(v)) {
            continue;
        }
        match i["in_use"].as_bool() {
            Some(true) => busy.extend(i["in_use_by"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_owned))),
            Some(false) => {}
            None => unknown = true,
        }
    }
    if !busy.is_empty() {
        busy.sort();
        busy.dedup();
        Use::Busy(busy)
    } else if unknown {
        Use::Unknown
    } else {
        Use::Idle
    }
}

/// Why `simctl runtime delete <image_id>` must not run now, `None` when it may: simctl itself
/// shuts down booted devices on the runtime first, so simee checks every device set it knows right
/// before the call. A runtime the list doesn't name, or a set that can't be listed, refuses too:
/// what can't be accounted for isn't assumed idle.
pub fn delete_blocked(image_id: &str, runtimes: &[Runtime], sets: &[(String, Result<Vec<SimDevice>, String>)]) -> Option<String> {
    let Some(r) = runtimes.iter().find(|r| r.image_id.eq_ignore_ascii_case(image_id)) else {
        return Some(format!("simctl no longer lists runtime image {image_id}: nothing was deleted"));
    };
    let mut booted: Vec<&str> = Vec::new();
    for (path, devices) in sets {
        match devices {
            Ok(list) => booted.extend(list.iter().filter(|d| d.runtime_id == r.runtime_id && d.booted()).map(|d| d.udid.as_str())),
            Err(e) => {
                return Some(format!(
                    "the device set {path} can't be listed ({e}), so whether a device runs {} can't be told",
                    r.runtime_id
                ));
            }
        }
    }
    if booted.is_empty() {
        None
    } else {
        Some(format!(
            "{} {} {} booted on {} ({} {}); simctl would shut {} down: stop {} first",
            booted.len(),
            if booted.len() == 1 { "device is" } else { "devices are" },
            booted.join(", "),
            r.runtime_id,
            r.version,
            r.build,
            if booted.len() == 1 { "it" } else { "them" },
            if booted.len() == 1 { "it" } else { "them" },
        ))
    }
}

#[cfg(test)]
mod tests {
    use sim_core::apple_runtime::parse_runtimes;
    use sim_core::support::Version;

    use super::super::{DeviceSet, Inventory, Xcode, inventory, parse_devices, parse_matches};
    use super::*;

    // The fixtures stay with `sim_core::apple_runtime`'s own.
    const RUNTIMES: &str = include_str!("../../../sim-core/testdata/simctl-runtime-list-xcode27.2.json");
    const TYPES: &str = include_str!("../../../sim-core/testdata/simctl-list-runtimes-types-xcode27.2.json");
    const MATCHES: &str = include_str!("../../../sim-core/testdata/simctl-runtime-match-list-xcode27.2.json");
    const DEVICES: &str = include_str!("../../../sim-core/testdata/simctl-list-devices-xcode27.2.json");

    fn fixture() -> Value {
        let xcode = Xcode {
            app: "/Applications/Xcode-27.2.0.app".into(),
            version: Some(Version::new(27, 2, 0)),
            build: Some("27B52".into()),
            bytes: None,
            selected: false,
            simee: true,
            matches: parse_matches(MATCHES),
        };
        let sets = vec![DeviceSet {
            path: "/Users/USER/Library/Developer/CoreSimulator/Devices".into(),
            sources: vec!["default"],
            exists: true,
            devices: parse_devices(DEVICES),
        }];
        inventory(
            &Inventory {
                xcodes: vec![xcode],
                runtimes: parse_runtimes(RUNTIMES),
                device_types: super::super::parse_device_types(TYPES),
                sets,
                sizes: false,
                goldens: Vec::new(),
                goldens_error: None,
            },
            None,
        )
    }

    #[test]
    fn items_name_an_os_and_a_build() {
        assert_eq!(parse_item("ios:24B8118"), Ok(Item { os: AppleOs::Ios, build: "24B8118".into() }));
        assert_eq!(parse_item("tvOS:24K122").map(|i| i.id()), Ok("tvos:24K122".into()));
        assert_eq!(parse_item("xros:24N120").map(|i| i.os), Ok(AppleOs::VisionOs));
        assert_eq!(parse_item("visionos:23O470").map(|i| i.download_name()), Ok("visionOS"));
        for bad in ["ios", "ios:", "ios:24K122;rm", "ios:../x", "android:24K122", "carplay:24K122", "ios:K122", "ios:24 K"] {
            assert!(parse_item(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_item("watchos:24S118").map(|i| i.dir_name()), Ok("watchos-24S118".into()));
    }

    #[test]
    fn the_commands_are_xcodebuild_and_simctl_through_xcrun() {
        let item = parse_item("tvos:24K122").expect("item");
        let argv = download_argv(&item, "/s/apple-staged/tvos-24K122", false);
        assert_eq!(command(&argv), "xcrun xcodebuild -downloadPlatform tvOS -buildVersion 24K122 -exportPath /s/apple-staged/tvos-24K122");
        assert_eq!(download_argv(&item, "/d", true)[7..], ["-architectureVariant", "arm64"]);
        assert_eq!(command(&add_argv("/d/a b.dmg")), "xcrun simctl runtime add '/d/a b.dmg' --move");
        assert_eq!(
            command(&prewarm_argv("com.apple.CoreSimulator.SimRuntime.tvOS-27-2")),
            "xcrun simctl runtime dyld_shared_cache update com.apple.CoreSimulator.SimRuntime.tvOS-27-2"
        );
        assert_eq!(command(&match_set_argv("appletvos27.2", "24K122")), "xcrun simctl runtime match set appletvos27.2 24K122");
    }

    #[test]
    fn an_sdk_still_paired_elsewhere_after_the_add_gets_a_match_set_not_run() {
        // iOS 27.2's SDK (24B8118) uses 24B8117 here. Before 24B8118 is installed: nothing to pair.
        let item = parse_item("ios:24B8118").expect("item");
        let mut inv = fixture();
        assert_eq!(match_after_add(&inv, &item), Vec::<Value>::new());
        let items = inv["items"].as_array_mut().expect("items");
        items.push(serde_json::json!({"kind": "sim_runtime", "platform": "ios", "revision": "24B8118", "version": "27.2", "device_specific": false}));
        let m = match_after_add(&inv, &item);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0]["sdk"], "iphoneos27.2");
        assert_eq!(m[0]["uses"], "24B8117");
        assert_eq!(m[0]["fix"], "xcrun simctl runtime match set iphoneos27.2 24B8118");
        // For one device model only: never; not known: said, with no command.
        let last = inv["items"].as_array().expect("items").len() - 1;
        inv["items"][last]["device_specific"] = true.into();
        assert_eq!(match_after_add(&inv, &item), Vec::<Value>::new());
        inv["items"][last]["device_specific"] = Value::Null;
        let m = match_after_add(&inv, &item);
        assert!(m[0].get("fix").is_none() && m[0]["no_fix"].is_string(), "{m:?}");
        // Another OS's build, or one no SDK was made with, pairs nothing.
        assert!(match_after_add(&inv, &parse_item("tvos:24B8118").expect("item")).is_empty());
        assert!(match_after_add(&inv, &parse_item("ios:24B9999").expect("item")).is_empty());
    }

    #[test]
    fn a_default_that_differs_is_not_an_override_and_a_chosen_build_is() {
        let item = parse_item("ios:24B8118").expect("item");
        let mut inv = fixture();
        inv["items"]
            .as_array_mut()
            .expect("items")
            .push(serde_json::json!({"kind": "sim_runtime", "platform": "ios", "revision": "24B8118", "version": "27.2", "device_specific": false}));
        let row = |inv: &mut Value| {
            inv["mismatches"].as_array_mut().expect("rows").iter_mut().find(|m| m["sdk"] == "iphoneos27.2").expect("row").take()
        };
        let mut base = row(&mut inv);
        let mut with = |runtime: Value, default: Value| {
            base["runtime"] = runtime;
            base["default_build"] = default;
            let mut i = inv.clone();
            i["mismatches"] = serde_json::json!([base.clone()]);
            match_after_add(&i, &item)
        };
        // simctl's own default differs from the SDK build and nothing was set: not reported.
        assert!(with("24B8117".into(), "24B8117".into()).is_empty());
        // A `match set` to another build than the default: reported.
        assert_eq!(with("24B8117".into(), "24B8116".into()).len(), 1);
        // No chosen build, or no known default: nothing to blame.
        assert!(with(Value::Null, "24B8116".into()).is_empty());
        assert!(with("24B8117".into(), Value::Null).is_empty());
    }

    #[test]
    fn this_macs_inventory_wants_no_download() {
        // tvOS 27.2's SDK wants 24K122 and 24K150 is installed: a `match set`, not a download.
        // iOS 27.2's SDK uses 24B8117 in place of its own 24B8118: a substitute, not missing.
        assert_eq!(wanted(&fixture()), vec![]);
    }

    #[test]
    fn a_missing_pairing_with_a_download_fix_is_wanted_once() {
        let mut inv = fixture();
        let m = serde_json::json!({"xcode": "xcode-27.2.0", "sdk": "xros27.3", "platform": "visionos", "sdk_build": "24N200",
            "status": "missing", "fix": "xcodebuild -downloadPlatform visionOS -buildVersion 24N200", "reason": "paired with nothing"});
        let set = serde_json::json!({"sdk": "appletvos27.2", "platform": "tvos", "sdk_build": "24K122", "status": "missing",
            "fix": "xcrun simctl runtime match set appletvos27.2 24K150"});
        inv["mismatches"] = serde_json::json!([m.clone(), m, set]);
        let w = wanted(&inv);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].item.id(), "visionos:24N200");
        assert_eq!(w[0].version.as_deref(), Some("27.3"));
        assert_eq!(w[0].reason.as_deref(), Some("paired with nothing"));
    }

    #[test]
    fn one_dmg_is_picked_and_anything_else_is_an_error() {
        let one = vec![("appletvsimulator_27.2_24K122.dmg".to_owned(), 3), (".partial".to_owned(), 1), ("log.txt".to_owned(), 1)];
        assert_eq!(pick_dmg(&one), Ok(("appletvsimulator_27.2_24K122.dmg".to_owned(), 3)));
        assert!(pick_dmg(&[]).expect_err("none").contains("no .dmg"));
        let two = vec![("a.dmg".to_owned(), 1), ("b.DMG".to_owned(), 1)];
        assert!(pick_dmg(&two).expect_err("two").contains("2 disk images"));
        assert_eq!(version_in_name("appletvsimulator_27.2_24K122.dmg").as_deref(), Some("27.2"));
        assert_eq!(version_in_name("iOS_26.5.1_Simulator_Runtime.dmg").as_deref(), Some("26.5.1"));
        assert_eq!(version_in_name("runtime.dmg"), None);
    }

    #[test]
    fn an_installed_build_is_found_and_the_booted_watch_runtime_is_busy() {
        let inv = fixture();
        assert!(installed(&inv, &parse_item("tvos:24K150").expect("item")).is_some());
        assert!(installed(&inv, &parse_item("tvos:24K122").expect("item")).is_none());
        // The fixture's one booted device is a watch on watchOS 27.2.
        let watch = parse_item("watchos:24S200").expect("item");
        let Use::Busy(by) = replaced_use(&inv, &watch, Some("27.2")) else { panic!("busy") };
        assert_eq!(by, ["D72DC2DF-4543-499F-A00F-C678ABD873F3"]);
        assert_eq!(replaced_use(&inv, &watch, Some("27.3")), Use::Idle, "a new version sits beside");
        assert!(matches!(replaced_use(&inv, &watch, None), Use::Busy(_)), "an unknown version counts every watchOS runtime");
        assert_eq!(replaced_use(&inv, &parse_item("tvos:24K122").expect("item"), None), Use::Idle);
        let mut unknown = inv.clone();
        for i in unknown["items"].as_array_mut().expect("items") {
            i["in_use"] = Value::Null;
            i["in_use_by"] = serde_json::json!([]);
        }
        assert_eq!(replaced_use(&unknown, &watch, Some("27.2")), Use::Unknown);
    }

    #[test]
    fn a_delete_waits_for_booted_devices_and_sets_it_cant_list() {
        let runtimes = parse_runtimes(RUNTIMES).expect("runtimes");
        let devices = parse_devices(DEVICES).expect("devices");
        let sets = vec![("/default".to_owned(), Ok(devices.clone()))];
        // watchOS 27.2 (02D202E8...) has the booted watch.
        let why = delete_blocked("02D202E8-2AF5-485E-9DAA-6078E0A2FDA1", &runtimes, &sets).expect("blocked");
        assert!(why.contains("D72DC2DF-4543-499F-A00F-C678ABD873F3") && why.contains("watchOS-27-2"), "{why}");
        assert_eq!(delete_blocked("9f28042a-241a-44a6-a046-2e13770f8376", &runtimes, &sets), None, "iOS 26.5: nothing booted");
        assert!(delete_blocked("00000000-0000-0000-0000-000000000000", &runtimes, &sets).expect("gone").contains("no longer lists"));
        let broken = vec![("/default".to_owned(), Ok(devices)), ("/other".to_owned(), Err("timed out".to_owned()))];
        assert!(delete_blocked("9F28042A-241A-44A6-A046-2E13770F8376", &runtimes, &broken).expect("unlisted").contains("/other"));
    }
}
