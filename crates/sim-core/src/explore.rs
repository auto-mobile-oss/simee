//! Which element an exploring run presses next (#4035), by AutoMobile's rules (`Explore*.ts`): what
//! on a screen can lead somewhere, its scores, and what has been tried. The loop that reads the
//! screen and sends the taps is `sim-api`'s `navigation`.
//!
//! An element's navigation score is 5 for taking a tap, 3 for scrolling, and up to 25 for being near
//! the root; its novelty is 10 until it is pressed, then one less a press. An element is spent on a
//! screen after two presses there, or after one that changed nothing.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use sim_a11y::screen::foreground_app_window;
use sim_a11y::wire::{Node, ObserveFrame};
use sim_a11y::{Bounds, Role, ios_owner};

use crate::screen_graph::{label_of, selector_for};

/// The least width and height of an element worth pressing, and of a list worth scrolling, in pixels.
const MIN_TAP: i32 = 10;
const MIN_LIST: i32 = 50;
/// Presses an element gets on one screen.
const PRESSES: u32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    /// The highest navigation score.
    Breadth,
    /// What was never pressed first, then the score.
    Depth,
    /// Score, novelty and coverage together.
    #[default]
    Weighted,
}

impl Strategy {
    pub const NAMES: &str = "breadth-first, depth-first or weighted";

    pub fn parse(s: &str) -> Option<Strategy> {
        Some(match s {
            "breadth-first" => Strategy::Breadth,
            "depth-first" => Strategy::Depth,
            "weighted" => Strategy::Weighted,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Favors what was never pressed.
    Discover,
    /// Walks the transitions already known and says which still hold.
    Validate,
    #[default]
    Hybrid,
}

impl Mode {
    pub const NAMES: &str = "discover, validate or hybrid";

    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "discover" => Mode::Discover,
            "validate" => Mode::Validate,
            "hybrid" => Mode::Hybrid,
            _ => return None,
        })
    }
}

/// An element an exploring run may press or scroll.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Candidate {
    /// What tells it from the others on any screen: its id and text, and its place among those of a
    /// screen that share them.
    #[serde(skip)]
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// As `tap` takes it; `None` for an element with no name, pressed where it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<Value>,
    pub bounds: Bounds,
    pub scrolls: bool,
    #[serde(skip)]
    pub depth: u32,
}

fn flag(n: &Node, name: &str) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == name))
}

/// Whether a tap on the node does something.
pub fn takes_tap(n: &Node, ios: bool) -> bool {
    flag(n, "clickable") || n.actions.iter().any(|a| a == "click") || (ios && ios_owner::pressable(n))
}

/// The bar's way back: pressing it leaves the screen, which a dead end does anyway.
fn is_back(n: &Node) -> bool {
    n.identifier.as_deref() == Some("BackButton") || n.label.as_deref() == Some("Navigate up")
}

/// The iOS bar's back button, as `tap` takes it, when the screen has one.
pub fn back_button(frame: &ObserveFrame) -> Option<Value> {
    let root = foreground_app_window(frame)?.root.as_ref()?;
    root.walk().iter().any(|n| n.identifier.as_deref() == Some("BackButton")).then(|| serde_json::json!({"elementId": "BackButton"}))
}

