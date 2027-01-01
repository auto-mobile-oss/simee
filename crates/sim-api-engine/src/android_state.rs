//! The device-state methods on Android (#418), with iOS's parameters and results (each returns
//! nothing): `erase` (simee's user data, from the image's golden when it has one),
//! `status_bar` / `clear_status_bar` (SystemUI's demo mode), `increase_contrast`,
//! `hardware_keyboard` and `memory_warning`, through `sim_android::state`.
//!
//! `keyboard_language` stays iOS-only: an Android keyboard's language is its input method's
//! subtype, which only that input method's own settings choose; nothing the host can run
//! (`ime`, `settings`) sets it without a subtype id the IME computes, so the method says so in
//! its help rather than pretending.

use serde_json::{Value, json};
use sim_android::state::{DemoStatusBar, Radio};
use sim_android::{Android, Device};
use sim_core::debug;
use sim_guest::input_check;

use crate::params::{need_bool, opt_bool, str_param};

/// iOS methods Android has no host-side counterpart for, and why: the dispatcher adds the reason
/// to its "isn't available on Android devices" error.
pub const UNSUPPORTED_WHY: &[(&str, &str)] = &[(
    "keyboard_layout",
    "a physical keyboard's layout is chosen per input device in Settings > Physical keyboard and kept by the input \
     manager service; no `settings` key or shell command sets it, so emu's keyboard types through whatever layout the \
     guest picked (US unless changed there)",
)];

/// The methods this module serves on Android devices.
pub const METHODS: [&str; 6] = ["erase", "status_bar", "clear_status_bar", "increase_contrast", "hardware_keyboard", "memory_warning"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// One of [`METHODS`] on `d`. Parameters are read before anything runs, so a missing or bad one
/// is reported whether or not the device is up.
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let done = |r: Result<(), String>| r.map(|()| Value::Null);
    match method {
        "erase" => android.erase(d).map(|_| {
            crate::android_screen_lock::forget(d);
            Value::Null
        }),
        // Demo mode says that it is on, not what it shows (#4751).
        "status_bar" if crate::refuse_early::status_bar_read(p)? => {
            d.adb(android)?.demo_mode().map(|on| json!({"overridden": on, "overrides": Value::Null}))
        }
        "status_bar" => {
            let bar = demo_status_bar(p)?;
            done(d.adb(android)?.demo_status_bar(&bar))
        }
        "clear_status_bar" => done(d.adb(android)?.clear_demo_status_bar()),
        "increase_contrast" => {
            let on = need_bool(p, "on")?;
            let api = d.avd.as_ref().and_then(|a| a.api_level());
            d.adb(android)?.set_increase_contrast(on, api)?;
            Ok(json!({"on": on, "backend_used": "stock"}))
        }
        "hardware_keyboard" => {
            let on = need_bool(p, "on")?;
            d.adb(android)?.set_hardware_keyboard(on)?;
            Ok(json!({"on": on, "backend_used": "stock"}))
        }
        _ => {
            let package = str_param(p, "bundle_id").map(sim_android::apps::package_name).transpose()?;
            d.adb(android)?.memory_warning(package).map(|_| Value::Null)
        }
    }
}

/// iOS's Wi-Fi bars (0-3, the most it shows) as Android's (0-4).
fn wifi_level(bars: u64) -> u8 {
    [0, 1, 3, 4][bars.min(3) as usize]
}

/// `status_bar`'s iOS parameters as demo mode shows them. A name iOS doesn't know is refused as
/// iOS refuses it; `operator` (demo mode shows no carrier name) and a `time` with no time of day
/// are refused too. Bars without their mode are ignored, as on iOS.
pub fn demo_status_bar(p: &Value) -> Result<DemoStatusBar, String> {
    let pick = |key: &str, table: &[&str]| -> Result<Option<u64>, String> {
        match str_param(p, key) {
            Some(name) => debug::index_of(table, debug::status_bar_name(name)).map(Some).ok_or_else(|| format!("unknown {key} `{name}`")),
            None => Ok(None),
        }
    };
    let wifi_bars = input_check::bounded(p, "wifi_bars", 3, 3)?;
    let cellular_bars = input_check::bounded(p, "cellular_bars", 4, 3)?;
    let battery_level = input_check::bounded(p, "battery_level", 100, 100)?;
    if str_param(p, "operator").is_some_and(|o| !o.is_empty()) {
        return Err("`status_bar` takes `operator` for iOS devices only (Android's demo-mode status bar shows no carrier name)".into());
    }
    let clock = match str_param(p, "time") {
        Some(t) => Some(
            sim_android::state::demo_clock(t)
                .ok_or_else(|| format!("Android's demo-mode clock takes a time of day (HH:MM, or an ISO 8601 date and time), not `{t}`"))?,
        ),
        None => None,
    };
    // debug::RADIO_MODES: not-supported, searching, failed, active.
    let radio = |mode: u64, level: u8| match mode {
        0 => Radio::Hidden,
        3 => Radio::Up(level),
        _ => Radio::Down,
    };
    let wifi_mode = pick("wifi_mode", debug::RADIO_MODES)?;
    let mut wifi = wifi_mode.map(|m| radio(m, wifi_level(wifi_bars)));
    let mobile = pick("cellular_mode", debug::RADIO_MODES)?.map(|m| radio(m, cellular_bars as u8));
    // debug::DATA_NETWORKS, in order: what demo mode's `datatype` shows for each.
    let datatype = match pick("data_network", debug::DATA_NETWORKS)? {
        None => None,
        Some(1) => {
            // Wi-Fi as the data network: the Wi-Fi icon, at full bars unless wifi_mode says.
            wifi = wifi.or(Some(Radio::Up(4)));
            None
        }
        Some(n) => Some(["none", "", "3g", "4g", "lte", "lte+", "lte+", "5g", "5g+", "5g+", "5g+"][n as usize]),
    };
    // debug::BATTERY_STATES: charging, charged, discharging.
    let battery = pick("battery_state", debug::BATTERY_STATES)?.map(|state| (battery_level as u8, state != 2));
    Ok(DemoStatusBar { clock, wifi, mobile, datatype, battery, hide_notifications: opt_bool(p, "hide_notifications")? })
}
