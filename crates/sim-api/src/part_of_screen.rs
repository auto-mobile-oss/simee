//! Reading part of the screen (#4778): `screenshot`'s `crop` (a rectangle or one element, with
//! `padding`) and `observe`'s `scope` (one subtree, one region, an outline), AutoMobile's
//! `snapshotOf`, `observe.crop` and `observe.scope`; and `observe`'s `suggest` (#4785). The picture's geometry is `sim_core::crop`, the
//! tree's cuts `sim_a11y::scope`; here the parameters are read and the element is looked up.

use std::time::Instant;

use serde_json::{Map, Value, json};
use sim_a11y::Bounds;
use sim_a11y::scope::{self, Focus, Region, Scope};
use sim_core::crop::{self, MAX_PADDING};
use sim_core::selector::suggest;

use crate::Session;
use crate::by_selector::{self, Goal, Io, Live, Target};
use crate::params::str_param;

const RECT: &str = "{x, y, width, height}";

fn given<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

/// `v` as a rectangle when it names one (it has a `width` or an `x`), else `None`: a selector.
fn rect(key: &str, v: &Value) -> Result<Option<Bounds>, String> {
    let map = v.as_object().ok_or_else(|| format!("`{key}` is {RECT} or a selector such as {{\"text\": \"Settings\"}}, not {v}"))?;
    if !["x", "y", "width", "height"].iter().any(|k| map.contains_key(*k)) {
        return Ok(None);
    }
    if let Some(odd) = map.keys().find(|k| !["x", "y", "width", "height"].contains(&k.as_str())) {
        return Err(format!("`{key}` is {RECT} or a selector, not both: it has `{odd}` too"));
    }
    let b: Bounds = serde_json::from_value(v.clone()).map_err(|e| format!("`{key}` is {RECT} in whole pixels: {e}"))?;
    if b.width <= 0 || b.height <= 0 {
        return Err(format!("`{key}` is {}x{}: give a `width` and `height` over 0", b.width, b.height));
    }
    Ok(Some(b))
}

#[derive(Debug)]
enum Part {
    Rect(Bounds),
    Element(Box<Target>),
}

/// What a `screenshot` call cuts out.
#[derive(Debug)]
pub(crate) struct Crop {
    part: Part,
    padding: i32,
}

impl Crop {
    /// `crop` and `padding`, or `None` for the whole screen.
    pub(crate) fn of(p: &Value) -> Result<Option<Crop>, String> {
        let padding = given(p, "padding");
        let Some(v) = given(p, "crop") else {
            return if padding.is_some() { Err("`padding` widens a `crop`: give `crop` too".into()) } else { Ok(None) };
        };
        let padding = padding.map_or(Some(0), Value::as_i64).and_then(|n| i32::try_from(n).ok()).filter(|n| (0..=MAX_PADDING).contains(n));
        let padding = padding.ok_or_else(|| format!("`padding` is a whole number of pixels, 0 to {MAX_PADDING}"))?;
        let part = match rect("crop", v)? {
            Some(b) => Part::Rect(b),
            None if !matches!(str_param(p, "display"), None | Some("main")) => {
                return Err("an element is found on the device's main display: give `crop` as a rectangle for another `display`".into());
            }
            None => Part::Element(Box::new(Target::read("crop", v)?)),
        };
        Ok(Some(Crop { part, padding }))
    }
}

fn side(v: &Value, key: &str) -> i32 {
    v[key].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0)
}

/// How many of the screen's likeliest actions `observe`'s `suggest` asks for (#4785).
pub(crate) fn suggest_arg(p: &Value) -> Result<Option<usize>, String> {
    let Some(v) = given(p, "suggest") else { return Ok(None) };
    let n = v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| (1..=suggest::MAX).contains(n));
    n.map(Some).ok_or_else(|| format!("`suggest` is how many actions to answer, 1 to {}, not {v}", suggest::MAX))
}

/// The box of the element `target` names in `frame`, the display's size, and the element as other
/// answers describe it.
fn locate(frame: &Value, target: &Target) -> Result<(Bounds, (i32, i32), Value), String> {
    let typed = by_selector::parsed(frame)?;
    let found = by_selector::pick(&typed, &target.query, Goal::Inspect).map_err(|e| by_selector::lookup_error(&target.name, &e))?;
    let (x, y) = found.bounds.center();
    let screen = typed.displays.first().map(|d| (d.width, d.height)).ok_or("the screen's size couldn't be read")?;
    Ok((found.bounds, screen, by_selector::describe(&found, (x.into(), y.into()))))
}

