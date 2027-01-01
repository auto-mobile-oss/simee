//! What `fold_stress` (#6421) does to a foldable, and what it makes of the screen after: a seeded sequence of hinge
//! moves ([`plan`]), the same for the same seed on every host, and the faults of an app's layout in an `observe`
//! frame ([`layout`]). Pure: `sim-api`'s `fold_stress.rs` moves the hinge and reads the device.

use serde::Serialize;
use serde_json::{Value, json};

use crate::a11y::wire::{Node, ObserveFrame};
use crate::a11y::{Bounds, Role};

/// Hinge angles of the two ends.
pub const CLOSED: f64 = 0.0;
pub const OPEN: f64 = 180.0;

/// The most cycles one call runs.
pub const MAX_CYCLES: u64 = 1_000;

/// How long a whole sweep takes, in ms: from faster than a hand to slower than one.
const SWEEPS_MS: [u64; 4] = [120, 250, 500, 1_000];

/// What one half of a cycle, a close or an open, does on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// From one end to the other.
    Sweep,
    /// With a stop in between, where the app has to settle too.
    Stop,
    /// Turned around before the sweep is over, once or twice, then to the other end.
    Reversal,
}

/// The hinge, moved to an angle.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Move {
    pub to: f64,
    pub ms: u64,
    /// The hinge rests here, and the app is looked at. Otherwise the next move begins at once.
    pub rest: bool,
}

/// One half of a cycle.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    /// From 1.
    pub step: u64,
    /// From 1.
    pub cycle: u64,
    pub kind: Kind,
    pub moves: Vec<Move>,
}

/// SplitMix64: small, fast and the same on every host.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`; `n` is small, so the modulo's bias is nothing.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// A whole angle in `from..=to`.
    fn angle(&mut self, from: u64, to: u64) -> f64 {
        (from + self.below(to - from + 1)) as f64
    }

    fn sweep_ms(&mut self) -> u64 {
        SWEEPS_MS[self.below(SWEEPS_MS.len() as u64) as usize]
    }
}

/// The steps of `cycles` cycles from an open device: each closes it and opens it again. Any three cycles in a row
/// hold at least one of each [`Kind`] in each direction, so a short run tries them all.
pub fn plan(seed: u64, cycles: u64) -> Vec<Step> {
    let mut rng = Rng(seed);
    let mut bags = [Vec::new(), Vec::new()];
    let mut out = Vec::new();
    for cycle in 1..=cycles.min(MAX_CYCLES) {
        for (bag, (from, to)) in bags.iter_mut().zip([(OPEN, CLOSED), (CLOSED, OPEN)]) {
            // Cut up in a new order every three cycles.
            if bag.is_empty() {
                *bag = vec![Kind::Sweep, Kind::Stop, Kind::Reversal];
                let (a, b) = (rng.below(3) as usize, rng.below(2) as usize);
                bag.swap(a, 2);
                bag.swap(b, 1);
            }
            let kind = bag.pop().unwrap_or(Kind::Sweep);
            let moves = moves(&mut rng, kind, from, to);
            out.push(Step { step: out.len() as u64 + 1, cycle, kind, moves });
        }
    }
    out
}

fn moves(rng: &mut Rng, kind: Kind, from: f64, to: f64) -> Vec<Move> {
    // A part of a sweep takes its part of the time.
    let part = |ms: u64, a: f64, b: f64| ((ms as f64 * (b - a).abs() / OPEN) as u64).max(30);
    let end = |rng: &mut Rng, at: f64| Move { to, ms: part(rng.sweep_ms(), at, to), rest: true };
    match kind {
        Kind::Sweep => vec![end(rng, from)],
        Kind::Stop => {
            let at = rng.angle(40, 140);
            let stop = Move { to: at, ms: part(rng.sweep_ms(), from, at), rest: true };
            vec![stop, end(rng, at)]
        }
        Kind::Reversal => {
            let mut out = Vec::new();
            for _ in 0..=rng.below(2) {
                // Far enough to light the other screen in some, not in others.
                let turn = rng.angle(10, 170);
                let ms = rng.sweep_ms();
                out.push(Move { to: turn, ms: part(ms, from, turn), rest: false });
                out.push(Move { to: from, ms: part(ms, turn, from), rest: false });
            }
            out.push(end(rng, from));
            out
        }
    }
}

