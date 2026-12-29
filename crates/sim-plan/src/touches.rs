//! `record_calls {touches: true}` (#2521): what a person does on an Android device's own screen as the
//! calls that do it again, AutoMobile's `recordDeviceGestures` (`DualTrackRecorder.ts`). The pure half:
//! `getevent -lt` lines and the screens read between touches go in, calls for [`crate::recorder`] come out.
//!
//! - A tap is on an element when the screen read before it, and after the touch before that, has a
//!   pressable one there that a selector tells apart by id, text or description; else it is a point.
//! - Taps on the keyboard are no steps: the text they left in the field is one `type`, and its Done,
//!   Search or Send key one `ime_action`. What a password field holds is never read.
//! - The navigation bar's buttons, and the volume and power keys, are `button`.

use std::collections::VecDeque;

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::{Node, ObserveFrame, Window};
use sim_core::gesture_classify::{Gesture, Kind, Phase, Sample, Thresholds, classify};
use sim_core::getevent::{Geometry, Reader};
use sim_core::input_nodes::InputNode;
use sim_core::selector::{self, Field};

/// Two taps this close in time, first up to second down, are a double tap (`ViewConfiguration`).
const DOUBLE_TAP_MS: u64 = 300;
/// How far apart they may be, in dp.
const DOUBLE_TAP_DP: f64 = 100.0;
/// Android's touch slop, in dp.
const SLOP_DP: f64 = 8.0;
/// A key held this long is held on purpose.
const KEY_HOLD_MS: u64 = 500;
/// The screens kept: a touch is matched with the last one read before it began.
const FRAMES: usize = 3;
/// The most samples one touch keeps, some minutes of one finger.
const MAX_SAMPLES: usize = 20_000;

/// One thing the person did.
#[derive(Clone, Debug, PartialEq)]
pub enum Done {
    /// A call that does it again, with the size of the screen its points are on.
    Call { method: &'static str, args: Map<String, Value>, screen: Option<(u32, u32)> },
    /// What a plan can't hold.
    Left(String),
}

/// Text being typed into a field.
struct Typing {
    key: String,
    selector: Option<Value>,
    before: String,
    now: String,
    password: bool,
}

struct PendingTap {
    done: Done,
    at: (f64, f64),
    end_ms: u64,
}

pub struct Touches {
    node: InputNode,
    reader: Reader,
    samples: Vec<Sample>,
    down: Vec<u32>,
    frames: VecDeque<ObserveFrame>,
    /// When the last touch ended, in the device's uptime.
    last_end: u64,
    typing: Option<Typing>,
    /// A tap that a second one would make a double tap.
    tap: Option<PendingTap>,
    /// A call is driving the device: its touches are that call, not the person.
    muted: bool,
    /// The key held, and since when.
    key: Option<(&'static str, u64)>,
    out: Vec<Done>,
}

fn object(v: Value) -> Map<String, Value> {
    if let Value::Object(m) = v { m } else { Map::new() }
}

fn geometry(node: &InputNode, frame: Option<&ObserveFrame>) -> Geometry {
    let main = frame.and_then(|f| f.displays.iter().find(|d| d.id == 0).or(f.displays.first()));
    let (w, h, rotation) = main.map_or((0, 0, 0), |d| (d.width.max(0) as u32, d.height.max(0) as u32, d.rotation.unwrap_or(0)));
    // The digitizer's axes are the panel's own, whichever way it is turned.
    let (width, height) = if rotation % 2 == 1 { (h, w) } else { (w, h) };
    Geometry { x_range: (node.x.min, node.x.max), y_range: (node.y.min, node.y.max), width, height, rotation }
}

fn screen(frame: &ObserveFrame) -> Option<(u32, u32)> {
    let d = frame.displays.iter().find(|d| d.id == 0).or(frame.displays.first())?;
    Some((u32::try_from(d.width).ok()?, u32::try_from(d.height).ok()?))
}

fn scale(frame: Option<&ObserveFrame>) -> f64 {
    frame.and_then(|f| f.displays.first()).map_or(1.0, |d| d.scale).max(1.0)
}

fn has_flag(n: &Node, flag: &str) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == flag))
}

