//! `location`, `appearance`, `content_size`, `push`, `notification_post` (a push, #2471), `open_url`, `status_bar` and
//! `clear_status_bar` on iOS with two paths (#2451, #2428):
//!
//! - native: CoreSimulator in process.
//! - stock: `xcrun simctl location`, `ui appearance`, `ui content_size`, `push`,
//!   `openurl` and `status_bar`.
//!
//! Each of these changes the device, so `auto` runs stock only when native's check refuses: the
//! CoreSimulator in use no longer has the call ([`Device::offers`]). Nothing has run by then.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::debug::CONTENT_SIZES;
use sim_core::device::PrivacyState;
use sim_core::platform::Platform;
use sim_coresim::{Appearance, Device, SimCall};

use super::{Session, booted_with_simctl, simctl_for};
use crate::params::{err, need_str, str_param};
use crate::refuse_early::{
    STATUS_BAR_KEYS, content_size_request, location_request, open_url_route, post_request, push_request, status_bar_answer,
    status_bar_read, status_bar_values,
};
use sim_core::ios_status_bar::{self, StatusBar};

/// How long one `simctl` run may take.
const LIMIT: Duration = Duration::from_secs(30);

/// The device, once CoreSimulator is known to have `call`.
pub(super) fn native_check(s: &mut Session, p: &Value, call: SimCall) -> Result<Device, String> {
    let d = s.device(p)?;
    d.offers(call).map_err(err)?;
    Ok(d)
}

fn simctl(d: &Device, what: &str, args: &[Option<&str>]) -> Result<String, String> {
    simctl_within(d, what, args, LIMIT)
}