/// The angles a move sends, `every_ms` apart, and when: the last one is the move's own, at its end.
pub fn angles(from: f64, m: &Move, every_ms: u64) -> Vec<(u64, f64)> {
    let n = (m.ms / every_ms.max(1)).max(1);
    (1..=n).map(|i| (m.ms * i / n, if i == n { m.to } else { (from + (m.to - from) * i as f64 / n as f64).round() })).collect()
}

/// A fault in how the app is laid out.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fault {
    /// `no_window`, `window_size`, `other_screen` or `outside`.
    pub id: &'static str,
    pub finding: String,
    pub evidence: Value,
}

/// A screen's width and height, in the frame's pixels.
pub type Size = (i32, i32);

/// Within half a percent: an iPhone Duo's screens differ by 1.3 % in one direction.
fn same(a: Size, b: Size) -> bool {
    let close = |a: i32, b: i32| (a - b).abs() * 200 <= a.max(b);
    close(a.0, b.0) && close(a.1, b.1)
}

fn size(b: &Bounds) -> Size {
    (b.width, b.height)
}

fn named(n: &Node) -> String {
    let name = n.label.as_deref().or(n.identifier.as_deref()).or(n.value.as_deref()).filter(|t| !t.trim().is_empty());
    name.map_or_else(|| n.key.clone(), |t| format!("\u{201c}{}\u{201d}", t.chars().take(60).collect::<String>()))
}

/// What is wrong with how `app` is laid out on the screen in use, `screen`, when the device's other one is `other` (if known yet):
/// its window doesn't fill the screen, its content has the other screen's size, or something to press lies where
/// nobody can press it.
pub fn layout(frame: &ObserveFrame, app: &str, screen: Size, other: Option<Size>) -> Vec<Fault> {
    let size_of = |(w, h): Size| json!({"width": w, "height": h});
    // A picture-in-picture window is meant to be small, and a dialog's is its own size.
    let window = frame
        .windows
        .iter()
        .filter(|w| w.app.as_deref() == Some(app) && !w.pip)
        .max_by_key(|w| i64::from(w.bounds.width) * i64::from(w.bounds.height));
    let Some(window) = window else {
        return vec![Fault {
            id: "no_window",
            finding: format!("{app} has no window on the screen"),
            evidence: json!({"screen": size_of(screen)}),
        }];
    };
    let mut out = Vec::new();
    let has = size(&window.bounds);
    let covers = |w: Size| f64::from(w.0) * f64::from(w.1) / (f64::from(screen.0) * f64::from(screen.1)).max(1.0);
    let evidence = json!({"window": size_of(has), "screen": size_of(screen), "other_screen": other.map(size_of)});
    // A device whose two screens are one size has no wrong one.
    let other = other.filter(|o| !same(screen, *o));
    if other.is_some_and(|o| same(has, o)) {
        out.push(Fault { id: "window_size", finding: "the app's window still has the other screen's size".into(), evidence });
        return out;
    }
    // Android's bars can take their share of the window; letterboxes take more.
    if !(0.8..=1.05).contains(&covers(has)) {
        let finding = format!("the app's window covers {:.0} % of the screen", covers(has) * 100.0);
        out.push(Fault { id: "window_size", finding, evidence });
        return out;
    }
    let Some(root) = &window.root else { return out };
    if let Some(other) = other
        && let Some(n) = stale(root, screen, other)
    {
        let evidence = json!({"element": n.key, "bounds": n.bounds, "screen": size_of(screen), "other_screen": size_of(other)});
        out.push(Fault { id: "other_screen", finding: format!("{} is laid out for the other screen", named(n)), evidence });
    }
    let mut lost = Vec::new();
    outside(root, screen, &mut lost);
    if let Some(first) = lost.first() {
        let more = match lost.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        let evidence = json!({"elements": lost.iter().take(5).map(|n| json!({"element": n.key, "label": n.label, "bounds": n.bounds})).collect::<Vec<_>>(),
            "count": lost.len(), "screen": size_of(screen)});
        let finding = format!("{}{more} can be pressed but lies outside the screen", named(first));
        out.push(Fault { id: "outside", finding, evidence });
    }
    out
}

