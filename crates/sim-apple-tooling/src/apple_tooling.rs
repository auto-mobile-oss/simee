//! Apple's tools as `tooling_inventory` and `tooling_check` see them (#865, design in
//! docs/research/tooling-updates.md): what `xcrun simctl runtime list -j`, `simctl runtime match
//! list -j`, `simctl list devices -j` and `xcodes list|runtimes` print, parsed, and put together
//! as inventory items and check results. Pure: the caller runs the commands (sim-api's
//! `tooling/apple.rs`, macOS only) and reads the Xcode apps' plists; fixtures from one Mac (Xcode
//! 27.2, xcodes 2.2.1) in sim-core's `testdata/` test it on every host. The runtime list itself is
//! parsed in `sim_core::apple_runtime`, which `sim_core::runtime_why` shares.
//!
//! `simctl runtime match list` says which runtime build each of an Xcode's SDKs is paired with
//! (`chosenRuntimeBuild`). A pairing to a build that isn't installed is a mismatch: on the Mac the
//! fixtures come from, the tvOS 27.2 SDK (24K122) is paired with 24K122, but the installed tvOS
//! 27.2 runtime is 24K150. A point release's SDK is different (#6022): Xcode 26.6's iOS SDK is 26.5.1
//! (23F81a), a build Apple publishes no runtime for, and it runs on the 26.5 runtime (23F77), so the
//! installed general runtime of the same major.minor is a `substitute`.
//!
//! [`stage`] holds what staging and adding a runtime decide (#867).

pub mod stage;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sim_core::apple_runtime::{Runtime, os_of_platform, text, unix_time, version_of};
use sim_core::platform::AppleOs;
use sim_core::support::Version;

use crate::runtime_catalog::{Arch, Catalog};

/// The OS xcodes names in its headings and lines (`iOS`, `tvOS`, `watchOS`, `visionOS`).
fn os_of_label(label: &str) -> Option<AppleOs> {
    [AppleOs::Ios, AppleOs::TvOs, AppleOs::WatchOs, AppleOs::VisionOs].into_iter().find(|os| os.label() == label)
}

/// The name `xcodebuild -downloadPlatform` takes for an OS.
fn download_name(os: AppleOs) -> &'static str {
    match os {
        AppleOs::VisionOs => "visionOS",
        other => other.label(),
    }
}

/// One SDK of an Xcode and the runtime build it is paired with (`simctl runtime match list -j`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkMatch {
    /// The SDK's canonical name: `iphoneos27.2`.
    pub sdk: String,
    pub os: Option<AppleOs>,
    pub sdk_version: String,
    pub sdk_build: String,
    pub default_build: Option<String>,
    /// The build simctl uses for it: the default, or what `simctl runtime match set` chose.
    pub chosen_build: Option<String>,
}

/// `simctl runtime match list -j`, ordered by SDK name.
pub fn parse_matches(json: &str) -> Result<Vec<SdkMatch>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("simctl runtime match list -j: {e}"))?;
    let map = v.as_object().ok_or("simctl runtime match list -j: not an object")?;
    Ok(map
        .iter()
        .map(|(sdk, m)| SdkMatch {
            sdk: sdk.clone(),
            os: m.get("platform").and_then(Value::as_str).and_then(os_of_platform),
            sdk_version: text(m, "sdkVersion").unwrap_or_default(),
            sdk_build: text(m, "sdkBuild").unwrap_or_default(),
            default_build: text(m, "defaultBuild"),
            chosen_build: text(m, "chosenRuntimeBuild"),
        })
        .collect())
}

/// How an SDK's paired runtime stands against what is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchStatus {
    /// The SDK's own build is installed and chosen.
    Match,
    /// Another installed build is used: chosen (simctl's default, or `match set`), or of the SDK's
    /// release where the chosen one isn't installed. It works, but isn't the build the SDK was made
    /// with.
    Substitute,
    /// The chosen build isn't installed (or nothing is chosen), and no other is known to serve.
    Missing,
}

impl MatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchStatus::Match => "match",
            MatchStatus::Substitute => "substitute",
            MatchStatus::Missing => "missing",
        }
    }
}

/// One SDK's pairing, judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchCheck {
    pub sdk: SdkMatch,
    pub status: MatchStatus,
    /// The installed runtimes of the SDK's OS, as `(version, build)`, newest first.
    pub installed: Vec<(String, String)>,
    pub reason: Option<String>,
    /// A command that would fix it (simee runs none).
    pub fix: Option<String>,
    /// The installed build that serves the SDK in place of a paired one that isn't installed.
    pub served_by: Option<String>,
    /// Whether Apple's catalog lists the SDK's build, when a download is the only fix left; `None`:
    /// not asked.
    pub published: Option<bool>,
}

/// The device types each runtime runs, by runtime identifier.
pub type DeviceTypes = BTreeMap<String, Vec<String>>;

/// `simctl list runtimes -j`: each runtime's `supportedDeviceTypes` (`simctl runtime list` has none).
pub fn parse_device_types(json: &str) -> Result<DeviceTypes, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("simctl list runtimes -j: {e}"))?;
    let list = v.get("runtimes").and_then(Value::as_array).ok_or("simctl list runtimes -j: no `runtimes`")?;
    Ok(list
        .iter()
        .filter_map(|r| {
            let types = r.get("supportedDeviceTypes")?.as_array()?;
            Some((text(r, "identifier")?, types.iter().filter_map(|t| text(t, "identifier")).collect()))
        })
        .collect())
}

/// What judging a pairing reads besides the runtimes installed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Known<'a> {
    /// `None`: couldn't be read, so no runtime is shown to be a general one.
    pub device_types: Option<&'a DeviceTypes>,
    /// Apple's catalog and the architecture of the Mac that would run its runtimes; `None`: not
    /// asked, so whether a build is published isn't known.
    pub catalog: Option<(&'a Catalog, Arch)>,
}

impl Known<'_> {
    fn types(&self, r: &Runtime) -> Option<&Vec<String>> {
        self.device_types?.get(&r.runtime_id).filter(|t| !t.is_empty())
    }

    /// Whether `r` serves only special hardware: its identifier names a model
    /// (`iOS-27-2-iPhone19-4`), or it runs a single device type or only folding ones (the 27.1
    /// runtime 24A94425 is named `iOS-27-1` and runs only the iPhone Duo). visionOS has one model, so
    /// one type there is every device. `None`: its device types aren't known.
    pub fn device_specific(&self, r: &Runtime) -> Option<bool> {
        if r.device_specific() {
            return Some(true);
        }
        let types = self.types(r)?;
        Some(r.os != Some(AppleOs::VisionOs) && (types.len() == 1 || types.iter().all(|t| sim_core::duo::folds(t))))
    }

    /// The models `r` runs, for a sentence.
    fn models(&self, r: &Runtime) -> String {
        match self.types(r) {
            Some(t) => t.iter().map(|t| t.rsplit('.').next().unwrap_or(t).replace('-', " ")).collect::<Vec<_>>().join(", "),
            None => "one device model".to_owned(),
        }
    }
}

/// Each SDK of `matches` against the `runtimes` installed.
pub fn check_matches(matches: &[SdkMatch], runtimes: &[Runtime], known: &Known) -> Vec<MatchCheck> {
    matches
        .iter()
        .map(|m| {
            let mut same_os: Vec<&Runtime> = runtimes.iter().filter(|r| r.os.is_some() && r.os == m.os).collect();
            same_os.reverse();
            let installed: Vec<(String, String)> = same_os.iter().map(|r| (r.version.clone(), r.build.clone())).collect();
            let label = m.os.map_or("an unknown platform's", AppleOs::label);
            let wanted = m.chosen_build.as_deref().or(m.default_build.as_deref());
            let have = |b: &str| same_os.iter().any(|r| r.build == b);
            // Another build serves only when simctl can use it.
            let serves = |b: &str| same_os.iter().any(|r| r.build == b && ready(r));
            let (status, reason, fix) = match wanted {
                Some(b) if have(b) && b == m.sdk_build => (MatchStatus::Match, None, None),
                Some(b) if serves(b) => (
                    MatchStatus::Substitute,
                    Some(format!("the {label} {} SDK ({}) uses runtime {b}, not its own build", m.sdk_version, m.sdk_build)),
                    None,
                ),
                _ => return not_installed(m, wanted, &same_os, installed, known),
            };
            MatchCheck { sdk: m.clone(), status, installed, reason, fix, served_by: None, published: None }
        })
        .collect()
}

/// Whether simctl can use `r`.
fn ready(r: &Runtime) -> bool {
    r.state == "Ready"
}

