//! What a call is refused for by its parameters alone, read before a parked device is unparked for
//! it (#4541). The owner's rule (2026-12-20): a call simee refuses because of its parameters
//! leaves a parked device parked.
//!
//! `methods::call` runs [`refuse`] only once it knows the device is parked and the method needs it
//! running (`crate::park::before_call`, `android_park::ensure_unparked_in`): a device that isn't
//! parked sees the same calls in the same order, and the method's own checks still run afterwards.
//! Each entry is the function its handler reads its parameters with, run on its own, so a rule
//! exists once and a call is refused with the same words before and after the unpark. Android's
//! table ([`crate::android::EARLY`]) lives beside its handlers; iOS's is here, because the code it
//! shares with `ios.rs` (macOS only) is portable and so its tests run on every host.
//!
//! A refusal that needs the running device (a point off the screen, an element that isn't there, a
//! feature the image lacks, the device type for an iPhone Duo's `display`) is not made here: that
//! call unparks first, then is refused. `covered` and the table test in this file make a new
//! unparking method name which of the two it is.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::duo::Display;
use sim_core::gesture::ScreenEdge;
use sim_core::ios_status_bar::StatusBar;
use sim_core::platform::Platform;

use crate::params::{
    button, crown_delta, display, need_bool, need_f64, need_str, opt_bool, opt_edge, opt_u64, pencil_request, pointer_request,
    remote_swipe_samples, scroll_params, str_param, swipe_samples, tap_samples, touch_sample,
};

/// A method's refusals by parameters alone.
type Early = fn(&Value) -> Result<(), String>;

/// Refuses `method` on a `platform` device when its parameters alone say so: the error its handler
/// would give, with nothing done. `Ok` for a method no table lists (it decides after the unpark).
pub fn refuse(platform: Platform, method: &str, p: &Value) -> Result<(), String> {
    if method == "wait_for" {
        return crate::wait_for::Request::parse(p).map(drop);
    }
    if crate::navigation::is_method(method) {
        return crate::navigation::Request::parse(method, p).map(drop);
    }
    if method == "share_sheet" {
        return crate::share_sheet::Request::parse(p).map(drop);
    }
    if method == "set_ui_state" {
        return crate::ui_state::Request::parse(p).map(drop);
    }
    if method == "notification" {
        return crate::notification::Request::parse(p).map(drop);
    }
    // A gesture aimed at an element (#4767): its own parameters, then the rest with a point in its place.
    let aimed = if crate::by_selector::wanted(method, p) { Some(crate::by_selector::stand_in(method, p)?) } else { None };
    let edge = crate::swipe_edge::Edge::of(method, p)?.map(|e| e.on(platform, p, (100.0, 100.0)));
    let p = aimed.as_ref().or(edge.as_ref()).unwrap_or(p);
    crate::by_selector::check_points(method, p)?;
    match platform {
        Platform::Android => crate::android::refuse_early(method, p),
        Platform::Ios => IOS.iter().find(|(m, _)| *m == method).map_or(Ok(()), |(_, check)| check(p)),
    }
}

/// Whether [`refuse`] makes some refusals of `method` on `platform` before an unpark.
#[cfg(any(test, feature = "testing"))]
pub fn covered(platform: Platform, method: &str) -> bool {
    if matches!(method, "wait_for" | "set_ui_state" | "notification" | "share_sheet") || crate::navigation::is_method(method) {
        return true;
    }
    match platform {
        Platform::Android => crate::android::EARLY.iter().any(|(m, _)| *m == method),
        Platform::Ios => IOS.iter().any(|(m, _)| *m == method),
    }
}

