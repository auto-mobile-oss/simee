//! The Navigation pane's view model (#3439): the app's screen graph from `sim_core::nav_graph`
//! (#3343) with its layered layout, the current screen, a selection, pan and zoom, and a graph
//! kept per app under the state dir for an offline view. Pure: no Rune, no device, no clock; the
//! view, [`body`], draws [`NavPane::nodes`] and [`NavPane::edges`] on the Navigation page.
//!
//! - **Feed**: [`NavPane::push_event`] folds one SDK event in ([`Graph::apply_event`]; anything
//!   but a navigation event changes nothing), [`NavPane::push_line`] decodes one JSON event first.
//! - **Selection** is by node id (the templated destination), so it survives every update: a
//!   node's cell can move as the graph grows, its id doesn't.
//! - **View** is pan (in layout points) and zoom (clamped to [`MIN_ZOOM`]..=[`MAX_ZOOM`]); an
//!   update never moves it.
//! - **Files**: [`NavPane::save`] writes `<state dir>/nav/<app>.json` and [`NavPane::load`] reads
//!   it back. A loaded graph has no current screen (nav_graph's rule), so an offline view shows
//!   the screens and transitions with nothing highlighted until a live event arrives.
//! - **Scenes**: [`NavPane::scene`] names the picture to draw, each with its own key for the
//!   headless scenes (see [`SCENES`]) and the accessibility audit; an empty graph is its own.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use rune::tok::{Theme, radius, type_};
use rune::{El, Tx, col, el, row, text};
use sim_core::nav_graph::{Graph, Kind, ParseError, Placed};
use sim_core::sdk_channel::Event;

use crate::State;
use crate::sidebar::{PaneId, header};

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 4.0;

/// One screen to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeView {
    pub id: String,
    pub cell: Placed,
    pub visits: u64,
    pub current: bool,
    pub selected: bool,
}

/// One transition to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeView {
    pub from: String,
    pub to: String,
    pub kind: Kind,
    pub count: u64,
    /// Touches the selected screen.
    pub selected: bool,
}

/// Which picture the pane draws; the key names its headless scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// No screen seen yet.
    Empty,
    /// The graph.
    Graph,
}

impl Scene {
    pub const ALL: [Scene; 2] = [Scene::Empty, Scene::Graph];

    /// Unique across scenes, the name `--scene` takes.
    pub fn key(self) -> &'static str {
        match self {
            Scene::Empty => "pane-navigation-empty",
            Scene::Graph => "pane-navigation",
        }
    }
}

pub struct NavPane {
    graph: Graph,
    selected: Option<String>,
    pan: (f32, f32),
    zoom: f32,
}

impl Default for NavPane {
    fn default() -> Self {
        Self { graph: Graph::default(), selected: None, pan: (0.0, 0.0), zoom: 1.0 }
    }
}

/// The file of `app`'s graph under `state_dir`; anything in the id but letters, digits, `.`, `-`
/// and `_` becomes `_`, so an id can't leave the directory.
pub fn file_path(state_dir: &Path, app: &str) -> PathBuf {
    let name: String = app.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let name = if name.is_empty() || name.chars().all(|c| c == '.') { "app".to_owned() } else { name };
    state_dir.join("nav").join(format!("{name}.json"))
}