/// The elements of the app in front that may lead to another screen: enabled, on the display, big
/// enough, and neither a text field nor a switch, whose press changes a setting instead.
pub fn candidates(frame: &ObserveFrame) -> Vec<Candidate> {
    let ios = frame.platform == "ios";
    let Some(window) = foreground_app_window(frame) else { return Vec::new() };
    let Some(root) = window.root.as_ref() else { return Vec::new() };
    let screen = window.bounds;
    let mut out: Vec<Candidate> = Vec::new();
    // Each candidate's id and text, with its center.
    let mut places: Vec<(String, (i32, i32))> = Vec::new();
    let mut open = vec![(root, 0u32)];
    while let Some((n, depth)) = open.pop() {
        open.extend(n.children.iter().rev().map(|c| (c, depth + 1)));
        let Some(b) = n.bounds else { continue };
        let on_screen = b.x + b.width / 2 >= screen.x
            && b.y + b.height / 2 >= screen.y
            && b.x + b.width / 2 < screen.x + screen.width
            && b.y + b.height / 2 < screen.y + screen.height;
        if n.enabled == Some(false) || !on_screen || is_back(n) {
            continue;
        }
        let setting = n.checked.is_some() || matches!(n.role, Role::TextField | Role::Switch | Role::Checkbox | Role::Radio | Role::Slider);
        let taps = takes_tap(n, ios) && !setting && b.width >= MIN_TAP && b.height >= MIN_TAP;
        let scrolls = (matches!(n.role, Role::ScrollView | Role::List) || n.actions.iter().any(|a| a.starts_with("scroll")))
            && b.width >= MIN_LIST
            && b.height >= MIN_LIST;
        if !taps && !scrolls {
            continue;
        }
        let scrolls = scrolls && !taps;
        let label = if scrolls { n.label.clone().filter(|l| !l.is_empty()) } else { label_of(n).map(str::to_owned) };
        let id = n.identifier.clone().filter(|i| !i.is_empty());
        let name = match (&id, &label) {
            (None, None) => format!("at {},{} {}x{}", b.x, b.y, b.width, b.height),
            _ => format!("{}|{}|{scrolls}", id.as_deref().unwrap_or_default(), label.as_deref().unwrap_or_default()),
        };
        // iOS nests a button's box in its row's: one press covers both.
        let place = (name, b.center());
        if places.contains(&place) {
            continue;
        }
        let selector = if scrolls { None } else { selector_for(frame, n) };
        // The "Open" of each of ten cards is an element of its own (#5140). The first keeps the plain
        // name, as the only one on another screen has. Counted here: a list has no selector to say it.
        let nth = places.iter().filter(|(name, _)| *name == place.0).count();
        let key = if nth > 0 { format!("{}#{nth}", place.0) } else { place.0.clone() };
        places.push(place);
        out.push(Candidate { key, label, selector, bounds: b, scrolls, depth });
    }
    out
}

/// How good a candidate is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Score {
    pub navigation: f64,
    pub novelty: f64,
    pub total: f64,
}

/// What an exploring run has pressed.
#[derive(Clone, Debug, Default)]
pub struct Tried {
    /// Presses of each element, by its key, on any screen.
    presses: BTreeMap<String, u32>,
    /// Presses of an element on a screen.
    here: BTreeMap<(String, String), u32>,
    /// Elements whose press left a screen as it was.
    dead: BTreeSet<(String, String)>,
    /// Every element seen.
    seen: BTreeSet<String>,
}

impl Tried {
    pub fn saw(&mut self, all: &[Candidate]) {
        self.seen.extend(all.iter().map(|c| c.key.clone()));
    }

    pub fn pressed(&mut self, screen: &str, c: &Candidate, changed: bool) {
        *self.presses.entry(c.key.clone()).or_default() += 1;
        let at = (screen.to_owned(), c.key.clone());
        *self.here.entry(at.clone()).or_default() += 1;
        if !changed {
            self.dead.insert(at);
        }
    }

    pub fn spent(&self, screen: &str, c: &Candidate) -> bool {
        let at = (screen.to_owned(), c.key.clone());
        self.dead.contains(&at) || self.here.get(&at).is_some_and(|n| *n >= PRESSES)
    }

    /// How many elements were pressed, and how many were seen.
    pub fn coverage(&self) -> (usize, usize) {
        (self.presses.len(), self.seen.len())
    }

    pub fn score(&self, c: &Candidate, strategy: Strategy, mode: Mode) -> Score {
        let navigation = if c.scrolls { 3.0 } else { 5.0 } + f64::from(25u32.saturating_sub(c.depth.saturating_mul(2)));
        let presses = self.presses.get(&c.key).copied();
        let novelty = presses.map_or(10.0, |n| f64::from(10u32.saturating_sub(n).max(1)));
        let coverage = (navigation / 10.0).max(1.0);
        let total = match (strategy, mode) {
            (Strategy::Breadth, _) => navigation,
            (Strategy::Depth, _) => navigation + if presses.is_none() { 100.0 } else { 0.0 },
            (Strategy::Weighted, Mode::Discover) => navigation * 0.3 + novelty * 0.4 + coverage * 0.3,
            (Strategy::Weighted, _) => navigation * 0.4 + novelty * 0.4 + coverage * 0.2,
        };
        Score { navigation, novelty, total }
    }

