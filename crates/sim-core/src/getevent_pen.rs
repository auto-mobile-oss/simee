//! Reads uinput and digitizer pen strokes from `getevent -lt` text (#3793): the stock half of
//! recording stylus gestures on Android (#2521), ported from AutoMobile's `TouchFrameReconstructor`
//! pen path, `PenHoverTracker` and `parseInputNodeChange`.
//!
//! A pen node is a single-touch digitizer: `ABS_X`/`ABS_Y` position, `ABS_PRESSURE`,
//! `ABS_DISTANCE` (hover), `ABS_TILT_X`/`ABS_TILT_Y` in degrees, `BTN_TOUCH` for contact,
//! `BTN_TOOL_PEN` (printed `BTN_DIGI` on some kernels) or `BTN_TOOL_RUBBER` for the tool in range,
//! and `BTN_STYLUS`/`BTN_STYLUS2` for the barrel buttons. Values are signed 32-bit hex, and the
//! kernel prints only the axes that changed: a missing axis keeps its last value, 0 for a new pen.
//!
//! Each `SYN_REPORT` that changed something with the pen in range emits one [`PenSample`]:
//! `Hover` while in range without contact, `Down` on the frame contact starts, `Move` after, and
//! `Up` on the frame it ends (or when the pen leaves range, or its node is removed, mid-contact).
//! An `Up` carries the contact's last pressure: the driver zeroes `ABS_PRESSURE` in the release
//! frame, which describes the lifted pen. Pressure and distance are fractions of the node's ranges,
//! tilt and orientation are radians from Android's mapping (`tilt = acos(cos x * cos y)`,
//! `orientation = atan2(-sin x, sin y)`), and positions scale to pixels with [`Geometry`].
//!
//! Lines come from one node (`getevent -lt <path>`) or from all nodes (a `/dev/input/eventN:`
//! token before the type); [`PenReader::for_node`] keeps one node's lines. `add device` and
//! `remove device` lines are the hot-plug stream: [`parse_node_change`] reads them, and a removal
//! of the reader's node ends its contact and forgets the pen. Capabilities come from
//! [`crate::input_nodes`]. [`PenPath`] keeps a long contact or hover bounded at [`MAX_SAMPLES`]
//! while keeping its first sample and its pressure extremes; [`read`] applies it per episode.

use crate::getevent::Geometry;
use crate::input_nodes::InputNode;

/// The most samples one contact or hover episode keeps (AutoMobile's `PEN_MAX_SAMPLES`).
pub const MAX_SAMPLES: usize = 100;

/// Where a sample sits in a pen's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PenPhase {
    /// In range, not touching.
    Hover,
    Down,
    Move,
    Up,
}

/// The stylus barrel buttons held (`BTN_STYLUS` and `BTN_STYLUS2`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub primary: bool,
    pub secondary: bool,
}

/// One pen report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PenSample {
    pub t_ms: u64,
    /// Display pixels.
    pub x: f64,
    pub y: f64,
    /// 0 to 1 of the node's pressure range.
    pub pressure: f64,
    /// 0 to 1 of the node's distance range; 0 in contact.
    pub distance: f64,
    /// Radians from the screen normal, 0 to pi/2.
    pub tilt: f64,
    /// Radians, -pi to pi.
    pub orientation: f64,
    pub buttons: Buttons,
    /// `BTN_TOOL_RUBBER` is the tool in range.
    pub eraser: bool,
    pub phase: PenPhase,
}

/// A node's pen axis ranges. The default is the API 37 emulator's virtual pen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PenAxes {
    pub pressure: (i64, i64),
    pub distance: (i64, i64),
    /// The raw tilt value that means 90 degrees.
    pub tilt_max: i64,
}

impl Default for PenAxes {
    fn default() -> Self {
        PenAxes { pressure: (0, 4095), distance: (0, 255), tilt_max: 90 }
    }
}