impl NavPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// A pane showing `graph`, with nothing selected.
    pub fn from_graph(graph: Graph) -> Self {
        Self { graph, ..Self::default() }
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn app(&self) -> &str {
        &self.graph.app
    }

    /// Fold one SDK event in; whether it was a navigation event.
    pub fn push_event(&mut self, event: &Event) -> bool {
        self.graph.apply_event(event)
    }

    /// Decode one JSON event and fold it in; `false` for a line that isn't a navigation event.
    pub fn push_line(&mut self, line: &str) -> bool {
        Event::decode(line).is_ok_and(|e| self.push_event(&e))
    }

    /// A new SDK session or app launch: no current screen, the graph and the view stay.
    pub fn restart(&mut self) {
        self.graph.restart();
    }

    /// Forget the graph, the selection and the view.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.graph.nodes.is_empty()
    }

    pub fn current(&self) -> Option<&str> {
        self.graph.current.as_deref()
    }

    pub fn scene(&self) -> Scene {
        if self.is_empty() { Scene::Empty } else { Scene::Graph }
    }

    /// What the pane says when there is nothing to draw.
    pub fn empty_message(&self) -> Option<&'static str> {
        self.is_empty().then_some("No screens yet. Navigation events from the app's SDK, or a saved graph, appear here.")
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Select a screen by id; an unknown id clears the selection.
    pub fn select(&mut self, id: Option<&str>) {
        self.selected = id.filter(|id| self.graph.nodes.contains_key(*id)).map(str::to_owned);
    }

    /// The screens in layout order, the current one and the selected one marked.
    pub fn nodes(&self) -> Vec<NodeView> {
        self.graph
            .layout()
            .into_iter()
            .map(|cell| NodeView {
                visits: self.graph.nodes.get(&cell.id).map_or(0, |n| n.visits),
                current: self.graph.current.as_deref() == Some(cell.id.as_str()),
                selected: self.selected.as_deref() == Some(cell.id.as_str()),
                id: cell.id.clone(),
                cell,
            })
            .collect()
    }

    /// The transitions, sorted by (from, to, kind).
    pub fn edges(&self) -> Vec<EdgeView> {
        self.graph
            .edges
            .iter()
            .map(|e| EdgeView {
                from: e.from.clone(),
                to: e.to.clone(),
                kind: e.kind,
                count: e.count,
                selected: self.selected.as_deref().is_some_and(|s| s == e.from || s == e.to),
            })
            .collect()
    }

    pub fn pan(&self) -> (f32, f32) {
        self.pan
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Move the view by `(dx, dy)` layout points.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan = (self.pan.0 + dx, self.pan.1 + dy);
    }

    /// Scale the zoom by `factor`, kept within the limits; a factor that isn't a positive number
    /// changes nothing.
    pub fn zoom_by(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0.0 {
            self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        }
    }

    /// Back to the origin at 100%.
    pub fn reset_view(&mut self) {
        self.pan = (0.0, 0.0);
        self.zoom = 1.0;
    }

    /// Write the graph to its file under `state_dir` (through a temporary file, so a crash leaves
    /// the old one); the path. A graph that names no app is kept as `app.json`.
    pub fn save(&self, state_dir: &Path) -> io::Result<PathBuf> {
        let path = file_path(state_dir, &self.graph.app);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, self.graph.to_json())?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// Read `app`'s saved graph for an offline view. `Ok(None)` when none was saved.
    pub fn load(state_dir: &Path, app: &str) -> Result<Option<Self>, LoadError> {
        let text = match std::fs::read_to_string(file_path(state_dir, app)) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(LoadError::Io(e)),
        };
        Graph::parse(&text).map(|g| Some(Self::from_graph(g))).map_err(LoadError::Parse)
    }

    /// Add a saved graph's counts to this one (the live session over its history).
    pub fn merge(&mut self, saved: &Graph) {
        self.graph.merge(saved);
    }

    /// The pane as text: the empty message, else one line a screen (the current `*`, the selected
    /// `>`, its cell and visits), then one line a transition.
    pub fn text(&self) -> String {
        if let Some(m) = self.empty_message() {
            return format!("{m}\n");
        }
        let mut out = String::new();
        for n in self.nodes() {
            let _ = writeln!(
                out,
                "{}{} {} ({}, {}) {}x",
                if n.selected { '>' } else { ' ' },
                if n.current { '*' } else { ' ' },
                n.id,
                n.cell.x,
                n.cell.y,
                n.visits
            );
        }
        for e in self.edges() {
            let arrow = match e.kind {
                Kind::Forward => "->",
                Kind::Back => "<-",
            };
            let _ = writeln!(out, "  {} {arrow} {} {}x", e.from, e.to, e.count);
        }
        out
    }
}

