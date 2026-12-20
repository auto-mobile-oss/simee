//! An `XCUIApplication.debugDescription` dump as an accessibility tree.
//!
//! The runner answers with this text where axserver can't read the device (watchOS). Its
//! `Element subtree:` section has one line per element, indented by depth:
//!
//! ```text
//!  →Application, 0x1, pid: 7, label: 'ClockFace'
//!     Window, 0x2, {{0.0, 0.0}, {187.0, 223.0}}
//!       Button, 0x3, {{46.4, 195.8}, {94.2, 20.2}}, label: 'Edit'
//! ```
//!
//! A line is the XCUIElement type, an address, then optional `{{x, y}, {w, h}}` frame, `identifier:`,
//! `label:` and `value:` fields (quoted, or bare for a value: `value: Active`) and bare flags. A
//! quoted field ends at a quote followed by the end of the line, another keyed field or a flag, so
//! a label can hold an apostrophe, `, ` or a field name. A line with no frame takes its parent's;
//! the root takes the first Window's, which is the screen. Frames are in points: a box's left and
//! top round down and its right and bottom up, so the box covers the element.
//!
//! A line whose type is followed by anything but a comma, such as `Window (Main), …`, isn't a node
//! and is dropped with its fields, as the TypeScript reader this follows does.

use serde_json::json;

use super::ios_ax::{SECURE_AUTOMATION_TYPE, is_secure, mask_secure, password_flags};
use super::{A11yNode, Bounds, Role, finish};

const HEADER: &str = "Element subtree:";
/// Types that are tapped.
const TAPPABLE: [&str; 5] = ["Button", "Cell", "Link", "Switch", "Key"];

/// A frame in points: left, top, width, height.
type Frame = (f64, f64, f64, f64);

struct Line<'a> {
    depth: usize,
    kind: &'a str,
    frame: Option<Frame>,
    identifier: Option<String>,
    label: Option<String>,
    value: Option<String>,
    placeholder: Option<String>,
}

/// The tree in `dump`: the subtree's first element as the root, the rest nested by indentation.
pub fn parse(dump: &str) -> Result<A11yNode, String> {
    let lines = subtree_lines(dump);
    let screen = lines
        .iter()
        .find(|l| l.kind == "Window" && l.frame.is_some())
        .and_then(|l| l.frame)
        .ok_or("the XCUI dump has no element subtree with a window frame: capture it again")?;
    // The first line is the root, so a frame-less one has nothing to inherit but the screen.
    let mut stack: Vec<(usize, A11yNode, Frame)> = Vec::new();
    for line in &lines {
        let parent_frame = stack.last().map_or(screen, |s| s.2);
        let frame = line.frame.unwrap_or(parent_frame);
        while stack.len() > 1 && stack.last().is_some_and(|s| s.0 >= line.depth) {
            attach(&mut stack);
        }
        stack.push((line.depth, node(line, frame), frame));
    }
    while stack.len() > 1 {
        attach(&mut stack);
    }
    let mut root = stack.pop().ok_or("the XCUI dump has no elements")?.1;
    finish(&mut root, false);
    Ok(root)
}

fn attach(stack: &mut Vec<(usize, A11yNode, Frame)>) {
    if let Some((_, done, _)) = stack.pop()
        && let Some(parent) = stack.last_mut()
    {
        parent.1.children.push(done);
    }
}

fn node(line: &Line, frame: Frame) -> A11yNode {
    let mut n = A11yNode::new(role_for_type(line.kind));
    let secure = is_secure(None, 0, Some(line.kind));
    if secure {
        // A password never reaches the tree as text, whatever XCUI printed: the label is the app's, and
        // the value is `ios_ax`'s bullets (and none when empty or showing the placeholder).
        n.label = line.label.clone();
        n.value = mask_secure(line.value.as_deref(), line.placeholder.as_deref());
    } else {
        // A text's value is its text; XCUI prints no label for some of them.
        n.label = line.label.clone().or_else(|| line.value.clone());
        n.value = line.value.clone();
    }
    n.identifier = line.identifier.clone();
    n.bounds = Some(bounds(frame));
    if TAPPABLE.contains(&line.kind) {
        n.actions.push("click".into());
    }
    n.native.insert("type".into(), json!(line.kind));
    if secure {
        n.native.insert("flags".into(), password_flags());
        n.native.insert("automation_type".into(), json!(SECURE_AUTOMATION_TYPE));
    }
    n
}

fn bounds((x, y, w, h): Frame) -> Bounds {
    // `as` saturates, which is what a corrupt frame deserves.
    Bounds::from_corners(x.floor() as i32, y.floor() as i32, (x + w).ceil() as i32, (y + h).ceil() as i32)
}

