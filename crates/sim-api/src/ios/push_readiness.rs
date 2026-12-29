//! `push_readiness` on a simulator (#5631): what `sim_core::push_readiness` judges, read from the
//! host (its chip, macOS and Xcode, the installed bundle's entitlements) and from the device's log.
//! Nothing is changed and nothing is sent.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::push_readiness::{self as push, Host, NotificationSettings};
use sim_coresim::Device;

use super::{LOG_SHOW_STOCK_LIMIT, Session, app_container_stock, booted_with_simctl, log_lines, simctl_for};
use crate::params::{err, need_str};

/// How far back the device's log is read for the app's device token.
const LOG_WINDOW: &str = "1h";

/// An app's notification authorization and its alert, badge and sound settings. simee doesn't read
/// them yet: #2470 (`privacy`'s `notifications`) finds where the simulator keeps them, and this is
/// the one place to call it from.
fn notification_settings(_d: &Device, _bundle_id: &str) -> Result<NotificationSettings, String> {
    Err("simee doesn't read an app's notification settings on iOS yet (#2470): see Settings > Notifications on the device".to_owned())
}

pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "push_readiness",
        sim_core::platform::Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| {
                need_str(p, "bundle_id")?;
                s.device(p)
            },
            |_: &mut Session, d: Device| {
                let root = d.runtime_root().ok().map(PathBuf::from);
                let app = crate::app_info::ios_app_find(Path::new(&d.data_path()), root.as_deref(), p);
                probe(&d, need_str(p, "bundle_id")?, app, |args| log_lines(d.exec("log", args, &[]).map_err(err)?))
            },
        ),
        (
            |s: &mut Session| {
                need_str(p, "bundle_id")?;
                booted_with_simctl(s, p)
            },
            |_: &mut Session, d: Device| {
                let id = need_str(p, "bundle_id")?;
                probe(&d, id, app_container_stock(&d, id), |args| {
                    let mut cmd = simctl_for(&d);
                    cmd.args(["spawn", &d.info().udid, "log"]).args(args);
                    let out = crate::memtools::run_command(cmd, "simctl spawn log show", LOG_SHOW_STOCK_LIMIT)?;
                    if out.code != Some(0) {
                        return Err(format!("simctl spawn log show: {}", out.stderr.trim()));
                    }
                    Ok(out.stdout.lines().map(str::to_owned).collect())
                })
            },
        ),
    )
}

/// The checks on either path: `app` is the installed bundle, `log` runs the device's `log`.
fn probe(
    d: &Device,
    id: &str,
    app: Result<PathBuf, String>,
    log: impl FnOnce(&[String]) -> Result<Vec<String>, String>,
) -> Result<Value, String> {
    let info = d.info();
    // Neither path tells a missing app from a container it couldn't read; the device's own list does.
    let installed = match &app {
        Ok(_) => Ok(true),
        Err(e) => match d.installed_app_records() {
            Ok(all) if all.iter().any(|a| a.get("CFBundleIdentifier").is_some_and(|a| a == id)) => Err(e.clone()),
            Ok(_) => Ok(false),
            // Only a booted device lists its apps.
            Err(_) => Err(e.clone()),
        },
    };
    let token_lines = if info.state == DeviceState::Booted {
        let args = crate::ios_logs::show_args(LOG_WINDOW, None, Some(&push::token_predicate(id)));
        log(&args).map(|lines| push::token_lines(lines, id))
    } else {
        Err("the device isn't booted".to_owned())
    };
    let checks = push::ios(&push::Ios {
        bundle_id: id,
        host: host(),
        runtime: &info.runtime_id,
        installed,
        entitlements: app.and_then(|app| entitlements(&app)),
        token_lines,
        settings: notification_settings(d, id),
    });
    Ok(push::answer("ios", id, &checks))
}

/// This Mac: its chip, macOS and the Xcode simee uses.
fn host() -> Host {
    let machine = sim_host::machine();
    let xcode = sim_apple_tooling::xcode_host::developer_dir().ok().and_then(|dir| crate::doctor::xcode(&dir)).map(|(v, _)| v);
    // An x86_64 build under Rosetta runs on Apple silicon too.
    Host { apple_silicon: cfg!(target_arch = "aarch64") || machine.translated == Some(true), macos: machine.macos, xcode }
}

/// The entitlements of the app's executable: a simulator build's `__entitlements` section, else its
/// signature's. An executable with neither has none.
fn entitlements(app: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(app.join("Info.plist")).map_err(|e| format!("{}: no Info.plist: {e}", app.display()))?;
    let info = crate::app_info::info_plist(&bytes)?;
    let exe = info["CFBundleExecutable"].as_str().ok_or_else(|| format!("{}: Info.plist names no executable", app.display()))?;
    let (mut file, _) = crate::app_info::open_executable(app, exe)?;
    let sig = sim_core::codesign::read_from(&mut file).ok_or_else(|| format!("{}: `{exe}` isn't a 64-bit Mach-O", app.display()))?;
    match sig.entitlements_xml.as_deref() {
        None => Ok(json!({})),
        Some(xml) => sim_core::plist::xml_to_json(xml).ok_or_else(|| "its entitlements aren't a property list".to_owned()),
    }
}
