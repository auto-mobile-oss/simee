//! The stage as a split tree (#1457, epic #1461): pure logic, no Rune and no devices.
//!
//! The stage is a binary tree. A leaf is a [`Pane`] showing one device (or none yet), in 2D or 3D;
//! an inner node is a [`Split`] of two subtrees side by side ([`Axis::Row`]) or one above the other
//! ([`Axis::Column`]), with the share of the room its first child takes. One pane is focused: the
//! window's keys, inspector and Tools pane follow it ([`crate::split_view`] does that part).
//!
//! Everything here is a function of the tree and, for geometry, a rectangle in points: splitting a
//! pane toward an edge, closing one (its sibling takes the room), a divider's share held so neither
//! side gets narrower than [`MIN_PANE`], moving focus to the pane beside the focused one, where a
//! drop lands in a pane ([`zone_at`]) and what a drop of a device or of another pane does there
//! (#1458). The tree serializes as it is into the settings; [`Tree::repair`] makes a file that was
//! edited by hand, or written by another build, a tree this one can draw.
//!
//! Every pop-out window (#1459) owns a `Tree` too; a pane moving between windows is a
//! [`Tree::lift`] in one and a [`Tree::receive`] in the other ([`crate::windows`] says where a drag
//! lands). See docs/design/desktop-split-view.md.

use serde::{Deserialize, Serialize};

/// A pane's id: unique in its tree, kept across runs (the settings hold it).
pub type PaneId = u32;

/// Points between two panes: the divider a drag resizes them by.
pub const DIVIDER: f32 = 6.0;

/// The narrowest (or shortest) a pane gets by a divider's drag, in points.
pub const MIN_PANE: f32 = 160.0;

/// The smallest share a split gives either side, whatever the room: a file can't hide a pane.
pub const MIN_RATIO: f32 = 0.05;

/// How far into a pane its edge zones reach for a drop: this share of its width (or height)...
pub const EDGE_SHARE: f32 = 0.25;
/// ...and at most this many points, so a wide pane's middle is still a big target.
pub const EDGE_MAX: f32 = 140.0;

/// How a split lays its two children out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Side by side: the first on the left.
    Row,
    /// One above the other: the first on top.
    Column,
}

/// A side of a pane: where a split puts the new pane, where a drop near an edge goes, and which
/// way focus moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];

    /// The split that puts a pane on this side of another.
    pub fn axis(self) -> Axis {
        match self {
            Edge::Left | Edge::Right => Axis::Row,
            Edge::Top | Edge::Bottom => Axis::Column,
        }
    }

    /// Whether a pane on this side comes first in its split.
    fn first(self) -> bool {
        matches!(self, Edge::Left | Edge::Top)
    }

    /// What a menu or a tooltip calls it.
    pub fn label(self) -> &'static str {
        match self {
            Edge::Left => "left",
            Edge::Right => "right",
            Edge::Top => "above",
            Edge::Bottom => "below",
        }
    }
}

/// Where in a pane a drop lands: its middle replaces what it shows (or swaps two panes), an edge
/// splits it toward that edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Center,
    Edge(Edge),
}

/// One pane: the device it shows (by UDID or AVD name; `None` for an empty pane), whether it
/// shows it in 3D, and its 3D camera as last left (#1460).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pane {
    pub id: PaneId,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub view3d: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Pose>,
}

impl Pane {
    pub fn new(id: PaneId, device: Option<String>, view3d: bool) -> Pane {
        Pane { id, device, view3d, camera: None }
    }
}

/// A 3D pane's camera at rest, as the settings keep it (#1460): the orbit (`yaw`, `pitch`,
/// radians), the zoom (stops), the pan (slot heights), how far it frames the screen 1:1, and the
/// device's turn (`flip`, `spin`, radians). Plain numbers: `split_view` makes the scene's `View`
/// from it and reads one back into it, so this file needs nothing of the scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pose {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub one_to_one: f32,
    pub flip: f32,
    pub spin: f32,
}

/// The widest pan, zoom and turn a saved pose keeps (slot heights, stops, radians): past these a
/// hand-edited file holds a camera lost off the stage.
const POSE_PAN: f32 = 4.0;
const POSE_ZOOM: f32 = 8.0;
const POSE_TURN: f32 = 64.0 * std::f32::consts::PI;

impl Pose {
    /// Every number finite and in reach: one that isn't finite is the default's (0), and one past
    /// its range is held to it. The scene holds pitch and zoom again as it moves the camera; this
    /// keeps a file from carrying a camera nothing can draw.
    pub fn repaired(self) -> Pose {
        let held = |v: f32, lo: f32, hi: f32| if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
        let half_pi = std::f32::consts::FRAC_PI_2;
        Pose {
            yaw: held(self.yaw, -POSE_TURN, POSE_TURN),
            pitch: held(self.pitch, -half_pi, half_pi),
            zoom: held(self.zoom, -POSE_ZOOM, POSE_ZOOM),
            pan: self.pan.map(|p| held(p, -POSE_PAN, POSE_PAN)),
            one_to_one: held(self.one_to_one, 0.0, 1.0),
            flip: held(self.flip, -POSE_TURN, POSE_TURN),
            spin: held(self.spin, -POSE_TURN, POSE_TURN),
        }
    }
}

/// Two subtrees and the share of the room the first takes (`0..1`, the divider aside).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub axis: Axis,
    pub ratio: f32,
    pub first: Box<Node>,
    pub second: Box<Node>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Pane(Pane),
    Split(Split),
}

/// A divider as laid out: the split it resizes (its [`Tree::split_at`] path), its axis, its own
/// rectangle, and the split's whole rectangle (a drag's ratio is a share of it).
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub path: String,
    pub axis: Axis,
    pub rect: [f32; 4],
    pub room: [f32; 4],
    pub ratio: f32,
}

/// Where everything goes in a rectangle: each pane's rectangle in tree order, and the dividers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub panes: Vec<(PaneId, [f32; 4])>,
    pub dividers: Vec<Divider>,
}

impl Layout {
    pub fn rect(&self, id: PaneId) -> Option<[f32; 4]> {
        self.panes.iter().find(|(p, _)| *p == id).map(|(_, r)| *r)
    }
}

/// The stage's panes and which one is focused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    pub root: Node,
    pub focus: PaneId,
}

impl Default for Tree {
    fn default() -> Self {
        Tree::new(None)
    }
}

/// The room a split gives its first child: `ratio` of what the divider leaves.
fn first_extent(extent: f32, ratio: f32) -> f32 {
    (extent - DIVIDER).max(0.0) * ratio
}

