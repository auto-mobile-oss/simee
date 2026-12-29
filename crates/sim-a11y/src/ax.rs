//! An iOS simulator's accessibility tree, as the AccessibilityPlatformTranslation reader gives it.
//!
//! `sim-coresim` walks the `AXPMacPlatformElement` tree the translator builds from the device's
//! accessibility answers and fills one [`AxElement`] per element, in the device's own order and
//! in points. [`convert`] turns that into the shared model: roles by AX name, frames to `screen`
//! pixels, a switch's value into `checked`. Parsing here keeps the reader's FFI tiny and lets a
//! recorded tree (`testdata/a11y-ax-*.json`) stand in for a device.

use serde::Deserialize;
use serde_json::json;

use super::ios_ax::{SECURE_AUTOMATION_TYPE, is_secure, mask_secure, password_flags};
use super::{A11yNode, Bounds, Role, finish, mark_clipped};

/// An element's frame in points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
pub struct AxFrame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One element as the translator reports it. Every field but `role` may be absent.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AxElement {
    /// `AXButton`, `AXStaticText`, ...
    pub role: String,
    pub subrole: Option<String>,
    pub label: Option<String>,
    /// A string; a switch's is `0` or `1`.
    pub value: Option<String>,
    pub help: Option<String>,
    pub identifier: Option<String>,
    pub frame: Option<AxFrame>,
    pub enabled: Option<bool>,
    pub focused: Option<bool>,
    pub selected: Option<bool>,
    /// `AXPress`, `AXIncrement`, ...
    pub actions: Vec<String>,
    /// The translator's number for the element, the same in a tree and in a hit test's answer.
    pub object: Option<u64>,
    /// Nothing of the element is drawn where its frame says ([`mark_hidden`]).
    pub hidden: bool,
    pub children: Vec<AxElement>,
}

/// The most hit tests one [`mark_hidden`] makes (4 ms each on iOS 27.2); elements past it stay shown.
const MAX_HITS: usize = 400;
/// How many elements [`mark_hidden`] tries each turn of the screen with.
const TURN_SAMPLE: usize = 12;

/// Marks `hidden` the elements of `root` that aren't drawn where their frames say, by asking the
/// device what is there (#4264): SwiftUI lists every row of a scroll view, scrolled out of it or
/// not, and the translator names no scroll view to clip them against. `hit` answers the
/// [`AxElement::object`] of the element at a point of the portrait screen.
///
/// An element is shown when a hit in the middle or near an edge of its part on the screen answers
/// it, something inside it, or a container it is in (but the application), or when a child is
/// shown. Hit tests take the portrait screen's points while frames are the turned screen's, so each
/// turn that fits the root's shape is tried and the one that finds most elements is used; when none
/// finds any, nothing is known and nothing is marked.
pub fn mark_hidden(root: &mut AxElement, hit: &mut dyn FnMut(f64, f64) -> Option<u64>) {
    let Some(screen) = root.frame.filter(|f| f.width > 0.0 && f.height > 0.0) else { return };
    let (w, h) = (screen.width, screen.height);
    type Turn = fn(f64, f64, f64, f64) -> (f64, f64);
    let turns: [Turn; 2] =
        if w > h { [|x, y, _, h| (h - y, x), |x, y, w, _| (y, w - x)] } else { [|x, y, _, _| (x, y), |x, y, w, h| (w - x, h - y)] };
    let mut left = MAX_HITS;
    let mut best: Option<(usize, Turn)> = None;
    for turn in turns {
        let mut sample = Vec::new();
        leaves(root, screen, &mut sample);
        sample.truncate(TURN_SAMPLE);
        let found = sample
            .iter()
            .filter(|(object, (x, y))| {
                left = left.saturating_sub(1);
                let (x, y) = turn(*x, *y, w, h);
                hit(x, y) == Some(*object)
            })
            .count();
        if found > best.map_or(0, |(n, _)| n) {
            best = Some((found, turn));
        }
        // Most of the sample answering settles it: the other turn need not be asked.
        if found * 2 > sample.len() {
            break;
        }
    }
    let Some((_, turn)) = best else { return };
    let mut at = |x: f64, y: f64| {
        left = left.checked_sub(1)?;
        let (x, y) = turn(x, y, w, h);
        Some(hit(x, y))
    };
    for child in &mut root.children {
        mark(child, screen, &mut Vec::new(), &mut at);
    }
}