/// A node appearing or going away in a `getevent -lt` stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeChange {
    Added(String),
    Removed(String),
}

/// `add device 13: /dev/input/event12` or `remove device 13: /dev/input/event12`.
pub fn parse_node_change(line: &str) -> Option<NodeChange> {
    let (verb, rest) = line.trim().split_once(" device ")?;
    let (index, path) = rest.split_once(':')?;
    let path = path.trim();
    let numbered = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit());
    let node = path.strip_prefix("/dev/input/event").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !numbered || !node {
        return None;
    }
    match verb {
        "add" => Some(NodeChange::Added(path.to_string())),
        "remove" => Some(NodeChange::Removed(path.to_string())),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Pen,
    Rubber,
}

/// Incremental reader: feed `getevent -lt` lines, collect samples as frames close.
pub struct PenReader {
    geometry: Geometry,
    axes: PenAxes,
    /// Only this node's lines are read; `None` reads every node's.
    path: Option<String>,
    /// The node the last event line came from, for a removal with no filter.
    last_path: Option<String>,
    tool: Option<Tool>,
    touching: bool,
    x: Option<i64>,
    y: Option<i64>,
    pressure: i64,
    distance: i64,
    tilt_x: i64,
    tilt_y: i64,
    buttons: Buttons,
    t_ms: u64,
    /// Something changed since the last frame.
    dirty: bool,
    went_down: bool,
    ended: bool,
    /// The pressure of the contact's last frame in contact.
    contact_pressure: f64,
}

impl PenReader {
    pub fn new(geometry: Geometry, axes: PenAxes) -> Self {
        PenReader {
            geometry,
            axes,
            path: None,
            last_path: None,
            tool: None,
            touching: false,
            x: None,
            y: None,
            pressure: 0,
            distance: 0,
            tilt_x: 0,
            tilt_y: 0,
            buttons: Buttons::default(),
            t_ms: 0,
            dirty: false,
            went_down: false,
            ended: false,
            contact_pressure: 0.0,
        }
    }

    /// A reader for one pen node of `getevent -lp`: its position and axis ranges scale the samples
    /// to a display of `width` x `height` at `rotation`, and only its lines are read. A node with
    /// no pressure, distance or tilt axis keeps the default range for that axis.
    pub fn for_node(node: &InputNode, width: u32, height: u32, rotation: u8) -> Self {
        let geometry = Geometry { x_range: (node.x.min, node.x.max), y_range: (node.y.min, node.y.max), width, height, rotation };
        let defaults = PenAxes::default();
        let axes = PenAxes {
            pressure: node.pressure.map_or(defaults.pressure, |a| (a.min, a.max)),
            distance: node.distance.map_or(defaults.distance, |a| (a.min, a.max)),
            tilt_max: node.tilt.map_or(defaults.tilt_max, |(x, _)| x.max.max(1)),
        };
        let mut reader = PenReader::new(geometry, axes);
        reader.path = Some(node.path.clone());
        reader
    }

    /// Changes the geometry for samples after this call (a rotation).
    pub fn set_geometry(&mut self, geometry: Geometry) {
        self.geometry = geometry;
    }

    /// Feeds one line; returns the samples of the frame it closes, or of the contact a node
    /// removal ends (empty for any other line). Lines that aren't events or hot-plug notices are
    /// ignored.
    pub fn feed_line(&mut self, line: &str) -> Vec<PenSample> {
        if let Some(change) = parse_node_change(line) {
            let mine = match (&self.path, &self.last_path) {
                (Some(path), _) => path,
                (None, Some(path)) => path,
                (None, None) => return Vec::new(),
            };
            if matches!(&change, NodeChange::Removed(p) if p == mine) {
                return self.remove();
            }
            return Vec::new();
        }
        let Some(event) = parse_event(line) else { return Vec::new() };
        if let (Some(want), Some(got)) = (&self.path, event.path)
            && want != got
        {
            return Vec::new();
        }
        if let Some(got) = event.path {
            self.last_path = Some(got.to_string());
        }
        self.t_ms = event.t_ms;
        match event.ty {
            "EV_ABS" => self.abs(event.code, event.value),
            "EV_KEY" => self.key(event.code, event.value),
            "EV_SYN" if event.code == "SYN_REPORT" && event.value == "00000000" => return self.frame(),
            _ => {}
        }
        Vec::new()
    }

