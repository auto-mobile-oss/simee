//! The touch input node of an Android device and its axis ranges (#3577), read from `getevent -p`
//! and `dumpsys input`: scaling a raw touch value to pixels needs the node's `(min, max)` per axis.
//!
//! - [`parse_input_nodes`] reads `getevent -p` (hex codes) and `getevent -lp` (named codes), also
//!   when a capture holds both, including the first axis that real output prints on the
//!   `ABS (0003):` line. The touch node is the first to report `ABS_MT_POSITION_X` and `_Y`; a pen
//!   digitizer reports `ABS_X` and `ABS_Y` plus a pen tool key, which an accelerometer lacks.
//! - [`parse_input_devices`] reads the Input Devices section of `dumpsys input`: a device's
//!   `Enabled:` line and its touch mapper's mode. A foldable has a touch node per display and only
//!   the one for the current posture is live: `virtio_input_multi_touch_7` is `DISABLED` when open
//!   and `DIRECT` when closed.
//! - [`live_touch_node`] joins the two.

use std::collections::BTreeMap;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_PRESSURE: u16 = 0x18;
const ABS_DISTANCE: u16 = 0x19;
const ABS_TILT_X: u16 = 0x1a;
const ABS_TILT_Y: u16 = 0x1b;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_PRESSURE: u16 = 0x3a;
const ABS_MT_DISTANCE: u16 = 0x3b;

/// The `ABS_*` names `getevent -lp` prints, for the axes this module reads.
const NAMES: [(&str, u16); 10] = [
    ("ABS_X", ABS_X),
    ("ABS_Y", ABS_Y),
    ("ABS_PRESSURE", ABS_PRESSURE),
    ("ABS_DISTANCE", ABS_DISTANCE),
    ("ABS_TILT_X", ABS_TILT_X),
    ("ABS_TILT_Y", ABS_TILT_Y),
    ("ABS_MT_POSITION_X", ABS_MT_POSITION_X),
    ("ABS_MT_POSITION_Y", ABS_MT_POSITION_Y),
    ("ABS_MT_PRESSURE", ABS_MT_PRESSURE),
    ("ABS_MT_DISTANCE", ABS_MT_DISTANCE),
];

/// One absolute axis's range as `getevent -p` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Axis {
    pub min: i64,
    pub max: i64,
    pub resolution: Option<i64>,
}

/// What a node is: a multi-touch screen or a pen digitizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Touch,
    Pen,
}

/// A `/dev/input/eventN` node that reports positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputNode {
    pub path: String,
    pub name: String,
    pub kind: Kind,
    pub x: Axis,
    pub y: Axis,
    /// The pressure axis, when it has a range.
    pub pressure: Option<Axis>,
    /// The hover distance axis, when it has a range.
    pub distance: Option<Axis>,
    /// Both tilt axes, or neither.
    pub tilt: Option<(Axis, Axis)>,
}

/// The nodes `getevent -p` lists, classified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputNodes {
    /// The first multi-touch node.
    pub touch: Option<InputNode>,
    /// Nodes with single-touch `ABS_X`/`ABS_Y` and a pen tool, and no multi-touch position.
    pub pen: Vec<InputNode>,
}

struct Device {
    path: String,
    name: String,
    abs: BTreeMap<u16, Axis>,
    pen_tool: bool,
}

/// Classify the nodes in `getevent -p` or `-lp` output.
pub fn parse_input_nodes(output: &str) -> InputNodes {
    let nodes = parse_nodes(output);
    InputNodes {
        touch: nodes.iter().find(|n| n.kind == Kind::Touch).cloned(),
        pen: nodes.into_iter().filter(|n| n.kind == Kind::Pen).collect(),
    }
}

/// Every multi-touch node in `output`, in order. A capture holding `-p` then `-lp` lists a node
/// twice.
pub fn parse_touch_nodes(output: &str) -> Vec<InputNode> {
    let mut nodes = parse_nodes(output);
    nodes.retain(|n| n.kind == Kind::Touch);
    nodes
}

fn parse_nodes(output: &str) -> Vec<InputNode> {
    let mut nodes = Vec::new();
    for d in split_devices(output) {
        if let (Some(&x), Some(&y)) = (d.abs.get(&ABS_MT_POSITION_X), d.abs.get(&ABS_MT_POSITION_Y)) {
            nodes.push(node(&d, Kind::Touch, x, y, ABS_MT_PRESSURE, ABS_MT_DISTANCE));
        } else if let (Some(&x), Some(&y), true) = (d.abs.get(&ABS_X), d.abs.get(&ABS_Y), d.pen_tool) {
            nodes.push(node(&d, Kind::Pen, x, y, ABS_PRESSURE, ABS_DISTANCE));
        }
    }
    nodes
}