/// `ratio` held so that neither side of a split `extent` points long is shorter than
/// [`MIN_PANE`] (or [`MIN_RATIO`] of it, in a small room). A room too small for two minimums
/// splits evenly. Not a number is an even split.
pub fn clamp_ratio(ratio: f32, extent: f32) -> f32 {
    if !ratio.is_finite() {
        return 0.5;
    }
    let room = (extent - DIVIDER).max(0.0);
    let least = if room > 0.0 { (MIN_PANE / room).max(MIN_RATIO) } else { MIN_RATIO };
    if least >= 0.5 { 0.5 } else { ratio.clamp(least, 1.0 - least) }
}

/// Where a point lands in a pane at `rect`: an edge zone when it is within [`EDGE_SHARE`] of that
/// side (at most [`EDGE_MAX`] points), nearest edge first; otherwise its middle. `None` outside.
pub fn zone_at([x, y, w, h]: [f32; 4], [px, py]: [f32; 2]) -> Option<Zone> {
    if w <= 0.0 || h <= 0.0 || px < x || py < y || px > x + w || py > y + h {
        return None;
    }
    let band_w = (w * EDGE_SHARE).min(EDGE_MAX);
    let band_h = (h * EDGE_SHARE).min(EDGE_MAX);
    // How deep into each edge's band the point is: under 1 is inside it.
    let depth = [
        (Edge::Left, (px - x) / band_w),
        (Edge::Right, (x + w - px) / band_w),
        (Edge::Top, (py - y) / band_h),
        (Edge::Bottom, (y + h - py) / band_h),
    ];
    let (edge, d) = depth.into_iter().fold((Edge::Left, f32::INFINITY), |best, e| if e.1 < best.1 { e } else { best });
    Some(if d < 1.0 { Zone::Edge(edge) } else { Zone::Center })
}

/// The part of `rect` a drop in `zone` would take: all of it for the middle, the half toward an
/// edge for an edge (what the highlight shows).
pub fn zone_rect([x, y, w, h]: [f32; 4], zone: Zone) -> [f32; 4] {
    match zone {
        Zone::Center => [x, y, w, h],
        Zone::Edge(Edge::Left) => [x, y, w / 2.0, h],
        Zone::Edge(Edge::Right) => [x + w / 2.0, y, w / 2.0, h],
        Zone::Edge(Edge::Top) => [x, y, w, h / 2.0],
        Zone::Edge(Edge::Bottom) => [x, y + h / 2.0, w, h / 2.0],
    }
}

/// What a pane's title bar has room for (#1545). The name always truncates; the rest goes into the
/// pane menu (which has every one of them) as the pane narrows, in [`TitleFit::DROP`]'s order, so
/// nothing runs past the pane's edge or over the name. Close goes last but one, since the menu has
/// it too, and the menu's button last of all: only a title narrower than that button
/// ([`TITLE_BUTTON_MIN`]) has no button, and its title still focuses it and ⌘⌥W closes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleFit {
    /// The device's platform (`iPadOS`).
    pub badge: bool,
    /// The environment a 3D pane is lit by.
    pub env: bool,
    pub view3d: bool,
    pub split_right: bool,
    pub split_down: bool,
    /// The pane menu's button.
    pub menu: bool,
    pub close: bool,
    /// Tight padding and no room kept for the name: the step before the menu's button goes.
    pub tight: bool,
}

/// A title bar's padding at its left and right, and between its items...
pub const TITLE_PAD: (f32, f32) = (10.0, 4.0);
pub const TITLE_GAP: f32 = 4.0;
/// ...and a tight one's.
pub const TITLE_PAD_TIGHT: (f32, f32) = (6.0, 2.0);
pub const TITLE_GAP_TIGHT: f32 = 0.0;
/// A title button: a 13 pt icon in 5 pt of padding each side.
pub const TITLE_BUTTON_W: f32 = 23.0;
/// The narrowest title a button is drawn in (the menu's, the last to go): one in tight padding.
pub const TITLE_BUTTON_MIN: f32 = TITLE_PAD_TIGHT.0 + TITLE_BUTTON_W + TITLE_PAD_TIGHT.1;
/// The name's share of a narrow title: below this the buttons go first, then the name truncates.
pub const TITLE_NAME_MIN: f32 = 48.0;
/// Points per character of the platform badge (12 pt mono) and of the environment's label (12 pt
/// label, in 6 pt of padding each side): estimates on the generous side, since the badge and
/// label also truncate when an estimate falls short.
const BADGE_CHAR_W: f32 = 7.5;
const ENV_CHAR_W: f32 = 7.0;
const ENV_PAD: f32 = 12.0;

impl TitleFit {
    /// Everything: a pane not laid out yet, or one with the room.
    pub const ALL: TitleFit =
        TitleFit { badge: true, env: true, view3d: true, split_right: true, split_down: true, menu: true, close: true, tight: false };

    /// The name alone, tightly: the narrowest title.
    pub const BARE: TitleFit =
        TitleFit { badge: false, env: false, view3d: false, split_right: false, split_down: false, menu: false, close: false, tight: true };

    /// The order a narrowing title gives items up in: the longest and least needed first; the
    /// actions before the platform, which says what the truncated name may not; then the room
    /// around the name, Close (the menu has it), and last the menu's button, the way to everything.
    pub const DROP: [fn(&mut TitleFit); 8] = [
        |f| f.env = false,
        |f| f.split_down = false,
        |f| f.split_right = false,
        |f| f.view3d = false,
        |f| f.badge = false,
        |f| f.tight = true,
        |f| f.close = false,
        |f| f.menu = false,
    ];

    /// Whether anything went into the pane menu.
    pub fn collapsed(&self) -> bool {
        *self != TitleFit::ALL
    }

    /// The padding at the title's left and right, and between its items.
    pub fn padding(&self) -> ((f32, f32), f32) {
        if self.tight { (TITLE_PAD_TIGHT, TITLE_GAP_TIGHT) } else { (TITLE_PAD, TITLE_GAP) }
    }

    /// The title's width with these items, the name at its minimum: `badge` and `env` are their
    /// labels' lengths in characters, if the pane has them.
    fn width(&self, badge: Option<usize>, env: Option<usize>) -> f32 {
        let ((left, right), gap) = self.padding();
        let item = |w: f32| w + gap;
        let mut w = left + right + if self.tight { 0.0 } else { TITLE_NAME_MIN };
        w += badge.filter(|_| self.badge).map_or(0.0, |n| item(n as f32 * BADGE_CHAR_W));
        w += env.filter(|_| self.env).map_or(0.0, |n| item(n as f32 * ENV_CHAR_W + ENV_PAD));
        let buttons = [self.view3d, self.split_right, self.split_down, self.menu, self.close];
        w += buttons.iter().filter(|on| **on).count() as f32 * item(TITLE_BUTTON_W);
        w
    }
}