/// The iOS methods that refuse a call for its parameters before they reach the device.
pub const IOS: &[(&str, Early)] = &[
    ("fold_stress", |p| crate::fold_stress::Request::parse(p).map(drop)),
    ("external_display", |p| sim_core::external_display::asked(p).map(drop)),
    ("trace_start", |p| crate::trace::options("trace_start", Platform::Ios, p).map(drop)),
    ("trace", |p| crate::trace::options("trace", Platform::Ios, p).map(drop)),
    ("focus_navigate", |p| crate::focus_navigate::early(Platform::Ios, p)),
    ("screen_reader_nav", |p| crate::screen_reader_nav::early(Platform::Ios, p)),
    ("device_resources", |p| sim_core::device_resources::Request::parse(Platform::Ios, p).map(drop)),
    ("device_snapshot", |p| crate::device_snapshot::params(p).map(drop)),
    ("tap", |p| {
        crate::backend::refuse_on_bypass("tap", p, "on iOS")?;
        tap_samples(p, Duration::ZERO)?;
        screen(p).map(drop)
    }),
    ("swipe", |p| {
        crate::backend::refuse_on_bypass("swipe", p, "on iOS")?;
        swipe_samples(p)?;
        let (which, _) = screen(p)?;
        carplay_edge(which, opt_edge(p)?)
    }),
    ("scroll", |p| {
        screen(p)?;
        scroll_params(p).map(drop)
    }),
    ("pinch", |p| gesture("pinch", p)),
    ("multi_touch", |p| gesture("multi_touch", p)),
    ("drag_path", |p| gesture("drag_path", p)),
    ("drag_and_drop", |p| {
        // Read before the drag and off the input worker (`ios.rs` `input`).
        opt_bool(p, "icon_drags")?;
        gesture("drag_and_drop", p)
    }),
    ("touch", |p| {
        touch_sample(p)?;
        let (which, _) = screen(p)?;
        carplay_edge(which, opt_edge(p)?)
    }),
    ("stylus", |p| pencil_request(p).map(drop)),
    ("pointer", |p| pointer_request(p).map(drop)),
    ("vision", |p| vision_command(p).map(drop)),
    ("rotary", |p| crown_delta(p).map(drop)),
    ("remote_swipe", |p| remote_swipe_samples(p).map(drop)),
    ("button", |p| {
        crate::backend::refuse_on_bypass("button", p, "on iOS")?;
        button(p, Duration::ZERO).map(drop)
    }),
    ("type", |p| type_request(p).map(drop)),
    ("select", |p| select_request(p).map(drop)),
    ("key", |p| {
        crate::backend::refuse_on_bypass("key", p, "on iOS")?;
        key_usage(p).map(drop)
    }),
    ("location", |p| location_request(p).map(drop)),
    ("push", |p| push_request(p).map(drop)),
    ("notification_post", |p| post_request(p).map(drop)),
    ("push_readiness", |p| bundle_id(p).map(drop)),
    ("notifications_watch", |p| crate::android_app_ops::watch_of(p, None).map(drop)),
    ("status_bar", |p| status_bar_read(p).and_then(|_| status_bar_values(p, &StatusBar::default())).map(drop)),
    ("content_size", |p| content_size_request(p).map(drop)),
    ("ca_debug", |p| ca_debug_request(p).map(drop)),
    ("exec", |p| exec_request(p).map(drop)),
    ("audio_volume", |p| crate::params::volume_level(p).map(drop)),
    ("uninstall", |p| bundle_id(p).map(drop)),
    ("terminate", |p| bundle_id(p).map(drop)),
    ("launch", |p| launch_flags(p).map(drop)),
    ("open_url", |p| need_str(p, "url").and_then(|_| open_url_route(p)).map(drop)),
    ("clone", |p| clone_name(p).map(drop)),
    ("logs_watch", |p| crate::ios_logs::WatchOptions::parse(p).map(drop)),
    ("crash_reports", |p| crate::ios_failures::reports_request(p).map(drop)),
    ("failures_watch", |p| crate::ios_failures::Request::parse(p).map(drop)),
    ("cert_install", |p| crate::certs::ios_install(p).map(drop)),
    ("cert_remove", |p| crate::certs::removal(p).map(drop)),
    ("keychain_items", |p| bundle_id(p).and_then(|_| sim_core::keychain::Call::parse(p)).map(drop)),
    ("db_list", |p| crate::db::ios_early("db_list", p)),
    ("db_tables", |p| crate::db::ios_early("db_tables", p)),
    ("db_query", |p| crate::db::ios_early("db_query", p)),
    ("db_exec", |p| crate::db::ios_early("db_exec", p)),
    ("read", |p| need_str(p, "path").map(drop)),
    ("write", |p| write_request(p).map(drop)),
    ("rm", |p| need_str(p, "path").map(drop)),
    ("clear_container", |p| container_to_clear(p).map(drop)),
];