fn node(d: &Device, kind: Kind, x: Axis, y: Axis, pressure: u16, distance: u16) -> InputNode {
    let ranged = |code: u16| d.abs.get(&code).copied().filter(|a| a.max > a.min);
    InputNode {
        path: d.path.clone(),
        name: d.name.clone(),
        kind,
        x,
        y,
        pressure: ranged(pressure),
        distance: ranged(distance),
        tilt: d.abs.get(&ABS_TILT_X).copied().zip(d.abs.get(&ABS_TILT_Y).copied()),
    }
}

fn split_devices(output: &str) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    let mut in_key_block = false;
    for line in output.lines() {
        let line = line.trim_end();
        if let Some(path) = add_device(line) {
            devices.push(Device { path: path.to_string(), name: path.to_string(), abs: BTreeMap::new(), pen_tool: false });
            in_key_block = false;
            continue;
        }
        let Some(d) = devices.last_mut() else {
            continue;
        };
        if let Some(name) = line.trim_start().strip_prefix("name:").filter(|_| line.starts_with(char::is_whitespace))
            && let Some(name) = name.trim().strip_prefix('"').and_then(|n| n.strip_suffix('"'))
        {
            d.name = name.to_string();
            in_key_block = false;
            continue;
        }
        if let Some((code, axis)) = absinfo(line) {
            d.abs.insert(code, axis);
            in_key_block = false;
        } else if let Some((block, rest)) = block_header(line) {
            in_key_block = block == "KEY" || block == "EV_KEY";
            if in_key_block && has_pen_tool(rest) {
                d.pen_tool = true;
            }
        } else {
            // The KEY block's continuation lines hold only key codes or names.
            let codes_only = line.starts_with(char::is_whitespace)
                && !line.trim().is_empty()
                && line.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ');
            if in_key_block && codes_only && has_pen_tool(line) {
                d.pen_tool = true;
            } else if !codes_only {
                in_key_block = false;
            }
        }
    }
    devices
}

/// `add device 2: /dev/input/event3` -> the path.
fn add_device(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("add device ")?;
    let (n, path) = rest.split_once(':')?;
    let path = path.trim();
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && path.starts_with("/dev/input/event")).then_some(path)
}

/// `    KEY (0001): 0141  014b` -> (`KEY`, the text after the colon). Indented, a word, a
/// parenthesized 4-digit hex code, a colon.
fn block_header(line: &str) -> Option<(&str, &str)> {
    if !line.starts_with(char::is_whitespace) {
        return None;
    }
    let s = line.trim_start();
    let word_end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let word = &s[..word_end];
    let rest = s[word_end..].trim_start().strip_prefix('(')?;
    let (code, rest) = rest.split_once(')')?;
    let rest = rest.strip_prefix(':')?;
    (!word.is_empty() && is_hex4(code)).then_some((word, rest))
}

fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// BTN_TOOL_PEN is 0x140 and BTN_TOOL_RUBBER 0x141.
fn has_pen_tool(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| matches!(w, "BTN_TOOL_PEN" | "BTN_TOOL_RUBBER" | "0140" | "0141"))
}

/// One absinfo entry, with an optional leading `ABS (0003):` (real output prints the first axis
/// there), and a hex code or an `ABS_*` name, optionally followed by its code in parentheses:
///
/// ```text
///     ABS (0003): 0000  : value 0, min 0, max 32767, ...
///                 0035  : value 0, ...
///     ABS (0003): ABS_X                 : value 0, ...
///     ABS_MT_POSITION_X (0035): value 0, ...
/// ```
fn absinfo(line: &str) -> Option<(u16, Axis)> {
    let mut s = line.trim_start();
    if let Some(rest) = s.strip_prefix("ABS").filter(|r| r.starts_with(char::is_whitespace)) {
        s = rest.trim_start().strip_prefix("(0003):")?.trim_start();
    }
    let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let (token, mut rest) = (&s[..end], s[end..].trim_start());
    let code;
    if token.starts_with("ABS_") {
        if let Some(inner) = rest.strip_prefix('(') {
            let (hex, after) = inner.split_once(')')?;
            code = is_hex4(hex).then(|| u16::from_str_radix(hex, 16).ok()).flatten();
            rest = after.trim_start();
        } else {
            code = NAMES.iter().find(|(n, _)| *n == token).map(|&(_, c)| c);
        }
    } else if is_hex4(token) {
        code = u16::from_str_radix(token, 16).ok();
    } else {
        return None;
    }
    let fields = rest.strip_prefix(':')?;
    let mut min = None;
    let mut max = None;
    let mut resolution = None;
    let mut value = false;
    for part in fields.split(',') {
        let (key, val) = part.trim().split_once(char::is_whitespace)?;
        let val = val.trim().parse::<i64>().ok();
        match key {
            "value" => value = val.is_some(),
            "min" => min = val,
            "max" => max = val,
            "resolution" => resolution = val,
            _ => {}
        }
    }
    (value).then_some(())?;
    Some((code?, Axis { min: min?, max: max?, resolution }))
}

