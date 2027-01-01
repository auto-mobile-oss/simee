//! `scene_set`'s parameters as an [`Edit`]: what the API takes, and what a script's planned calls
//! ([`super::timeline`]) carry. One reading for the API, a take and a player.

use std::collections::BTreeMap;

use serde_json::Value;

use super::camera::{LENS_MAX_MM, LENS_MIN_MM, ZOOM_LIMIT};
use super::{Ease, Edit, Layout, StudioEdit, View, parse_focus};

fn text<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}

/// A true or false parameter: absent or null is `None`.
fn flag(p: &Value, key: &str) -> Result<Option<bool>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(format!("`{key}` must be true or false, not {other}")),
    }
}

/// A finite number parameter: absent or null is `None`.
pub fn num(p: &Value, key: &str) -> Result<Option<f32>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().filter(|n| n.is_finite()).map(|n| Some(n as f32)).ok_or_else(|| format!("`{key}` must be a number, not {v}")),
    }
}

/// A whole number parameter: absent or null is `None`.
fn whole(p: &Value, key: &str) -> Result<Option<i64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number, not {v}")),
    }
}

/// A number parameter within `lo..=hi`: refused past it, as the studio's are, never clamped silently.
fn num_in(p: &Value, key: &str, (lo, hi): (f32, f32)) -> Result<Option<f32>, String> {
    match num(p, key)? {
        Some(n) if !(lo..=hi).contains(&n) => Err(format!("`{key}` is a number from {lo} to {hi}, not {n}")),
        n => Ok(n),
    }
}

impl Edit {
    /// The edit `scene_set`'s parameters `p` ask for, or what is wrong with them. Its `device`,
    /// `members` and `positions` are the caller's to fill in: `p` names devices as a client does.
    pub fn from_params(p: &Value) -> Result<Edit, String> {
        let view = match text(p, "view") {
            None => None,
            Some(v) => Some(View::parse(v).ok_or_else(|| {
                let names: Vec<&str> = View::ALL.iter().map(|v| v.name()).collect();
                format!("unknown view `{v}`; the views are {}", names.join(", "))
            })?),
        };
        let duration_ms = match whole(p, "duration_ms")? {
            None => None,
            Some(d) => Some(u32::try_from(d).map_err(|_| "`duration_ms` must not be negative".to_owned())?),
        };
        Ok(Edit {
            reset: flag(p, "reset")?.unwrap_or(false),
            view,
            yaw: num(p, "yaw")?,
            pitch: num(p, "pitch")?,
            zoom: num_in(p, "zoom", (-ZOOM_LIMIT, ZOOM_LIMIT))?,
            pan_x: num(p, "pan_x")?,
            pan_y: num(p, "pan_y")?,
            one_to_one: num(p, "one_to_one")?,
            lens_mm: num_in(p, "lens_mm", (LENS_MIN_MM, LENS_MAX_MM))?,
            focus: parse_focus(text(p, "focus"), num(p, "focus_mm")?.map(f64::from))?,
            f_number: num(p, "f_number")?,
            device: None,
            members: None,
            layout: text(p, "layout").map(Layout::parse_or_explain).transpose()?,
            positions: BTreeMap::new(),
            flip: flag(p, "flip")?,
            spin: whole(p, "spin")?,
            hinge: num(p, "hinge")?,
            studio: match p.get("studio").filter(|v| !v.is_null()) {
                Some(v) => StudioEdit::parse(v)?,
                None => StudioEdit::default(),
            },
            duration_ms,
            ease: text(p, "ease").map(Ease::parse_or_explain).transpose()?,
        })
    }
}