/// Why a saved graph couldn't be read.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    Parse(ParseError),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "navigation graph file: {e}"),
            Self::Parse(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

// ----- the view ---------------------------------------------------------------------------------

/// The graph canvas's height in points.
const CANVAS_H: f32 = 320.0;

/// How far one press of a pan button moves the view, in layout points.
const PAN_STEP: f32 = 40.0;

/// How much one press of Zoom in or Zoom out scales the view.
const ZOOM_STEP: f32 = 1.25;

/// Selects the screen `id` (a press on its box), or none when it already is.
fn toggle(s: &mut State, id: &str) {
    let on = s.debug.nav.selected() == Some(id);
    s.debug.nav.select(if on { None } else { Some(id) });
}

fn node_box(n: &NodeView, nth: usize, pan: (f32, f32), zoom: f32, t: Theme) -> El {
    let id = n.id.clone();
    let mut what = format!("{}, {} visits", n.id, n.visits);
    if n.current {
        what.push_str(", current screen");
    }
    let (fill, hover) = if n.selected { (t.hover, t.hover) } else { (t.control_track, t.hover) };
    let b = el()
        .key(format!("nav-node-{nth}"))
        .role("button")
        .label(what)
        .a11y_selected(n.selected)
        .absolute((n.cell.x as f32 + pan.0) * zoom, (n.cell.y as f32 + pan.1) * zoom)
        .size(n.cell.w as f32 * zoom, n.cell.h as f32 * zoom)
        .center()
        .radius(radius::SM)
        .fill(fill)
        .hover(hover)
        .on_press(move |s: &mut State, _: &mut Tx| toggle(s, &id))
        .child(text(format!("{} · {}x", n.id, n.visits)).font(type_::MONO_CAPTION).color(t.text).a11y_hidden());
    if n.current {
        b.border(2.0, crate::host_look::accent())
    } else if n.selected {
        b.border(1.0, t.text)
    } else {
        b
    }
}

/// A transition as a line from the bottom of its source's box to the top of its destination's.
fn edge_line(e: &EdgeView, nth: usize, from: &Placed, to: &Placed, pan: (f32, f32), zoom: f32, t: Theme) -> El {
    let pt = |c: &Placed, bottom: bool| {
        let y = if bottom { c.y + c.h } else { c.y };
        (((c.x + c.w / 2) as f32 + pan.0) * zoom, (y as f32 + pan.1) * zoom)
    };
    let (a, b) = (pt(from, true), pt(to, false));
    let len = (b.0 - a.0).hypot(b.1 - a.1);
    let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let color = if e.selected { t.text } else { t.text_secondary };
    let width = if e.selected { 2.0 } else { 1.0 };
    el().key(format!("nav-edge-{nth}"))
        .absolute(mid.0 - len / 2.0, mid.1 - width / 2.0)
        .w(len.max(1.0))
        .h(width)
        .fill(color)
        .rotate((b.1 - a.1).atan2(b.0 - a.0))
        .inert()
}

fn button(key: &'static str, label: &'static str, t: Theme, on: impl Fn(&mut State) + 'static) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .w(28.0)
        .h(24.0)
        .center()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(move |s: &mut State, _: &mut Tx| on(s))
        .child(
            text(match label {
                "Zoom in" => "+",
                "Zoom out" => "\u{2212}",
                "Pan left" => "\u{2190}",
                "Pan right" => "\u{2192}",
                "Pan up" => "\u{2191}",
                "Pan down" => "\u{2193}",
                _ => "1:1",
            })
            .font(type_::LABEL)
            .color(t.text)
            .a11y_hidden(),
        )
}

fn controls(t: Theme) -> El {
    row()
        .key("nav-controls")
        .gap(4.0)
        .child(button("nav-zoom-in", "Zoom in", t, |s| s.debug.nav.zoom_by(ZOOM_STEP)))
        .child(button("nav-zoom-out", "Zoom out", t, |s| s.debug.nav.zoom_by(1.0 / ZOOM_STEP)))
        .child(button("nav-pan-left", "Pan left", t, |s| s.debug.nav.pan_by(PAN_STEP, 0.0)))
        .child(button("nav-pan-right", "Pan right", t, |s| s.debug.nav.pan_by(-PAN_STEP, 0.0)))
        .child(button("nav-pan-up", "Pan up", t, |s| s.debug.nav.pan_by(0.0, PAN_STEP)))
        .child(button("nav-pan-down", "Pan down", t, |s| s.debug.nav.pan_by(0.0, -PAN_STEP)))
        .child(button("nav-reset", "Reset view", t, |s| s.debug.nav.reset_view()))
}

pub fn body(s: &State, t: Theme) -> El {
    let m = &s.debug.nav;
    let mut c = col().key("panel-navigation").w_full().gap(8.0).child(header(PaneId::Navigation, Vec::new(), t));
    if let Some(message) = m.empty_message() {
        return c.child(text(message).key("nav-empty").font(type_::BODY).color(t.text_secondary).wrap());
    }
    let (nodes, edges) = (m.nodes(), m.edges());
    let (pan, zoom) = (m.pan(), m.zoom());
    let mut canvas = el().key("nav-canvas").w_full().h(CANVAS_H).radius(radius::SM).clip_rounded(radius::SM).fill(t.control_off);
    for (i, e) in edges.iter().enumerate() {
        let cell = |id: &str| nodes.iter().find(|n| n.id == id).map(|n| &n.cell);
        if e.from != e.to
            && let (Some(a), Some(b)) = (cell(&e.from), cell(&e.to))
        {
            canvas = canvas.child(edge_line(e, i, a, b, pan, zoom, t));
        }
    }
    for (i, n) in nodes.iter().enumerate() {
        canvas = canvas.child(node_box(n, i, pan, zoom, t));
    }
    c = c.child(controls(t)).child(canvas);
    let current = m.current().map_or_else(|| "No current screen.".to_owned(), |id| format!("Current screen: {id}"));
    c = c.child(text(format!("{current} Zoom {:.0}%.", zoom * 100.0)).key("nav-status").font(type_::LABEL).color(t.text_secondary).wrap());
    c = c.child(text("TRANSITIONS").font(type_::SECTION).color(t.text_secondary));
    for (i, e) in edges.iter().enumerate() {
        let arrow = match e.kind {
            Kind::Forward => "to",
            Kind::Back => "back to",
        };
        let line = format!("{} {arrow} {}  {}x", e.from, e.to, e.count);
        c = c.child(text(line).key(format!("nav-transition-{i}")).font(type_::MONO_CAPTION).color(if e.selected {
            t.text
        } else {
            t.text_secondary
        }));
    }
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// The demo's navigation events: the golden line's shape (a screen, then its list, an item and
/// back), as `Event` lines the pane decodes like the live ones.
fn demo_lines() -> Vec<String> {
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("../../crates/sim-core/testdata/sdk/event-navigation.json")).unwrap_or_default();
    let step = |ts: i64, dest: &str, action: Option<&str>| {
        let mut v = golden.clone();
        v["timestamp"] = ts.into();
        v["destination"] = dest.into();
        if let Some(a) = action {
            v["metadata"] = serde_json::json!({ "action": a });
        }
        v.to_string()
    };
    vec![
        step(1_700_000_000_000, "home", None),
        step(1_700_000_000_001, "list", None),
        step(1_700_000_000_002, "item/42", None),
        step(1_700_000_000_003, "list", Some("back")),
        step(1_700_000_000_004, "settings", None),
    ]
}

/// The demo graph: five navigation events through the pane's own feed.
pub fn demo(m: &mut NavPane) {
    for line in demo_lines() {
        m.push_line(&line);
    }
}

/// `pane-navigation-selected`: the list screen picked.
pub fn selected_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Navigation, false, true);
    s.debug.nav.select(Some("list"));
}