/// The verdict on an SDK whose paired build (`wanted`) isn't installed (or can't be used), from
/// `same_os`, the installed runtimes of its OS, newest first.
fn not_installed(m: &SdkMatch, wanted: Option<&str>, same_os: &[&Runtime], installed: Vec<(String, String)>, known: &Known) -> MatchCheck {
    let label = m.os.map_or("an unknown platform's", AppleOs::label);
    let list = if installed.is_empty() {
        "none".to_owned()
    } else {
        installed.iter().map(|(v, b)| format!("{v} ({b})")).collect::<Vec<_>>().join(", ")
    };
    let wants = wanted.map_or_else(|| "no runtime".to_owned(), |b| format!("runtime {b}"));
    let paired = same_os.iter().find(|r| Some(r.build.as_str()) == wanted);
    let missing = paired.map_or_else(|| "isn't installed".to_owned(), |r| format!("simctl says is {}", r.state));
    let mut reason = format!(
        "the {label} {} SDK ({}) is paired with {wants}, which {missing}; installed {label} runtimes: {list}",
        m.sdk_version, m.sdk_build
    );
    let sdk = version_of(&m.sdk_version);
    // The release (27.2) is what pairs: a point release's SDK (26.5.1) runs on the 26.5 runtime.
    let same_release: Vec<&Runtime> = same_os
        .iter()
        .copied()
        .filter(|r| {
            r.version == m.sdk_version || sdk.zip(version_of(&r.version)).is_some_and(|(a, b)| (a.major, a.minor) == (b.major, b.minor))
        })
        .collect();
    let general = |r: &&&Runtime| ready(r) && known.device_specific(r) == Some(false);
    let exact = same_release.iter().filter(|r| r.version == m.sdk_version).find(general);
    let mut out =
        MatchCheck { sdk: m.clone(), status: MatchStatus::Missing, installed, reason: None, fix: None, served_by: None, published: None };
    if let Some(r) = exact {
        out.fix = Some(stage::command(&stage::match_set_argv(&m.sdk, &r.build)));
    } else if let Some(r) = same_release.iter().find(general) {
        out.status = MatchStatus::Substitute;
        out.served_by = Some(r.build.clone());
        reason = format!(
            "the {label} {} SDK ({}) is paired with {wants}, which {missing}; the installed {label} {} runtime ({}) is the same release and serves it",
            m.sdk_version, m.sdk_build, r.version, r.build
        );
    } else {
        // One that may serve once it can be read or used: a download would fetch what is there.
        let mut unsure = false;
        for r in &same_release {
            // One device model's never serves the SDK, whatever its state.
            if !ready(r) && known.device_specific(r) != Some(true) {
                unsure = true;
                reason.push_str(&format!(
                    "; simctl says {} ({}) is {}: {}",
                    r.version,
                    r.build,
                    r.state,
                    sim_core::runtime_why::image_fix(label)
                ));
                continue;
            }
            unsure |= known.device_specific(r).is_none();
            reason.push_str(&match known.device_specific(r) {
                Some(_) => format!("; {} ({}) runs only {}, so pairing the SDK with it isn't offered", r.version, r.build, known.models(r)),
                None => {
                    format!("; which devices {} ({}) runs couldn't be read, so pairing the SDK with it isn't offered", r.version, r.build)
                }
            });
        }
        if unsure {
            reason.push_str("; no download is offered until that is known");
        } else if let Some(os) = m.os {
            out.published = known.catalog.map(|(c, _)| c.lists(os, &m.sdk_build));
            if out.published == Some(false) {
                reason.push_str(&format!(
                    "; Apple's runtime catalog lists no {label} build {}, so there is no download to offer",
                    m.sdk_build
                ));
                if let Some((build, stability)) = known
                    .catalog
                    .zip(sdk)
                    .and_then(|((c, arch), v)| c.release_build(os, v, arch))
                    .filter(|(b, _)| !same_os.iter().any(|r| r.build == *b))
                {
                    reason.push_str(&format!(
                        "; it does list {build}{} for that release (`tooling_stage` with items [\"{}:{build}\"])",
                        stability.note(),
                        os.as_str()
                    ));
                }
            } else if known.catalog.is_some_and(|(c, arch)| !c.runs_on(os, &m.sdk_build, arch)) {
                reason.push_str(&format!(
                    "; Apple publishes {label} build {} for Apple silicon only, so there is no download for this Mac",
                    m.sdk_build
                ));
            } else {
                if out.published.is_none() {
                    reason.push_str("; whether Apple publishes that build wasn't checked (`tooling_check` asks)");
                }
                out.fix = Some(format!("xcodebuild -downloadPlatform {} -buildVersion {}", download_name(os), m.sdk_build));
            }
        }
    }
    out.reason = Some(reason);
    out
}

/// One simulator device (`simctl list devices -j`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimDevice {
    pub udid: String,
    pub name: String,
    pub state: String,
    /// The runtime it runs (the key it is listed under).
    pub runtime_id: String,
    pub device_type: Option<String>,
    /// False when CoreSimulator can't use it, its runtime missing say (`availability_error`).
    pub available: bool,
    pub availability_error: Option<String>,
    pub data_path: Option<String>,
    pub last_used_unix: Option<u64>,
    /// `dataPathSize` plus `logPathSize`, when simctl reports them.
    pub bytes: Option<u64>,
}

impl SimDevice {
    pub fn booted(&self) -> bool {
        self.state == "Booted"
    }
}

/// `simctl list devices -j`, ordered by runtime, then name.
pub fn parse_devices(json: &str) -> Result<Vec<SimDevice>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("simctl list devices -j: {e}"))?;
    let map = v.get("devices").and_then(Value::as_object).ok_or("simctl list devices -j: no `devices`")?;
    let mut out = Vec::new();
    for (runtime, list) in map {
        for d in list.as_array().into_iter().flatten() {
            let size = |k: &str| d.get(k).and_then(Value::as_u64);
            let bytes = match (size("dataPathSize"), size("logPathSize")) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
            };
            out.push(SimDevice {
                udid: text(d, "udid").unwrap_or_default(),
                name: text(d, "name").unwrap_or_default(),
                state: text(d, "state").unwrap_or_default(),
                runtime_id: runtime.clone(),
                device_type: text(d, "deviceTypeIdentifier"),
                available: d.get("isAvailable").and_then(Value::as_bool).unwrap_or(true),
                availability_error: text(d, "availabilityError"),
                data_path: text(d, "dataPath"),
                last_used_unix: d.get("lastUsedAt").and_then(Value::as_str).and_then(unix_time),
                bytes,
            });
        }
    }
    out.sort_by(|a, b| (&a.runtime_id, &a.name, &a.udid).cmp(&(&b.runtime_id, &b.name, &b.udid)));
    Ok(out)
}

/// An installed Xcode app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xcode {
    /// The app: `/Applications/Xcode-27.2.0.app`.
    pub app: String,
    pub version: Option<Version>,
    pub build: Option<String>,
    pub bytes: Option<u64>,
    /// `xcode-select` names it.
    pub selected: bool,
    /// It is simee's developer directory.
    pub simee: bool,
    /// The pairings `simctl runtime match list` gives with this Xcode's developer directory, or
    /// why they couldn't be read.
    pub matches: Result<Vec<SdkMatch>, String>,
}

impl Xcode {
    /// `Xcode 27.2.0 (27B52)`: the item id.
    pub fn id(&self) -> String {
        let v = self.version.map_or_else(|| "?".to_owned(), |v| format!("{}.{}.{}", v.major, v.minor, v.patch));
        match &self.build {
            Some(b) => format!("Xcode {v} ({b})"),
            None => format!("Xcode {v}"),
        }
    }
}

/// A device set and what listing it gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSet {
    pub path: String,
    /// `default`, `env` (the process's or `SIMEE_IOS_DEVICE_SET`), `registry`, and Xcode's own sets
    /// when they exist: `xctest` (`XCTestDevices`) and `previews` (SwiftUI previews).
    pub sources: Vec<&'static str>,
    pub exists: bool,
    /// Its devices, or why they couldn't be listed (a set that doesn't exist isn't listed:
    /// simctl would create it).
    pub devices: Result<Vec<SimDevice>, String>,
}

/// What [`inventory`] puts together.
#[derive(Clone, Debug)]
pub struct Inventory {
    pub xcodes: Vec<Xcode>,
    /// The installed runtimes, or why they couldn't be read.
    pub runtimes: Result<Vec<Runtime>, String>,
    /// The device types each runtime runs, or why they couldn't be read.
    pub device_types: Result<DeviceTypes, String>,
    pub sets: Vec<DeviceSet>,
    /// Whether to report sizes (`sizes: false` drops them).
    pub sizes: bool,
    /// The goldens the registry records (`crate::ios_golden`): their devices are listed as
    /// `ios_golden`, not `sim_device`.
    pub goldens: Vec<GoldenMark>,
    /// Why the registry couldn't be read, when it couldn't: no device can then be told from a
    /// golden, so every device is listed with `in_use: null` (unknown, which protection keeps)
    /// and the inventory carries a note.
    pub goldens_error: Option<String>,
}

/// A golden as the inventory lists it: its record, and whether a clone of it is in flight.
#[derive(Clone, Debug, PartialEq)]
pub struct GoldenMark {
    pub golden: crate::ios_golden::Golden,
    pub cloning: bool,
}

/// The Apple item kinds, in the order [`inventory`] lists them.
pub const KINDS: &[&str] = &["xcode", "sim_runtime", "sim_device", "ios_golden"];

