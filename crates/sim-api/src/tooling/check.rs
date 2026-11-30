//! `tooling_check` (#860): which installed Android packages have a newer revision in Google's
//! repository manifests. It compares each package with the newest revision in the channel it was
//! installed from (`emu_sdk::local::MARKER`; the `channel` setting for one sdkmanager installed),
//! never offers a downgrade, and says when it read old manifests or none (`emu_sdk::update`). It
//! never downloads an archive and changes nothing but the manifest cache and `last-check.json`
//! in the tooling state directory, which the CLI's hint and the desktop's badge read.
//!
//! The SDK's own `emulator` package isn't checked (sdkmanager owns it). simee's renderer is: its
//! updates are newer revisions of that package.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use emu_sdk::update::{self, Check, Status};
use emu_sdk::{Host, Sdk};
use serde_json::{Value, json};

use super::policy::{self, RENDERER_ID};
use crate::params::{opt_bool, str_param};

/// Written under `<state dir>/tooling/` after every check.
pub const LAST_CHECK: &str = "last-check.json";
/// How often the background check runs.
pub const DAILY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// What `tooling_check` was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The channel to follow for a package with no install record.
    pub channel: &'static str,
    /// Fetch every manifest again, whatever the cache's age.
    pub refresh: bool,
    /// Read the cache only: no network at all.
    pub offline: bool,
}