/// `pane-navigation-empty`: no screen yet.
pub fn empty_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Navigation, false, true);
    s.debug.nav.clear();
}

/// The Navigation page's headless scenes beside the sidebar's `pane-navigation`; each [`Scene`]'s
/// key is one of them.
pub static SCENES: &[crate::Scene] = &[("pane-navigation-empty", empty_scene), ("pane-navigation-selected", selected_scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const GOLDEN: &str = include_str!("../../crates/sim-core/testdata/sdk/event-navigation.json");

    /// The golden navigation line at `ts`, going to `dest` (with `action` in its metadata).
    fn line(ts: i64, dest: &str, action: Option<&str>) -> String {
        let mut v: Value = serde_json::from_str(GOLDEN).unwrap();
        v["timestamp"] = ts.into();
        v["destination"] = dest.into();
        if let Some(a) = action {
            v["metadata"] = serde_json::json!({ "action": a });
        }
        v.to_string()
    }

    fn pane() -> NavPane {
        let mut p = NavPane::new();
        for (i, d) in ["home", "list", "item/42"].iter().enumerate() {
            assert!(p.push_line(&line(1_700_000_000_000 + i as i64, d, None)));
        }
        assert!(p.push_line(&line(1_700_000_000_003, "list", Some("back"))));
        p
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nav_pane-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_golden_line_is_one_current_screen() {
        let mut p = NavPane::new();
        assert!(p.push_line(GOLDEN));
        assert_eq!(p.app(), "com.example.app");
        assert_eq!(p.current(), Some("home"));
        let nodes = p.nodes();
        assert_eq!(nodes.len(), 1);
        assert!(nodes[0].current && !nodes[0].selected);
        assert!(p.edges().is_empty());
        assert_eq!(p.scene(), Scene::Graph);
    }

    #[test]
    fn a_sequence_gives_nodes_edges_and_the_current_screen() {
        let p = pane();
        let ids: Vec<_> = p.nodes().iter().map(|n| n.id.clone()).collect();
        assert_eq!(ids, ["home", "list", "item/{id}"]);
        assert_eq!(p.current(), Some("list"));
        let current: Vec<_> = p.nodes().iter().filter(|n| n.current).map(|n| n.id.clone()).collect();
        assert_eq!(current, ["list"]);
        let edges: Vec<_> = p.edges().iter().map(|e| (e.from.clone(), e.to.clone(), e.kind, e.count)).collect();
        assert_eq!(
            edges,
            [
                ("home".into(), "list".into(), Kind::Forward, 1),
                ("item/{id}".into(), "list".into(), Kind::Back, 1),
                ("list".into(), "item/{id}".into(), Kind::Forward, 1),
            ]
        );
        // The layout is the graph's: one row a step down, nothing overlapping.
        let ys: Vec<_> = p.nodes().iter().map(|n| n.cell.y).collect();
        assert!(ys.windows(2).all(|w| w[0] < w[1]));
        assert!(p.text().contains("home") && p.text().contains("<-"));
    }

    #[test]
    fn what_is_not_navigation_changes_nothing() {
        let mut p = pane();
        let before = p.text();
        assert!(!p.push_line("not json"));
        assert!(!p.push_line(r#"{"type":"hang","timestamp":1}"#));
        assert_eq!(p.text(), before);
    }

    #[test]
    fn save_and_reload_is_identical() {
        let dir = temp("roundtrip");
        let p = pane();
        let path = p.save(&dir).unwrap();
        assert_eq!(path, dir.join("nav").join("com.example.app.json"));
        let back = NavPane::load(&dir, "com.example.app").unwrap().unwrap();
        assert_eq!(back.graph().nodes, p.graph().nodes);
        assert_eq!(back.graph().edges, p.graph().edges);
        assert_eq!(back.graph().layout(), p.graph().layout());
        // A saved file has no current screen; the rest of the rows match.
        assert_eq!(back.current(), None);
        let strip = |p: &NavPane| p.nodes().into_iter().map(|n| NodeView { current: false, ..n }).collect::<Vec<_>>();
        assert_eq!(strip(&back), strip(&p));
        assert_eq!(back.edges(), p.edges());
        // Saving the reloaded graph writes the same bytes.
        let again = std::fs::read_to_string(back.save(&dir).unwrap()).unwrap();
        assert_eq!(again, std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_says_none_for_an_unsaved_app_and_an_error_for_a_bad_file() {
        let dir = temp("load");
        assert!(NavPane::load(&dir, "com.example.none").unwrap().is_none());
        let path = file_path(&dir, "com.example.bad");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{").unwrap();
        assert!(matches!(NavPane::load(&dir, "com.example.bad"), Err(LoadError::Parse(_))));
        std::fs::write(&path, r#"{"version":9,"current":null,"nodes":{},"edges":[]}"#).unwrap();
        let e = NavPane::load(&dir, "com.example.bad").err().unwrap();
        assert!(e.to_string().contains("version 9"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_graph_merges_under_the_live_one() {
        let dir = temp("merge");
        pane().save(&dir).unwrap();
        let saved = NavPane::load(&dir, "com.example.app").unwrap().unwrap();
        let mut live = NavPane::new();
        live.push_line(&line(1_700_000_001_000, "home", None));
        live.push_line(&line(1_700_000_001_001, "list", None));
        live.merge(saved.graph());
        assert_eq!(live.graph().nodes["list"].visits, 3);
        assert_eq!(live.graph().edges.iter().find(|e| e.kind == Kind::Forward && e.to == "list").unwrap().count, 2);
        assert_eq!(live.current(), Some("list"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_id_cannot_leave_the_directory() {
        let d = Path::new("/state");
        assert_eq!(file_path(d, "../../etc/passwd"), d.join("nav").join(".._.._etc_passwd.json"));
        assert_eq!(file_path(d, ""), d.join("nav").join("app.json"));
        assert_eq!(file_path(d, ".."), d.join("nav").join("app.json"));
    }

    #[test]
    fn selection_survives_an_update() {
        let mut p = pane();
        p.select(Some("list"));
        assert_eq!(p.selected(), Some("list"));
        p.push_line(&line(1_700_000_000_010, "settings", None));
        p.push_line(&line(1_700_000_000_011, "settings/about", None));
        p.restart();
        assert_eq!(p.selected(), Some("list"));
        let marked: Vec<_> = p.nodes().iter().filter(|n| n.selected).map(|n| n.id.clone()).collect();
        assert_eq!(marked, ["list"]);
        assert!(p.edges().iter().any(|e| e.selected) && p.edges().iter().any(|e| !e.selected));
        assert_eq!(p.current(), None);
    }

    #[test]
    fn an_unknown_screen_clears_the_selection() {
        let mut p = pane();
        p.select(Some("list"));
        p.select(Some("nowhere"));
        assert_eq!(p.selected(), None);
    }

    #[test]
    fn pan_and_zoom_are_kept_across_updates_and_zoom_is_clamped() {
        let mut p = pane();
        p.pan_by(10.0, -5.0);
        p.pan_by(2.0, 0.0);
        p.zoom_by(100.0);
        assert_eq!((p.pan(), p.zoom()), ((12.0, -5.0), MAX_ZOOM));
        p.zoom_by(0.0);
        p.zoom_by(f32::NAN);
        assert_eq!(p.zoom(), MAX_ZOOM);
        p.zoom_by(1e-6);
        assert_eq!(p.zoom(), MIN_ZOOM);
        p.push_line(&line(1_700_000_000_020, "settings", None));
        assert_eq!(p.pan(), (12.0, -5.0));
        p.reset_view();
        assert_eq!((p.pan(), p.zoom()), ((0.0, 0.0), 1.0));
    }

    #[test]
    fn an_empty_graph_has_its_own_scene() {
        let p = NavPane::new();
        assert!(p.is_empty());
        assert_eq!(p.scene(), Scene::Empty);
        assert!(p.nodes().is_empty() && p.edges().is_empty());
        assert!(p.empty_message().unwrap().starts_with("No screens yet"));
        assert_eq!(p.text(), format!("{}\n", p.empty_message().unwrap()));
        assert_eq!(pane().scene(), Scene::Graph);
        assert!(pane().empty_message().is_none());
        let mut p = pane();
        p.select(Some("home"));
        p.clear();
        assert_eq!((p.scene(), p.selected()), (Scene::Empty, None));
    }

    #[test]
    fn scene_keys_are_unique() {
        let keys: std::collections::BTreeSet<_> = Scene::ALL.iter().map(|s| s.key()).collect();
        assert_eq!(keys.len(), Scene::ALL.len());
    }
    use crate::registry::testing::{info, press, window};

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    #[test]
    fn the_graph_scene_draws_screens_and_transitions() {
        let rt = window(|s| crate::sidebar::scene(s, PaneId::Navigation, false, true));
        assert!(info(&rt, "panel-navigation").is_some() && info(&rt, "nav-canvas").is_some());
        // home, list, item/{id}, settings: four boxes, one of them the current screen.
        assert!(info(&rt, "nav-node-3").is_some() && info(&rt, "nav-node-4").is_none());
        assert_eq!(texts(&rt, "nav-status"), "Current screen: settings Zoom 100%.");
        assert!(info(&rt, "nav-edge-0").is_some());
        assert!(texts(&rt, "nav-transition-0").starts_with("home to list"));
        assert!(info(&rt, "nav-empty").is_none());
    }

    #[test]
    fn pressing_a_screen_selects_it_and_again_unselects() {
        let mut rt = window(|s| crate::sidebar::scene(s, PaneId::Navigation, false, true));
        press(&mut rt, "nav-node-1");
        assert_eq!(rt.state.debug.nav.selected(), Some("list"));
        press(&mut rt, "nav-node-1");
        assert_eq!(rt.state.debug.nav.selected(), None);
    }

    #[test]
    fn the_buttons_zoom_and_pan_the_model() {
        let mut rt = window(|s| crate::sidebar::scene(s, PaneId::Navigation, false, true));
        press(&mut rt, "nav-zoom-in");
        assert!((rt.state.debug.nav.zoom() - ZOOM_STEP).abs() < 1e-6);
        press(&mut rt, "nav-pan-left");
        press(&mut rt, "nav-pan-down");
        assert_eq!(rt.state.debug.nav.pan(), (PAN_STEP, -PAN_STEP));
        assert!(texts(&rt, "nav-status").ends_with("Zoom 125%."));
        press(&mut rt, "nav-reset");
        assert_eq!((rt.state.debug.nav.pan(), rt.state.debug.nav.zoom()), ((0.0, 0.0), 1.0));
    }

    #[test]
    fn the_empty_scene_says_so() {
        let rt = window(empty_scene);
        assert_eq!(texts(&rt, "nav-empty"), NavPane::new().empty_message().unwrap());
        assert!(info(&rt, "nav-canvas").is_none() && info(&rt, "nav-node-0").is_none());
    }

    #[test]
    fn the_selected_scene_marks_the_selection_and_every_scene_is_registered() {
        let rt = window(selected_scene);
        assert_eq!(rt.state.debug.nav.selected(), Some("list"));
        let names: Vec<_> = SCENES.iter().map(|(n, _)| *n).collect();
        for scene in Scene::ALL {
            assert!(names.contains(&scene.key()) || scene.key() == "pane-navigation", "{}", scene.key());
        }
    }
}