    fn abs(&mut self, code: &str, value: &str) {
        let Ok(v) = u32::from_str_radix(value, 16) else { return };
        let v = i64::from(v as i32);
        match code {
            "ABS_X" => self.x = Some(v),
            "ABS_Y" => self.y = Some(v),
            "ABS_PRESSURE" => self.pressure = v,
            "ABS_DISTANCE" => self.distance = v,
            "ABS_TILT_X" => self.tilt_x = v,
            "ABS_TILT_Y" => self.tilt_y = v,
            _ => return,
        }
        self.dirty = true;
    }

    fn key(&mut self, code: &str, value: &str) {
        let down = match value {
            "DOWN" => true,
            "UP" => false,
            _ => return,
        };
        match code {
            // getevent labels BTN_TOOL_PEN (0x140) BTN_DIGI on some kernels.
            "BTN_DIGI" | "BTN_TOOL_PEN" => self.set_tool(Tool::Pen, down),
            "BTN_TOOL_RUBBER" => self.set_tool(Tool::Rubber, down),
            "BTN_STYLUS" => self.buttons.primary = down,
            "BTN_STYLUS2" => self.buttons.secondary = down,
            "BTN_TOUCH" => {
                if down && !self.touching {
                    self.went_down = true;
                } else if !down && self.touching {
                    self.ended = true;
                }
                self.touching = down;
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn set_tool(&mut self, tool: Tool, down: bool) {
        if down {
            self.tool = Some(tool);
        } else if self.tool == Some(tool) {
            self.tool = None;
            // A pen leaving range ends its contact even if the driver sent no BTN_TOUCH UP.
            if self.touching {
                self.touching = false;
                self.ended = true;
            }
        }
    }

    fn frame(&mut self) -> Vec<PenSample> {
        if !std::mem::take(&mut self.dirty) {
            return Vec::new();
        }
        let (went_down, ended) = (std::mem::take(&mut self.went_down), std::mem::take(&mut self.ended));
        let phase = if ended {
            PenPhase::Up
        } else if went_down {
            PenPhase::Down
        } else if self.touching {
            PenPhase::Move
        } else if self.tool.is_some() {
            PenPhase::Hover
        } else {
            return Vec::new();
        };
        self.sample(phase).into_iter().collect()
    }

    /// The node went away: a contact in progress ends where it was, and the pen is forgotten.
    fn remove(&mut self) -> Vec<PenSample> {
        let out = if self.touching { self.sample(PenPhase::Up).into_iter().collect() } else { Vec::new() };
        let (geometry, axes, path, last_path, t_ms) = (self.geometry, self.axes, self.path.take(), self.last_path.take(), self.t_ms);
        *self = PenReader::new(geometry, axes);
        self.path = path;
        self.last_path = last_path;
        self.t_ms = t_ms;
        out
    }

    fn sample(&mut self, phase: PenPhase) -> Option<PenSample> {
        let (x, y) = self.geometry.to_screen(self.x?, self.y?);
        let touching = phase != PenPhase::Hover;
        let pressure = if phase == PenPhase::Up { self.contact_pressure } else { fraction(self.pressure, self.axes.pressure) };
        if touching && phase != PenPhase::Up {
            self.contact_pressure = pressure;
        }
        let degrees = |v: i64| (v as f64 * 90.0 / self.axes.tilt_max.max(1) as f64).to_radians();
        let (tx, ty) = (degrees(self.tilt_x), degrees(self.tilt_y));
        Some(PenSample {
            t_ms: self.t_ms,
            x,
            y,
            pressure,
            distance: if touching { 0.0 } else { fraction(self.distance, self.axes.distance) },
            tilt: (tx.cos() * ty.cos()).clamp(-1.0, 1.0).acos(),
            orientation: (-tx.sin()).atan2(ty.sin()),
            buttons: self.buttons,
            eraser: self.tool == Some(Tool::Rubber),
            phase,
        })
    }
}

fn fraction(raw: i64, (min, max): (i64, i64)) -> f64 {
    if max <= min {
        return 0.0;
    }
    ((raw - min) as f64 / (max - min) as f64).clamp(0.0, 1.0)
}

struct Event<'a> {
    t_ms: u64,
    path: Option<&'a str>,
    ty: &'a str,
    code: &'a str,
    value: &'a str,
}

/// `[  86.281233] /dev/input/event12: EV_ABS  ABS_X  0000021c`, with or without the node path.
fn parse_event(line: &str) -> Option<Event<'_>> {
    let rest = line.strip_prefix('[')?;
    let (stamp, rest) = rest.split_once(']')?;
    let secs: f64 = stamp.trim().parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let mut fields = rest.split_whitespace().peekable();
    let path = fields.next_if(|f| f.ends_with(':')).map(|f| f.trim_end_matches(':'));
    let (ty, code, value) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next().is_some() {
        return None;
    }
    Some(Event { t_ms: (secs * 1000.0).round() as u64, path, ty, code, value })
}

/// One contact's or hover episode's samples, kept to [`MAX_SAMPLES`]: at the cap the path halves
/// its temporal resolution, keeping the first sample, the lowest and the highest pressure, and
/// every odd-indexed sample, then appends the newest.
#[derive(Clone, Debug, Default)]
pub struct PenPath {
    samples: Vec<PenSample>,
}

impl PenPath {
    pub fn push(&mut self, sample: PenSample) {
        if self.samples.len() >= MAX_SAMPLES {
            let (mut lo, mut hi) = (0, 0);
            for (i, s) in self.samples.iter().enumerate() {
                if s.pressure < self.samples[lo].pressure {
                    lo = i;
                }
                if s.pressure > self.samples[hi].pressure {
                    hi = i;
                }
            }
            let mut index = 0;
            self.samples.retain(|_| {
                let keep = index == 0 || index == lo || index == hi || index % 2 == 1;
                index += 1;
                keep
            });
        }
        self.samples.push(sample);
    }