/// What iOS `clear_container` empties.
#[derive(Debug, PartialEq, Eq)]
pub enum ToClear<'a> {
    Path(&'a str),
    App(&'a str),
}

pub fn container_to_clear(p: &Value) -> Result<ToClear<'_>, String> {
    match (str_param(p, "path"), str_param(p, "bundle_id")) {
        (Some(_), Some(_)) => Err("clear_container takes `path` or `bundle_id`, not both".into()),
        (_, Some(app)) if !app.is_empty() => Ok(ToClear::App(app)),
        _ => need_str(p, "path").map(ToClear::Path),
    }
}

/// The `panel` parameter of `screen`, `swipe` and `touch`: points in the framebuffer's pixels as
/// stored, unturned (what the desktop window and the display stream send), instead of upright.
pub fn opt_panel(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "panel")?.unwrap_or(false))
}

/// The screen an input call names and whether its points are the panel's.
fn screen(p: &Value) -> Result<(Display, bool), String> {
    let which = display(p)?;
    if which == Display::External {
        return Err("an external display takes no touches: iOS shows it without any input of its own".into());
    }
    Ok((which, opt_panel(p)?))
}

/// CarPlay's screen has no edge to come in from.
pub fn carplay_edge(which: Display, edge: Option<ScreenEdge>) -> Result<(), String> {
    if which == Display::CarPlay && edge.is_some() {
        return Err("`edge` is for the device's own screen, not CarPlay's".into());
    }
    Ok(())
}

/// The screen a multi-finger gesture plays on: the device's own, never CarPlay's.
pub fn gesture_screen(method: &str, p: &Value) -> Result<(Display, bool), String> {
    let (which, panel) = screen(p)?;
    if which == Display::CarPlay {
        return Err(format!("`{method}` is for the device's own screen, not CarPlay's"));
    }
    Ok((which, panel))
}

/// A multi-finger gesture's screen and its request, as the input worker reads them.
fn gesture(method: &str, p: &Value) -> Result<(), String> {
    gesture_screen(method, p)?;
    match method {
        "pinch" => crate::params::pinch_request(p).map(drop),
        "multi_touch" => crate::params::multi_touch_request(p).map(drop),
        "drag_and_drop" => crate::params::drag_and_drop_request(p).map(drop),
        _ => crate::params::drag_path_request(p).map(drop),
    }
}

/// `vision`'s command, parsed and checked.
pub fn vision_command(p: &Value) -> Result<sim_core::vision::VisionCommand, String> {
    let command: sim_core::vision::VisionCommand =
        serde_json::from_value(p.clone()).map_err(|e| format!("vision: {e} ({})", sim_core::vision::USAGE))?;
    command.check()?;
    Ok(command)
}

/// What iOS `type` reads from its parameters. The handler (macOS) reads every field.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct TypeRequest<'a> {
    pub text: &'a str,
    pub clear: bool,
    pub restore: bool,
    /// `clipboard_settle_ms`, when given.
    pub settle: Option<Duration>,
}

/// `type`'s request on iOS: text of a length it takes, no Android `mode`, booleans that are
/// booleans, and no `backend: stock` (simctl sends no key input).
pub fn type_request(p: &Value) -> Result<TypeRequest<'_>, String> {
    let text = need_str(p, "text")?;
    sim_core::paste::check_length(text)?;
    if str_param(p, "mode").is_some_and(|m| m != "auto") {
        return Err("`mode` (other than auto) is Android's: iOS types US ASCII as keys and pastes the rest by word".into());
    }
    let clear = opt_bool(p, "clear")?.unwrap_or(false);
    let restore = opt_bool(p, "restore_clipboard")?.unwrap_or(false);
    let settle = opt_u64(p, "clipboard_settle_ms").map(Duration::from_millis);
    refuse_stock_keys("type", p)?;
    Ok(TypeRequest { text, clear, restore, settle })
}