/// Runs `simctl <args>` on `d` for at most `limit`; the UDID goes where `args` has `None`. What it printed.
pub(super) fn simctl_within(d: &Device, what: &str, args: &[Option<&str>], limit: Duration) -> Result<String, String> {
    let out = run(d, what, args, limit)?;
    if out.code != Some(0) {
        return Err(format!("simctl {what}: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// [`simctl_within`] for a `simctl spawn` of a program that says on stdout why it failed: what it
/// printed, whatever it exited with, unless it printed nothing.
pub(super) fn spawned(d: &Device, what: &str, args: &[Option<&str>], limit: Duration) -> Result<String, String> {
    let out = run(d, what, args, limit)?;
    if out.code != Some(0) && out.stdout.trim().is_empty() {
        return Err(format!("simctl {what}: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

fn run(d: &Device, what: &str, args: &[Option<&str>], limit: Duration) -> Result<crate::memtools::Output, String> {
    let udid = d.udid();
    let mut cmd = simctl_for(d);
    cmd.args(args.iter().map(|a| a.unwrap_or(&udid)));
    crate::memtools::run_command(cmd, &format!("simctl {what}"), limit)
}

/// `location` on iOS by the path `backend` asks for.
pub(super) fn location(s: &mut Session, p: &Value) -> Result<Value, String> {
    let at = location_request(p)?;
    let call = if at.is_some() { SimCall::Location } else { SimCall::ClearLocation };
    crate::backend::run(
        "location",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, call),
            |_: &mut Session, d: Device| {
                match at {
                    Some((latitude, longitude)) => d.set_location(latitude, longitude),
                    None => d.clear_location(),
                }
                .map(|()| Value::Null)
                .map_err(err)
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| {
                let place = at.map(location_arg);
                let args = match &place {
                    Some(place) => vec![Some("location"), None, Some("set"), Some(place)],
                    None => vec![Some("location"), None, Some("clear")],
                };
                simctl(&d, "location", &args).map(|_| Value::Null)
            },
        ),
    )
}

/// A place as `simctl location set` takes it: `.` for the decimals whatever the host's locale is.
fn location_arg((latitude, longitude): (f64, f64)) -> String {
    format!("{latitude},{longitude}")
}

/// `appearance` on iOS by the path `backend` asks for; without a mode it reads the one in force.
pub(super) fn appearance(s: &mut Session, p: &Value) -> Result<Value, String> {
    let mode = match str_param(p, "mode") {
        None => None,
        Some("light") => Some(("light", Appearance::Light)),
        Some("dark") => Some(("dark", Appearance::Dark)),
        Some(other) => return Err(format!("unknown mode `{other}` (light or dark)")),
    };
    // The set the device is read in: only the read's `defaults` needs it.
    let set = s.set()?;
    crate::backend::run(
        "appearance",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| if mode.is_some() { native_check(s, p, SimCall::Appearance) } else { s.device(p) },
            |_: &mut Session, d: Device| match mode {
                Some((_, style)) => d.set_appearance(style).map(|()| Value::Null).map_err(err),
                None => Ok(json!({"mode": super::appearance_of(set.as_deref(), &d)?})),
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| match mode {
                Some((name, _)) => simctl(&d, "ui appearance", &[Some("ui"), None, Some("appearance"), Some(name)]).map(|_| Value::Null),
                None => {
                    let out = simctl(&d, "ui appearance", &[Some("ui"), None, Some("appearance")])?;
                    Ok(json!({"mode": style_name(&out)?}))
                }
            },
        ),
    )
}

/// The mode `simctl ui appearance` printed; its `unsupported` and `unknown` are errors.
fn style_name(out: &str) -> Result<&'static str, String> {
    match out.trim() {
        "light" => Ok("light"),
        "dark" => Ok("dark"),
        other => Err(format!("simctl ui appearance: the device's appearance is `{other}`")),
    }
}

/// `content_size` on iOS by the path `backend` asks for; without a size it reads the one in force.
pub(super) fn content_size(s: &mut Session, p: &Value) -> Result<Value, String> {
    let asked = content_size_request(p)?;
    let name = |i: i64| usize::try_from(i).ok().and_then(|i| CONTENT_SIZES.get(i)).copied();
    let call = if asked.is_some() { SimCall::ContentSize } else { SimCall::ReadContentSize };
    crate::backend::run(
        "content_size",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, call),
            |_: &mut Session, d: Device| {
                let category = match asked {
                    Some(category) => d.set_content_size(category).map(|()| Some(category)),
                    None => d.content_size(),
                };
                Ok(json!({"size": category.map_err(err)?.and_then(name)}))
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| {
                let ui = [Some("ui"), None, Some("content_size")];
                let size = match asked.and_then(name) {
                    Some(size) => {
                        simctl(&d, "ui content_size", &[ui[0], ui[1], ui[2], Some(size)])?;
                        Some(size)
                    }
                    None => size_name(&simctl(&d, "ui content_size", &ui)?)?,
                };
                Ok(json!({"size": size}))
            },
        ),
    )
}

/// The size `simctl ui content_size` printed; `None` for its `unknown` and `unsupported`. It prints
/// two of the names it takes in another case (Xcode 27.2: `Small` and `extra-Small`).
fn size_name(out: &str) -> Result<Option<&'static str>, String> {
    let out = out.trim();
    match CONTENT_SIZES.iter().find(|s| s.eq_ignore_ascii_case(out)) {
        Some(size) => Ok(Some(size)),
        None if matches!(out, "unknown" | "unsupported") => Ok(None),
        None => Err(format!("simctl ui content_size: `{out}` isn't a size simee knows")),
    }
}

/// `push` on iOS by the path `backend` asks for.
pub(super) fn push(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (payload, bundle) = push_request(p)?;
    let payload = payload.to_string();
    crate::backend::run(
        "push",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Push),
            |_: &mut Session, d: Device| push_native(&d, bundle, &payload).map(|()| Value::Null),
        ),
        (|s: &mut Session| booted_with_simctl(s, p), |_: &mut Session, d: Device| push_stock(&d, bundle, &payload).map(|()| Value::Null)),
    )
}

fn push_failed(d: &Device, bundle: &str, e: &str) -> String {
    sim_ios_guest::ios_error_text::push_failed(bundle, e, || super::is_installed(d, bundle))
}

fn push_native(d: &Device, bundle: &str, payload: &str) -> Result<(), String> {
    d.push(bundle, payload).map_err(|e| push_failed(d, bundle, &err(e)))
}

/// A simulated push to an app of a prototype's own that no connection reaches (#4093). iOS drops a push to an app
/// that may not show notifications without a word, so that is an error here.
pub(super) fn push_prototype(d: &Device, bundle: &str, payload: &Value) -> Result<(), String> {
    push_native(d, bundle, &payload.to_string())?;
    match super::privacy::notification_authorization(std::path::Path::new(&d.data_path()), bundle) {
        Ok(a) if matches!(a.state, PrivacyState::Denied | PrivacyState::NotDetermined) => Err(format!(
            "{bundle} may not show notifications ({}), so iOS shows no push: allow them with `privacy` {{action: grant, service: notifications}}",
            a.state.as_str()
        )),
        // What can't be read is no reason to call a sent push failed.
        _ => Ok(()),
    }
}

fn push_stock(d: &Device, bundle: &str, payload: &str) -> Result<(), String> {
    // simctl reads a payload from a file or its stdin; the file goes with `dir`.
    let dir = sim_core::scratch::Scratch::new("simee-push");
    let file = dir.join("payload.json");
    std::fs::write(&file, payload).map_err(|e| format!("{}: {e}", file.display()))?;
    let file = file.display().to_string();
    simctl(d, "push", &[Some("push"), None, Some(bundle), Some(&file)]).map(drop).map_err(|e| push_failed(d, bundle, &e))
}

/// `notification_post` on iOS (#2471): a push with the title and text, by `push`'s two paths. The
/// answer says it is one, since no host tool posts an app's local notification.
pub(super) fn notification_post(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (payload, bundle) = post_request(p)?;
    let payload = payload.to_string();
    let sent = json!({"via": "push", "bundle_id": bundle,
        "note": "delivered as a push, not a local notification: the app must be allowed to show notifications, and in front it decides whether to show it"});
    crate::backend::run(
        "notification_post",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Push),
            |_: &mut Session, d: Device| push_native(&d, bundle, &payload).map(|()| sent.clone()),
        ),
        (|s: &mut Session| booted_with_simctl(s, p), |_: &mut Session, d: Device| push_stock(&d, bundle, &payload).map(|()| sent.clone())),
    )
}