/// `screenshot` with a `crop`: the element or the screen's size is read, then the whole screen is
/// shot by `shoot` and cut.
pub(crate) fn screenshot(
    s: &mut Session,
    p: &Value,
    crop: &Crop,
    route: fn(&mut Session, &str, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let shape = crate::params::shot_shape(p)?;
    let (platform, _) = crate::methods::resolve(s, p)?;
    let (part, screen, element) = match &crop.part {
        Part::Element(target) => {
            let mut io = Live { session: s, platform, params: p, route, started: Instant::now(), reads_only: false };
            let (b, screen, element) = locate(&io.observe()?, target)?;
            (b, screen, Some(element))
        }
        Part::Rect(b) => {
            let ask: Map<String, Value> =
                ["device", "platform", "set", "display"].iter().filter_map(|k| given(p, k).map(|v| ((*k).to_owned(), v.clone()))).collect();
            let screen = route(s, "screen", &ask.into())?;
            (*b, (side(&screen, "width"), side(&screen, "height")), None)
        }
    };
    let mut whole = p.clone();
    if let Value::Object(o) = &mut whole {
        for k in ["crop", "padding", "path", "scale", "max_size", "format", "quality", "simulate", "severity"] {
            o.remove(k);
        }
    }
    let shot = crate::params::inline_bytes(|| route(s, "screenshot", &whole))?;
    cut(shot, p, &shape, (part, crop.padding), screen, element)
}

/// The whole screen's answer `shot`, cut to `part` and shaped as the call asked.
fn cut(
    mut shot: Value,
    p: &Value,
    shape: &sim_core::screenshot::Shape,
    (part, padding): (Bounds, i32),
    screen: (i32, i32),
    element: Option<Value>,
) -> Result<Value, String> {
    let png = shot["png"].as_str().ok_or("the screenshot has no PNG to cut")?;
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).map_err(|e| e.to_string())?;
    let frame = sim_core::frame::decode_png(&png)?;
    let at = crop::cut(part, padding, screen, (frame.width, frame.height))?;
    let shaped = crate::params::shaped_result(&sim_core::visual_baseline::crop(&frame, at.pixels)?, shape, p)?;
    // The cut image replaces the whole one; what the call said about its path stays.
    if let (Value::Object(shot), Value::Object(shaped)) = (&mut shot, shaped) {
        shot.remove("png");
        shot.extend(shaped);
    }
    shot["crop"] = json!({
        "requested": at.requested, "shown": at.shown, "clipped": at.clipped(), "pixels": at.pixels,
        "screen": {"width": screen.0, "height": screen.1}, "scale": at.scale.0,
    });
    if let Some(element) = element {
        shot["crop"]["element"] = element;
    }
    Ok(shot)
}

#[derive(Debug)]
enum Focused {
    App,
    Element(Box<Target>),
}

/// What an `observe` call's `scope` keeps, before its element is found.
#[derive(Debug)]
pub(crate) struct ScopeArgs {
    focus: Option<Focused>,
    region: Option<Region>,
    overview: bool,
}

impl ScopeArgs {
    pub(crate) fn of(p: &Value) -> Result<Option<ScopeArgs>, String> {
        let Some(v) = given(p, "scope") else { return Ok(None) };
        let map = v.as_object().ok_or("`scope` is an object: {focus?, region?, overview?}")?;
        if let Some(odd) = map.keys().find(|k| !["focus", "region", "overview"].contains(&k.as_str())) {
            return Err(format!("`scope` has no `{odd}`: it takes `focus`, `region` and `overview`"));
        }
        let focus = match given(v, "focus") {
            None | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => Some(Focused::App),
            Some(selector) => Some(Focused::Element(Box::new(Target::read("scope.focus", selector)?))),
        };
        let region = match given(v, "region") {
            None | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => Some(Region::Content),
            Some(r) => Some(share(r)?.map_or_else(|| whole_rect(r), Ok)?),
        };
        let overview = match given(v, "overview") {
            None => false,
            Some(o) => o.as_bool().ok_or("`scope.overview` is true or false")?,
        };
        if focus.is_none() && region.is_none() && !overview {
            return Err("`scope` keeps everything: give `focus`, `region` or `overview`".into());
        }
        Ok(Some(ScopeArgs { focus, region, overview }))
    }

    /// Cuts `frame` to it.
    pub(crate) fn apply(&self, frame: &mut Value) -> Result<(), String> {
        let focus = match &self.focus {
            None => None,
            Some(Focused::App) => Some(Focus::App),
            Some(Focused::Element(target)) => {
                let typed = by_selector::parsed(frame)?;
                let found =
                    by_selector::pick(&typed, &target.query, Goal::Inspect).map_err(|e| by_selector::lookup_error(&target.name, &e))?;
                Some(Focus::Node { window: found.window, key: found.node.key.clone() })
            }
        };
        scope::apply(frame, &Scope { focus, region: self.region, overview: self.overview })
    }
}

/// `scope.region` as corners in shares of the screen, or `None` when it isn't written so.
fn share(v: &Value) -> Result<Option<Region>, String> {
    const WHAT: &str = "`scope.region` is {x1, y1, x2, y2} as shares of the screen, 0 to 1, with x1 < x2 and y1 < y2";
    let corners = ["x1", "y1", "x2", "y2"];
    let Some(map) = v.as_object().filter(|m| corners.iter().any(|k| m.contains_key(*k))) else { return Ok(None) };
    let at = |k: &str| map.get(k).and_then(Value::as_f64).filter(|n| (0.0..=1.0).contains(n)).ok_or(WHAT);
    let (x1, y1, x2, y2) = (at("x1")?, at("y1")?, at("x2")?, at("y2")?);
    if map.len() != corners.len() || x1 >= x2 || y1 >= y2 { Err(WHAT.into()) } else { Ok(Some(Region::Share { x1, y1, x2, y2 })) }
}

fn whole_rect(v: &Value) -> Result<Region, String> {
    let why = || format!("`scope.region` is true (the content without the system's bars), {RECT}, or {{x1, y1, x2, y2}} from 0 to 1");
    if !v.is_object() {
        return Err(why());
    }
    rect("scope.region", v)?.map(Region::Rect).ok_or_else(why)
}

#[cfg(test)]
#[path = "part_of_screen_tests.rs"]
mod tests;