/// The Apple part of `tooling_inventory`: `items` (each with the Android items' fields: `kind`,
/// `id`, `path`, `revision`, `bytes`, `last_used_unix`, `referenced_by`, `in_use`, `in_use_by`,
/// `managed`), `device_sets`, `mismatches` (every SDK whose pairing isn't `match`), `totals` and
/// `errors`. Only items of `kind` when given.
pub fn inventory(inv: &Inventory, kind: Option<&str>) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let runtimes: &[Runtime] = match &inv.runtimes {
        Ok(r) => r,
        Err(e) => {
            errors.push(e.clone());
            &[]
        }
    };
    if let Err(e) = &inv.device_types {
        errors.push(e.clone());
    }
    let known = Known { device_types: inv.device_types.as_ref().ok(), catalog: None };
    // The runtimes that serve an SDK whose paired build isn't installed: (OS, build, SDK, Xcode).
    let mut serving: Vec<(Option<AppleOs>, String, String, String)> = Vec::new();
    let size = |b: Option<u64>| if inv.sizes { b } else { None };
    // Every device in every listed set, with its set, and whether any set couldn't be listed.
    let mut devices: Vec<(&str, &SimDevice)> = Vec::new();
    let mut sets_out = Vec::new();
    let mut unlisted = false;
    for s in &inv.sets {
        let mut set = json!({"path": s.path, "sources": s.sources, "exists": s.exists});
        match &s.devices {
            Ok(list) => {
                set["devices"] = json!(list.len());
                set["booted"] = json!(list.iter().filter(|d| d.booted()).count());
                devices.extend(list.iter().map(|d| (s.path.as_str(), d)));
            }
            Err(e) => {
                unlisted |= s.exists;
                set["error"] = json!(e);
            }
        }
        sets_out.push(set);
    }

    let mut items: Vec<Value> = Vec::new();
    let mut mismatches: Vec<Value> = Vec::new();
    for x in &inv.xcodes {
        let mut sdks = Vec::new();
        match &x.matches {
            Ok(m) => {
                for c in check_matches(m, runtimes, &known) {
                    if let Some(b) = &c.served_by {
                        serving.push((c.sdk.os, b.clone(), c.sdk.sdk.clone(), x.id()));
                    }
                    sdks.push(json!({"sdk": c.sdk.sdk, "status": c.status.as_str(), "runtime": c.sdk.chosen_build}));
                    if c.status != MatchStatus::Match {
                        mismatches.push(match_json(&x.id(), &c));
                    }
                }
            }
            Err(e) => errors.push(format!("{}: {e}", x.app)),
        }
        let mut item = json!({
            "kind": "xcode",
            "id": x.id(),
            "path": x.app,
            "revision": x.version.map(|v| format!("{}.{}.{}", v.major, v.minor, v.patch)),
            "build": x.build,
            "referenced_by": [],
            "in_use": if x.simee { json!(true) } else { Value::Null },
            "in_use_by": if x.simee { json!(["simee"]) } else { json!([]) },
            "managed": true,
            "selected": x.selected,
            "simee": x.simee,
            "sdks": sdks,
        });
        if let Some(b) = size(x.bytes) {
            item["bytes"] = json!(b);
        }
        items.push(item);
    }
    for r in runtimes {
        let on: Vec<&(&str, &SimDevice)> = devices.iter().filter(|(_, d)| d.runtime_id == r.runtime_id).collect();
        let mut referenced_by: Vec<Value> =
            on.iter().map(|(set, d)| json!({"kind": device_kind(inv, &d.udid), "id": d.udid, "set": set})).collect();
        for x in &inv.xcodes {
            for m in x.matches.as_ref().map(Vec::as_slice).unwrap_or_default() {
                if m.os == r.os && m.chosen_build.as_deref() == Some(r.build.as_str()) {
                    referenced_by.push(json!({"kind": "sdk", "id": m.sdk, "xcode": x.id()}));
                }
            }
        }
        for (_, _, sdk, xcode) in serving.iter().filter(|(os, b, ..)| *os == r.os && *b == r.build) {
            referenced_by.push(json!({"kind": "sdk", "id": sdk, "xcode": xcode}));
        }
        let booted: Vec<String> = on.iter().filter(|(_, d)| d.booted()).map(|(_, d)| d.udid.clone()).collect();
        let in_use = if !booted.is_empty() {
            json!(true)
        } else if unlisted {
            Value::Null
        } else {
            json!(false)
        };
        let mut item = json!({
            "kind": "sim_runtime",
            "id": r.runtime_id,
            "path": Value::Null,
            "revision": r.build,
            "version": r.version,
            "platform": r.os.map(AppleOs::as_str),
            "image_id": r.image_id,
            "image_kind": r.kind,
            "image_path": r.path,
            "state": r.state,
            "devices": on.len(),
            "referenced_by": referenced_by,
            "in_use": in_use,
            "in_use_by": booted,
            "managed": r.deletable,
            "device_specific": known.device_specific(r),
        });
        if let Some(t) = r.last_used_unix {
            item["last_used_unix"] = json!(t);
        }
        if let Some(b) = size(r.bytes) {
            item["bytes"] = json!(b);
        }
        if r.state != "Ready" {
            let os = r.os.map_or("iOS", AppleOs::label);
            item["note"] = json!(format!("simctl says the runtime is {}: {}", r.state, sim_core::runtime_why::image_fix(os)));
        }
        items.push(item);
    }
    for (set, d) in &devices {
        let installed = runtimes.iter().any(|r| r.runtime_id == d.runtime_id);
        let path = d.data_path.as_deref().and_then(|p| p.strip_suffix("/data")).map_or_else(|| format!("{set}/{}", d.udid), str::to_owned);
        let mut item = json!({
            "kind": "sim_device",
            "id": d.udid,
            "path": path,
            "name": d.name,
            "set": set,
            "runtime": d.runtime_id,
            "runtime_installed": installed,
            "device_type": d.device_type,
            "state": d.state,
            "referenced_by": [],
            "in_use": if inv.goldens_error.is_some() { Value::Null } else { json!(d.booted()) },
            "in_use_by": if d.booted() && inv.goldens_error.is_none() { json!([d.udid]) } else { json!([]) },
            "managed": false,
        });
        if let Some(t) = d.last_used_unix {
            item["last_used_unix"] = json!(t);
        }
        if let Some(b) = size(d.bytes) {
            item["bytes"] = json!(b);
        }
        if !d.available {
            item["note"] = json!(d.availability_error.clone().unwrap_or_else(|| "CoreSimulator can't use it".to_owned()));
        } else if !installed && !runtimes.is_empty() {
            item["note"] = json!("its runtime isn't a disk image simctl lists: bundled with an Xcode, or gone");
        }
        if let Some(mark) = golden_of(inv, &d.udid) {
            mark_golden(&mut item, mark, d, inv.runtimes.as_ref().ok().map(|r| r.as_slice()));
        }
        items.push(item);
    }
    items.retain(|i| kind.is_none_or(|k| i["kind"] == k));

    let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for i in &items {
        let t = totals.entry(i["kind"].as_str().unwrap_or_default().to_owned()).or_default();
        t.0 += 1;
        t.1 += i["bytes"].as_u64().unwrap_or(0);
    }
    let by_kind: serde_json::Map<String, Value> = totals
        .into_iter()
        .map(|(k, (count, bytes))| (k, if inv.sizes { json!({"count": count, "bytes": bytes}) } else { json!({"count": count}) }))
        .collect();
    let mut out = json!({
        "platform": "ios",
        "device_sets": sets_out,
        "items": items,
        "mismatches": mismatches,
        "totals": by_kind,
    });
    if inv.sizes {
        out["bytes"] = json!(items.iter().filter_map(|i| i["bytes"].as_u64()).sum::<u64>());
    }
    if !errors.is_empty() {
        out["errors"] = json!(errors);
    }
    if let Some(why) = &inv.goldens_error {
        out["notes"] = json!([format!(
            "the golden registry couldn't be read ({why}): a golden can't be told from another device, so no device's use is known and none is reclaimed or cleaned until it can"
        )]);
    }
    out
}

fn golden_of<'a>(inv: &'a Inventory, udid: &str) -> Option<&'a GoldenMark> {
    inv.goldens.iter().find(|m| m.golden.udid.eq_ignore_ascii_case(udid))
}

/// What a device is listed as: `ios_golden` when the registry records it, else `sim_device`.
fn device_kind(inv: &Inventory, udid: &str) -> &'static str {
    if golden_of(inv, udid).is_some() { "ios_golden" } else { "sim_device" }
}