fn holds(n: &Node, (x, y): (f64, f64)) -> bool {
    n.bounds.is_some_and(|b| {
        let (left, top) = (f64::from(b.x), f64::from(b.y));
        x >= left && y >= top && x < left + f64::from(b.width) && y < top + f64::from(b.height)
    })
}

/// The nodes under a point, outermost first: at each level the last drawn that holds it.
fn path_at(root: &Node, at: (f64, f64)) -> Vec<&Node> {
    let mut path = vec![root];
    let mut node = root;
    while let Some(next) = node.children.iter().rev().find(|c| holds(c, at) && (has_flag(c, "visible_to_user") || !c.children.is_empty())) {
        path.push(next);
        node = next;
    }
    path
}

/// The topmost window at a point.
fn window_at(frame: &ObserveFrame, (x, y): (f64, f64)) -> Option<&Window> {
    let over = |w: &&Window| {
        let b = w.bounds;
        w.display == 0
            && w.root.is_some()
            && x >= f64::from(b.x)
            && y >= f64::from(b.y)
            && x < f64::from(b.x + b.width)
            && y < f64::from(b.y + b.height)
    };
    frame.windows.iter().filter(over).max_by_key(|w| w.layer)
}

/// The selector of what a tap at `at` presses: the deepest node of the pressable one under it that an id,
/// text or description tells apart, else the text inside it (a press on a button's padding). A class and a
/// count hold on this screen only.
fn pressed(frame: &ObserveFrame, at: (f64, f64)) -> Option<Value> {
    let path = path_at(window_at(frame, at)?.root.as_ref()?, at);
    let owner = path.iter().rposition(|n| pressable(n))?;
    let named = |n: &Node| {
        let s = selector::for_node(frame, n)?;
        (s.index.is_none() && !matches!(s.field, Field::ClassName(_))).then(|| s.to_json())
    };
    path[owner..].iter().rev().find_map(|n| named(n)).or_else(|| inside(path[owner]).into_iter().find_map(named))
}

fn pressable(n: &Node) -> bool {
    n.actions.iter().any(|a| a == "click" || a == "long_click")
}

/// The nodes a press on `n` also presses: what is in it and takes no press of its own.
fn inside(n: &Node) -> Vec<&Node> {
    n.children.iter().filter(|c| !pressable(c)).flat_map(|c| std::iter::once(c).chain(inside(c))).collect()
}

/// The navigation bar's button at a point.
fn nav_button(frame: &ObserveFrame, at: (f64, f64)) -> Option<&'static str> {
    let root = window_at(frame, at)?.root.as_ref()?;
    path_at(root, at).iter().rev().find_map(|n| match n.identifier.as_deref()?.strip_prefix("com.android.systemui:id/")? {
        "back" => Some("back"),
        "home" | "home_button" => Some("home"),
        "recent_apps" => Some("recents"),
        _ => None,
    })
}

/// What the keyboard's action key at a point does.
fn ime_action(root: &Node, at: (f64, f64)) -> Option<&'static str> {
    path_at(root, at).iter().rev().find_map(|n| {
        let label = n.label.as_deref()?;
        ["done", "next", "search", "send", "go", "previous"].into_iter().find(|a| label.eq_ignore_ascii_case(a))
    })
}

fn text_of(n: &Node) -> String {
    if has_flag(n, "showing_hint") { String::new() } else { n.value.clone().unwrap_or_default() }
}

fn find(frame: &ObserveFrame, wanted: impl Fn(&Node) -> bool) -> Option<&Node> {
    frame.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk).find(|n| wanted(n))
}

fn key_button(code: &str) -> Option<&'static str> {
    Some(match code {
        "KEY_VOLUMEUP" => "volume-up",
        "KEY_VOLUMEDOWN" => "volume-down",
        "KEY_POWER" => "power",
        "KEY_BACK" => "back",
        "KEY_HOME" | "KEY_HOMEPAGE" => "home",
        "KEY_APPSELECT" => "recents",
        _ => return None,
    })
}

impl Touches {
    /// `node` is the live touch screen of `getevent -p`.
    pub fn new(node: InputNode) -> Touches {
        let reader = Reader::new(geometry(&node, None));
        Touches {
            node,
            reader,
            samples: Vec::new(),
            down: Vec::new(),
            frames: VecDeque::new(),
            last_end: 0,
            typing: None,
            tap: None,
            muted: false,
            key: None,
            out: Vec::new(),
        }
    }