/// `open_url` on iOS by the path `backend` asks for: the same route and the same wait on both.
pub(super) fn open_url(s: &mut Session, p: &Value) -> Result<Value, String> {
    need_str(p, "url")?;
    open_url_route(p)?;
    crate::backend::run(
        "open_url",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::OpenUrl),
            |s: &mut Session, d: Device| super::open_url(s, &d, p, |d, url| d.open_url(url).map_err(err)),
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |s: &mut Session, d: Device| {
                super::open_url(s, &d, p, |d, url| simctl(d, "openurl", &[Some("openurl"), None, Some(url)]).map(drop))
            },
        ),
    )
}

/// The overrides in place, as `simctl status_bar list` says them.
fn listed(d: &Device) -> Result<StatusBar, String> {
    ios_status_bar::parse_list(&simctl(d, "status_bar list", &[Some("status_bar"), None, Some("list")])?)
}

/// `status_bar` on iOS by the path `backend` asks for. A set reads the overrides in place first: a
/// value whose other half isn't given keeps the half it has.
pub(super) fn status_bar(s: &mut Session, p: &Value) -> Result<Value, String> {
    let read = status_bar_read(p)?;
    // Refused before a device is touched; what is held only fills in the halves.
    status_bar_values(p, &StatusBar::default())?;
    crate::backend::run(
        "status_bar",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| {
                let d = native_check(s, p, SimCall::ReadStatusBar)?;
                if !read {
                    d.offers(SimCall::StatusBar).map_err(err)?;
                }
                Ok(d)
            },
            |_: &mut Session, d: Device| {
                let held = d.status_bar().map_err(err)?;
                if read {
                    return Ok(status_bar_answer(&held));
                }
                d.override_status_bar(&status_bar_values(p, &held)?).map_err(err)?;
                Ok(super::applied_answer(p, &STATUS_BAR_KEYS))
            },
        ),
        (
            |s: &mut Session| {
                let d = booted_with_simctl(s, p)?;
                let held = listed(&d)?;
                let args = if read { Vec::new() } else { ios_status_bar::override_args(&status_bar_values(p, &held)?)? };
                Ok((d, held, args))
            },
            |_: &mut Session, (d, held, args): (Device, StatusBar, Vec<String>)| {
                if read {
                    return Ok(status_bar_answer(&held));
                }
                // simctl refuses an `override` with nothing to set; there is nothing to do.
                if !args.is_empty() {
                    let mut all = vec![Some("status_bar"), None, Some("override")];
                    all.extend(args.iter().map(|a| Some(a.as_str())));
                    simctl(&d, "status_bar override", &all)?;
                }
                Ok(super::applied_answer(p, &STATUS_BAR_KEYS))
            },
        ),
    )
}

/// `clear_status_bar` on iOS by the path `backend` asks for.
pub(super) fn clear_status_bar(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "clear_status_bar",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::ClearStatusBar),
            |_: &mut Session, d: Device| d.clear_status_bar().map(|()| Value::Null).map_err(err),
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| simctl(&d, "status_bar clear", &[Some("status_bar"), None, Some("clear")]).map(|_| Value::Null),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_written_with_points_and_no_exponent() {
        assert_eq!(location_arg((-33.8568, 151.2153)), "-33.8568,151.2153");
        assert_eq!(location_arg((0.0000001, -0.0)), "0.0000001,-0");
        assert_eq!(location_arg((90.0, 180.0)), "90,180");
    }

    #[test]
    fn what_simctl_prints_is_read_as_the_native_path_says_it() {
        assert_eq!((style_name("dark\n"), style_name("light\n")), (Ok("dark"), Ok("light")));
        assert!(style_name("unsupported\n").expect_err("no style").contains("`unsupported`"));
        assert_eq!(size_name("accessibility-large\n"), Ok(Some("accessibility-large")));
        assert_eq!((size_name("extra-Small\n"), size_name("Small\n")), (Ok(Some("extra-small")), Ok(Some("small"))));
        assert_eq!((size_name("unsupported\n"), size_name("unknown\n")), (Ok(None), Ok(None)));
        assert!(size_name("").is_err(), "nothing printed isn't a device without sizes");
    }
}