/// A `sim_device` item made the `ios_golden` item of `mark`: its record, whether it can still be
/// cloned (`valid`; `null` when the runtimes couldn't be listed), and `in_use` while it is booted
/// or a clone of it is in flight. Never `managed`: `tooling_cleanup` doesn't offer it.
fn mark_golden(item: &mut Value, mark: &GoldenMark, d: &SimDevice, runtimes: Option<&[Runtime]>) {
    let g = &mark.golden;
    let validity = runtimes.map(|rs| {
        let build = rs.iter().find(|r| r.runtime_id.eq_ignore_ascii_case(&g.runtime)).map(|r| r.build.as_str());
        crate::ios_golden::validity(g, true, build)
    });
    item["kind"] = json!("ios_golden");
    item["golden"] = json!({
        "device_type": g.device_type,
        "runtime": g.runtime,
        "runtime_build": g.runtime_build,
        "xcode": g.xcode,
        "created_unix": g.created_unix,
        "valid": validity.as_ref().map(crate::ios_golden::Validity::is_valid),
        "stale_reason": validity.as_ref().and_then(crate::ios_golden::Validity::reason),
    });
    let mut by: Vec<String> = if d.booted() { vec![d.udid.clone()] } else { Vec::new() };
    if mark.cloning {
        by.push("clone in progress".into());
    }
    item["in_use"] = json!(!by.is_empty());
    item["in_use_by"] = json!(by);
    if item.get("note").is_none() {
        item["note"] = json!("a golden: farm devices are cloned from it (`boot_many {clone_from}`); never booted or cleaned up");
    }
}

/// Whether a check's answer offers a runtime download as the fix of a pairing.
pub fn wants_download(check: &Value) -> bool {
    check["matches"].as_array().into_iter().flatten().any(stage::is_download)
}

fn match_json(xcode: &str, c: &MatchCheck) -> Value {
    let mut v = json!({
        "xcode": xcode,
        "sdk": c.sdk.sdk,
        "platform": c.sdk.os.map(AppleOs::as_str),
        "sdk_build": c.sdk.sdk_build,
        "runtime": c.sdk.chosen_build,
        "default_build": c.sdk.default_build,
        "status": c.status.as_str(),
        "installed": c.installed.iter().map(|(v, b)| json!({"version": v, "build": b})).collect::<Vec<_>>(),
    });
    if let Some(r) = &c.reason {
        v["reason"] = json!(r);
    }
    if let Some(f) = &c.fix {
        v["fix"] = json!(f);
    }
    if let Some(b) = &c.served_by {
        v["served_by"] = json!(b);
    }
    if let Some(p) = c.published {
        v["published"] = json!(p);
    }
    if c.published.is_none() && stage::is_download(&v) {
        v["fix_unverified"] = json!(true);
    }
    v
}

/// One Xcode release `xcodes list` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcodeRelease {
    pub version: Version,
    /// `Beta 3`, `Release Candidate`, `GM Seed`; `None` for a release.
    pub prerelease: Option<String>,
    pub build: Option<String>,
    pub installed: bool,
}

/// `xcodes list` (xcodes 2.2.1, text): `27.2 Beta 3 (27B5038j) [Apple Silicon] (Installed,
/// Selected)`. Lines that aren't a release (the closing hint) are skipped.
pub fn parse_xcodes_list(out: &str) -> Vec<XcodeRelease> {
    out.lines()
        .filter_map(|line| {
            let (head, flags) = split_flags(line);
            let head = head.split(" [").next()?.trim();
            let (head, build) = match head.rsplit_once(" (") {
                Some((h, b)) => (h, b.strip_suffix(')').map(str::to_owned)),
                None => (head, None),
            };
            let (version, label) = head.split_once(' ').map_or((head, None), |(v, l)| (v, Some(l.trim().to_owned())));
            Some(XcodeRelease { version: version_of(version)?, prerelease: label, build, installed: flags.contains("Installed") })
        })
        .collect()
}

/// A line's trailing `(Installed, Selected)`, split off.
fn split_flags(line: &str) -> (&str, &str) {
    let line = line.trim();
    match line.rsplit_once(" (") {
        Some((head, f)) if f.ends_with(')') && f.split(", ").all(|w| matches!(w.trim_end_matches(')'), "Installed" | "Selected")) => {
            (head, f)
        }
        _ => (line, ""),
    }
}

/// One downloadable runtime `xcodes runtimes` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeRelease {
    pub os: AppleOs,
    pub version: Version,
    /// `beta1` in `iOS 27.1-beta1`.
    pub prerelease: Option<String>,
    pub installed: bool,
}

/// `xcodes runtimes` (xcodes 2.2.1, text): `-- iOS --` headings, then `iOS 27.2 [Apple Silicon]
/// (Installed)` lines.
pub fn parse_xcodes_runtimes(out: &str) -> Vec<RuntimeRelease> {
    out.lines()
        .filter_map(|line| {
            let (head, flags) = split_flags(line);
            let head = head.split(" [").next()?.trim();
            let (os, version) = head.split_once(' ')?;
            let (version, pre) = version.split_once('-').map_or((version, None), |(v, p)| (v, Some(p.to_owned())));
            Some(RuntimeRelease {
                os: os_of_label(os)?,
                version: version_of(version)?,
                prerelease: pre,
                installed: flags.contains("Installed"),
            })
        })
        .collect()
}

/// What `xcodes` said, for the check: its lists, or why there are none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Available {
    Lists {
        xcodes: Result<Vec<XcodeRelease>, String>,
        runtimes: Result<Vec<RuntimeRelease>, String>,
    },
    /// xcodes isn't installed, or the check was offline.
    Unavailable(String),
}

/// Where a build stands among one version's builds: betas by number, then release candidates (and
/// GM seeds), then the release. `None` is the release.
fn prerelease_rank(label: Option<&str>) -> (u8, u32) {
    let Some(label) = label else { return (3, 0) };
    let lower = label.to_ascii_lowercase();
    let n = lower.split_whitespace().find_map(|w| w.parse::<u32>().ok());
    if lower.starts_with("release candidate") || lower.starts_with("rc") {
        (1, n.unwrap_or(1))
    } else if lower.starts_with("gm") {
        (2, n.unwrap_or(1))
    } else {
        // `Beta` is the first beta, `Beta 2` the second.
        (0, n.unwrap_or(1))
    }
}

/// The beta an Xcode app's name says (`Xcode-27.3-Beta-2.app`), the first when it has no number.
fn beta_rank_of_app(app: &str) -> (u8, u32) {
    let lower = app.to_ascii_lowercase();
    let after = lower.split_once("beta").map_or("", |(_, rest)| rest);
    let digits: String = after.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).chars().take_while(char::is_ascii_digit).collect();
    (0, digits.parse().unwrap_or(1))
}

fn dotted(v: Version) -> String {
    format!("{}.{}.{}", v.major, v.minor, v.patch)
}

/// The Apple part of `tooling_check`: `items` (each Xcode against the newest in its channel, and
/// per OS the newest installed runtime against the newest downloadable one, statuses as Android's:
/// `update`, `up_to_date`, `ahead`, `unknown`), `matches` (every SDK pairing, judged), `updates`
/// and `mismatches` (counts). Never a downgrade: an install newer than anything offered is
/// `ahead`. With a catalog in `known`, a pairing's download is offered only for a build Apple
/// publishes. A prerelease Xcode follows prereleases; a release one, and every runtime, releases only.
pub fn check(xcodes: &[Xcode], runtimes: &[Runtime], available: &Available, known: &Known) -> Value {
    let (rel_x, rel_r, why) = match available {
        Available::Lists { xcodes, runtimes } => (xcodes.as_ref().ok(), runtimes.as_ref().ok(), {
            let errs: Vec<&String> = [xcodes.as_ref().err(), runtimes.as_ref().err()].into_iter().flatten().collect();
            (!errs.is_empty()).then(|| errs.iter().map(|e| e.as_str()).collect::<Vec<_>>().join("; "))
        }),
        Available::Unavailable(why) => (None, None, Some(why.clone())),
    };
    let mut items = Vec::new();
    for x in xcodes {
        let Some(v) = x.version else { continue };
        let listed = rel_x.and_then(|l| l.iter().find(|r| r.build.is_some() && r.build == x.build));
        let prerelease = listed.map_or_else(|| x.app.to_ascii_lowercase().contains("beta"), |r| r.prerelease.is_some());
        let have_rank = match listed {
            Some(r) => prerelease_rank(r.prerelease.as_deref()),
            None if prerelease => beta_rank_of_app(&x.app),
            None => prerelease_rank(None),
        };
        // A prerelease follows every later build, betas and the release; a release, releases.
        let newest = rel_x.and_then(|l| {
            l.iter().filter(|r| prerelease || r.prerelease.is_none()).max_by_key(|r| (r.version, prerelease_rank(r.prerelease.as_deref())))
        });
        let mut item = json!({
            "kind": "xcode", "id": x.id(), "installed": dotted(v), "build": x.build,
            "channel": if prerelease { "prerelease" } else { "release" },
        });
        let status = status(Some((v, have_rank)), newest.map(|n| (n.version, prerelease_rank(n.prerelease.as_deref()))));
        item["status"] = json!(status);
        if let Some(n) = newest {
            item["newest"] = json!({"version": dotted(n.version), "build": n.build, "prerelease": n.prerelease});
        }
        if status == "unknown" {
            item["reason"] = json!(why.clone().unwrap_or_else(|| "xcodes lists no release in its channel".to_owned()));
        }
        items.push(item);
    }
    let mut oses: Vec<AppleOs> = runtimes.iter().filter_map(|r| r.os).collect();
    oses.sort_by_key(|o| o.label());
    oses.dedup();
    for os in oses {
        let have = runtimes.iter().filter(|r| r.os == Some(os)).filter_map(|r| version_of(&r.version)).max();
        let newest = rel_r.and_then(|l| l.iter().filter(|r| r.os == os && r.prerelease.is_none()).map(|r| r.version).max());
        let status = status(have, newest);
        let mut item =
            json!({"kind": "sim_runtime", "id": os.label(), "platform": os.as_str(), "installed": have.map(dotted), "status": status});
        if let Some(n) = newest {
            item["newest"] = json!({"version": dotted(n)});
        }
        if status == "update" {
            item["fix"] = json!(format!("xcodebuild -downloadPlatform {}", download_name(os)));
        }
        if status == "unknown" {
            item["reason"] = json!(why.clone().unwrap_or_else(|| format!("xcodes lists no {} runtime", os.label())));
        }
        items.push(item);
    }
    let matches: Vec<Value> = xcodes
        .iter()
        .flat_map(|x| match &x.matches {
            Ok(m) => check_matches(m, runtimes, known).iter().map(|c| match_json(&x.id(), c)).collect(),
            Err(e) => vec![json!({"xcode": x.id(), "status": "unknown", "reason": e})],
        })
        .collect();
    let mut out = json!({
        "platform": "ios",
        "updates": items.iter().filter(|i| i["status"] == "update").count(),
        "mismatches": matches.iter().filter(|m| m["status"] == "missing").count(),
        "items": items,
        "matches": matches,
    });
    if let Some(w) = why {
        out["note"] = json!(w);
    }
    out
}

