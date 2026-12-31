//! `highlight` (#2525): shapes drawn over a device's frames on the host, on both platforms. The
//! method only keeps them, per device under `<state dir>/highlight/<device>.json` (private files)
//! with the moment they expire; the desktop, screenshots (opt-in), recordings and streams read
//! the file and draw them with `sim_core::highlight` over the frames they already have. The
//! device, its windows and its observe tree never change, and no device call happens.
//!
//! One path, simee's own host drawing: no stock tool draws over a device's frames, so
//! `backend: stock` answers `unsupported` and says what is missing.

use std::sync::Mutex;

use serde_json::{Value, json};
use sim_core::highlight::{self, MAX_SHAPES, Shape};
use sim_core::highlight_store::{Active, Store, now_ms};
use sim_core::platform::Platform;

use crate::observe::{code, coded};
use crate::params::{opt_bool, opt_u64, str_param};
use crate::session::Session;

pub const METHODS: &[&str] = &["highlight"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How long shapes stay when a call gives no `ttl_ms`.
pub const DEFAULT_TTL_MS: u64 = 5_000;
/// The longest `ttl_ms`: an hour.
pub const MAX_TTL_MS: u64 = 3_600_000;

/// Drops a deleted device's shapes.
pub fn forget(device: &str) {
    if let Ok(store) = store() {
        let _ = store.write(device, &Active::default());
    }
}

pub fn store() -> Result<Store, String> {
    crate::state_dir()
        .map(|d| Store::at(d.join("highlight")))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

/// `screenshot` with `highlights: true` (#2525): the device's live shapes drawn over the full-size
/// screenshot in device pixels, then the call's `path`, `scale`, `max_size`, `format`, `quality` and
/// `simulate` applied as for any screenshot. `shoot` takes the screenshot (a call with those
/// parameters left out, so it returns the full-size PNG inline). With no live shapes the plain
/// screenshot is returned as it is; either way the result says `highlights` drawn.
/// Whether a `screenshot` call asked for the highlights.
pub fn wanted(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "highlights")?.unwrap_or(false))
}

pub fn screenshot(
    s: &mut Session,
    p: &Value,
    shoot: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (_, device) = crate::table::resolve(s, p)?;
    let store = store()?;
    shot_with(&store, &device, now_ms(), p, |p| shoot(s, p))
}

pub fn shot_with(
    store: &Store,
    device: &str,
    now_ms: u64,
    p: &Value,
    shoot: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let shapes = store.read(device, now_ms)?.shapes;
    // The inner call never carries `highlights`: dispatch would hand it straight back here.
    let mut inner = p.clone();
    if let Value::Object(o) = &mut inner {
        o.remove("highlights");
    }
    let mut out = if shapes.is_empty() {
        shoot(&inner)?
    } else {
        let mut plain = inner;
        if let Value::Object(o) = &mut plain {
            for k in ["path", "scale", "max_size", "format", "quality", "simulate", "severity"] {
                o.remove(k);
            }
        }
        let shape = crate::params::shot_shape(p)?;
        let (mut shot, mut frame) = crate::params::shot_frame(|| shoot(&plain))?;
        let (width, height) = (frame.width, frame.height);
        let mut canvas = highlight::Canvas { width, height, pixels: &mut frame.rgba, order: highlight::Order::Rgba };
        highlight::draw(&mut canvas, &shapes, 1.0)?;
        let drawn = crate::params::shaped_result(&frame, &shape, p)?;
        // The drawn image goes in; what the call said about its path stays.
        if let (Value::Object(shot), Value::Object(drawn)) = (&mut shot, drawn) {
            shot.extend(drawn);
        }
        shot
    };
    out["highlights"] = json!(shapes.len());
    Ok(out)
}

/// What the platform's stock tool lacks (`backend: stock`'s answer).
fn no_stock_path(platform: Platform) -> String {
    let tool = match platform {
        Platform::Ios => "`simctl`",
        Platform::Android => "`adb`",
    };
    format!(
        "highlight has no stock path on {}: {tool} can't draw over a device's frames, and the stock tools show nothing of the host's \
         overlay; only simee's host drawing (the desktop, screenshots, recordings and streams) does",
        platform.as_str()
    )
}

pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (platform, device) = crate::table::resolve(s, p)?;
    let device = crate::methods::ios_state_id(s, platform, &device)?;
    let store = store()?;
    run(&store, platform, &device, p, now_ms())
}

/// One call against a store at `now_ms`; the dispatcher's body, apart from resolving the device.
///
/// With `shapes` it replaces what the device shows (`append: true` adds to it), every shape
/// ending `ttl_ms` from now; `clear: true` (or no shapes) removes them; with neither it reads.
pub fn run(store: &Store, platform: Platform, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    // One path (#2525): `backend: stock` is answered `unsupported` before anything is read or
    // kept; `auto` and `native` run it and say so (`backend_used`).
    if sim_core::backend::Requested::parse(str_param(p, "backend"))? == sim_core::backend::Requested::Stock {
        return Err(coded(code::UNSUPPORTED, no_stock_path(platform)));
    }
    let mut ctx = ();
    crate::backend::run(
        "highlight",
        platform,
        p,
        &mut ctx,
        |_| None,
        (|_| Ok(()), |_, ()| act(store, device, p, now_ms)),
        (|_| Err(no_stock_path(platform)), |_, ()| Err(no_stock_path(platform))),
    )
}

/// A call's switches: whether it clears, whether it adds to what shows, and how long shapes stay.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    clear: bool,
    append: bool,
    ttl_ms: u64,
}

pub fn options(p: &Value) -> Result<Options, String> {
    Ok(Options { clear: opt_bool(p, "clear")?.unwrap_or(false), append: opt_bool(p, "append")?.unwrap_or(false), ttl_ms: ttl_ms(p)? })
}

/// Held across a call's read and write, so two appends to a device in this process don't lose one.
static CALLS: Mutex<()> = Mutex::new(());

fn act(store: &Store, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    let _turn = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let Options { clear, append, ttl_ms: ttl } = options(p)?;
    let new: Option<Vec<Shape>> = match p.get("shapes").filter(|v| !v.is_null()) {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| format!("shapes: {e}"))?),
        None => None,
    };
    if clear && new.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err("`clear` removes the device's shapes: leave out `shapes`".to_owned());
    }
    let before = store.read(device, now_ms)?;
    // What the shapes were set with, for a read to say; a set or an append reports this call's.
    let mut shown_ttl = store.ttl_ms(device).filter(|_| !before.shapes.is_empty()).unwrap_or(DEFAULT_TTL_MS);
    let after = match new {
        // Nothing to change: read what shows.
        None if !clear => before,
        // `clear`, or an empty list.
        None => Active::default(),
        Some(shapes) => {
            let mut all = if append { before.shapes } else { Vec::new() };
            all.extend(shapes);
            highlight::check(&all)?;
            if all.len() > MAX_SHAPES {
                return Err(format!("at most {MAX_SHAPES} shapes, not {}", all.len()));
            }
            shown_ttl = ttl;
            Active { shapes: all, expires_at_ms: now_ms.saturating_add(ttl) }
        }
    };
    if p.get("shapes").is_some_and(|v| !v.is_null()) || clear {
        store.write_with_ttl(device, &after, Some(shown_ttl))?;
    }
    Ok(json!({
        "device": device,
        "count": after.shapes.len(),
        "shapes": after.shapes,
        "ttl_ms": shown_ttl,
        "expires_in_ms": after.expires_in_ms(now_ms),
    }))
}

/// `ttl_ms`: 1 to an hour, [`DEFAULT_TTL_MS`] when absent.
fn ttl_ms(p: &Value) -> Result<u64, String> {
    if p.get("ttl_ms").is_none_or(Value::is_null) {
        return Ok(DEFAULT_TTL_MS);
    }
    match opt_u64(p, "ttl_ms") {
        Some(t) if (1..=MAX_TTL_MS).contains(&t) => Ok(t),
        _ => Err(format!("ttl_ms must be a whole number of milliseconds from 1 to {MAX_TTL_MS}")),
    }
}