/// The node laid out for the `other` screen: of its size, or of as much of it as `screen` shows (Android cuts a view's
/// box to its parent's) with nothing beside it. A pane of a layout that fits has another next to it.
fn stale(root: &Node, screen: Size, other: Size) -> Option<&Node> {
    let all = root.walk();
    let shown: Vec<(&Node, Bounds)> = all.into_iter().filter(|n| n.visible).filter_map(|n| n.bounds.map(|b| (n, b))).collect();
    if let Some((n, _)) = shown.iter().find(|(_, b)| same(size(b), other)) {
        return Some(n);
    }
    let cut = (other.0.min(screen.0), other.1.min(screen.1));
    if same(cut, screen) {
        return None;
    }
    let (n, page) = shown.iter().find(|(_, b)| (b.x, b.y) == (0, 0) && same(size(b), cut))?;
    let inside = |b: &Bounds| b.x + b.width <= page.width && b.y + b.height <= page.height;
    // Its ancestors, which hold it, are larger; anything else out there is content the app did lay out.
    let holds = |b: &Bounds| b.x <= 0 && b.y <= 0 && b.width >= page.width && b.height >= page.height;
    shown.iter().all(|(_, b)| b.width == 0 || b.height == 0 || inside(b) || holds(b)).then_some(*n)
}

fn pressable(n: &Node) -> bool {
    let role = matches!(
        n.role,
        Role::Button | Role::Link | Role::TextField | Role::Switch | Role::Checkbox | Role::Radio | Role::Slider | Role::Tab
    );
    n.visible && n.enabled != Some(false) && role
}