/// An installed version against the newest offered; `unknown` without both.
fn status<T: Ord>(installed: Option<T>, newest: Option<T>) -> &'static str {
    match (installed, newest) {
        (Some(i), Some(n)) if n > i => "update",
        (Some(i), Some(n)) if n < i => "ahead",
        (Some(_), Some(_)) => "up_to_date",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use sim_core::apple_runtime::parse_runtimes;

    use super::*;

    // The fixtures stay with `sim_core::apple_runtime`'s own.
    const RUNTIMES: &str = include_str!("../../sim-core/testdata/simctl-runtime-list-xcode27.2.json");
    const TYPES: &str = include_str!("../../sim-core/testdata/simctl-list-runtimes-types-xcode27.2.json");
    const MATCHES: &str = include_str!("../../sim-core/testdata/simctl-runtime-match-list-xcode27.2.json");
    const DEVICES: &str = include_str!("../../sim-core/testdata/simctl-list-devices-xcode27.2.json");
    const EMPTY_SET: &str = include_str!("../../sim-core/testdata/simctl-list-devices-empty-set-xcode27.2.json");
    const XCODES_LIST: &str = include_str!("../../sim-core/testdata/xcodes-2.2.1-list.txt");
    const XCODES_RUNTIMES: &str = include_str!("../../sim-core/testdata/xcodes-2.2.1-runtimes.txt");

    fn xcode(matches: Result<Vec<SdkMatch>, String>) -> Xcode {
        Xcode {
            app: "/Applications/Xcode-27.2.0.app".into(),
            version: Some(Version::new(27, 2, 0)),
            build: Some("27B52".into()),
            bytes: Some(3_400_000_000),
            selected: false,
            simee: true,
            matches,
        }
    }

    fn types() -> DeviceTypes {
        parse_device_types(TYPES).expect("fixture")
    }

    fn known(types: &DeviceTypes) -> Known<'_> {
        Known { device_types: Some(types), catalog: None }
    }

    fn fixture_inventory(sizes: bool) -> Inventory {
        Inventory {
            xcodes: vec![xcode(parse_matches(MATCHES))],
            runtimes: parse_runtimes(RUNTIMES),
            device_types: parse_device_types(TYPES),
            sets: vec![
                DeviceSet {
                    path: "/Users/USER/Library/Developer/CoreSimulator/Devices".into(),
                    sources: vec!["default"],
                    exists: true,
                    devices: parse_devices(DEVICES),
                },
                DeviceSet {
                    path: "/Users/USER/Library/Developer/XCTestDevices".into(),
                    sources: vec!["registry"],
                    exists: true,
                    devices: parse_devices(EMPTY_SET),
                },
                DeviceSet {
                    path: "/gone/set".into(),
                    sources: vec!["registry"],
                    exists: false,
                    devices: Err("not listed: the set doesn't exist".into()),
                },
            ],
            sizes,
            goldens: Vec::new(),
            goldens_error: None,
        }
    }

    #[test]
    fn the_tvos_sdk_is_paired_with_a_build_that_isnt_installed() {
        let types = types();
        let checks = check_matches(&parse_matches(MATCHES).expect("fixture"), &parse_runtimes(RUNTIMES).expect("fixture"), &known(&types));
        let by: BTreeMap<&str, MatchStatus> = checks.iter().map(|c| (c.sdk.sdk.as_str(), c.status)).collect();
        assert_eq!(
            by,
            BTreeMap::from([
                ("appletvos27.2", MatchStatus::Missing),
                ("iphoneos27.2", MatchStatus::Substitute),
                ("watchos27.2", MatchStatus::Match),
                ("xros27.2", MatchStatus::Match),
            ])
        );
        let tv = checks.iter().find(|c| c.sdk.sdk == "appletvos27.2").expect("tv");
        assert_eq!(tv.installed[0], ("27.2".to_owned(), "24K150".to_owned()));
        assert!(tv.reason.as_deref().is_some_and(|r| r.contains("24K122") && r.contains("27.2 (24K150)")), "{tv:?}");
        assert_eq!(tv.fix.as_deref(), Some("xcrun simctl runtime match set appletvos27.2 24K150"));
        let ios = checks.iter().find(|c| c.sdk.sdk == "iphoneos27.2").expect("ios");
        assert!(ios.reason.as_deref().is_some_and(|r| r.contains("24B8117")), "{ios:?}");
    }

    #[test]
    fn a_missing_runtime_with_no_same_version_suggests_a_download() {
        let m = SdkMatch {
            sdk: "xros28.0".into(),
            os: Some(AppleOs::VisionOs),
            sdk_version: "28.0".into(),
            sdk_build: "25N1".into(),
            default_build: Some("25N1".into()),
            chosen_build: None,
        };
        let c = &check_matches(&[m], &[], &Known::default())[0];
        assert_eq!(c.status, MatchStatus::Missing);
        assert_eq!(c.fix.as_deref(), Some("xcodebuild -downloadPlatform visionOS -buildVersion 25N1"));
        // No catalog was read, so the download is offered as one nobody checked.
        let end = "runtimes: none; whether Apple publishes that build wasn't checked (`tooling_check` asks)";
        assert!(c.reason.as_deref().is_some_and(|r| r.ends_with(end)), "{c:?}");
    }

    #[test]
    fn devices_parse_per_runtime_and_an_empty_set_has_none() {
        let d = parse_devices(DEVICES).expect("fixture");
        assert_eq!(d.len(), 59);
        assert_eq!(d.iter().filter(|d| d.booted()).count(), 1);
        assert_eq!(d.iter().filter(|d| d.runtime_id.ends_with("iOS-27-2")).count(), 15);
        assert!(d.iter().all(|d| d.available && d.data_path.as_deref().is_some_and(|p| p.starts_with("/Users/USER/"))));
        assert_eq!(parse_devices(EMPTY_SET).expect("fixture"), []);
        assert!(parse_devices("{}").is_err());
    }

    #[test]
    fn inventory_counts_devices_per_runtime_and_reports_the_mismatches() {
        let v = inventory(&fixture_inventory(true), None);
        assert_eq!(v["totals"]["xcode"]["count"], 1);
        assert_eq!(v["totals"]["sim_runtime"]["count"], 12);
        assert_eq!(v["totals"]["sim_device"]["count"], 59);
        let items = v["items"].as_array().expect("items");
        let watch = items.iter().find(|i| i["id"] == "com.apple.CoreSimulator.SimRuntime.watchOS-27-2").expect("watch");
        assert_eq!(watch["devices"], 6);
        assert_eq!(watch["in_use"], true);
        assert_eq!(watch["in_use_by"].as_array().map(Vec::len), Some(1));
        assert!(watch["referenced_by"].as_array().expect("refs").iter().any(|r| r["kind"] == "sdk" && r["id"] == "watchos27.2"));
        let tv = items.iter().find(|i| i["id"] == "com.apple.CoreSimulator.SimRuntime.tvOS-27-2").expect("tv");
        assert_eq!(tv["in_use"], false);
        // The tvOS SDK names 24K122, so the installed 24K150 has no SDK pointing at it.
        assert!(tv["referenced_by"].as_array().expect("refs").iter().all(|r| r["kind"] == "sim_device"));
        let statuses: Vec<(&str, &str)> = v["mismatches"]
            .as_array()
            .expect("m")
            .iter()
            .map(|m| (m["sdk"].as_str().unwrap_or(""), m["status"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(statuses, [("appletvos27.2", "missing"), ("iphoneos27.2", "substitute")]);
        let sets = v["device_sets"].as_array().expect("sets");
        assert_eq!((sets[0]["devices"].as_u64(), sets[0]["booted"].as_u64()), (Some(59), Some(1)));
        assert_eq!(sets[1]["devices"], 0);
        assert_eq!(sets[2]["exists"], false);
        let device = items.iter().find(|i| i["kind"] == "sim_device").expect("device");
        assert!(device["path"].as_str().is_some_and(|p| !p.ends_with("/data")), "{device}");
        assert!(v["bytes"].as_u64().is_some_and(|b| b > 77_045_772_687));
    }

    #[test]
    fn a_recorded_golden_is_listed_as_ios_golden() {
        let mut inv = fixture_inventory(false);
        let devices = parse_devices(DEVICES).expect("fixture");
        let d = devices.iter().find(|d| d.runtime_id.ends_with("iOS-27-2") && !d.booted()).expect("an idle iPhone");
        let build = parse_runtimes(RUNTIMES).expect("runtimes").into_iter().find(|r| r.runtime_id == d.runtime_id).expect("rt").build;
        let golden = crate::ios_golden::Golden {
            udid: d.udid.clone(),
            name: d.name.clone(),
            device_type: d.device_type.clone().unwrap_or_default(),
            runtime: d.runtime_id.clone(),
            runtime_build: build.clone(),
            xcode: None,
            created_unix: 1,
            set: None,
            profile: None,
            settled: true,
            unsettled: None,
        };
        inv.goldens = vec![GoldenMark { golden: golden.clone(), cloning: true }];
        let v = inventory(&inv, None);
        let items = v["items"].as_array().expect("items");
        let g = items.iter().find(|i| i["id"] == d.udid.as_str()).expect("golden");
        assert_eq!(g["kind"], "ios_golden");
        assert_eq!(g["golden"]["valid"], true);
        assert_eq!((g["in_use"].clone(), g["in_use_by"].clone()), (json!(true), json!(["clone in progress"])));
        assert_eq!(g["managed"], false);
        assert_eq!((v["totals"]["sim_device"]["count"].clone(), v["totals"]["ios_golden"]["count"].clone()), (json!(58), json!(1)));
        let rt = items.iter().find(|i| i["id"] == d.runtime_id.as_str()).expect("runtime");
        assert!(rt["referenced_by"].as_array().expect("refs").iter().any(|r| r["kind"] == "ios_golden" && r["id"] == d.udid.as_str()));
        // A runtime update since the golden was made: listed, but stale.
        inv.goldens[0].golden.runtime_build = "0A000".into();
        inv.goldens[0].cloning = false;
        let v = inventory(&inv, Some("ios_golden"));
        let g = &v["items"][0];
        assert_eq!((g["golden"]["valid"].clone(), g["in_use"].clone()), (json!(false), json!(false)));
        assert!(g["golden"]["stale_reason"].as_str().is_some_and(|r| r.contains(&build)), "{g}");
    }

    #[test]
    fn an_unreadable_registry_leaves_every_device_in_use_unknown() {
        let mut inv = fixture_inventory(false);
        inv.goldens_error = Some("ios-goldens.json doesn't parse".into());
        let v = inventory(&inv, None);
        let devices: Vec<&Value> = v["items"].as_array().expect("items").iter().filter(|i| i["kind"] == "sim_device").collect();
        assert!(!devices.is_empty());
        assert!(devices.iter().all(|d| d["in_use"].is_null() && d["in_use_by"] == json!([])), "unknown, so protected");
        assert!(devices.iter().all(|d| crate::apple_cleanup::device_kept(d).is_some()), "no cache is offered");
        assert!(v["notes"][0].as_str().is_some_and(|n| n.contains("doesn't parse")), "{}", v["notes"]);
        let readable = inventory(&fixture_inventory(false), None);
        assert!(readable.get("notes").is_none());
        assert!(readable["items"].as_array().expect("items").iter().any(|i| i["kind"] == "sim_device" && i["in_use"] == json!(false)));
    }

    /// #2379: a runtime simctl calls Unusable says how to get it back.
    #[test]
    fn an_unusable_runtime_names_the_fix() {
        let mut inv = fixture_inventory(false);
        let rts = inv.runtimes.as_mut().expect("runtimes");
        let tv = rts.iter_mut().find(|r| r.runtime_id.ends_with("tvOS-27-2")).expect("tv");
        tv.state = "Unusable".into();
        let v = inventory(&inv, Some("sim_runtime"));
        let items = v["items"].as_array().expect("items");
        let note = items.iter().find(|i| i["id"] == "com.apple.CoreSimulator.SimRuntime.tvOS-27-2").expect("tv")["note"].clone();
        let note = note.as_str().expect("a note");
        assert!(note.starts_with("simctl says the runtime is Unusable: restart the simulator service"), "{note}");
        assert!(note.contains("simee tooling setup --runtime tvOS"), "{note}");
        assert!(items.iter().filter(|i| i["state"] == "Ready").all(|i| i.get("note").is_none()));
    }

    #[test]
    fn inventory_filters_by_kind_and_drops_sizes() {
        let v = inventory(&fixture_inventory(false), Some("sim_runtime"));
        let items = v["items"].as_array().expect("items");
        assert_eq!(items.len(), 12);
        assert!(items.iter().all(|i| i.get("bytes").is_none()));
        assert!(v.get("bytes").is_none());
        assert_eq!(v["totals"], json!({"sim_runtime": {"count": 12}}));
    }

    #[test]
    fn an_unlisted_set_makes_idle_runtimes_unknown() {
        let mut inv = fixture_inventory(true);
        inv.sets[1].devices = Err("simctl failed".into());
        let v = inventory(&inv, Some("sim_runtime"));
        let tv = v["items"].as_array().expect("items").iter().find(|i| i["id"] == "com.apple.CoreSimulator.SimRuntime.tvOS-27-2").cloned();
        assert_eq!(tv.expect("tv")["in_use"], Value::Null);
        let mut inv = fixture_inventory(true);
        inv.runtimes = Err("simctl runtime list -j: no developer directory".into());
        let v = inventory(&inv, None);
        assert_eq!(v["errors"], json!(["simctl runtime list -j: no developer directory"]));
    }

    #[test]
    fn xcodes_list_parses_releases_and_prereleases() {
        let l = parse_xcodes_list(XCODES_LIST);
        assert!(l.len() > 250, "{}", l.len());
        let installed: Vec<&XcodeRelease> = l.iter().filter(|r| r.installed).collect();
        assert_eq!(installed.len(), 1);
        assert_eq!(
            (installed[0].version, installed[0].build.as_deref(), installed[0].prerelease.as_deref()),
            (Version::new(27, 2, 0), Some("27B52"), None)
        );
        let rc = l.iter().find(|r| r.build.as_deref() == Some("27B48")).expect("rc");
        assert_eq!(rc.prerelease.as_deref(), Some("Release Candidate"));
        let b = l.iter().find(|r| r.build.as_deref() == Some("27C5035i")).expect("beta");
        assert_eq!((b.version, b.prerelease.as_deref()), (Version::new(27, 3, 0), Some("Beta 2")));
    }

    #[test]
    fn xcodes_runtimes_parse_per_os() {
        let r = parse_xcodes_runtimes(XCODES_RUNTIMES);
        assert_eq!(r.iter().filter(|r| r.installed).count(), 12);
        let beta = r.iter().find(|r| r.prerelease.is_some()).expect("beta");
        assert_eq!((beta.os, beta.version, beta.prerelease.as_deref()), (AppleOs::Ios, Version::new(27, 1, 0), Some("beta1")));
        assert!(r.iter().any(|r| r.os == AppleOs::VisionOs && r.version == Version::new(27, 2, 0)));
        assert!(r.iter().any(|r| r.os == AppleOs::Ios && r.version == Version::new(12, 4, 0)));
    }

    #[test]
    fn check_is_up_to_date_here_and_never_offers_a_beta_or_a_downgrade() {
        let available =
            Available::Lists { xcodes: Ok(parse_xcodes_list(XCODES_LIST)), runtimes: Ok(parse_xcodes_runtimes(XCODES_RUNTIMES)) };
        let runtimes = parse_runtimes(RUNTIMES).expect("fixture");
        let v = check(&[xcode(parse_matches(MATCHES))], &runtimes, &available, &known(&types()));
        let items = v["items"].as_array().expect("items");
        let x = &items[0];
        // 27.3 is only in beta: a release Xcode follows releases.
        assert_eq!(
            (x["status"].as_str(), x["channel"].as_str(), x["newest"]["version"].as_str()),
            (Some("up_to_date"), Some("release"), Some("27.2.0"))
        );
        assert!(items.iter().filter(|i| i["kind"] == "sim_runtime").all(|i| i["status"] == "up_to_date"), "{items:?}");
        assert_eq!((v["updates"].as_u64(), v["mismatches"].as_u64()), (Some(0), Some(1)));

        // An older Xcode and an older tvOS: updates. A newer one than any listed: ahead.
        let mut old = xcode(Ok(vec![]));
        old.version = Some(Version::new(26, 4, 0));
        old.build = Some("17E192".into());
        let mut new = xcode(Ok(vec![]));
        new.version = Some(Version::new(28, 0, 0));
        new.build = Some("28A1".into());
        let tv: Vec<Runtime> = runtimes.iter().filter(|r| r.os == Some(AppleOs::TvOs) && r.version == "26.5").cloned().collect();
        let v = check(&[old, new], &tv, &available, &Known::default());
        let s: Vec<&str> = v["items"].as_array().expect("items").iter().filter_map(|i| i["status"].as_str()).collect();
        assert_eq!(s, ["update", "ahead", "update"]);
        assert_eq!(v["items"][2]["fix"], "xcodebuild -downloadPlatform tvOS");
        assert_eq!(v["updates"], 2);
    }

    #[test]
    fn a_prerelease_xcode_follows_prereleases() {
        let available = Available::Lists { xcodes: Ok(parse_xcodes_list(XCODES_LIST)), runtimes: Ok(vec![]) };
        let mut beta = xcode(Ok(vec![]));
        beta.build = Some("27B5038j".into());
        let v = check(&[beta], &[], &available, &Known::default());
        assert_eq!((v["items"][0]["channel"].as_str(), v["items"][0]["status"].as_str()), (Some("prerelease"), Some("update")));
        assert_eq!(v["items"][0]["newest"]["version"], "27.3.0");
    }

    #[test]
    fn without_xcodes_everything_is_unknown_but_matches_still_count() {
        let runtimes = parse_runtimes(RUNTIMES).expect("fixture");
        let v = check(
            &[xcode(parse_matches(MATCHES))],
            &runtimes,
            &Available::Unavailable("xcodes isn't installed (brew install xcodes)".into()),
            &known(&types()),
        );
        assert!(
            v["items"]
                .as_array()
                .expect("items")
                .iter()
                .all(|i| i["status"] == "unknown" && i["reason"].as_str().is_some_and(|r| r.contains("brew")))
        );
        assert_eq!(v["mismatches"], 1);
        assert_eq!(v["matches"].as_array().map(Vec::len), Some(4));
    }

    fn release(version: (u32, u32, u32), pre: Option<&str>, build: &str) -> XcodeRelease {
        XcodeRelease {
            version: Version::new(version.0, version.1, version.2),
            prerelease: pre.map(str::to_owned),
            build: Some(build.into()),
            installed: false,
        }
    }

    fn beta_status(app: &str, build: &str, listed: Vec<XcodeRelease>) -> (String, Option<String>) {
        let mut x = xcode(Ok(vec![]));
        x.app = app.into();
        x.version = Some(Version::new(27, 3, 0));
        x.build = Some(build.into());
        let v = check(&[x], &[], &Available::Lists { xcodes: Ok(listed), runtimes: Ok(vec![]) }, &Known::default());
        let i = &v["items"][0];
        (i["status"].as_str().unwrap_or_default().to_owned(), i["newest"]["prerelease"].as_str().map(str::to_owned))
    }

    #[test]
    fn a_beta_is_older_than_the_next_beta_the_candidate_and_the_release() {
        let b1 = release((27, 3, 0), Some("Beta"), "27C5020n");
        let b2 = release((27, 3, 0), Some("Beta 2"), "27C5035i");
        let rc = release((27, 3, 0), Some("Release Candidate"), "27C48");
        let gm = release((27, 3, 0), Some("GM Seed"), "27C49");
        let rel = release((27, 3, 0), None, "27C52");
        let run = |have: &str, listed: &[&XcodeRelease]| {
            beta_status("/Applications/Xcode-beta.app", have, listed.iter().map(|r| (*r).clone()).collect())
        };
        // 27.3 Beta installed, Beta 2 listed: an update to the newer beta (the report).
        assert_eq!(run("27C5020n", &[&b1, &b2]), ("update".into(), Some("Beta 2".into())));
        assert_eq!(run("27C5035i", &[&b1, &b2]), ("up_to_date".into(), Some("Beta 2".into())));
        assert_eq!(run("27C5035i", &[&b1, &b2, &rc]), ("update".into(), Some("Release Candidate".into())));
        assert_eq!(run("27C48", &[&b2, &rc, &gm]), ("update".into(), Some("GM Seed".into())));
        // The release, once it exists, is offered to a beta.
        assert_eq!(run("27C5035i", &[&b1, &b2, &rc, &rel]), ("update".into(), None));
        // Never a downgrade: a newer beta than any listed is ahead.
        assert_eq!(beta_status("/Applications/Xcode-beta-2.app", "27C5035i", vec![b1.clone()]), ("ahead".into(), Some("Beta".into())));
        assert_eq!(run("27C52", &[&b2, &rc, &rel]), ("up_to_date".into(), None));
    }

    #[test]
    fn a_beta_not_in_the_list_is_ranked_by_its_app_name() {
        let b1 = release((27, 3, 0), Some("Beta"), "27C5020n");
        let b2 = release((27, 3, 0), Some("Beta 2"), "27C5035i");
        let b3 = release((27, 3, 0), Some("Beta 3"), "27C5040a");
        let by = |app: &str| beta_status(app, "unlisted", vec![b1.clone(), b2.clone(), b3.clone()]).0;
        assert_eq!(by("/Applications/Xcode-27.3.0-Beta.app"), "update");
        assert_eq!(by("/Applications/Xcode-27.3.0-Beta.2.app"), "update");
        assert_eq!(by("/Applications/Xcode-27.3.0-Beta.3.app"), "up_to_date");
        assert_eq!(by("/Applications/Xcode-27.3.0-Beta.4.app"), "ahead");
    }

    #[test]
    fn a_release_xcode_still_follows_releases_only() {
        let rc = release((27, 3, 0), Some("Release Candidate"), "27C48");
        let mut x = xcode(Ok(vec![]));
        x.version = Some(Version::new(27, 2, 0));
        let v = check(
            &[x],
            &[],
            &Available::Lists { xcodes: Ok(vec![release((27, 2, 0), None, "27B52"), rc]), runtimes: Ok(vec![]) },
            &Known::default(),
        );
        assert_eq!((v["items"][0]["status"].as_str(), v["items"][0]["channel"].as_str()), (Some("up_to_date"), Some("release")));
    }

    fn runtime(id: &str, version: &str, build: &str) -> Runtime {
        Runtime {
            image_id: build.into(),
            runtime_id: format!("com.apple.CoreSimulator.SimRuntime.{id}"),
            os: Some(AppleOs::Ios),
            version: version.into(),
            build: build.into(),
            state: "Ready".into(),
            deletable: true,
            bytes: None,
            last_used_unix: None,
            supported_architectures: vec![],
            mount_path: None,
            parent_mount_path: None,
            kind: None,
            path: None,
        }
    }

    #[test]
    fn device_specific_runtimes_are_told_from_general_ones() {
        assert!(!runtime("iOS-27-2", "27.2", "24B8117").device_specific());
        assert!(!runtime("watchOS-27-2", "27.2", "24S118").device_specific());
        assert!(!runtime("iOS-27-2-1", "27.2.1", "24B9").device_specific());
        assert!(runtime("iOS-27-2-iPhone19-4", "27.2", "24B91016s").device_specific());
        let from_fixture = parse_runtimes(RUNTIMES).expect("fixture");
        let specific: Vec<&str> = from_fixture.iter().filter(|r| r.device_specific()).map(|r| r.build.as_str()).collect();
        assert_eq!(specific, ["24B91016s"]);
    }

    #[test]
    fn the_fix_never_names_a_device_specific_runtime() {
        // The fixture's own runtimes, with the SDK paired to a build that isn't installed: the
        // iPhone19-4-only runtime sorts first (its build is the largest), the general one is the fix.
        let runtimes = parse_runtimes(RUNTIMES).expect("fixture");
        let mut m = parse_matches(MATCHES).expect("fixture").into_iter().find(|m| m.sdk == "iphoneos27.2").expect("ios");
        m.chosen_build = Some("24B0000".into());
        let types = types();
        let c = &check_matches(&[m.clone()], &runtimes, &known(&types))[0];
        assert_eq!(c.status, MatchStatus::Missing);
        assert_eq!(c.installed[0].1, "24B91016s");
        assert_eq!(c.fix.as_deref(), Some("xcrun simctl runtime match set iphoneos27.2 24B8117"));
        // Only a device-specific runtime of the SDK's version: download the general one.
        let only: Vec<Runtime> = runtimes.into_iter().filter(|r| r.build == "24B91016s").collect();
        let c = &check_matches(&[m], &only, &known(&types))[0];
        assert_eq!(c.fix.as_deref(), Some("xcodebuild -downloadPlatform iOS -buildVersion 24B8118"));
    }

    // The host of #6022: Xcode 26.6 beside 27.1, and four iOS runtimes, 27.1's only for the iPhone Duo.
    const HOST: &str = include_str!("../testdata/pairings-xcode26.6-27.1.json");

    fn host() -> (Vec<Xcode>, Vec<Runtime>, DeviceTypes) {
        let v: Value = serde_json::from_str(HOST).expect("fixture");
        let xcodes = v["xcodes"]
            .as_array()
            .expect("xcodes")
            .iter()
            .map(|x| Xcode {
                app: x["app"].as_str().expect("app").into(),
                version: x["version"].as_str().and_then(version_of),
                build: text(x, "build"),
                bytes: None,
                selected: false,
                simee: false,
                matches: parse_matches(&x["matches"].to_string()),
            })
            .collect();
        (
            xcodes,
            parse_runtimes(&v["runtime_list"].to_string()).expect("runtimes"),
            parse_device_types(&v["list_runtimes"].to_string()).expect("types"),
        )
    }

    fn host_inventory(device_types: Result<DeviceTypes, String>) -> Value {
        let (xcodes, runtimes, _) = host();
        let runtimes = Ok(runtimes);
        inventory(&Inventory { xcodes, runtimes, device_types, sets: vec![], sizes: false, goldens: vec![], goldens_error: None }, None)
    }

    fn row<'a>(rows: &'a Value, sdk: &str) -> &'a Value {
        rows.as_array().expect("rows").iter().find(|m| m["sdk"] == sdk).expect("the SDK's row")
    }

    #[test]
    fn a_point_release_sdk_is_served_by_the_runtime_of_its_release() {
        let inv = host_inventory(Ok(host().2));
        let m = row(&inv["mismatches"], "iphoneos26.5");
        assert_eq!(
            (m["status"].as_str(), m["served_by"].as_str(), m["runtime"].as_str()),
            (Some("substitute"), Some("23F77"), Some("23F81a"))
        );
        assert!(m.get("fix").is_none(), "{m}");
        assert!(m["reason"].as_str().is_some_and(|r| r.contains("23F81a") && r.contains("26.5 runtime (23F77)")), "{m}");
        // What serves an SDK is needed by it: a cleanup must not offer it.
        let r = inv["items"].as_array().expect("items").iter().find(|i| i["revision"] == "23F77").expect("23F77");
        assert_eq!(r["referenced_by"], json!([{"kind": "sdk", "id": "iphoneos26.5", "xcode": "Xcode 26.6.0 (17F113)"}]));
        let kept = crate::apple_cleanup::runtime_kept(r, crate::apple_cleanup::Context::of(&inv));
        assert!(kept.as_deref().is_some_and(|k| k.contains("iphoneos26.5")), "{kept:?}");
    }

    #[test]
    fn a_runtime_for_one_device_type_is_never_the_match_set() {
        let inv = host_inventory(Ok(host().2));
        let m = row(&inv["mismatches"], "iphoneos27.1");
        assert_eq!(m["status"], "missing");
        assert!(m["reason"].as_str().is_some_and(|r| r.contains("24A94425) runs only iPhone Duo")), "{m}");
        assert!(!inv["mismatches"].to_string().contains("match set"), "{}", inv["mismatches"]);
        let specific = |b: &str| {
            inv["items"].as_array().expect("items").iter().find(|i| i["revision"] == b).expect("runtime")["device_specific"].clone()
        };
        assert_eq!((specific("24A94425"), specific("24A434")), (json!(true), json!(false)));
        // Two folding types are special hardware too; one visionOS type is every Vision Pro.
        let (_, runtimes, mut types) = host();
        let duo = runtimes.iter().find(|r| r.build == "24A94425").expect("duo");
        let list = types.get_mut(&duo.runtime_id).expect("types");
        list.push(list[0].clone());
        assert_eq!(known(&types).device_specific(duo), Some(true));
        let mut vision = runtime("xrOS-27-2", "27.2", "24N120");
        vision.os = Some(AppleOs::VisionOs);
        types.insert(vision.runtime_id.clone(), vec!["com.apple.CoreSimulator.SimDeviceType.Apple-Vision-Pro".into()]);
        assert_eq!(known(&types).device_specific(&vision), Some(false));
    }

    #[test]
    fn device_types_that_cannot_be_read_offer_no_match_set_and_say_so() {
        let inv = host_inventory(Err("simctl list runtimes -j: no answer".into()));
        for sdk in ["iphoneos26.5", "iphoneos27.1"] {
            let m = row(&inv["mismatches"], sdk);
            assert_eq!(m["status"], "missing");
            assert!(m["reason"].as_str().is_some_and(|r| r.contains("couldn't be read")), "{m}");
            assert!(m.get("fix").is_none(), "gigabytes that may be there already: {m}");
        }
        assert!(!inv["mismatches"].to_string().contains("match set"));
        assert!(inv["errors"].to_string().contains("no answer"));
    }

    #[test]
    fn a_build_apple_does_not_publish_has_no_download_and_says_why() {
        let (xcodes, mut runtimes, types) = host();
        // A fresh host: no runtime of either release.
        runtimes.retain(|r| r.build == "24A434");
        let mut catalog = crate::runtime_catalog::parse(include_str!("../testdata/index2-pairings.plist")).expect("catalog");
        let none = Available::Unavailable("xcodes isn't installed".into());
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: Some((&catalog, Arch::Arm64)) });
        let m = row(&v["matches"], "iphoneos26.5");
        assert_eq!((m["status"].as_str(), m["published"].as_bool()), (Some("missing"), Some(false)));
        assert!(m.get("fix").is_none(), "{m}");
        let why = m["reason"].as_str().expect("reason");
        assert!(why.contains("lists no iOS build 23F81a") && why.contains("ios:23F77"), "{why}");
        // The catalog's only 27.1 build is the iPhone Duo's: not pointed to.
        let m = row(&v["matches"], "iphoneos27.1");
        assert!(m["published"] == false && !m.to_string().contains("24A94425"), "{m}");
        // An Intel Mac can't run 23F77, whose image is arm64's alone: not pointed to there.
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: Some((&catalog, Arch::X86_64)) });
        let m = row(&v["matches"], "iphoneos26.5");
        assert_eq!((m["published"].as_bool(), m.get("fix")), (Some(false), None));
        assert!(!m.to_string().contains("23F77"), "{m}");
        // Listed: the download stays. Not asked: it stays too, and nothing is claimed.
        catalog.assets.iter_mut().find(|a| a.build == "24A94425").expect("27.1").build = "24A9275".into();
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: Some((&catalog, Arch::Arm64)) });
        let m = row(&v["matches"], "iphoneos27.1");
        assert_eq!(
            (m["published"].as_bool(), m["fix"].as_str()),
            (Some(true), Some("xcodebuild -downloadPlatform iOS -buildVersion 24A9275"))
        );
        // Listed, but not for this Mac.
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: Some((&catalog, Arch::X86_64)) });
        let m = row(&v["matches"], "iphoneos27.1");
        assert_eq!((m["published"].as_bool(), m.get("fix")), (Some(true), None));
        assert!(m["reason"].as_str().is_some_and(|r| r.contains("for Apple silicon only")), "{m}");
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: None });
        let m = row(&v["matches"], "iphoneos26.5");
        assert!(m["fix"].is_string() && m.get("published").is_none(), "{m}");
        assert!(m["fix_unverified"] == true && m["reason"].as_str().is_some_and(|r| r.contains("wasn't checked")), "{m}");
        // A beta is named as one.
        for a in catalog.assets.iter_mut().filter(|a| a.build == "23F77") {
            a.stability = crate::runtime_catalog::Stability::Beta;
        }
        let v = check(&xcodes, &runtimes, &none, &Known { device_types: Some(&types), catalog: Some((&catalog, Arch::Arm64)) });
        assert!(row(&v["matches"], "iphoneos26.5")["reason"].as_str().is_some_and(|r| r.contains("23F77 (a beta)")));
    }

    #[test]
    fn a_runtime_simctl_cannot_use_serves_no_sdk() {
        let (xcodes, mut runtimes, types) = host();
        for r in runtimes.iter_mut().filter(|r| r.build == "23F77") {
            r.state = "Unusable".into();
        }
        let none = Available::Unavailable("xcodes isn't installed".into());
        let v = check(&xcodes, &runtimes, &none, &known(&types));
        let m = row(&v["matches"], "iphoneos26.5");
        assert_eq!((m["status"].as_str(), m.get("fix"), m.get("served_by")), (Some("missing"), None, None), "{m}");
        assert!(m["reason"].as_str().is_some_and(|r| r.contains("is Unusable") && r.contains("restart the simulator service")), "{m}");
        // The iPhone Duo's own runtime, unusable, holds up no download of the general one.
        for r in runtimes.iter_mut().filter(|r| r.build == "24A94425") {
            r.state = "Unusable".into();
        }
        let v = check(&xcodes, &runtimes, &none, &known(&types));
        assert!(row(&v["matches"], "iphoneos27.1")["fix"].as_str().is_some_and(|f| f.contains("-downloadPlatform iOS")));
    }
}