/// `select`'s extent and count on iOS.
pub fn select_request(p: &Value) -> Result<(sim_core::textedit::Extent, u32), String> {
    let extent = sim_core::textedit::Extent::parse(str_param(p, "extent").unwrap_or("all"))?;
    let count = sim_core::textedit::select_count(opt_u64(p, "count"))?;
    refuse_stock_keys("select", p)?;
    Ok((extent, count))
}

/// The HID usage `key` presses: `usage` (16 bits within a page), or the one key an Android
/// keycode name (`ENTER`, `KEYCODE_A`) stands for on a keyboard, so a key name works on both
/// platforms. A number, a combination and a key without a keyboard usage stay Android's.
pub fn key_usage(p: &Value) -> Result<u32, String> {
    let name = match p.get("android_keycode") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.contains('+') && !name.trim().chars().all(|c| c.is_ascii_digit()) => Some(name),
        Some(_) => {
            return Err("`android_keycode` is Android only; on iOS press a key by HID `usage`, or by a key name such as ENTER".into());
        }
    };
    if let Some(name) = name {
        if p.get("usage").is_some_and(|v| !v.is_null()) {
            return Err("give `usage` (a HID usage) or a key name, not both".into());
        }
        refuse_android_key_params(p)?;
        let code = sim_core::keys::keycode(name)?;
        return sim_core::keys::hid_usage(code)
            .ok_or_else(|| format!("`{name}` has no key on an iOS keyboard (`button` presses the device's own buttons)"));
    }
    refuse_android_key_params(p)?;
    sim_core::input_check::hid_usage(opt_u64(p, "usage").ok_or("missing number parameter `usage`")?)
}

/// `key` on iOS presses a HID `usage` once: `modifiers`, `long_press` and `hold_ms` belong to
/// Android's `android_keycode`, so they are an error here, not silently ignored.
pub fn refuse_android_key_params(p: &Value) -> Result<(), String> {
    for name in ["modifiers", "long_press", "hold_ms"] {
        if p.get(name).is_some_and(|v| !v.is_null()) {
            return Err(format!("`{name}` is Android only (with `android_keycode`); on iOS `key` presses a HID `usage` once"));
        }
    }
    Ok(())
}

/// Why `method` (`type`, `select`) has no stock path on iOS: simctl sends no key input.
pub fn no_stock_keys(method: &str) -> String {
    crate::observe::coded(
        crate::observe::code::UNSUPPORTED,
        format!("`{method}` has no stock path on iOS: simctl sends no key input; use backend native or auto"),
    )
}

/// `backend: stock` on a key method with no stock path answers `unsupported` before anything runs.
pub fn refuse_stock_keys(method: &str, p: &Value) -> Result<(), String> {
    if str_param(p, "backend") == Some("stock") { Err(no_stock_keys(method)) } else { Ok(()) }
}

/// The name `clone` gives the copy.
pub fn clone_name(p: &Value) -> Result<&str, String> {
    need_str(p, "name")
}

/// What `write` writes: `text`, else the bytes of `base64`.
pub fn file_bytes(p: &Value) -> Result<Vec<u8>, String> {
    use base64::Engine;
    match (str_param(p, "text"), str_param(p, "base64")) {
        (Some(t), _) => Ok(t.as_bytes().to_vec()),
        (None, Some(b)) => base64::engine::general_purpose::STANDARD.decode(b).map_err(|e| e.to_string()),
        (None, None) => Err("give `text` or `base64`".into()),
    }
}

/// iOS `write`'s bytes and the path they go to.
pub fn write_request(p: &Value) -> Result<(Vec<u8>, &str), String> {
    let bytes = file_bytes(p)?;
    Ok((bytes, need_str(p, "path")?))
}

