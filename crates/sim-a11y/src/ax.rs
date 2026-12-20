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
    pub children: Vec<AxElement>,
}

/// The shared tree for `root`, with frames multiplied by `scale` (pixels per point), and the rows
/// scrolled out of a list marked `visible: false` ([`mark_clipped`]).
pub fn convert(root: &AxElement, scale: f64) -> A11yNode {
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

fn bounds(f: &AxFrame, scale: f64) -> Option<Bounds> {
    if ![f.x, f.y, f.width, f.height].iter().all(|v| v.is_finite()) {
        return None;
    }
    let px = |v: f64| (v * scale).round() as i32;
    Some(Bounds::from_corners(px(f.x), px(f.y), px(f.x + f.width), px(f.y + f.height)))
}

fn checked(value: &str) -> Option<bool> {
    match value {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

fn node(e: &AxElement, scale: f64) -> A11yNode {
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
