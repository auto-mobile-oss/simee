//! `keychain_items` on iOS (#2518): one app's keychain items, listed and deleted without its code.
//! securityd serves a program the items of the access groups its entitlements name, so simee's
//! in-device tool (`native/keychaintool.m`) is built with the app's own groups, read from its
//! installed bundle, one build per set of groups. The tool never asks for an item's secret.
//!
//! Both paths run that tool: native through CoreSimulator, stock with `simctl spawn`. The database
//! itself (`data/Library/Keychains/keychain-2-debug.db`) is readable on the host but doesn't say what
//! an item is: accounts and services are stored as SHA-1 digests, the attributes sealed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::keychain::{self, Call, Item, MISSING_ENTITLEMENT};
use sim_core::platform::Platform;
use sim_coresim::Device;

use super::{Session, booted_with_simctl, stock_settings};
use crate::params::{err, need_str};

const SOURCE: &str = include_str!("../../native/keychaintool.m");

/// How long one run of the tool may take: securityd answers in milliseconds.
const LIMIT: Duration = Duration::from_secs(20);

/// How many items one `delete` names to the tool: a reference is some 30 characters.
const BATCH: usize = 500;

/// An app's groups on a device, and how the tool is started there.
struct Target {
    device: Device,
    groups: Vec<String>,
    simctl: bool,
}

/// Runs `keychain_items` by the path `backend` asks for.
pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let bundle = need_str(p, "bundle_id")?;
    let call = Call::parse(p)?;
    crate::backend::run(
        "keychain_items",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| target(native_device(s, p)?, p, false), |_: &mut Session, t: Target| t.answer(bundle, &call)),
        (|s: &mut Session| target(booted_with_simctl(s, p)?, p, true), |_: &mut Session, t: Target| t.answer(bundle, &call)),
    )
}

/// The device, booted: securityd runs only in a booted one.
fn native_device(s: &mut Session, p: &Value) -> Result<Device, String> {
    let d = s.device(p)?;
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    Ok(d)
}

fn target(device: Device, p: &Value, simctl: bool) -> Result<Target, String> {
    let root = device.runtime_root().ok().map(PathBuf::from);
    let app = crate::app_info::ios_app_find(Path::new(&device.data_path()), root.as_deref(), p)?;
    let info = crate::app_info::ios_bundle(&app, need_str(p, "bundle_id")?)?;
    Ok(Target { groups: keychain::groups(&info["entitlements"]), device, simctl })
}

impl Target {
    fn answer(&self, bundle: &str, call: &Call) -> Result<Value, String> {
        let mut out = json!({"bundle_id": bundle, "groups": self.groups});
        let items = if self.groups.is_empty() {
            out["note"] = json!(format!(
                "`{bundle}`'s entitlements name no keychain access group, so it has no keychain: SecItemAdd answers {MISSING_ENTITLEMENT}"
            ));
            Vec::new()
        } else {
            keychain::items(&self.run(&["list".to_owned()])?).map_err(err)?
        };
        let picked: Vec<Item> = items.into_iter().filter(|i| call.selector().matches(i)).collect();
        if let Call::Delete(_) = call {
            for batch in picked.chunks(BATCH) {
                let args: Vec<String> = std::iter::once("delete".to_owned()).chain(batch.iter().map(|i| i.reference.clone())).collect();
                keychain::deleted(&self.run(&args)?, batch.len()).map_err(err)?;
            }
        }
        let key = if matches!(call, Call::Delete(_)) { "deleted" } else { "items" };
        out[key] = picked.into_iter().map(|i| i.json).collect();
        Ok(out)
    }

    /// What the tool prints for `args`.
    fn run(&self, args: &[String]) -> Result<String, String> {
        let tool = built(sim_netshape::Sdk::for_runtime(&self.device.info().runtime_id)?, &self.groups)?.display().to_string();
        if self.simctl {
            let line: Vec<Option<&str>> =
                [Some("spawn"), None, Some(tool.as_str())].into_iter().chain(args.iter().map(|a| Some(a.as_str()))).collect();
            return stock_settings::spawned(&self.device, "spawn keychaintool", &line, LIMIT);
        }
        let out = self.device.exec_within(&tool, args, &[], LIMIT).map_err(err)?;
        Ok(out.stdout)
    }
}

/// The tool with `groups` linked into `__TEXT,__entitlements`. The name carries the groups, so two
/// apps' builds at once don't share their files.
fn built(sdk: sim_netshape::Sdk, groups: &[String]) -> Result<PathBuf, String> {
    let entitlements = keychain::entitlements(groups);
    let name = format!("keychaintool-{:016x}", sim_netshape::fnv1a(&entitlements));
    sim_netshape::entitled_tool(sdk, &name, SOURCE, &entitlements, &["-framework", "Foundation", "-framework", "Security"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_items_is_ios_only_with_two_paths() {
        assert_eq!(crate::methods::platforms("keychain_items"), &[Platform::Ios]);
        assert_eq!(crate::backend::help("keychain_items"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
    }

    #[test]
    fn the_tool_never_asks_for_a_secret() {
        let code: String = SOURCE.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        assert!(code.contains("kSecReturnAttributes") && code.contains("kSecReturnPersistentRef"));
        assert!(!code.contains("kSecReturnData") && !code.contains("kSecReturnRef"));
    }
}