/// The elements with no children that are on the screen: each one's object and its middle there.
fn leaves(e: &AxElement, screen: AxFrame, out: &mut Vec<(u64, (f64, f64))>) {
    if e.children.is_empty()
        && let (Some(object), Some(f)) = (e.object, e.frame.and_then(|f| f.within(screen)))
    {
        out.push((object, (f.x + f.width / 2.0, f.y + f.height / 2.0)));
    }
    for c in &e.children {
        leaves(c, screen, out);
    }
}

/// [`mark_hidden`] for `e` and what is in it; `around` is the containers it is in. Whether it is
/// shown. `at` answers `None` once the hit tests are used up.
fn mark(e: &mut AxElement, screen: AxFrame, around: &mut Vec<u64>, at: &mut dyn FnMut(f64, f64) -> Option<Option<u64>>) -> bool {
    around.extend(e.object);
    let mut inside = false;
    for c in &mut e.children {
        inside |= mark(c, screen, around, at);
    }
    // `around` holds `e` itself and its containers.
    let shown = inside || is_drawn(e, screen, around, at);
    if e.object.is_some() {
        around.pop();
    }
    e.hidden = !shown;
    shown
}

fn is_drawn(e: &AxElement, screen: AxFrame, around: &[u64], at: &mut dyn FnMut(f64, f64) -> Option<Option<u64>>) -> bool {
    // No object to compare or no box to look in: nothing is known.
    let (Some(_), Some(frame)) = (e.object, e.frame.filter(|f| f.width > 0.0 && f.height > 0.0)) else { return true };
    let Some(f) = frame.within(screen) else { return false };
    let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
    let (dx, dy) = ((f.width / 2.0 - 1.0).max(0.0), (f.height / 2.0 - 1.0).max(0.0));
    [(cx, cy), (cx, cy - dy), (cx, cy + dy), (cx - dx, cy), (cx + dx, cy)].into_iter().any(|(x, y)| match at(x, y) {
        None => true,
        Some(None) => false,
        Some(Some(object)) => around.contains(&object) || e.holds(object),
    })
}

impl AxFrame {
    /// The part of the frame in `outer`; `None` when there is none.
    fn within(self, outer: AxFrame) -> Option<AxFrame> {
        let (x, y) = (self.x.max(outer.x), self.y.max(outer.y));
        let width = (self.x + self.width).min(outer.x + outer.width) - x;
        let height = (self.y + self.height).min(outer.y + outer.height) - y;
        (width > 0.0 && height > 0.0).then_some(AxFrame { x, y, width, height })
    }
}

impl AxElement {
    fn holds(&self, object: u64) -> bool {
        self.children.iter().any(|c| c.object == Some(object) || c.holds(object))
    }
}

/// The shared tree for `root`, with frames multiplied by `scale` (pixels per point), and the rows
/// scrolled out of a list marked `visible: false` ([`mark_hidden`], and [`mark_clipped`] where the
/// tree names the list).
pub fn convert(root: &AxElement, scale: f64) -> A11yNode {
    convert_by(root, (scale, scale))
}

/// [`convert`] with the pixels per point across and down, which differ a little under Display Zoom.
pub fn convert_by(root: &AxElement, scale: (f64, f64)) -> A11yNode {
    let mut node = node(root, scale);
    finish(&mut node, false);
    mark_clipped(&mut node);
    node
}