    /// The candidates worth pressing on `screen`, best first; the first of equals stays first.
    pub fn rank<'a>(&self, screen: &str, all: &'a [Candidate], strategy: Strategy, mode: Mode) -> Vec<(&'a Candidate, Score)> {
        let mut out: Vec<_> = all.iter().filter(|c| !self.spent(screen, c)).map(|c| (c, self.score(c, strategy, mode))).collect();
        out.sort_by(|a, b| b.1.total.total_cmp(&a.1.total));
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn node(key: &str, role: &str, label: &str, y: i32, flags: Value, children: Value) -> Value {
        json!({"key": key, "role": role, "label": label, "bounds": {"x": 0, "y": y, "width": 400, "height": 100},
            "native": {"flags": flags}, "children": children})
    }

    fn frame(children: Value) -> ObserveFrame {
        let mut root = node("root", "group", "", 0, json!([]), children);
        root["bounds"]["height"] = json!(1000);
        ObserveFrame::from_value(&json!({"platform": "android", "source": "t", "seq": 1, "wire": 1, "frame": "full", "epoch": "e",
            "device_uptime_ms": 1, "read_ms": 1, "hash": "", "displays": [{"id": 0, "width": 400, "height": 1000, "scale": 2.0, "rotation": 0}],
            "windows": [{"id": 7, "kind": "app", "app": "a.b", "display": 0, "layer": 1, "focused": true, "active": true, "pip": false,
                "hash": "", "bounds": {"x": 0, "y": 0, "width": 400, "height": 1000}, "root": root}]}))
        .expect("a frame")
    }

    #[test]
    fn a_run_presses_what_can_lead_on_and_leaves_fields_and_switches_alone() {
        let click = || json!(["clickable", "visible_to_user"]);
        let row = node("row", "group", "", 100, click(), json!([node("t", "text", "Sound", 100, json!(["visible_to_user"]), json!([]))]));
        let mut switch = node("w", "switch", "Wi-Fi", 200, click(), json!([]));
        switch["checked"] = json!(true);
        let mut off = node("o", "button", "Later", 300, click(), json!([]));
        off["enabled"] = json!(false);
        let f = frame(json!([
            row,
            switch,
            off,
            node("e", "text_field", "Name", 400, click(), json!([])),
            node("u", "button", "Navigate up", 0, click(), json!([])),
            node("gone", "button", "Below", 1200, click(), json!([])),
            node("l", "list", "", 500, json!(["visible_to_user"]), json!([node("b", "button", "Open", 500, click(), json!([]))])),
        ]));
        let all = candidates(&f);
        let names: Vec<_> = all.iter().map(|c| (c.label.as_deref(), c.scrolls, c.selector.clone())).collect();
        assert_eq!(
            names,
            [
                (Some("Sound"), false, Some(json!({"text": "Sound"}))),
                (None, true, None),
                (Some("Open"), false, Some(json!({"text": "Open"})))
            ]
        );
        let mut tried = Tried::default();
        tried.saw(&all);
        let first = |t: &Tried, s| t.rank("Home", &all, s, Mode::Hybrid).first().map(|(c, _)| c.key.clone());
        assert_eq!(first(&tried, Strategy::Weighted), Some(all[0].key.clone()), "nearest the root");
        tried.pressed("Home", &all[0], true);
        assert_eq!(first(&tried, Strategy::Breadth), Some(all[0].key.clone()), "one more press");
        assert_eq!(first(&tried, Strategy::Depth), Some(all[1].key.clone()), "never pressed goes first");
        tried.pressed("Home", &all[0], true);
        assert!(tried.spent("Home", &all[0]) && !tried.spent("Other", &all[0]));
        tried.pressed("Home", &all[2], false);
        assert!(tried.spent("Home", &all[2]), "a press that changes nothing isn't repeated");
        assert_eq!(tried.coverage(), (2, 3));
    }

    #[test]
    fn elements_with_one_id_and_text_are_pressed_and_counted_one_by_one() {
        // #5140: the "Open" of each of three cards.
        let open = |i: i32| {
            let mut n = node(&format!("k{i}"), "button", "Open", i * 200, json!(["clickable", "visible_to_user"]), json!([]));
            n["identifier"] = json!("a.b:id/open");
            n
        };
        let all = candidates(&frame(json!([open(0), open(1), open(2)])));
        let mut tried = Tried::default();
        tried.saw(&all);
        tried.pressed("Home", &all[0], true);
        tried.pressed("Home", &all[0], true);
        let left = |t: &Tried| t.rank("Home", &all, Strategy::Weighted, Mode::Hybrid).len();
        assert_eq!((left(&tried), tried.coverage()), (2, (1, 3)));
        // Two lists with one id are two as well.
        let list = |i: i32| {
            let mut n = node(&format!("l{i}"), "list", "", i * 300, json!(["visible_to_user"]), json!([]));
            (n["identifier"], n["label"]) = (json!("a.b:id/recycler"), json!(null));
            n
        };
        let lists = candidates(&frame(json!([list(0), list(1)])));
        let keys: Vec<&str> = lists.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["a.b:id/recycler||true", "a.b:id/recycler||true#1"]);
        // The only one on another screen is the first of these.
        let alone = candidates(&frame(json!([open(0)])));
        assert_eq!(alone[0].key, all[0].key);
    }
}