/// `location`'s latitude and longitude, in range, or `None` for `clear: true` (iOS and Android).
pub fn location_request(p: &Value) -> Result<Option<(f64, f64)>, String> {
    if opt_bool(p, "clear")? == Some(true) {
        let alone = ["latitude", "longitude"].iter().all(|k| p.get(k).is_none_or(Value::is_null));
        return if alone { Ok(None) } else { Err("give `clear: true` alone, or a `latitude` and `longitude`".into()) };
    }
    if p.get("latitude").is_none_or(Value::is_null) {
        return Err("give `latitude` and its longitude, or `clear`".into());
    }
    if p.get("longitude").is_none_or(Value::is_null) {
        return Err("a `latitude` needs its `longitude`".into());
    }
    let (latitude, longitude) = (need_f64(p, "latitude")?, need_f64(p, "longitude")?);
    sim_core::input_check::location(latitude, longitude)?;
    Ok(Some((latitude, longitude)))
}

/// iOS `push`'s payload and app.
pub fn push_request(p: &Value) -> Result<(&Value, &str), String> {
    let payload = p.get("payload").ok_or("missing parameter `payload`")?;
    Ok((payload, need_str(p, "bundle_id")?))
}

/// iOS `notification_post`'s push (#2471): the payload with the title and text, and the app it goes
/// to. No host tool posts an app's local notification, so what only Android's post has is refused.
pub fn post_request(p: &Value) -> Result<(Value, &str), String> {
    use sim_core::error_detail::coded;
    if let Some(key) = ["tag", "picture", "channel", "importance", "actions"].into_iter().find(|k| p.get(k).is_some_and(|v| !v.is_null())) {
        return Err(coded(
            "unsupported",
            format!("`{key}` is Android's: on iOS the post is a push, whose looks the app decides (`push` sends a payload of your own)"),
        ));
    }
    let text = need_str(p, "text")?;
    let (_, title, text) = sim_core::notifications::post_args(None, str_param(p, "title"), text)?;
    let mut alert = json!({"body": text});
    if let Some(title) = title {
        alert["title"] = json!(title);
    }
    Ok((json!({"aps": {"alert": alert}}), need_str(p, "bundle_id")?))
}

/// iOS `content_size`'s category: the table's index for the size asked, `None` for a read.
pub fn content_size_request(p: &Value) -> Result<Option<i64>, String> {
    let Some(size) = p.get("size").filter(|v| !v.is_null()) else { return Ok(None) };
    let size = size.as_str().map_or_else(|| size.to_string(), str::to_owned);
    sim_core::debug::content_size(&size).map(Some).ok_or_else(|| sim_core::debug::unknown_content_size(&size))
}

/// iOS `ca_debug`'s option id and switch.
pub fn ca_debug_request(p: &Value) -> Result<(u32, bool), String> {
    let option = p.get("option").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).ok_or("missing parameter `option`")?;
    let id = sim_core::debug::ca_option(&option).ok_or_else(|| format!("unknown option `{option}`"))?;
    Ok((id, need_bool(p, "on")?))
}

/// iOS `exec`'s program, after the refusal of `root` (a simulator has no root to give).
pub fn exec_request(p: &Value) -> Result<&str, String> {
    sim_core::root_access::refuse_on_ios(opt_bool(p, "root")?.unwrap_or(false))?;
    need_str(p, "program")
}

/// What `status_bar` sets, on both platforms.
pub const STATUS_BAR_KEYS: [&str; 10] = [
    "time",
    "data_network",
    "wifi_mode",
    "wifi_bars",
    "cellular_mode",
    "cellular_bars",
    "operator",
    "battery_state",
    "battery_level",
    "hide_notifications",
];

/// Whether `status_bar` is asked what it shows (`read: true`), which goes with no value to set.
pub fn status_bar_read(p: &Value) -> Result<bool, String> {
    if opt_bool(p, "read")? != Some(true) {
        return Ok(false);
    }
    match STATUS_BAR_KEYS.iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null())) {
        Some(key) => Err(format!("`status_bar` with `read` sets nothing: leave out `{key}`, or `read`")),
        None => Ok(true),
    }
}