/// The role an XCUIElement type stands for.
pub fn role_for_type(kind: &str) -> Role {
    match kind {
        "Application" => Role::Application,
        "Button" | "Key" | "PopUpButton" | "MenuButton" => Role::Button,
        "Cell" => Role::ListItem,
        "Link" => Role::Link,
        "Switch" | "Toggle" => Role::Switch,
        "CheckBox" => Role::Checkbox,
        "RadioButton" => Role::Radio,
        "Slider" => Role::Slider,
        "StaticText" => Role::Text,
        "Image" | "Icon" => Role::Image,
        "TextField" | "SecureTextField" | "SearchField" | "TextView" => Role::TextField,
        "Table" | "CollectionView" => Role::List,
        "ScrollView" => Role::ScrollView,
        "WebView" => Role::Web,
        "Tab" | "TabBar" => Role::Tab,
        "Window" | "Other" | "Alert" | "Sheet" | "Keyboard" | "NavigationBar" | "Toolbar" => Role::Group,
        _ => Role::Other,
    }
}

/// The node lines of the `Element subtree:` section, which ends at the next unindented line.
fn subtree_lines(dump: &str) -> Vec<Line<'_>> {
    let lines: Vec<&str> = dump.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim() == HEADER) else {
        return Vec::new();
    };
    lines[start + 1..].iter().take_while(|l| !l.starts_with(|c: char| !c.is_whitespace())).filter_map(|l| parse_line(l)).collect()
}

/// One subtree line; `None` when it isn't a node.
fn parse_line(line: &str) -> Option<Line<'_>> {
    let body = line.trim_start();
    let depth = line.chars().count() - body.chars().count();
    let body = body.strip_prefix('→').unwrap_or(body);
    let end = body.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(body.len());
    let (kind, fields) = body.split_at(end);
    if kind.is_empty() || !(fields.is_empty() || fields.starts_with(',')) {
        return None;
    }
    let mut out = Line { depth, kind, frame: read_frame(fields), identifier: None, label: None, value: None, placeholder: None };
    // A quoted field is cut out so a bare `value: ` is only looked for outside the quotes.
    let mut unquoted = fields.to_string();
    for key in ["identifier", "label", "value", "placeholderValue"] {
        let marker = format!(", {key}: '");
        let Some(at) = fields.find(&marker) else { continue };
        let from = at + marker.len();
        let Some(len) = quoted_len(&fields[from..]) else { continue };
        let text = fields[from..from + len].to_string();
        unquoted = unquoted.replacen(&fields[at..from + len + 1], "", 1);
        match key {
            "identifier" => out.identifier = Some(text),
            "label" => out.label = Some(text),
            "placeholderValue" => out.placeholder = Some(text),
            _ => out.value = Some(text),
        }
    }
    if out.value.is_none() {
        out.value = bare_value(&unquoted).map(str::to_string);
    }
    Some(out)
}

/// The length of a quoted field's text: up to the first quote that ends the line or is followed by
/// another field.
fn quoted_len(rest: &str) -> Option<usize> {
    rest.match_indices('\'').map(|(i, _)| i).find(|&i| field_starts(&rest[i + 1..]))
}

/// Whether `rest` is the end of the line, another keyed field or a bare flag.
fn field_starts(rest: &str) -> bool {
    let Some(next) = rest.strip_prefix(", ") else { return rest.is_empty() };
    ["identifier: ", "label: ", "value: ", "placeholderValue: "].iter().any(|k| next.starts_with(k))
        || ["Selected", "Disabled", "Focused"].iter().any(|f| next.strip_prefix(f).is_some_and(|t| t.is_empty() || t.starts_with(',')))
}

/// A `value: Active` outside quotes, which runs to the next field.
fn bare_value(fields: &str) -> Option<&str> {
    let from = fields.find(", value: ")? + ", value: ".len();
    let rest = &fields[from..];
    if rest.starts_with('\'') {
        return None;
    }
    // The first character is part of the value, whatever it is.
    let first = rest.chars().next()?.len_utf8();
    let len = (first..=rest.len()).find(|&i| rest.is_char_boundary(i) && field_starts(&rest[i..]))?;
    Some(&rest[..len])
}

/// The first `{{x, y}, {w, h}}` in `fields`.
fn read_frame(fields: &str) -> Option<Frame> {
    fields.match_indices("{{").find_map(|(i, _)| {
        let rest = &fields[i + 2..];
        let (head, tail) = rest.split_once("}, {")?;
        let (size, _) = tail.split_once("}}")?;
        let (x, y) = head.split_once(", ")?;
        let (w, h) = size.split_once(", ")?;
        Some((x.parse().ok()?, y.parse().ok()?, w.parse().ok()?, h.parse().ok()?))
    })
}

#[cfg(test)]
#[path = "xcui_debug_tests.rs"]
mod tests;