    pub fn samples(&self) -> &[PenSample] {
        &self.samples
    }

    pub fn into_samples(self) -> Vec<PenSample> {
        self.samples
    }
}

/// Reads a whole capture into samples, each contact and each hover episode bounded by [`PenPath`].
/// Pass the node's axes from `getevent -lp`, or [`PenAxes::default`].
pub fn read_with(text: &str, geometry: &Geometry, axes: PenAxes) -> Vec<PenSample> {
    let mut reader = PenReader::new(*geometry, axes);
    let mut out = Vec::new();
    let mut path = PenPath::default();
    let mut hovering = false;
    for sample in text.lines().flat_map(|line| reader.feed_line(line)) {
        let now_hover = sample.phase == PenPhase::Hover;
        if sample.phase == PenPhase::Down || (now_hover != hovering && !path.samples().is_empty()) {
            out.extend(std::mem::take(&mut path).into_samples());
        }
        hovering = now_hover;
        let up = sample.phase == PenPhase::Up;
        path.push(sample);
        if up {
            out.extend(std::mem::take(&mut path).into_samples());
        }
    }
    out.extend(path.into_samples());
    out
}

/// [`read_with`] with the default axes (the API 37 emulator's virtual pen).
pub fn read(text: &str, geometry: &Geometry) -> Vec<PenSample> {
    read_with(text, geometry, PenAxes::default())
}

#[cfg(test)]
mod tests;