/// The pressable nodes whose middle is off `screen`. What a list or a scroll view holds is skipped: its items go on
/// beyond its edge, and scrolling brings them.
fn outside<'a>(n: &'a Node, screen: Size, out: &mut Vec<&'a Node>) {
    if matches!(n.role, Role::List | Role::ScrollView) {
        return;
    }
    if let Some(b) = n.bounds.filter(|b| b.width > 0 && b.height > 0 && pressable(n)) {
        let (x, y) = b.center();
        if !(0..screen.0).contains(&x) || !(0..screen.1).contains(&y) {
            out.push(n);
        }
    }
    for c in &n.children {
        outside(c, screen, out);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const INNER: Size = (2853, 2007);
    const OUTER: Size = (1398, 2034);

    #[test]
    fn a_seed_makes_one_plan_that_tries_everything() {
        let steps = plan(7, 30);
        assert_eq!(steps, plan(7, 30));
        assert_ne!(steps, plan(8, 30));
        assert_eq!((steps.len(), steps[59].step, steps[59].cycle), (60, 60, 30));
        assert_eq!(plan(7, 3), steps[..6], "a shorter run is the start of a longer one");
        for three in steps.chunks(6) {
            for kind in [Kind::Sweep, Kind::Stop, Kind::Reversal] {
                let ways: Vec<u64> = three.iter().filter(|s| s.kind == kind).map(|s| s.step % 2).collect();
                assert_eq!(ways.len(), 2, "{kind:?} in {three:?}");
                assert_ne!(ways[0], ways[1], "one each way");
            }
        }
        for s in &steps {
            let end = if s.step % 2 == 1 { CLOSED } else { OPEN };
            let last = s.moves.last().unwrap();
            assert!(last.to == end && last.rest, "{s:?}");
            assert!(s.moves.iter().all(|m| (CLOSED..=OPEN).contains(&m.to) && (30..=1_000).contains(&m.ms)), "{s:?}");
            let rests = s.moves.iter().filter(|m| m.rest).count();
            assert_eq!(rests, if s.kind == Kind::Stop { 2 } else { 1 });
        }
        assert!(plan(7, u64::MAX).len() as u64 == 2 * MAX_CYCLES);
    }

    #[test]
    fn a_move_is_sent_in_even_parts_and_ends_where_it_says() {
        let m = Move { to: 0.0, ms: 120, rest: true };
        assert_eq!(angles(180.0, &m, 30), [(30, 135.0), (60, 90.0), (90, 45.0), (120, 0.0)]);
        assert_eq!(angles(180.0, &Move { to: 55.0, ms: 10, rest: false }, 30), [(10, 55.0)]);
    }

    fn node(role: &str, label: &str, [x, y, width, height]: [i32; 4], children: Vec<Value>) -> Value {
        json!({"key": format!("k/{label}"), "role": role, "label": label, "bounds": {"x": x, "y": y, "width": width, "height": height}, "children": children})
    }

    fn frame(window: Size, children: Vec<Value>) -> ObserveFrame {
        let bounds = json!({"x": 0, "y": 0, "width": window.0, "height": window.1});
        let root = node("group", "root", [0, 0, window.0, window.1], children);
        serde_json::from_value(json!({"wire": 1, "frame": "observe", "platform": "ios", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "axserver",
            "read_ms": 1, "displays": [], "windows": [
                {"id": 1, "kind": "app", "app": "com.example", "display": 0, "layer": 1, "active": true, "focused": true, "pip": false, "hash": "", "bounds": bounds, "root": root},
                {"id": 2, "kind": "app", "app": "com.example", "display": 0, "layer": 2, "active": false, "focused": false, "pip": true, "hash": "", "bounds": {"x": 0, "y": 0, "width": 9000, "height": 9000}}]}))
        .unwrap()
    }

    fn faults(f: &ObserveFrame, screen: Size, other: Size) -> Vec<&'static str> {
        layout(f, "com.example", screen, Some(other)).iter().map(|f| f.id).collect()
    }

    #[test]
    fn a_layout_that_fits_has_no_fault() {
        let half = node("group", "column", [0, 0, 1426, 2007], vec![node("button", "Go", [10, 10, 200, 80], vec![])]);
        let list = node("list", "rows", [0, 0, 2853, 2007], vec![node("button", "Row 90", [0, 9000, 2853, 90], vec![])]);
        assert!(faults(&frame(INNER, vec![half, list]), INNER, OUTER).is_empty());
        assert!(faults(&frame((1080, 2092 - 130), vec![]), (1080, 2092), (2208, 1840)).is_empty(), "less the system bars");
        // A device whose screens are one size has no wrong one.
        assert!(faults(&frame(INNER, vec![node("group", "all", [0, 0, 2853, 2007], vec![])]), INNER, INNER).is_empty());
    }

    #[test]
    fn the_wrong_screens_layout_is_named() {
        assert_eq!(faults(&frame(INNER, vec![]), OUTER, INNER), ["window_size"]);
        assert_eq!(faults(&frame((1204, 2007), vec![]), INNER, OUTER), ["window_size"], "letterboxed");
        let stale = vec![node("group", "page", [0, 0, 1398, 2034], vec![])];
        assert_eq!(faults(&frame(INNER, stale), INNER, OUTER), ["other_screen"]);
        let stale = vec![node("group", "page", [0, 0, 2853, 2007], vec![node("button", "Buy", [2400, 1800, 300, 100], vec![])])];
        let f = frame(OUTER, stale);
        assert_eq!(faults(&f, OUTER, INNER), ["other_screen", "outside"]);
        assert!(layout(&f, "com.example", OUTER, Some(INNER))[1].finding.starts_with("\u{201c}Buy\u{201d} can be pressed"));
        assert_eq!(layout(&f, "com.other", OUTER, None)[0].id, "no_window");
    }

    #[test]
    fn a_page_cut_to_its_parent_is_still_the_other_screens() {
        let (closed, open) = ((1080, 2092), (2208, 1840));
        let page = |more: Vec<Value>| {
            let mut kids = vec![node("group", "page", [0, 0, 1080, 1840], vec![node("button", "Go", [40, 40, 200, 90], vec![])])];
            kids.extend(more);
            kids
        };
        assert_eq!(faults(&frame(open, page(vec![])), open, closed), ["other_screen"], "opened");
        assert_eq!(faults(&frame(closed, page(vec![])), closed, open), ["other_screen"], "closed");
        let detail = node("text", "Detail", [1100, 40, 900, 90], vec![]);
        assert!(faults(&frame(open, page(vec![detail])), open, closed).is_empty(), "a pane with another beside it");
        let bar = node("button", "Home", [0, 1900, 500, 150], vec![]);
        assert!(faults(&frame(closed, page(vec![bar])), closed, open).is_empty(), "a page over a bar");
    }

    #[test]
    fn only_what_shows_and_can_be_pressed_counts_as_outside() {
        let mut hidden = node("button", "Hidden", [5000, 0, 10, 10], vec![]);
        hidden["visible"] = json!(false);
        let mut off = node("button", "Off", [5000, 0, 10, 10], vec![]);
        off["enabled"] = json!(false);
        let kids = vec![hidden, off, node("text", "Words", [5000, 0, 10, 10], vec![]), node("button", "Flat", [5000, 0, 0, 0], vec![])];
        assert!(faults(&frame(INNER, kids), INNER, OUTER).is_empty());
    }
}