/// `status_bar {read}`'s answer on iOS: the overrides in place, by the parameters that set them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn status_bar_answer(v: &StatusBar) -> Value {
    use sim_core::debug;
    let mut out = serde_json::Map::new();
    let name = |table: &[(&str, u64)], i: u64| table.iter().find(|(_, n)| *n == i).map_or_else(|| json!(i), |(name, _)| json!(name));
    out.extend(v.time.as_ref().map(|t| ("time".to_owned(), json!(t))));
    out.extend(v.data_network.map(|n| ("data_network".to_owned(), name(debug::IOS_DATA_NETWORKS, n))));
    for (what, unit, table, held) in [
        ("wifi_mode", "wifi_bars", debug::IOS_RADIO_MODES, v.wifi),
        ("cellular_mode", "cellular_bars", debug::IOS_RADIO_MODES, v.cellular),
        ("battery_state", "battery_level", debug::IOS_BATTERY_STATES, v.battery),
    ] {
        if let Some((mode, level)) = held {
            out.insert(what.to_owned(), name(table, mode));
            out.insert(unit.to_owned(), json!(level));
        }
    }
    out.extend(v.operator.as_ref().map(|o| ("operator".to_owned(), json!(o))));
    json!({"overridden": !out.is_empty(), "overrides": out})
}

/// `status_bar`'s values: names found in their tables, bars and a level within their bounds, and a
/// time that reads as one. The service sets a radio's mode with its bars (and the operator), and a
/// battery's state with its level: a part not given keeps what `held` (the overrides in force) has,
/// else an active radio with full bars and a full battery off the charger (#4850).
pub fn status_bar_values(p: &Value, held: &StatusBar) -> Result<StatusBar, String> {
    use sim_core::debug;
    let pick = |key: &str, table: &[(&str, u64)]| -> Result<Option<u64>, String> {
        match str_param(p, key) {
            Some(name) => {
                let known = table.iter().find(|(n, _)| *n == debug::status_bar_name(name));
                known.map(|(_, i)| Some(*i)).ok_or_else(|| format!("unknown {key} `{name}`"))
            }
            None => Ok(None),
        }
    };
    let level = |key: &str, max: u64| -> Result<Option<u64>, String> {
        let given = p.get(key).is_some_and(|v| !v.is_null());
        sim_core::input_check::bounded(p, key, max, max).map(|n| given.then_some(n))
    };
    let pair = |mode: Option<u64>, level: Option<u64>, held: Option<(u64, u64)>, default: (u64, u64)| {
        let (m, l) = held.unwrap_or(default);
        (mode.is_some() || level.is_some()).then(|| (mode.unwrap_or(m), level.unwrap_or(l)))
    };
    let (wifi_bars, cellular_bars, battery_level) = (level("wifi_bars", 3)?, level("cellular_bars", 4)?, level("battery_level", 100)?);
    let time = str_param(p, "time");
    if let Some(time) = time {
        sim_core::input_check::status_time(time)?;
    }
    if p.get("hide_notifications").is_some_and(|v| !v.is_null()) {
        return Err(
            "`status_bar` takes `hide_notifications` for Android devices only (a simulator's status bar shows no notification icons)"
                .into(),
        );
    }
    let operator = str_param(p, "operator").map(str::to_owned);
    // Full bars are 3 for Wi-Fi and 4 for cellular, and a radio with no name given is "Carrier", as `simctl` has them.
    let (wifi_active, active) = ((3, 3), (3, 4));
    let cellular = pair(pick("cellular_mode", debug::IOS_RADIO_MODES)?, cellular_bars, held.cellular, active)
        .or_else(|| operator.as_ref().map(|_| held.cellular.unwrap_or(active)));
    // The service itself names a failed radio "No Service": not a name to keep for the next mode.
    let kept = || held.operator.clone().filter(|o| o != "No Service").unwrap_or_else(|| "Carrier".to_owned());
    Ok(StatusBar {
        time: time.map(str::to_owned),
        data_network: pick("data_network", debug::IOS_DATA_NETWORKS)?,
        wifi: pair(pick("wifi_mode", debug::IOS_RADIO_MODES)?, wifi_bars, held.wifi, wifi_active),
        operator: operator.or_else(|| cellular.map(|_| kept())),
        cellular,
        battery: pair(pick("battery_state", debug::IOS_BATTERY_STATES)?, battery_level, held.battery, (0, 100)),
    })
}