    /// Whether the touches from now on are a call's.
    pub fn mute(&mut self, on: bool) {
        self.muted = on;
    }

    /// Whether the screen should be read: no finger is down, and none was read since the last touch.
    pub fn stale(&self) -> bool {
        self.down.is_empty() && self.frames.back().is_none_or(|f| f.device_uptime_ms <= self.last_end)
    }

    /// Whether no finger is down.
    pub fn lifted(&self) -> bool {
        self.down.is_empty()
    }

    /// A screen read between touches.
    pub fn frame(&mut self, frame: ObserveFrame) {
        self.reader.set_geometry(geometry(&self.node, Some(&frame)));
        if let Some(t) = &mut self.typing
            && let Some(field) = find(&frame, |n| n.key == t.key)
        {
            t.now = text_of(field);
        }
        if self.frames.len() == FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    /// One line of `getevent -lt`, for every node; what it ended.
    pub fn line(&mut self, line: &str) -> Vec<Done> {
        let Some((stamp, event)) = line.split_once("] ") else { return Vec::new() };
        let (path, event) = event.trim_start().split_once(": ").map_or((None, event), |(p, e)| (Some(p), e));
        if event.trim_start().starts_with("EV_KEY") {
            self.key_event(stamp, event);
        }
        if path.is_none_or(|p| p == self.node.path) {
            let samples = self.reader.feed_line(&format!("{stamp}] {}", event.trim_start()));
            for s in samples {
                match s.phase {
                    Phase::Down if !self.down.contains(&s.pointer) => self.down.push(s.pointer),
                    Phase::Up => self.down.retain(|p| *p != s.pointer),
                    _ => {}
                }
                if self.samples.len() < MAX_SAMPLES || s.phase == Phase::Up {
                    self.samples.push(s);
                }
            }
            if self.down.is_empty() && !self.samples.is_empty() {
                let samples = std::mem::take(&mut self.samples);
                let slop_px = SLOP_DP * scale(self.frames.back());
                for g in classify(&samples, &Thresholds { slop_px, ..Thresholds::default() }) {
                    self.gesture(&g);
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    /// What waited for a second tap that didn't come, once `idle_ms` passed since the last event.
    pub fn idle(&mut self, idle_ms: u64) -> Vec<Done> {
        if idle_ms > DOUBLE_TAP_MS && self.down.is_empty() {
            self.flush_tap();
        }
        std::mem::take(&mut self.out)
    }

    /// The end of the recording: the last tap and the text still being typed.
    pub fn finish(&mut self) -> Vec<Done> {
        self.flush_tap();
        self.flush_typing();
        std::mem::take(&mut self.out)
    }

    fn key_event(&mut self, stamp: &str, event: &str) {
        let mut words = event.split_whitespace().skip(1);
        let (Some(code), Some(value)) = (words.next(), words.next()) else { return };
        let Some(button) = key_button(code) else { return };
        let t_ms = stamp.trim_start_matches('[').trim().parse::<f64>().map_or(0, |s| (s * 1000.0) as u64);
        match value {
            "DOWN" => self.key = Some((button, t_ms)),
            "UP" => {
                if let Some((held, since)) = self.key.take().filter(|(b, _)| *b == button) {
                    let ms = t_ms.saturating_sub(since);
                    self.flush_tap();
                    self.flush_typing();
                    let mut args = object(json!({"button": held}));
                    if ms >= KEY_HOLD_MS {
                        args.insert("hold_ms".into(), json!(ms));
                    }
                    self.last_end = self.last_end.max(t_ms);
                    if self.muted {
                        return;
                    }
                    self.out.push(Done::Call { method: "button", args, screen: None });
                }
            }
            _ => {}
        }
    }

    fn flush_tap(&mut self) {
        if let Some(t) = self.tap.take() {
            self.out.push(t.done);
        }
    }

    fn flush_typing(&mut self) {
        let Some(t) = self.typing.take() else { return };
        if t.password {
            self.out.push(Done::Left("the text typed into a password field isn't recorded: add a sendKeys step for it".into()));
        } else if t.now.is_empty() && !t.before.is_empty() {
            self.out.push(Done::Left("a field was emptied, which a recorded step can't do".into()));
        } else if t.now != t.before {
            let mut args = object(json!({"text": t.now, "clear": true}));
            if let Some(s) = t.selector {
                args.insert("selector".into(), s);
            }
            self.out.push(Done::Call { method: "type", args, screen: None });
        }
    }

    fn gesture(&mut self, g: &Gesture) {
        let was_end = std::mem::replace(&mut self.last_end, g.end_ms);
        if self.muted {
            return;
        }
        let before = self.frames.iter().rposition(|f| f.device_uptime_ms <= g.start_ms).or_else(|| self.frames.len().checked_sub(1));
        let Some(frame) = before.map(|i| self.frames[i].clone()) else {
            self.out.push(Done::Left("a touch before the first look at the screen isn't recorded".into()));
            return;
        };
        // One read before the last touch may no longer be what this one landed on.
        let fresh = frame.device_uptime_ms > was_end;
        let size = screen(&frame);
        let window = window_at(&frame, g.from);
        if window.is_some_and(|w| w.kind == "keyboard") {
            self.on_keyboard(g, &frame);
            return;
        }
        self.flush_typing();
        let call = |method, args: Value| Done::Call { method, args: object(args), screen: size };
        let done = match g.kind {
            Kind::Tap | Kind::LongPress => {
                if let Some(t) = &self.tap {
                    let near = (t.at.0 - g.from.0).hypot(t.at.1 - g.from.1) <= DOUBLE_TAP_DP * scale(Some(&frame));
                    if g.kind == Kind::Tap && near && g.start_ms.saturating_sub(t.end_ms) <= DOUBLE_TAP_MS {
                        if let Some(PendingTap { done: Done::Call { method, mut args, screen }, .. }) = self.tap.take() {
                            args.insert("double".into(), json!(true));
                            self.out.push(Done::Call { method, args, screen });
                        }
                        return;
                    }
                }
                self.flush_tap();
                if let Some(button) = nav_button(&frame, g.from) {
                    self.out.push(call("button", json!({"button": button})));
                    return;
                }
                let mut args = match pressed(&frame, g.from).filter(|_| fresh) {
                    Some(s) => json!({"selector": s}),
                    None => json!({"x": g.from.0, "y": g.from.1}),
                };
                if g.kind == Kind::Tap {
                    self.tap = Some(PendingTap { done: call("tap", args), at: g.from, end_ms: g.end_ms });
                    return;
                }
                args["hold_ms"] = json!(g.duration_ms());
                call("tap", args)
            }
            Kind::Swipe | Kind::Drag => {
                call("swipe", json!({"x1": g.from.0, "y1": g.from.1, "x2": g.to.0, "y2": g.to.1, "duration_ms": g.duration_ms().max(1)}))
            }
            Kind::Pinch => {
                call("pinch", json!({"direction": if g.distance_px < 0.0 { "in" } else { "out" }, "duration_ms": g.duration_ms().max(1)}))
            }
            Kind::TwoFingerTap | Kind::TwoFingerDrag | Kind::MultiTouch => {
                Done::Left(format!("a {} isn't recorded: a plan has no step for it", g.kind.as_str().replace('_', " ")))
            }
        };
        self.flush_tap();
        self.out.push(done);
    }

    fn on_keyboard(&mut self, g: &Gesture, frame: &ObserveFrame) {
        self.flush_tap();
        if self.typing.is_none()
            && let Some(field) = find(frame, |n| n.focused == Some(true) && (has_flag(n, "editable") || has_flag(n, "password")))
        {
            let text = text_of(field);
            self.typing = Some(Typing {
                key: field.key.clone(),
                selector: selector::for_node(frame, field)
                    .filter(|s| s.index.is_none() && !matches!(s.field, Field::ClassName(_)))
                    .map(|s| s.to_json()),
                before: text.clone(),
                now: text,
                password: has_flag(field, "password"),
            });
        }
        let action = window_at(frame, g.from).and_then(|w| w.root.as_ref()).and_then(|root| ime_action(root, g.from));
        if let Some(action) = action.filter(|_| g.kind == Kind::Tap) {
            self.flush_typing();
            self.out.push(Done::Call { method: "ime_action", args: object(json!({"action": action})), screen: None });
        }
    }
}

#[cfg(test)]
#[path = "touches_tests.rs"]
mod tests;