/// What a title `width` points wide shows (`None`: not laid out yet, so everything); `badge` and
/// `env` are the lengths of its platform's and environment's labels, if it has them.
pub fn title_fit(width: Option<f32>, badge: Option<usize>, env: Option<usize>) -> TitleFit {
    let mut fit = TitleFit::ALL;
    let Some(width) = width else { return fit };
    if width < TITLE_BUTTON_MIN {
        return TitleFit::BARE;
    }
    for drop in TitleFit::DROP {
        if fit.width(badge, env) <= width {
            break;
        }
        drop(&mut fit);
    }
    fit
}

impl Node {
    fn panes<'a>(&'a self, out: &mut Vec<&'a Pane>) {
        match self {
            Node::Pane(p) => out.push(p),
            Node::Split(s) => {
                s.first.panes(out);
                s.second.panes(out);
            }
        }
    }

    fn each<'a>(&'a self, f: &mut impl FnMut(&'a Pane)) {
        match self {
            Node::Pane(p) => f(p),
            Node::Split(s) => {
                s.first.each(f);
                s.second.each(f);
            }
        }
    }

    fn each_mut(&mut self, f: &mut impl FnMut(&mut Pane)) {
        match self {
            Node::Pane(p) => f(p),
            Node::Split(s) => {
                s.first.each_mut(f);
                s.second.each_mut(f);
            }
        }
    }

    fn find(&self, id: PaneId) -> Option<&Pane> {
        match self {
            Node::Pane(p) => (p.id == id).then_some(p),
            Node::Split(s) => s.first.find(id).or_else(|| s.second.find(id)),
        }
    }

    /// Whether any pane satisfies `f`, without collecting them.
    fn any(&self, f: &impl Fn(&Pane) -> bool) -> bool {
        match self {
            Node::Pane(p) => f(p),
            Node::Split(s) => s.first.any(f) || s.second.any(f),
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        match self {
            Node::Pane(p) => (p.id == id).then_some(p),
            Node::Split(s) => s.first.pane_mut(id).or_else(|| s.second.pane_mut(id)),
        }
    }

    fn contains(&self, id: PaneId) -> bool {
        match self {
            Node::Pane(p) => p.id == id,
            Node::Split(s) => s.first.contains(id) || s.second.contains(id),
        }
    }

    fn first_pane(&self) -> &Pane {
        match self {
            Node::Pane(p) => p,
            Node::Split(s) => s.first.first_pane(),
        }
    }

    /// Replaces the leaf `id` with what `f` makes of it; true when it was found.
    fn replace(&mut self, id: PaneId, f: &mut dyn FnMut(Node) -> Node) -> bool {
        match self {
            Node::Pane(p) if p.id == id => {
                let leaf = std::mem::replace(self, Node::Pane(Pane::new(0, None, false)));
                *self = f(leaf);
                true
            }
            Node::Pane(_) => false,
            Node::Split(s) => s.first.replace(id, f) || s.second.replace(id, f),
        }
    }

    /// Removes leaf `id`: its parent split becomes its sibling. Returns the sibling's first pane
    /// (where focus goes) when it was found and wasn't the root.
    fn remove(&mut self, id: PaneId) -> Option<PaneId> {
        let Node::Split(s) = self else { return None };
        let take = |n: &mut Box<Node>| std::mem::replace(n.as_mut(), Node::Pane(Pane::new(0, None, false)));
        if matches!(s.first.as_ref(), Node::Pane(p) if p.id == id) {
            let rest = take(&mut s.second);
            let to = rest.first_pane().id;
            *self = rest;
            return Some(to);
        }
        if matches!(s.second.as_ref(), Node::Pane(p) if p.id == id) {
            let rest = take(&mut s.first);
            // The pane that was beside it: the sibling's last, nearest the closed one.
            let mut all = Vec::new();
            rest.panes(&mut all);
            let to = all.last().map_or(rest.first_pane().id, |p| p.id);
            *self = rest;
            return Some(to);
        }
        s.first.remove(id).or_else(|| s.second.remove(id))
    }

    fn layout(&self, [x, y, w, h]: [f32; 4], path: &mut String, out: &mut Layout) {
        match self {
            Node::Pane(p) => out.panes.push((p.id, [x, y, w, h])),
            Node::Split(s) => {
                let (a, d, b) = match s.axis {
                    Axis::Row => {
                        let fw = first_extent(w, s.ratio);
                        ([x, y, fw, h], [x + fw, y, DIVIDER.min(w), h], [x + fw + DIVIDER, y, (w - fw - DIVIDER).max(0.0), h])
                    }
                    Axis::Column => {
                        let fh = first_extent(h, s.ratio);
                        ([x, y, w, fh], [x, y + fh, w, DIVIDER.min(h)], [x, y + fh + DIVIDER, w, (h - fh - DIVIDER).max(0.0)])
                    }
                };
                out.dividers.push(Divider { path: path.clone(), axis: s.axis, rect: d, room: [x, y, w, h], ratio: s.ratio });
                path.push('0');
                s.first.layout(a, path, out);
                path.pop();
                path.push('1');
                s.second.layout(b, path, out);
                path.pop();
            }
        }
    }

    fn repair(&mut self, seen: &mut Vec<PaneId>, next: &mut PaneId) {
        match self {
            Node::Pane(p) => {
                if p.id == 0 || seen.contains(&p.id) {
                    p.id = *next;
                    *next += 1;
                }
                seen.push(p.id);
                p.camera = p.camera.map(Pose::repaired);
            }
            Node::Split(s) => {
                s.ratio = if s.ratio.is_finite() { s.ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO) } else { 0.5 };
                s.first.repair(seen, next);
                s.second.repair(seen, next);
            }
        }
    }
}

impl Tree {
    /// One pane showing `device`.
    pub fn new(device: Option<String>) -> Tree {
        Tree { root: Node::Pane(Pane::new(1, device, false)), focus: 1 }
    }