/// The app `uninstall`, `terminate` and `launch` name.
pub fn bundle_id(p: &Value) -> Result<&str, String> {
    need_str(p, "bundle_id")
}

/// What iOS `launch` reads from its parameters beyond the app. The handler (macOS) reads them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct LaunchRequest {
    pub restart: bool,
    pub shaped: bool,
    pub malloc_stack_logging: bool,
    pub ui_trace: bool,
    pub nav_reader: bool,
    pub wait_alive_ms: u64,
}

/// `launch`'s `restart`: true (the default) terminates a running instance and cold-starts the
/// app; false leaves a running app as it is.
pub fn launch_restart(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "restart")?.unwrap_or(true))
}

/// The reader is a library inserted at process start: a running app that `restart: false` leaves
/// alone never loads it, and there would be no report to name.
pub fn refuse_nav_reader_without_restart(nav_reader: bool, restart: bool) -> Result<(), String> {
    if nav_reader && !restart {
        return Err("`nav_reader` needs `restart` (true, the default): the reader is inserted when the app starts, and `restart: false` leaves a running app as it is, so no report would be written".into());
    }
    Ok(())
}

/// An intent's parameters are Android's: an iOS app starts with its bundle id and arguments.
/// `backend` is iOS's too (#2451).
pub fn refuse_intent_keys(p: &Value) -> Result<(), String> {
    if let Some(key) = sim_core::launch::INTENT_KEYS.iter().find(|k| **k != "backend" && p.get(**k).is_some_and(|v| !v.is_null())) {
        return Err(format!("`launch` takes `{key}` for Android devices only (an Android app starts from an intent: see `intent`)"));
    }
    Ok(())
}

/// The part of iOS `launch`'s request that needs no device, after the Android-only keys.
pub fn launch_flags(p: &Value) -> Result<LaunchRequest, String> {
    bundle_id(p)?;
    refuse_intent_keys(p)?;
    let shaped = p.get("shaped").and_then(Value::as_bool).unwrap_or(false);
    let malloc_stack_logging = opt_bool(p, "malloc_stack_logging")?.unwrap_or(false);
    let ui_trace = opt_bool(p, "ui_trace")?.unwrap_or(false);
    let nav_reader = opt_bool(p, "nav_reader")?.unwrap_or(false);
    let restart = launch_restart(p)?;
    refuse_nav_reader_without_restart(nav_reader, restart)?;
    let wait_alive_ms = sim_core::launch::wait_alive_ms(p)?;
    Ok(LaunchRequest { restart, shaped, malloc_stack_logging, ui_trace, nav_reader, wait_alive_ms })
}

/// How `open_url` reaches the app: `auto` (the default), or `app`, which approves the app's
/// domain first and so needs the app (`bundle_id`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Auto,
    App(&'a str),
}

impl Route<'_> {
    /// The `route` parameter's word for it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn name(self) -> &'static str {
        match self {
            Route::Auto => "auto",
            Route::App(_) => "app",
        }
    }
}

/// `open_url`'s `route` and the `bundle_id` it goes with. `browser` has no path on iOS yet.
pub fn open_url_route(p: &Value) -> Result<Route<'_>, String> {
    match str_param(p, "route").unwrap_or("auto") {
        "auto" => Ok(Route::Auto),
        "app" => Ok(Route::App(str_param(p, "bundle_id").ok_or("`route: \"app\"` needs `bundle_id`: the app the link is for")?)),
        "browser" => Err("`route: \"browser\"` has no path on iOS yet: MobileSafari ignores a URL it is launched with, and \
                          openURL routes an approved domain to its app (`app_links reset` drops simee's override)"
            .into()),
        other => Err(format!("unknown route `{other}` (auto, app)")),
    }
}