/// One device in `dumpsys input`'s Input Devices section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceState {
    pub name: String,
    /// The event hub's `Enabled:` line, when it printed one.
    pub enabled: Option<bool>,
    /// The touch mapper's mode (`DIRECT`, `DISABLED`, ...), when the input reader gave the device
    /// one.
    pub touch_mode: Option<String>,
    /// The device is in the input reader's list at all.
    pub in_reader: bool,
}

impl DeviceState {
    /// The node is delivering touches: the event hub has it enabled, and the reader's touch mapper
    /// isn't `DISABLED`. A device only the event hub lists has no touch mapper to ask.
    pub fn live(&self) -> bool {
        self.enabled != Some(false)
            && match &self.touch_mode {
                Some(mode) => mode != "DISABLED",
                None => !self.in_reader,
            }
    }
}

/// The devices in `dumpsys input`, by name, from its event hub (`Devices:`) and input reader
/// (`Input Reader State`) sections.
pub fn parse_input_devices(dumpsys: &str) -> Vec<DeviceState> {
    let mut states: Vec<DeviceState> = Vec::new();
    let mut hub = false;
    let mut reader = false;
    let mut current: Option<usize> = None;
    for line in dumpsys.lines() {
        let line = line.trim_end();
        if line.starts_with("Event Hub State") {
            (hub, reader, current) = (true, false, None);
        } else if line.starts_with("Input Reader State") {
            (hub, reader, current) = (false, true, None);
        } else if !line.is_empty() && !line.starts_with(' ') {
            (hub, reader, current) = (false, false, None);
        } else if hub {
            // `    2: virtio_input_multi_touch_1` at four spaces, its fields at six.
            if let Some(name) = numbered(line, "    ", "") {
                current = Some(state_index(&mut states, name));
            } else if let Some(v) = line.strip_prefix("      Enabled:")
                && let Some(i) = current
            {
                states[i].enabled = Some(v.trim() == "true");
            }
        } else if reader {
            // `  Device 12: virtio_input_multi_touch_1`, its mappers at four spaces.
            if let Some(name) = numbered(line, "  ", "Device ") {
                let i = state_index(&mut states, name);
                states[i].in_reader = true;
                current = Some(i);
            } else if let (Some(i), Some(rest)) = (current, line.strip_prefix("    Touch Input Mapper (mode - "))
                && let Some((mode, _)) = rest.split_once(')')
            {
                states[i].touch_mode = Some(mode.to_string());
            }
        }
    }
    states
}

fn state_index(states: &mut Vec<DeviceState>, name: &str) -> usize {
    states.iter().position(|d| d.name == name).unwrap_or_else(|| {
        states.push(DeviceState { name: name.to_string(), enabled: None, touch_mode: None, in_reader: false });
        states.len() - 1
    })
}

/// `<indent><label>N: name` -> name, at exactly that indent.
fn numbered<'a>(line: &'a str, indent: &str, label: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(indent)?.strip_prefix(label)?;
    let (n, name) = rest.split_once(": ")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(name.trim())
}

/// The touch node `dumpsys input` says is live. A node it doesn't list counts as live. When several
/// are (a foldable closed: the main panel's node and the cover's `virtio_input_multi_touch_7`), the
/// last in `getevent` order wins, the one that only exists for this posture.
pub fn live_touch_node<'a>(nodes: &'a [InputNode], dumpsys: &str) -> Option<&'a InputNode> {
    let states = parse_input_devices(dumpsys);
    nodes.iter().filter(|n| n.kind == Kind::Touch).rev().find(|n| states.iter().find(|s| s.name == n.name).is_none_or(DeviceState::live))
}

#[cfg(test)]
mod tests;