    /// The panes in order: left to right, top to bottom within each split.
    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        self.root.panes(&mut out);
        out
    }

    /// Calls `f` on each pane in order, without collecting them.
    pub fn each_pane<'a>(&'a self, mut f: impl FnMut(&'a Pane)) {
        self.root.each(&mut f);
    }

    /// Calls `f` on each pane in order, to change it (no allocation).
    pub fn each_pane_mut(&mut self, mut f: impl FnMut(&mut Pane)) {
        self.root.each_mut(&mut f);
    }

    /// Whether pane `id` is in the tree (no allocation: it runs every poll).
    pub fn has_pane(&self, id: PaneId) -> bool {
        self.root.any(&|p| p.id == id)
    }

    /// Whether some pane shows `device` (no allocation).
    pub fn shows(&self, device: &str) -> bool {
        self.root.any(&|p| p.device.as_deref() == Some(device))
    }

    pub fn len(&self) -> usize {
        self.panes().len()
    }

    /// More than one pane: the stage draws the tree, not the one screen.
    pub fn is_split(&self) -> bool {
        matches!(self.root, Node::Split(_))
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.root.find(id)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.root.pane_mut(id)
    }

    pub fn focused(&self) -> &Pane {
        self.pane(self.focus).unwrap_or_else(|| self.root.first_pane())
    }

    pub fn focused_mut(&mut self) -> &mut Pane {
        let id = self.focused().id;
        self.root.pane_mut(id).expect("the focused pane is in the tree")
    }

    /// Focuses pane `id`; false when there's no such pane.
    pub fn focus(&mut self, id: PaneId) -> bool {
        let found = self.root.contains(id);
        if found {
            self.focus = id;
        }
        found
    }

    /// A new pane's id: one past the largest.
    fn next_id(&self) -> PaneId {
        self.panes().iter().map(|p| p.id).max().unwrap_or(0) + 1
    }

    /// Splits pane `id` toward `edge`: the new pane (showing `device`, in 3D when `view3d`) takes
    /// that side, half the room. Returns the new pane's id; focus stays where it was.
    pub fn split(&mut self, id: PaneId, edge: Edge, device: Option<String>, view3d: bool) -> Option<PaneId> {
        let new = self.next_id();
        let mut fresh = Some(Node::Pane(Pane::new(new, device, view3d)));
        let found = self.root.replace(id, &mut |old| {
            let fresh = fresh.take().expect("one replacement");
            let (first, second) = if edge.first() { (fresh, old) } else { (old, fresh) };
            Node::Split(Split { axis: edge.axis(), ratio: 0.5, first: Box::new(first), second: Box::new(second) })
        });
        found.then_some(new)
    }

    /// Closes pane `id`: the pane beside it takes its room (and focus, when it had it). The last
    /// pane can't close.
    pub fn close(&mut self, id: PaneId) -> bool {
        let Some(to) = self.root.remove(id) else { return false };
        if self.focus == id || !self.root.contains(self.focus) {
            self.focus = to;
        }
        true
    }

    /// The split at `path` (`""` the root, then `0` first and `1` second per level).
    pub fn split_at(&mut self, path: &str) -> Option<&mut Split> {
        let mut node = &mut self.root;
        for step in path.chars() {
            let Node::Split(s) = node else { return None };
            node = if step == '0' { s.first.as_mut() } else { s.second.as_mut() };
        }
        match node {
            Node::Split(s) => Some(s),
            Node::Pane(_) => None,
        }
    }

    /// Sets the split at `path` to `ratio` of a room `extent` points long, held by [`clamp_ratio`].
    /// Returns the ratio it took.
    pub fn resize(&mut self, path: &str, ratio: f32, extent: f32) -> Option<f32> {
        let s = self.split_at(path)?;
        s.ratio = clamp_ratio(ratio, extent);
        Some(s.ratio)
    }

    /// Sets the split at `path` to `ratio`, held only to `0.0..=1.0` (not a number: an even split):
    /// the divider's own minimums ([`MIN_PANE`], held by rune-kit's `SplitPane`) already bounded it.
    pub fn set_ratio(&mut self, path: &str, ratio: f32) -> Option<f32> {
        let s = self.split_at(path)?;
        s.ratio = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 };
        Some(s.ratio)
    }

    /// Where every pane and divider goes in `rect`.
    pub fn layout(&self, rect: [f32; 4]) -> Layout {
        let mut out = Layout::default();
        self.root.layout(rect, &mut String::new(), &mut out);
        out
    }

    /// The pane beside pane `id` toward `edge` in `rect`: of the panes past that side that overlap
    /// it across, the nearest, then the one overlapping it most, then the first.
    pub fn neighbor(&self, id: PaneId, edge: Edge, rect: [f32; 4]) -> Option<PaneId> {
        let layout = self.layout(rect);
        let [x, y, w, h] = layout.rect(id)?;
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
        let mut best: Option<(f32, f32, PaneId)> = None;
        for &(other, [ox, oy, ow, oh]) in &layout.panes {
            if other == id {
                continue;
            }
            let (gap, across) = match edge {
                Edge::Left => (x - (ox + ow), overlap(y, y + h, oy, oy + oh)),
                Edge::Right => (ox - (x + w), overlap(y, y + h, oy, oy + oh)),
                Edge::Top => (y - (oy + oh), overlap(x, x + w, ox, ox + ow)),
                Edge::Bottom => (oy - (y + h), overlap(x, x + w, ox, ox + ow)),
            };
            if gap < -0.5 || across <= 0.0 {
                continue;
            }
            let better = best.is_none_or(|(g, a, _)| gap < g - 0.5 || ((gap - g).abs() <= 0.5 && across > a));
            if better {
                best = Some((gap, across, other));
            }
        }
        best.map(|(_, _, p)| p)
    }

    /// The pane after (or before) the focused one in order, round the end.
    pub fn cycle(&self, forward: bool) -> PaneId {
        let panes = self.panes();
        let at = panes.iter().position(|p| p.id == self.focus).unwrap_or(0);
        let n = panes.len();
        panes[if forward { (at + 1) % n } else { (at + n - 1) % n }].id
    }

    /// The devices on screen, each once, in pane order: what streams.
    pub fn devices(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for d in self.panes().into_iter().filter_map(|p| p.device.as_ref()) {
            if !out.contains(d) {
                out.push(d.clone());
            }
        }
        out
    }

    /// The panes showing `device`, the focused one first.
    pub fn panes_of(&self, device: &str) -> Vec<PaneId> {
        let mut out: Vec<PaneId> = self.panes().into_iter().filter(|p| p.device.as_deref() == Some(device)).map(|p| p.id).collect();
        out.sort_by_key(|&p| p != self.focus);
        out
    }

    /// Swaps what panes `a` and `b` show (device and view); their places stay, and so do their
    /// cameras (a pane's camera is its place's, as the window keeps it live).
    pub fn swap(&mut self, a: PaneId, b: PaneId) -> bool {
        if a == b {
            return false;
        }
        let (Some(pa), Some(pb)) = (self.pane(a).cloned(), self.pane(b).cloned()) else { return false };
        let pane = self.pane_mut(a).expect("found above");
        (pane.device, pane.view3d) = (pb.device, pb.view3d);
        let pane = self.pane_mut(b).expect("found above");
        (pane.device, pane.view3d) = (pa.device, pa.view3d);
        true
    }

    /// A device dropped on pane `target` at `zone` (#1458): its middle shows it there (in the
    /// pane's view); an edge splits the pane toward it with the device in the new pane. Returns
    /// the pane that shows it, which takes focus.
    pub fn drop_device(&mut self, target: PaneId, zone: Zone, device: &str) -> Option<PaneId> {
        let shown = match zone {
            Zone::Center => {
                self.pane_mut(target)?.device = Some(device.to_owned());
                target
            }
            Zone::Edge(edge) => self.split(target, edge, Some(device.to_owned()), false)?,
        };
        self.focus = shown;
        Some(shown)
    }

    /// Pane `from` dragged onto pane `target` at `zone` (#1458): onto its middle, the two swap;
    /// onto an edge, `from` leaves its place (its sibling takes the room) and splits `target`
    /// toward that edge. Returns where `from`'s device is now, which takes focus. A pane dropped
    /// on itself, or the last pane on an edge of itself, changes nothing.
    pub fn move_pane(&mut self, from: PaneId, target: PaneId, zone: Zone) -> Option<PaneId> {
        if from == target {
            return None;
        }
        let moved = self.pane(from)?.clone();
        self.pane(target)?;
        let to = match zone {
            Zone::Center => {
                self.swap(from, target);
                target
            }
            Zone::Edge(edge) => {
                self.close(from);
                let to = self.split(target, edge, moved.device, moved.view3d)?;
                // Its camera goes with it to its new place.
                self.pane_mut(to)?.camera = moved.camera;
                to
            }
        };
        self.focus = to;
        Some(to)
    }

    /// Takes pane `id` out of this tree (for another window's, #1459): what it showed. The last
    /// pane can't leave.
    pub fn take(&mut self, id: PaneId) -> Option<Pane> {
        let pane = self.pane(id)?.clone();
        self.close(id).then_some(pane)
    }

    /// A pane from another tree dropped on pane `target` at `zone` (#1459): as [`Tree::drop_device`],
    /// keeping its view and its camera.
    pub fn drop_pane(&mut self, target: PaneId, zone: Zone, pane: Pane) -> Option<PaneId> {
        let device = pane.device.clone()?;
        let to = self.drop_device(target, zone, &device)?;
        let arrived = self.pane_mut(to)?;
        (arrived.view3d, arrived.camera) = (pane.view3d, pane.camera);
        Some(to)
    }

    /// One pane showing nothing: a window with nothing in it.
    pub fn is_empty(&self) -> bool {
        !self.is_split() && self.focused().device.is_none()
    }

    /// Takes pane `id` out to move it to another window (#1459): [`Tree::take`], except that the
    /// last pane leaves an empty pane behind (the window then has nothing in it, [`Tree::is_empty`]).
    pub fn lift(&mut self, id: PaneId) -> Option<Pane> {
        if self.is_split() {
            return self.take(id);
        }
        let pane = self.pane_mut(id)?;
        let lifted = pane.clone();
        (pane.device, pane.view3d) = (None, false);
        lifted.device.is_some().then_some(lifted)
    }

    /// `device` leaves this window for another (#1459): every pane showing it closes, and the
    /// last pane, when it showed it, is left empty. True when a pane showed it.
    pub fn remove_device(&mut self, device: &str) -> bool {
        let panes = self.panes_of(device);
        for &id in &panes {
            if !self.close(id)
                && let Some(p) = self.pane_mut(id)
            {
                (p.device, p.view3d) = (None, false);
            }
        }
        !panes.is_empty()
    }

    /// A pane arriving from another window (#1459): dropped on `target` when the drag named one;
    /// from a menu (no target), into the focused pane when it is empty, else beside it on the
    /// right. Returns the pane that shows it, which takes focus.
    pub fn receive(&mut self, pane: Pane, target: Option<(PaneId, Zone)>) -> Option<PaneId> {
        let target = target.filter(|(id, _)| self.pane(*id).is_some()).unwrap_or_else(|| {
            let focused = self.focused();
            (focused.id, if focused.device.is_none() { Zone::Center } else { Zone::Edge(Edge::Right) })
        });
        self.drop_pane(target.0, target.1, pane)
    }

    /// Makes a tree read from a file one this build draws: every id unique and non-zero, every
    /// ratio a share, focus on a pane that exists.
    pub fn repair(&mut self) {
        let mut next = self.panes().iter().map(|p| p.id).max().unwrap_or(0).max(1) + 1;
        self.root.repair(&mut Vec::new(), &mut next);
        if !self.root.contains(self.focus) {
            self.focus = self.root.first_pane().id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: [f32; 4] = [0.0, 0.0, 1206.0, 806.0];

    fn devices(t: &Tree) -> Vec<Option<&str>> {
        t.panes().iter().map(|p| p.device.as_deref()).collect()
    }

    /// Four panes: A | (B over C) | D, made by splitting.
    fn four() -> (Tree, [PaneId; 4]) {
        let mut t = Tree::new(Some("A".into()));
        let a = t.focus;
        let b = t.split(a, Edge::Right, Some("B".into()), false).unwrap();
        let d = t.split(b, Edge::Right, Some("D".into()), false).unwrap();
        let c = t.split(b, Edge::Bottom, Some("C".into()), true).unwrap();
        (t, [a, b, c, d])
    }

    #[test]
    fn one_pane_is_not_split() {
        let t = Tree::new(Some("A".into()));
        assert!(!t.is_split());
        assert_eq!(t.len(), 1);
        assert_eq!(t.focused().device.as_deref(), Some("A"));
        assert_eq!(t.layout(ROOM).panes, [(1, ROOM)]);
    }

    #[test]
    fn a_split_puts_the_new_pane_on_its_side_and_keeps_focus() {
        for (edge, axis, want) in [
            (Edge::Right, Axis::Row, [Some("A"), Some("B")]),
            (Edge::Left, Axis::Row, [Some("B"), Some("A")]),
            (Edge::Bottom, Axis::Column, [Some("A"), Some("B")]),
            (Edge::Top, Axis::Column, [Some("B"), Some("A")]),
        ] {
            let mut t = Tree::new(Some("A".into()));
            let new = t.split(1, edge, Some("B".into()), false).expect("split");
            assert_eq!(new, 2, "{edge:?}");
            assert_eq!(devices(&t), want, "{edge:?}");
            assert_eq!(t.focus, 1, "{edge:?}: focus stays");
            let Node::Split(s) = &t.root else { panic!("{edge:?}: a split") };
            assert_eq!((s.axis, s.ratio), (axis, 0.5), "{edge:?}");
        }
        assert_eq!(Tree::new(None).split(9, Edge::Right, None, false), None, "no such pane");
    }

    #[test]
    fn the_layout_shares_the_room_less_the_dividers() {
        let (t, [a, b, c, d]) = four();
        let l = t.layout(ROOM);
        assert_eq!(l.panes.iter().map(|p| p.0).collect::<Vec<_>>(), [a, b, c, d], "in order");
        assert_eq!(l.dividers.len(), 3);
        let ra = l.rect(a).unwrap();
        assert_eq!(ra, [0.0, 0.0, 600.0, 806.0], "half of the room less a divider");
        let (rb, rc) = (l.rect(b).unwrap(), l.rect(c).unwrap());
        assert_eq!(rb[0], 606.0);
        assert_eq!(rb[1] + rb[3] + DIVIDER, rc[1], "B over C, a divider between");
        let rd = l.rect(d).unwrap();
        assert!((rd[0] + rd[2] - 1206.0).abs() < 0.01, "D reaches the right edge: {rd:?}");
        let area: f32 = l.panes.iter().map(|(_, r)| r[2] * r[3]).sum();
        let dividers: f32 = l.dividers.iter().map(|d| d.rect[2] * d.rect[3]).sum();
        assert!((area + dividers - 1206.0 * 806.0).abs() < 1.0, "panes and dividers tile the room");
    }

    #[test]
    fn closing_a_pane_gives_its_room_and_focus_to_its_neighbor() {
        let (mut t, [a, b, c, d]) = four();
        t.focus(c);
        assert!(t.close(c));
        assert_eq!(devices(&t), [Some("A"), Some("B"), Some("D")]);
        assert_eq!(t.focus, b, "the pane beside it");
        assert!(t.close(a));
        assert_eq!(t.focus, b, "focus stays where it was");
        assert!(t.close(d));
        assert!(!t.is_split());
        assert!(!t.close(b), "the last pane stays");
        assert_eq!(devices(&t), [Some("B")]);
    }

    #[test]
    fn closing_the_second_of_a_split_focuses_the_one_beside_it() {
        let (mut t, [_, b, c, d]) = four();
        t.focus(d);
        t.close(d);
        assert_eq!(t.focus, c, "the nearest pane of what was beside it");
        assert_eq!(t.pane(b).map(|p| p.id), Some(b));
    }

    #[test]
    fn a_divider_keeps_both_sides_at_least_the_minimum() {
        let mut t = Tree::new(Some("A".into()));
        t.split(1, Edge::Right, Some("B".into()), false);
        assert_eq!(t.resize("", 0.3, 1206.0), Some(0.3));
        let least = MIN_PANE / (1206.0 - DIVIDER);
        assert_eq!(t.resize("", 0.01, 1206.0), Some(least));
        assert_eq!(t.resize("", 0.99, 1206.0), Some(1.0 - least));
        assert_eq!(t.resize("", f32::NAN, 1206.0), Some(0.5), "not a number is even");
        assert_eq!(t.resize("", 0.2, 300.0), Some(0.5), "too small for two minimums: even");
        assert_eq!(t.resize("0", 0.2, 1206.0), None, "a pane, not a split");
        let r = t.layout(ROOM).panes[0].1;
        assert!(r[2] >= MIN_PANE - 0.01, "{r:?}");
    }

    #[test]
    fn focus_moves_to_the_pane_beside_it() {
        let (t, [a, b, c, d]) = four();
        assert_eq!(t.neighbor(a, Edge::Right, ROOM), Some(b), "B is nearest and overlaps A most (a tie with C on distance)");
        assert_eq!(t.neighbor(b, Edge::Bottom, ROOM), Some(c));
        assert_eq!(t.neighbor(c, Edge::Top, ROOM), Some(b));
        assert_eq!(t.neighbor(c, Edge::Left, ROOM), Some(a));
        assert_eq!(t.neighbor(c, Edge::Right, ROOM), Some(d));
        assert_eq!(t.neighbor(d, Edge::Left, ROOM).filter(|p| [b, c].contains(p)), t.neighbor(d, Edge::Left, ROOM), "B or C");
        assert_eq!(t.neighbor(a, Edge::Left, ROOM), None, "nothing past the edge");
        assert_eq!(t.neighbor(a, Edge::Top, ROOM), None);
        assert_eq!(t.cycle(true), b);
        assert_eq!(t.cycle(false), d, "round the start");
    }

    #[test]
    fn devices_on_screen_are_listed_once() {
        let (mut t, [a, _, c, _]) = four();
        t.pane_mut(c).unwrap().device = Some("A".into());
        assert_eq!(t.devices(), ["A", "B", "D"], "A shows twice and streams once");
        t.focus(c);
        assert_eq!(t.panes_of("A"), [c, a], "the focused one first");
        assert!(t.panes_of("Z").is_empty());
    }

    #[test]
    fn the_tree_round_trips_through_json() {
        let (mut t, [_, _, c, _]) = four();
        t.focus(c);
        t.resize("1", 0.6, 600.0);
        let json = serde_json::to_string(&t).unwrap();
        assert!(json.contains(r#""kind":"split""#) && json.contains(r#""axis":"column""#), "{json}");
        let back: Tree = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn a_hand_edited_tree_is_repaired() {
        let json = r#"{"root":{"kind":"split","axis":"row","ratio":7.0,
            "first":{"kind":"pane","id":3,"device":"A"},
            "second":{"kind":"pane","id":3,"device":"B","view3d":true}},"focus":42}"#;
        let mut t: Tree = serde_json::from_str(json).unwrap();
        t.repair();
        let ids: Vec<PaneId> = t.panes().iter().map(|p| p.id).collect();
        assert_eq!(ids, [3, 4], "duplicate ids made unique");
        assert_eq!(t.focus, 3, "focus on a pane that exists");
        let Node::Split(s) = &t.root else { panic!() };
        assert_eq!(s.ratio, 1.0 - MIN_RATIO);
        assert!(t.panes()[1].view3d);
    }

    #[test]
    fn a_drop_lands_in_the_middle_or_the_nearest_edge() {
        let r = [100.0, 50.0, 400.0, 800.0];
        assert_eq!(zone_at(r, [300.0, 450.0]), Some(Zone::Center));
        assert_eq!(zone_at(r, [110.0, 450.0]), Some(Zone::Edge(Edge::Left)));
        assert_eq!(zone_at(r, [495.0, 450.0]), Some(Zone::Edge(Edge::Right)));
        assert_eq!(zone_at(r, [300.0, 60.0]), Some(Zone::Edge(Edge::Top)));
        assert_eq!(zone_at(r, [300.0, 845.0]), Some(Zone::Edge(Edge::Bottom)));
        // Near the top-left corner, deeper into the left band than the top one.
        assert_eq!(zone_at(r, [101.0, 80.0]), Some(Zone::Edge(Edge::Left)));
        // The top band is EDGE_MAX deep in a tall pane, the left one a quarter of its width.
        assert_eq!(zone_at(r, [300.0, 50.0 + EDGE_MAX + 1.0]), Some(Zone::Center));
        assert_eq!(zone_at(r, [100.0 + 99.0, 450.0]), Some(Zone::Edge(Edge::Left)));
        assert_eq!(zone_at(r, [100.0 + 101.0, 450.0]), Some(Zone::Center));
        assert_eq!(zone_at(r, [99.0, 450.0]), None, "outside");
        assert_eq!(zone_rect(r, Zone::Edge(Edge::Right)), [300.0, 50.0, 200.0, 800.0]);
        assert_eq!(zone_rect(r, Zone::Edge(Edge::Top)), [100.0, 50.0, 400.0, 400.0]);
        assert_eq!(zone_rect(r, Zone::Center), r);
    }

    #[test]
    fn a_device_dropped_in_each_zone() {
        // The middle replaces what the pane shows, and focuses it.
        let (mut t, [a, b, ..]) = four();
        assert_eq!(t.drop_device(b, Zone::Center, "X"), Some(b));
        assert_eq!(devices(&t), [Some("A"), Some("X"), Some("C"), Some("D")]);
        assert_eq!(t.focus, b);
        // Each edge splits that pane toward it, the device in the new pane.
        for (edge, want) in [
            (Edge::Left, [Some("X"), Some("A")]),
            (Edge::Right, [Some("A"), Some("X")]),
            (Edge::Top, [Some("X"), Some("A")]),
            (Edge::Bottom, [Some("A"), Some("X")]),
        ] {
            let mut t = Tree::new(Some("A".into()));
            let new = t.drop_device(a, Zone::Edge(edge), "X").unwrap();
            assert_eq!(devices(&t), want, "{edge:?}");
            assert_eq!(t.focus, new, "{edge:?}: the new pane is focused");
            let Node::Split(s) = &t.root else { panic!() };
            assert_eq!(s.axis, edge.axis());
        }
        assert_eq!(Tree::new(None).drop_device(5, Zone::Center, "X"), None);
    }

    #[test]
    fn a_pane_dropped_on_another() {
        // On the middle: the two swap, views and all.
        let (mut t, [a, _, c, d]) = four();
        assert_eq!(t.move_pane(c, a, Zone::Center), Some(a));
        assert_eq!(devices(&t), [Some("C"), Some("B"), Some("A"), Some("D")]);
        assert!(t.pane(a).unwrap().view3d && !t.pane(c).unwrap().view3d, "the view moves with the device");
        assert_eq!(t.focus, a);
        // On an edge: it leaves its place and splits the target.
        let (mut t, [a, b, c, d2]) = four();
        let to = t.move_pane(d2, a, Zone::Edge(Edge::Bottom)).unwrap();
        assert_eq!(devices(&t), [Some("A"), Some("D"), Some("B"), Some("C")]);
        assert_eq!(t.focus, to);
        assert!(t.pane(d2).is_none(), "its old pane is gone");
        let l = t.layout(ROOM);
        assert_eq!(l.rect(a).unwrap()[3], l.rect(to).unwrap()[3], "A and D share A's old place, one over the other");
        assert!(l.rect(b).is_some() && l.rect(c).is_some());
        // Onto itself: nothing.
        let (mut t, [a, ..]) = four();
        let before = t.clone();
        assert_eq!(t.move_pane(a, a, Zone::Edge(Edge::Left)), None);
        assert_eq!(t.move_pane(a, a, Zone::Center), None);
        assert_eq!(t, before);
        let _ = d;
    }

    #[test]
    fn the_last_pane_lifts_out_and_leaves_an_empty_window() {
        let mut one = Tree::new(Some("A".into()));
        one.pane_mut(1).unwrap().view3d = true;
        let pane = one.lift(1).unwrap();
        assert_eq!((pane.device.as_deref(), pane.view3d), (Some("A"), true));
        assert!(one.is_empty() && !one.focused().view3d);
        assert_eq!(one.lift(1), None, "an empty pane has nothing to move");
        let (mut four, [a, ..]) = four();
        assert_eq!(four.lift(a).unwrap().device.as_deref(), Some("A"));
        assert_eq!(four.len(), 3);
    }

    #[test]
    fn a_device_leaving_closes_its_panes() {
        let (mut t, [a, b, ..]) = four();
        t.pane_mut(b).unwrap().device = Some("A".into());
        assert!(t.remove_device("A"));
        assert_eq!(devices(&t), [Some("C"), Some("D")]);
        assert!(!t.remove_device("A"), "nothing shows it any more");
        let mut one = Tree::new(Some("C".into()));
        assert!(one.remove_device("C"));
        assert!(one.is_empty(), "the last pane is left empty");
        let _ = a;
    }

    #[test]
    fn a_pane_from_another_window_lands_by_the_drag_or_beside_focus() {
        let pane = |d: &str| Pane::new(9, Some(d.into()), true);
        let mut empty = Tree::new(None);
        let at = empty.receive(pane("A"), None).unwrap();
        assert_eq!((devices(&empty), empty.len()), (vec![Some("A")], 1), "an empty window takes it in its pane");
        assert!(empty.pane(at).unwrap().view3d, "its view comes with it");
        let at = empty.receive(pane("B"), None).unwrap();
        assert_eq!(devices(&empty), [Some("A"), Some("B")], "beside the focused pane, on the right");
        assert_eq!(empty.focus, at);
        let first = empty.panes()[0].id;
        empty.receive(pane("C"), Some((first, Zone::Edge(Edge::Top))));
        assert_eq!(devices(&empty), [Some("C"), Some("A"), Some("B")], "where the drag dropped it");
        empty.receive(pane("D"), Some((99, Zone::Center)));
        assert_eq!(empty.len(), 4, "a target that's gone falls back to beside the focused pane");
    }

    #[test]
    fn a_pane_moves_between_trees() {
        let (mut from, [_, b, ..]) = four();
        let mut to = Tree::new(Some("Z".into()));
        let pane = from.take(b).unwrap();
        assert_eq!(from.len(), 3);
        let at = to.drop_pane(1, Zone::Edge(Edge::Right), pane).unwrap();
        assert_eq!(devices(&to), [Some("Z"), Some("B")]);
        assert_eq!(to.focus, at);
        let mut one = Tree::new(Some("A".into()));
        assert_eq!(one.take(1), None, "the last pane stays");
    }

    fn pose(yaw: f32) -> Pose {
        Pose { yaw, pitch: 0.3, zoom: 0.5, pan: [0.1, -0.2], one_to_one: 0.0, flip: 0.0, spin: std::f32::consts::FRAC_PI_2 }
    }

    #[test]
    fn a_panes_camera_round_trips_and_an_older_file_has_none() {
        let (mut t, [_, b, c, _]) = four();
        t.pane_mut(c).unwrap().camera = Some(pose(1.2));
        let json = serde_json::to_string(&t).unwrap();
        assert!(json.contains(r#""camera":{"yaw":1.2"#), "{json}");
        assert_eq!(json.matches("\"camera\"").count(), 1, "a pane with no camera writes none: {json}");
        let back: Tree = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pane(c).unwrap().camera, Some(pose(1.2)));
        assert_eq!(back.pane(b).unwrap().camera, None);
        // A file from before #1460, and a camera missing fields, read as they can.
        let old: Tree = serde_json::from_str(r#"{"root":{"kind":"pane","id":1,"device":"A","view3d":true},"focus":1}"#).unwrap();
        assert_eq!(old.focused().camera, None);
        let part: Tree = serde_json::from_str(r#"{"root":{"kind":"pane","id":1,"camera":{"yaw":0.5}},"focus":1}"#).unwrap();
        assert_eq!(part.focused().camera, Some(Pose { yaw: 0.5, ..Pose::default() }));
    }

    #[test]
    fn a_hand_edited_camera_is_held_in_reach() {
        let json = r#"{"root":{"kind":"pane","id":1,"camera":{"yaw":1e30,"pitch":9.0,"zoom":-50.0,"pan":[100.0,0.25],"one_to_one":3.0,"spin":-1.5}},"focus":1}"#;
        let mut t: Tree = serde_json::from_str(json).unwrap();
        t.repair();
        let p = t.focused().camera.unwrap();
        assert_eq!(p.yaw, POSE_TURN);
        assert_eq!(p.pitch, std::f32::consts::FRAC_PI_2);
        assert_eq!((p.zoom, p.pan, p.one_to_one, p.spin), (-POSE_ZOOM, [POSE_PAN, 0.25], 1.0, -1.5), "in range stays");
        let nan = Pose { yaw: f32::NAN, zoom: f32::INFINITY, ..pose(0.0) }.repaired();
        assert_eq!((nan.yaw, nan.zoom, nan.pitch), (0.0, 0.0, 0.3), "not a number is the default's");
        assert_eq!(pose(0.7).repaired(), pose(0.7), "a pose in reach is left alone");
    }

    #[test]
    fn a_camera_stays_with_its_place_on_a_swap_and_travels_on_a_move() {
        let (mut t, [a, b, c, _]) = four();
        t.pane_mut(c).unwrap().camera = Some(pose(2.0));
        t.move_pane(c, a, Zone::Center);
        assert_eq!(t.pane(c).unwrap().camera, Some(pose(2.0)), "a swap moves the devices, not the cameras");
        let to = t.move_pane(c, b, Zone::Edge(Edge::Top)).unwrap();
        assert_eq!(t.pane(to).unwrap().camera, Some(pose(2.0)), "a pane moved to an edge takes its camera");
        // Between trees too.
        let pane = t.take(to).unwrap();
        let mut other = Tree::new(Some("Z".into()));
        let at = other.drop_pane(1, Zone::Edge(Edge::Right), pane).unwrap();
        assert_eq!(other.pane(at).unwrap().camera, Some(pose(2.0)));
    }

    #[test]
    fn a_title_shows_everything_before_its_layout_and_with_the_room() {
        assert_eq!(title_fit(None, Some(6), Some(9)), TitleFit::ALL);
        assert_eq!(title_fit(Some(600.0), Some(6), Some(9)), TitleFit::ALL);
        // An empty pane has no badge or environment: they take no room.
        assert!(!title_fit(Some(200.0), None, None).collapsed());
    }

    #[test]
    fn a_narrowing_title_gives_up_the_environment_then_the_splits_then_3d_then_the_platform() {
        let at = |w| title_fit(Some(w), Some(6), Some(9));
        let full = TitleFit::ALL.width(Some(6), Some(9));
        assert_eq!(at(full), TitleFit::ALL);
        assert_eq!(at(full - 1.0), TitleFit { env: false, ..TitleFit::ALL });
        let no_env = TitleFit { env: false, ..TitleFit::ALL };
        assert_eq!(at(no_env.width(Some(6), Some(9)) - 1.0), TitleFit { split_down: false, ..no_env });
        // 240 pt: a third of the 960 pt stage's half (#1545's second and third panes).
        let third = at(240.0);
        assert!(!third.env && !third.split_down && third.split_right && third.view3d && third.badge, "{third:?}");
        let narrow = at(170.0);
        assert!(!narrow.split_right && !narrow.view3d && narrow.badge, "{narrow:?}");
        let tiny = at(120.0);
        assert_eq!(tiny, TitleFit { menu: true, close: true, tight: false, ..TitleFit::BARE });
        // Narrower than the menu's button and Close with room for a name: tight padding...
        assert_eq!(at(60.0), TitleFit { menu: true, close: true, ..TitleFit::BARE });
        // ...narrower than both buttons, the menu's alone (it has Close)...
        assert_eq!(at(40.0), TitleFit { menu: true, ..TitleFit::BARE });
        assert_eq!(at(TITLE_BUTTON_MIN), TitleFit { menu: true, ..TitleFit::BARE });
        // ...and narrower than that, the name alone.
        assert_eq!(at(TITLE_BUTTON_MIN - 1.0), TitleFit::BARE);
    }

    #[test]
    fn a_title_never_needs_more_than_its_width() {
        let mut last = TitleFit::ALL;
        for w in (0..=700).rev().map(|w| w as f32) {
            for (badge, env) in [(Some(6), Some(9)), (Some(12), None), (None, None), (Some(4), Some(30))] {
                let fit = title_fit(Some(w), badge, env);
                assert!(fit.width(badge, env) <= w.max(TitleFit::BARE.width(badge, env)), "{w} pt: {fit:?}");
                assert_eq!(fit.menu, w >= TITLE_BUTTON_MIN, "{w} pt: the menu's button from {TITLE_BUTTON_MIN} pt");
                assert!(!fit.close || fit.menu, "{w} pt: Close only beside the menu's button");
            }
            // Narrower never shows more.
            let fit = title_fit(Some(w), Some(6), Some(9));
            let shown = |f: TitleFit| [f.badge, f.env, f.view3d, f.split_right, f.split_down, f.menu, f.close, !f.tight];
            for (now, before) in shown(fit).into_iter().zip(shown(last)) {
                assert!(!now || before, "{w} pt shows what a wider title didn't: {fit:?}");
            }
            last = fit;
        }
    }
}