/// The role an AX role (and subrole) stands for.
pub fn role_for(role: &str, subrole: Option<&str>) -> Role {
    match role {
        "AXApplication" => Role::Application,
        "AXButton" | "AXPopUpButton" | "AXMenuButton" => Role::Button,
        "AXHeading" => Role::Heading,
        "AXStaticText" => Role::Text,
        "AXImage" => Role::Image,
        "AXTextField" | "AXTextArea" | "AXSecureTextField" | "AXSearchField" | "AXComboBox" => Role::TextField,
        // UIKit has no checkbox: a toggle the translator calls one is a UISwitch.
        "AXCheckBox" | "AXSwitch" | "AXToggle" => Role::Switch,
        "AXRadioButton" if subrole == Some("AXTabButton") => Role::Tab,
        "AXRadioButton" => Role::Radio,
        "AXTabButton" => Role::Tab,
        "AXSlider" | "AXIncrementor" | "AXValueIndicator" => Role::Slider,
        "AXLink" => Role::Link,
        "AXList" | "AXTable" | "AXOutline" | "AXCollection" => Role::List,
        "AXCell" | "AXRow" => Role::ListItem,
        "AXScrollArea" => Role::ScrollView,
        "AXWebArea" => Role::Web,
        "AXWindow" | "AXGroup" | "AXGenericElement" | "AXUnknown" | "AXTabGroup" | "AXToolbar" | "AXSplitGroup" | "AXLayoutArea" => {
            Role::Group
        }
        _ => Role::Other,
    }
}

/// `AXScrollDownByPage` as `scroll_down_by_page`; a custom action's name stays as the app wrote it.
pub fn action_name(raw: &str) -> String {
    let Some(rest) = raw.strip_prefix("AX") else {
        // Custom actions read `Name:Delete\nTarget:...\nSelector:...`.
        let first = raw.lines().next().unwrap_or(raw);
        return first.strip_prefix("Name:").unwrap_or(first).trim().to_string();
    };
    let mut out = String::new();
    for (i, c) in rest.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

fn text(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty() && *s != "(null)").map(str::to_string)
}

fn bounds(f: &AxFrame, (across, down): (f64, f64)) -> Option<Bounds> {
    if ![f.x, f.y, f.width, f.height].iter().all(|v| v.is_finite()) {
        return None;
    }
    let px = |v: f64, scale: f64| (v * scale).round() as i32;
    Some(Bounds::from_corners(px(f.x, across), px(f.y, down), px(f.x + f.width, across), px(f.y + f.height, down)))
}

fn checked(value: &str) -> Option<bool> {
    match value {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

fn node(e: &AxElement, scale: (f64, f64)) -> A11yNode {
    let role = role_for(&e.role, e.subrole.as_deref());
    let mut n = A11yNode::new(role);
    n.label = text(&e.label);
    n.hint = text(&e.help);
    n.identifier = text(&e.identifier);
    n.bounds = e.frame.as_ref().and_then(|f| bounds(f, scale));
    n.enabled = e.enabled;
    n.focused = e.focused;
    n.selected = e.selected;
    n.heading = Some(role == Role::Heading);
    n.visible = !e.hidden;
    n.actions = e.actions.iter().map(|a| action_name(a)).collect();
    // A secure field's value is bullets, as in `ios_ax`: the translator's text is never kept.
    let secure = is_secure(None, 0, Some(&e.role)) || e.subrole.as_deref().is_some_and(|s| is_secure(None, 0, Some(s)));
    let value = text(&e.value);
    let value = if secure { mask_secure(value.as_deref(), None) } else { value };
    if matches!(role, Role::Switch | Role::Checkbox | Role::Radio) {
        n.checked = value.as_deref().and_then(checked);
        if n.checked.is_none() {
            n.value = value.clone();
        }
    } else {
        n.value = value.clone();
    }
    if secure {
        n.native.insert("flags".into(), password_flags());
        n.native.insert("automation_type".into(), json!(SECURE_AUTOMATION_TYPE));
    }
    n.native.insert("ax_role".into(), json!(e.role));
    if let Some(sub) = &e.subrole {
        n.native.insert("ax_subrole".into(), json!(sub));
    }
    if let Some(raw) = value {
        n.native.insert("ax_value".into(), json!(raw));
    }
    n.children = e.children.iter().map(|c| node(c, scale)).collect();
    n
}