pub fn options(p: &Value) -> Result<Options, String> {
    if let Some(platform) = str_param(p, "platform")
        && platform != "android"
    {
        return Err(format!("tooling_check checks Android's tools; '{platform}' has no update check yet (#865)"));
    }
    let channel = match str_param(p, "channel") {
        Some(c) => update::parse_channel(c).map_err(|e| e.to_string())?,
        None => "stable",
    };
    let (refresh, offline) = (opt_bool(p, "refresh")?.unwrap_or(false), opt_bool(p, "offline")?.unwrap_or(false));
    if refresh && offline {
        return Err("`refresh` fetches and `offline` doesn't: pass one".into());
    }
    Ok(Options { channel, refresh, offline })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The check of the packages in `inventory` (`tooling_inventory`'s result) against the manifests
/// `sdk_root`'s SDK reads. `state` is where the pins are read and the result is kept.
pub fn run(sdk_root: Option<&Path>, inventory: &Value, opts: &Options, state: Option<&Path>) -> Result<Value, String> {
    let Some(root) = sdk_root.filter(|r| r.is_dir()) else {
        return Ok(json!({
            "platform": "android", "checked_at": now(), "updates": 0, "items": [], "stale": false,
            "note": "no Android SDK found (ANDROID_HOME / ANDROID_SDK_ROOT, or the default location): nothing to check",
        }));
    };
    let mut sdk = Sdk::new(root).map_err(|e| e.to_string())?;
    sdk.quiet = true;
    sdk.offline = opts.offline;
    sdk.refresh = opts.refresh;
    let max_age = sdk.manifest_max_age;
    let gathered = sdk.repository_manifests();
    let pins = state.and_then(|d| policy::read_state(d).ok()).map(|s| s.pins).unwrap_or_default();
    let items: Vec<Value> = compare_all(&gathered, inventory, opts.channel).iter().map(|(p, c)| item(p, c, pins.contains(&p.id))).collect();
    let updates = items.iter().filter(|i| i["status"] == "update").count();
    let oldest = gathered.oldest();
    let stale = !gathered.errors.is_empty() || oldest.is_none_or(|a| a > max_age);
    let mut out = json!({
        "platform": "android",
        "checked_at": now(),
        "host": Host::current().to_string(),
        "channel": opts.channel,
        "offline": opts.offline,
        "stale": stale,
        "updates": updates,
        "manifests": gathered.sources.iter().map(|s| json!({"url": s.url, "age_secs": s.age.map(|a| a.as_secs())})).collect::<Vec<_>>(),
        "items": items,
        "note": "the SDK's own `emulator` package isn't checked: sdkmanager owns it",
    });
    if !gathered.errors.is_empty() {
        out["errors"] = json!(gathered.errors);
    }
    if stale {
        out["stale_reason"] = json!(if gathered.manifests.is_empty() {
            "no manifest could be read, so nothing is known to be up to date".to_owned()
        } else if gathered.errors.is_empty() {
            format!("the manifests are {} old (checked after {} h): `refresh` fetches them again", ago(oldest), max_age.as_secs() / 3600)
        } else {
            "some manifests couldn't be read: the packages they carry read as unknown".to_owned()
        });
    }
    if let Some(dir) = state {
        remember(dir, &out);
    }
    Ok(out)
}

/// Every managed package of `inventory` compared with `gathered`'s manifests (`channel` for one with
/// no install record).
pub fn compare_all(gathered: &update::Gathered, inventory: &Value, channel: &str) -> Vec<(Package, Check)> {
    packages(inventory)
        .into_iter()
        .map(|p| {
            let host = if p.id == RENDERER_ID { emu_sdk::renderer::host() } else { Host::current() };
            let c = update::compare(&p.path, p.revision, p.channel.as_deref(), channel, &gathered.manifests, host);
            (p, c)
        })
        .collect()
}

fn ago(age: Option<std::time::Duration>) -> String {
    age.map_or_else(|| "unknown".into(), |a| format!("{} h", a.as_secs() / 3600))
}

/// A managed package: its id (the pin and lock id), repository path, and what the inventory knows of it.
pub struct Package {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub revision: Option<emu_sdk::Revision>,
    pub installed_by: Option<String>,
    pub channel: Option<String>,
}

/// System images, platform-tools and the renderer loaded now (once, by its package).
fn packages(inventory: &Value) -> Vec<Package> {
    let mut out = Vec::new();
    for i in inventory["items"].as_array().into_iter().flatten() {
        let (Some(kind), Some(id)) = (i["kind"].as_str(), i["id"].as_str()) else { continue };
        let (id, path) = match kind {
            "system_image" | "platform_tools" => (id.to_owned(), id.to_owned()),
            "renderer" if i["loaded"] == true => (RENDERER_ID.to_owned(), emu_sdk::renderer::PACKAGE.to_owned()),
            _ => continue,
        };
        out.push(Package {
            id,
            path,
            kind: kind.to_owned(),
            revision: i["revision"].as_str().and_then(|r| r.parse().ok()),
            installed_by: i["installed_by"].as_str().map(str::to_owned),
            channel: i["channel"].as_str().map(str::to_owned),
        });
    }
    out
}

fn item(p: &Package, c: &Check, pinned: bool) -> Value {
    let mut v = json!({
        "kind": p.kind,
        "id": p.id,
        "installed": p.revision.map(|r| r.to_string()),
        "status": c.status.as_str(),
        "channel": c.channel,
        "channel_from": c.channel_from.as_str(),
        "pinned": pinned,
    });
    if let Some(by) = &p.installed_by {
        v["installed_by"] = json!(by);
    }
    if let Some(d) = &c.newest {
        v["newest"] = json!({"revision": d.revision.to_string(), "channel": d.channel, "archive_bytes": d.size});
    }
    if let Some(l) = &c.license {
        v["license"] = json!(l.id);
    }
    if let Some(r) = &c.reason {
        v["reason"] = json!(r);
    }
    if pinned && c.status == Status::Update {
        v["note"] = json!("pinned: updates won't touch it until it is unpinned");
    }
    v
}

/// Keeps what the hint and badge need: when, how many, which. A failure to write is no failure of
/// the check.
fn remember(state: &Path, result: &Value) {
    let updates: Vec<Value> = result["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["status"] == "update")
        .map(|i| json!({"id": i["id"], "installed": i["installed"], "newest": i["newest"]["revision"], "pinned": i["pinned"]}))
        .collect();
    let body = json!({"checked_at": result["checked_at"], "stale": result["stale"], "updates": updates});
    if let Ok(bytes) = serde_json::to_vec_pretty(&body) {
        let _ = policy::write_atomic(&state.join(super::registry::DIR).join(LAST_CHECK), &bytes);
    }
}

/// The last check's result, `None` when none was kept.
pub fn last(state: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(state.join(super::registry::DIR).join(LAST_CHECK)).ok()?).ok()
}

/// One line saying how many updates the last check found, for a CLI hint or a badge; `None` when
/// there are none (or no check ran).
pub fn hint(state: &Path) -> Option<String> {
    let last = last(state)?;
    let n = last["updates"].as_array()?.iter().filter(|u| u["pinned"] != true).count();
    (n > 0).then(|| format!("{n} tooling update{} available: `simee tooling check` lists them", if n == 1 { "" } else { "s" }))
}

/// Whether the daily background check is due: no check yet, or the last was over a day ago.
pub fn due(state: &Path) -> bool {
    last(state).and_then(|l| l["checked_at"].as_u64()).is_none_or(|t| now().saturating_sub(t) >= DAILY.as_secs())
}

/// Set once a process has its daily checker.
static DAILY_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the caller is the first to ask on `flag`: only that one starts a checker.
fn claim(flag: &std::sync::atomic::AtomicBool) -> bool {
    !flag.swap(true, std::sync::atomic::Ordering::SeqCst)
}

/// Starts the daily background check on a thread of its own, once per process (a second call does
/// nothing): at most one a day, from the manifest cache only (#834), nothing fetched. It only
/// reports: `simee serve` calls it; a server a test starts doesn't.
pub fn start_daily() {
    if std::env::var_os("SIMEE_TOOLING_CHECK").is_some_and(|v| v == "0" || v == "off") || !claim(&DAILY_STARTED) {
        return;
    }
    let _ = std::thread::Builder::new().name("simee-tooling-check".into()).spawn(|| {
        // Not at once: a short-lived process never gets here.
        std::thread::sleep(std::time::Duration::from_secs(60));
        loop {
            if let Some(state) = crate::state_dir()
                && due(&state)
            {
                let mut session = crate::methods::Session::default();
                // `offline`: no network at all. A failure waits for the next lap.
                let _ = crate::tooling::call(&mut session, "tooling_check", &json!({"offline": true}));
            }
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    });
}

#[cfg(test)]
mod claim_tests {
    use std::sync::atomic::AtomicBool;

    #[test]
    fn two_starts_claim_one_checker() {
        let flag = AtomicBool::new(false);
        assert_eq!([super::claim(&flag), super::claim(&flag)], [true, false]);
    }
}
