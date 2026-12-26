//! Part of an observe frame (#4778): one subtree or the app in front (`focus`), what touches a
//! rectangle (`region`), and the containers and controls alone (`overview`), AutoMobile's
//! `observe.scope` and its order. It works on the frame's JSON, so what it keeps is as it was read:
//! the node keys still name the nodes `act` and `watch` know.

use serde_json::{Map, Value, json};

use crate::Bounds;

/// What to keep. An empty one keeps everything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    pub focus: Option<Focus>,
    pub region: Option<Region>,
    pub overview: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Focus {
    /// The windows of the app in front: no status bar, keyboard or system window.
    App,
    /// One node and what is below it.
    Node { window: i64, key: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Region {
    /// The main display without its system bars or safe-area insets.
    Content,
    /// Corners as shares of the main display, 0 to 1.
    Share { x1: f64, y1: f64, x2: f64, y2: f64 },
    /// In the frame's pixels.
    Rect(Bounds),
}

/// What a node keeps in an overview.
const OUTLINE: &[&str] = &["key", "id", "role", "label", "identifier", "bounds", "actions"];

fn bounds(v: &Value) -> Option<Bounds> {
    serde_json::from_value(v.clone()).ok()
}

fn touches(a: &Bounds, b: &Bounds) -> bool {
    a.x < b.x.saturating_add(b.width)
        && b.x < a.x.saturating_add(a.width.max(1))
        && a.y < b.y.saturating_add(b.height)
        && b.y < a.y.saturating_add(a.height.max(1))
}

fn count(node: &Value) -> u64 {
    1 + children(node).map(count).sum::<u64>()
}

fn children(node: &Value) -> impl Iterator<Item = &Value> {
    node["children"].as_array().into_iter().flatten()
}

fn nodes(frame: &Value) -> u64 {
    frame["windows"].as_array().into_iter().flatten().filter(|w| w["root"].is_object()).map(|w| count(&w["root"])).sum()
}

/// Cuts `frame` to `scope` and adds `scope` to it: which parts applied, the nodes before and after,
/// and the rectangle in pixels.
pub fn apply(frame: &mut Value, scope: &Scope) -> Result<(), String> {
    let before = nodes(frame);
    let mut applied = Vec::new();
    let mut said = Map::new();
    if let Some(focus) = &scope.focus {
        match focus {
            Focus::App => {
                let app = app_in_front(frame).ok_or("`scope.focus`: no app is in front")?;
                windows(frame)
                    .retain(|w| w["app"] == app.as_str() && !matches!(w["kind"].as_str(), Some("system" | "status_bar" | "keyboard")));
                said.insert("app".into(), app.into());
            }
            Focus::Node { window, key } => {
                windows(frame).retain(|w| w["id"] == *window);
                let w = windows(frame).first_mut().ok_or("the element's window has gone")?;
                w["root"] = take(&mut w["root"], key).ok_or("the element has gone")?;
            }
        }
        applied.push("focus");
    }
    if let Some(region) = &scope.region {
        let (display, rect) = pixels(frame, region)?;
        windows(frame).retain_mut(|w| {
            if w["display"] != display {
                return false;
            }
            if w["root"].is_object() { cut(&mut w["root"], &rect) } else { bounds(&w["bounds"]).is_some_and(|b| touches(&b, &rect)) }
        });
        said.insert("region".into(), json!(rect));
        applied.push("region");
    }
    if scope.overview {
        for w in windows(frame) {
            if w["root"].is_object() && outline(&mut w["root"]).0 {
                w["root"] = Value::Null;
            }
        }
        applied.push("overview");
    }
    // A hidden region is of a window: it goes with it.
    let left: Vec<Value> = windows(frame).iter().map(|w| w["id"].clone()).collect();
    if let Some(regions) = frame.get_mut("hidden_regions").and_then(Value::as_array_mut) {
        regions.retain(|r| left.contains(&r["window"]));
        if regions.is_empty()
            && let Some(members) = frame.as_object_mut()
        {
            members.remove("hidden_regions");
        }
    }
    said.insert("applied".into(), json!(applied));
    said.insert("nodes_before".into(), before.into());
    said.insert("nodes_after".into(), nodes(frame).into());
    frame["scope"] = said.into();
    Ok(())
}

fn windows(frame: &mut Value) -> &mut Vec<Value> {
    if !frame["windows"].is_array() {
        frame["windows"] = json!([]);
    }
    frame["windows"].as_array_mut().expect("an array")
}

/// The app in front: the frame's own pick, else the focused or topmost app window's.
fn app_in_front(frame: &Value) -> Option<String> {
    let apps = || frame["windows"].as_array().into_iter().flatten().filter(|w| w["kind"] == "app" && w["app"].is_string());
    let window = || apps().find(|w| w["focused"] == true).or_else(|| apps().next()).map(|w| &w["app"]);
    frame["primary_window"]["app"].as_str().or_else(|| window()?.as_str()).map(str::to_owned)
}

/// The node `key` names, taken out of `node`'s tree.
fn take(node: &mut Value, key: &str) -> Option<Value> {
    if node["key"] == key {
        return Some(node.take());
    }
    node["children"].as_array_mut()?.iter_mut().find_map(|c| take(c, key))
}

/// The main display's id and `region` on it, clipped.
fn pixels(frame: &Value, region: &Region) -> Result<(Value, Bounds), String> {
    let d = frame["displays"].get(0).ok_or("`scope.region`: the screen's size couldn't be read")?;
    let side = |key: &str| d[key].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
    let (w, h) = (side("width"), side("height"));
    let r = match *region {
        Region::Rect(r) => r,
        Region::Share { x1, y1, x2, y2 } => {
            let at = |share: f64, side: i32| share * f64::from(side);
            Bounds::from_corners(at(x1, w).floor() as i32, at(y1, h).floor() as i32, at(x2, w).ceil() as i32, at(y2, h).ceil() as i32)
        }
        Region::Content => {
            let insets = [&d["safe_area"]["insets"], &d["insets"]["system_bars"]["visible"]].into_iter().find(|i| i.is_object());
            let edge = |key: &str| insets.and_then(|i| i[key].as_i64()).and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
            Bounds::from_corners(edge("left"), edge("top"), w - edge("right"), h - edge("bottom"))
        }
    };
    let shown = Bounds::from_corners(
        r.x.clamp(0, w),
        r.y.clamp(0, h),
        r.x.saturating_add(r.width).clamp(0, w),
        r.y.saturating_add(r.height).clamp(0, h),
    );
    if shown.width == 0 || shown.height == 0 {
        return Err(format!("`scope.region` is outside the {w}x{h} screen"));
    }
    Ok((d["id"].clone(), shown))
}

/// Drops what is below `node` and off `rect`; whether the node itself stays: it touches the
/// rectangle, holds something that does, or has no box to judge it by.
fn cut(node: &mut Value, rect: &Bounds) -> bool {
    let mut holds = false;
    if let Some(c) = node["children"].as_array_mut() {
        c.retain_mut(|n| cut(n, rect));
        holds = !c.is_empty();
    }
    holds || bounds(&node["bounds"]).is_none_or(|b| touches(&b, rect))
}

/// Cuts `node`'s tree to containers and controls. Whether the node itself goes (nothing names it,
/// acts on it or is kept below it), and how many nodes went at and below it.
fn outline(node: &mut Value) -> (bool, u64) {
    let mut gone = 0;
    let mut holds = false;
    if let Some(c) = node["children"].as_array_mut() {
        c.retain_mut(|n| {
            let (goes, n) = outline(n);
            gone += n;
            !goes
        });
        holds = !c.is_empty();
    }
    let named = |key: &str| node[key].as_str().is_some_and(|s| !s.is_empty());
    let acts = node["actions"].as_array().is_some_and(|a| !a.is_empty());
    if !(holds || acts || named("identifier") || named("label")) {
        return (true, gone + 1);
    }
    if let Some(fields) = node.as_object_mut() {
        fields.retain(|k, v| (OUTLINE.contains(&k.as_str()) && !v.is_null()) || k == "children");
        if gone > 0 {
            fields.insert("omitted_descendants".into(), gone.into());
        }
    }
    (false, gone)
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;
