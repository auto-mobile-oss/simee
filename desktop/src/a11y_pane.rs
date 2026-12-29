//! The Accessibility pane (#671), a device pane on both platforms: the device's accessibility tree
//! from one `observe` read, drawn from [`crate::layout_pane`]'s model (#3342), with search, the
//! selected node's properties and breadcrumbs, and Pick.
//!
//! - **Reading:** `observe` on the debug panel's slow lane when the pane opens and on Reload; the
//!   answer is the device's, so a frame of another device (the stage switched meanwhile) is
//!   dropped.
//! - **Following** (#4019): the read is a `watch` join, whose cursor the pane then polls (every
//!   [`POLL`] seconds, from [`crate::debug::Debug::due`], so only while the pane shows in a visible
//!   window) and applies each diff to the frame it holds: the tree follows the screen with no
//!   press. The feed is let go when the pane hides or the device changes. The selection, the open
//!   rows and the search stay while their element is there. While Pick is on, the newest tree is
//!   held back ("Paused, screen changed") until one press goes on. A failed read stops the
//!   following; Reload is the retry.
//! - **Search** is the model's: text, id and class, expanding to the matches and selecting the
//!   first.
//! - **Pick** (the header's Pick button) gives the screen's pointer to the pane: hovering outlines
//!   the node under it, a press selects that node (clearing a search) and ends Pick, and the
//!   device gets no touch.
//!   Pressing the button again ends it too.
//! - **The outline** of the hovered (else selected) node is drawn over the screen only while the
//!   pane shows for the stage's device ([`layer`]); it is a window element, never in a screenshot.
//!   The element the screen reader's last move went to has its own box there, wider, in orange and
//!   under the node's ([`crate::reader_outline`], #6047).
//!
//! Coordinates: `observe` boxes are device pixels of the frame's first display; the screen shown
//! may be another size (emu streams a large panel downscaled), so points are scaled by the
//! display's size against the shown frame's.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_core::a11y::Bounds;
use sim_core::a11y::wire::{DiffFrame, Frame, ObserveFrame};

use crate::State;
use crate::layout_pane::{LayoutPane, Mark, Row};
use crate::sidebar::{PaneId, header, no_device, why_empty};

/// The most rows the pane draws; a larger tree says how many more there are (search narrows it).
pub const MAX_ROWS: usize = 400;

/// Seconds between the polls of the device's feed: a change shows within about this long.
pub const POLL: f64 = 0.5;

/// The pane's state, kept in [`crate::debug::Debug`].
#[derive(Default)]
pub struct Inspector {
    pub model: LayoutPane,
    /// The search box; the model's query follows it ([`Inspector::sync_query`]).
    pub search: TextEdit,
    /// Pick mode: the pointer over the screen is the pane's.
    pub pick: bool,
    /// The device whose frame the model holds.
    pub device: Option<String>,
    /// The last read's failure, cleared by the next frame.
    pub error: Option<String>,
    /// The device the failed read was for: the pane shows the error only on that device.
    pub error_for: Option<String>,
    /// A read is out.
    pub reading: bool,
    /// The newest frame the feed gave, which diffs apply to; the model shows it unless held back.
    held: Option<Frame>,
    /// The feed's cursor: the next poll asks for what came after it. None: join the feed.
    pub cursor: Option<String>,
    /// The pane follows the device's feed (set by a read, cleared by a failure or by hiding).
    pub following: bool,
    /// The number of the call whose answer applies: an older one (before a reload, a hide or a
    /// device switch) is dropped.
    pub out: Option<u64>,
    /// When the last poll went out, for the pace.
    pub last_poll: Option<f64>,
    /// The screen changed while the tree was held still: [`Inspector::resume`] shows the new one.
    pub stale: bool,
}

impl Inspector {
    /// Forget the frame (another device is on the stage).
    pub fn clear(&mut self) {
        *self = Inspector { search: std::mem::take(&mut self.search), ..Inspector::default() };
        self.sync_query();
    }

    /// An answer for `device`: a `watch`'s (the pane's reads) or an observe frame.
    pub fn took(&mut self, device: &str, value: &Value) {
        self.reading = false;
        self.out = None;
        if value.get("frames").is_some() {
            return self.followed(device, value);
        }
        match ObserveFrame::from_value(value) {
            Ok(frame) => {
                self.held = Frame::new(value).ok();
                self.show(device, frame);
            }
            Err(e) => self.failed(device, e),
        }
    }

    /// Puts `frame` in the model, keeping what the same element still has.
    fn show(&mut self, device: &str, frame: ObserveFrame) {
        if self.device.as_deref() != Some(device) {
            self.model = LayoutPane::new();
        }
        self.model.set_frame(frame);
        self.device = Some(device.to_owned());
        self.error = None;
        self.error_for = None;
        self.stale = false;
        self.sync_query();
    }

    /// A `watch` answer: its cursor, and the frames after the last one (a whole frame to start
    /// from, diffs to apply). A diff that doesn't fit starts the feed over.
    fn followed(&mut self, device: &str, value: &Value) {
        if let Some(c) = value["cursor"].as_str() {
            self.cursor = Some(c.to_owned());
        }
        let mut changed = false;
        for f in value["frames"].as_array().into_iter().flatten() {
            if f["frame"] == "diff" {
                let applied = serde_json::from_value::<DiffFrame>(f.clone()).map_err(|e| e.to_string()).and_then(|d| {
                    let held = self.held.as_mut().ok_or("a diff before a whole frame")?;
                    held.apply(&d).map(|()| !d.is_empty())
                });
                match applied {
                    Ok(c) => changed |= c,
                    Err(_) => {
                        self.cursor = None;
                        return;
                    }
                }
            } else {
                match Frame::new(f) {
                    Ok(h) => {
                        self.held = Some(h);
                        changed = true;
                    }
                    Err(e) => return self.failed(device, e),
                }
            }
        }
        if value["ended"] == true {
            self.cursor = None;
            if let Some(e) = value["error"].as_str() {
                return self.failed(device, e.to_owned());
            }
        }
        let shown = self.device.as_deref() == Some(device) && self.model.frame().is_some();
        if !(changed || !shown) {
            return;
        }
        let Some(frame) = self.held.as_ref().map(Frame::observe) else { return };
        match frame {
            Ok(_) if shown && self.pick => self.stale = true,
            Ok(frame) => self.show(device, frame),
            Err(e) => self.failed(device, e),
        }
    }

    /// The feed's newest frame, held back or not; `None` once the feed failed or was let go.
    pub fn newest(&self) -> Option<&Frame> {
        self.held.as_ref().filter(|_| self.error.is_none())
    }

    /// Shows the tree held back while Pick was on, and goes on following.
    pub fn resume(&mut self) {
        let Some(device) = self.device.clone() else { return };
        if let Some(Ok(frame)) = self.held.as_ref().map(Frame::observe) {
            self.show(&device, frame);
        }
        self.stale = false;
    }

    /// Forgets the feed (the pane hid, the device changed, or a read starts over): the cursor goes
    /// and the next poll joins again. Returns the cursor, which the caller lets go of.
    pub fn unfollow(&mut self) -> Option<String> {
        self.following = false;
        self.out = None;
        self.last_poll = None;
        self.held = None;
        self.stale = false;
        self.cursor.take()
    }

    /// A read for `device` failed (or never reached the worker).
    pub fn failed(&mut self, device: &str, error: String) {
        self.reading = false;
        self.out = None;
        self.following = false;
        self.error = Some(error);
        self.error_for = Some(device.to_owned());
    }

    /// The error to show while `device` is on the stage: only one from that device's read.
    pub fn error_on(&self, device: Option<&str>) -> Option<&str> {
        self.error.as_deref().filter(|_| device.is_some() && self.error_for.as_deref() == device)
    }

    /// The model's query follows the search box.
    pub fn sync_query(&mut self) {
        if self.model.query() != self.search.text.trim() {
            self.model.set_query(&self.search.text);
        }
    }

    /// The frame's display size in pixels, for scaling between the shown screen and the boxes.
    fn display(&self) -> Option<(f32, f32)> {
        let d = self.model.frame()?.displays.first()?;
        (d.width > 0 && d.height > 0).then_some((d.width as f32, d.height as f32))
    }

    /// One line on the read: how many nodes, from where, how long it took.
    pub fn summary(&self) -> Option<String> {
        let f = self.model.frame()?;
        let nodes: usize = f.windows.iter().filter_map(|w| w.root.as_ref()).map(|r| r.walk().len()).sum();
        let windows = f.windows.len();
        Some(format!("{nodes} nodes in {windows} window{} · {} · read in {} ms", if windows == 1 { "" } else { "s" }, f.source, f.read_ms))
    }
}

/// The `watch` call that reads the tree and starts (or joins) the device's feed.
pub fn read_params() -> Value {
    json!({"wait_ms": 0})
}

/// The `watch` call for what came after `cursor`.
pub fn poll_params(cursor: &str) -> Value {
    json!({"cursor": cursor, "wait_ms": 0})
}

// ----- the pointer ------------------------------------------------------------------------------

/// Whether the pane's frame is the stage's device's and the pane shows in the main window.
fn on_stage(s: &State) -> bool {
    let i = &s.debug.a11y;
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    s.debug.pane == Some(PaneId::Accessibility)
        && !popped
        && s.showing_screen()
        && i.device.is_some()
        && i.device == s.selected
        && i.model.frame().is_some()
}

/// Whether Pick has the pointer: a press on the screen selects a node instead of touching.
pub fn picking(s: &State) -> bool {
    s.debug.a11y.pick && on_stage(s)
}

/// Screen pixel `p` (of the frame shown) as the frame's device pixel.
fn to_device(s: &State, p: (f32, f32)) -> (i32, i32) {
    let (w, h) = s.screen_size();
    let (dw, dh) = s.debug.a11y.display().unwrap_or((w as f32, h as f32));
    ((p.0 * dw / w.max(1) as f32) as i32, (p.1 * dh / h.max(1) as f32) as i32)
}

/// A press, drag or release at screen pixel `p` while picking: the node under it is outlined, and
/// selected (ending Pick) on release.
pub fn on_point(s: &mut State, phase: rune::Phase, p: (f32, f32)) {
    let (x, y) = to_device(s, p);
    let i = &mut s.debug.a11y;
    if phase == rune::Phase::Up {
        // A search would hide the picked row when it isn't a match: the pick clears it, and the
        // tree shows the element in its place.
        if !i.search.text.is_empty() {
            i.search = TextEdit::default();
            i.sync_query();
        }
        i.model.pick(x, y);
        i.model.hover(None);
        i.pick = false;
    } else {
        i.model.hover_at(x, y);
    }
}

/// The pointer over the screen while picking: the node under it is outlined.
pub fn on_hover(s: &mut State, p: (f32, f32)) {
    if picking(s) {
        let (x, y) = to_device(s, p);
        s.debug.a11y.model.hover_at(x, y);
    }
}

/// The pointer left the screen: no hover outline.
pub fn on_leave(s: &mut State) {
    s.debug.a11y.model.hover(None);
}

/// The outline color: the accent.
fn outline() -> rune::Color {
    tok::accent(0, true)
}

/// The screen reader's outline color.
fn reader_outline() -> rune::Color {
    tok::accent(3, true)
}

/// The boxes over the screen, inert: the screen reader's element's, then the hovered (else selected)
/// node's; nothing unless the pane shows for the stage's device. On one element both show: the
/// reader's border is the wider, and the node's covers its outer half.
pub fn layer(device: El, s: &State) -> El {
    if !on_stage(s) {
        return device;
    }
    let i = &s.debug.a11y;
    let (vw, vh) = s.screen_points;
    if vw <= 0.0 || vh <= 0.0 {
        return device;
    }
    let boxed = |device: El, key: &'static str, b: Bounds, (dw, dh): (f32, f32), width: f32, color: rune::Color| {
        let r = rect_pt(b, vw / dw, vh / dh);
        device.child(el().key(key).absolute(r[0], r[1]).size(r[2], r[3]).border(width, color).instant_changes().inert())
    };
    let device = match s.debug.reader.outlined().filter(|_| i.newest().is_some()) {
        Some((b, display)) => boxed(device, "reader-outline", b, display, 4.0, reader_outline()),
        None => device,
    };
    let Some(b) = i.model.highlight() else { return device };
    let (w, h) = s.screen_size();
    boxed(device, "a11y-outline", b, i.display().unwrap_or((w as f32, h as f32)), 2.0, outline())
}

fn rect_pt(b: Bounds, kx: f32, ky: f32) -> [f32; 4] {
    [b.x as f32 * kx, b.y as f32 * ky, (b.width as f32 * kx).max(1.0), (b.height as f32 * ky).max(1.0)]
}

// ----- the view ---------------------------------------------------------------------------------

fn toggle_pick(s: &mut State) {
    let i = &mut s.debug.a11y;
    i.pick = !i.pick;
    if !i.pick {
        i.model.hover(None);
    }
}

fn select(s: &mut State, key: &str) {
    s.debug.a11y.model.select(Some(key));
}

fn fold(s: &mut State, key: &str) {
    s.debug.a11y.model.toggle(key);
}

fn mark_word(m: Mark) -> Option<&'static str> {
    match m {
        Mark::None => None,
        Mark::Added => Some("added"),
        Mark::Removed => Some("removed"),
        Mark::Changed => Some("changed"),
        Mark::Moved => Some("moved"),
    }
}

fn tree_row(r: &Row, nth: usize, t: Theme) -> El {
    let hover = if r.selected { t.control_track } else { t.hover };
    let key = r.key.clone();
    let disclosure = if r.has_children {
        let key = r.key.clone();
        let glyph = if r.expanded { &crate::icons::CHEVRON_DOWN } else { &crate::icons::CHEVRON_RIGHT };
        row()
            .key(format!("a11y-fold-{nth}"))
            .role("button")
            .label(format!("{} {}", if r.expanded { "Collapse" } else { "Expand" }, r.title))
            .size(16.0, 16.0)
            .center()
            .radius(radius::SM)
            .hover(t.hover)
            .on_press(move |s: &mut State| fold(s, &key))
            .child(rune::icon(glyph, 12.0).color(t.text_secondary))
    } else {
        el().size(16.0, 16.0)
    };
    let color = if r.matched { tok::accent(0, true) } else { t.text };
    let label = match mark_word(r.mark) {
        Some(m) => format!("{} ({m})", r.title),
        None => r.title.clone(),
    };
    row()
        .key(format!("a11y-row-{nth}"))
        .role("button")
        .label(label.clone())
        .a11y_selected(r.selected)
        .w_full()
        .h(22.0)
        .pl(4.0 + 12.0 * r.depth as f32)
        .pr(4.0)
        .gap(4.0)
        .center_y()
        .radius(radius::SM)
        .fill(if r.selected { t.control_track } else { t.control_off.alpha(0.0) })
        .hover(hover)
        .on_press(move |s: &mut State| select(s, &key))
        .child(disclosure)
        .child(text(label).key(format!("a11y-title-{nth}")).font(type_::MONO_CAPTION).color(color).grow(1.0).min_w(0.0).truncate())
}

fn pick_button(on: bool, screen: bool, t: Theme) -> El {
    let button = row()
        .key("a11y-pick")
        .role("button")
        .label("Pick an element on the screen")
        .help(if screen { PICK_HELP } else { PICK_NEEDS_SCREEN }.to_owned())
        .checked(on)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .child(rune::icon(&crate::icons::SELECT, 15.0).color(t.text))
        .child(text("Pick").font(type_::LABEL).color(t.text));
    if screen { button.on_press(toggle_pick) } else { button.opacity(0.5) }
}

const PICK_HELP: &str = "Pick: hover the screen to outline an element, click to select it";
/// Pick outlines on the stage's screen, which a stock-emulator device doesn't have here.
const PICK_NEEDS_SCREEN: &str = "Pick needs the device's screen, which shows only under simee's emulator";

/// The mark on a tree held still while the screen changed, with the one press that goes on.
fn paused_row(t: Theme) -> El {
    row()
        .key("a11y-paused")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text("Paused, screen changed").key("a11y-paused-text").font(type_::LABEL).color(tok::accent(2, true)).grow(1.0).min_w(0.0))
        .child(
            row()
                .key("a11y-resume")
                .role("button")
                .label("Show the current screen's tree")
                .h(24.0)
                .px(8.0)
                .center()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .on_press(|s: &mut State| s.debug.a11y.resume())
                .child(text("Continue").font(type_::LABEL).color(t.text)),
        )
}

fn search_box(i: &Inspector, t: Theme) -> El {
    rune::text_input(&i.search, type_::BODY)
        .key("a11y-search")
        .label("Search the accessibility tree")
        .single_line()
        .placeholder("Search label, #id or class", t.text_secondary)
        .color(t.text)
        .w_full()
        .px(8.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut State| &mut s.debug.a11y.search)
        .on_input_change(|s: &mut State, _: &mut Tx| s.debug.a11y.sync_query())
}

fn details(i: &Inspector, t: Theme) -> El {
    let props = i.model.properties();
    let mut c = col().key("a11y-details").w_full().gap(2.0);
    if props.is_empty() {
        return c.child(
            text("Select an element, or Pick one on the screen.").key("a11y-hint").font(type_::LABEL).color(t.text_secondary).wrap(),
        );
    }
    let crumbs: Vec<String> = i.model.breadcrumbs().into_iter().map(|c| c.text).collect();
    c = c.child(text(crumbs.join(" › ")).key("a11y-crumbs").font(type_::LABEL).color(t.text_secondary).wrap());
    for (n, (name, value)) in props.into_iter().enumerate() {
        c = c.child(
            row()
                .key(format!("a11y-prop-{name}"))
                .w_full()
                .gap(8.0)
                .child(text(name).font(type_::MONO_CAPTION).color(t.text_secondary).w(84.0))
                .child(text(value).key(format!("a11y-value-{n}")).font(type_::MONO_CAPTION).color(t.text).grow(1.0).min_w(0.0).wrap()),
        );
    }
    c
}

pub fn body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Accessibility) {
        return no_device(PaneId::Accessibility, &why, t);
    }
    let i = &s.debug.a11y;
    let mut trailing = vec![pick_button(i.pick, s.showing_screen(), t)];
    trailing.extend(crate::debug::view_trailing::<State>(&s.debug, t));
    let mut c = col().key("panel-accessibility").w_full().gap(8.0).child(header(PaneId::Accessibility, trailing, t));
    if !s.showing_screen() {
        c = c.child(text(PICK_NEEDS_SCREEN).key("a11y-pick-note").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    c = c.child(crate::reader_controls::section(s, t)).child(search_box(i, t));
    let error = i.error_on(s.selected.as_deref());
    if let Some(e) = error {
        c = c.child(text(format!("Couldn't read the tree: {e}")).key("a11y-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    let fresh = i.device.is_some() && i.device == s.selected;
    if !fresh || i.model.frame().is_none() {
        let word = if i.reading { "Reading the accessibility tree…" } else { "No tree read yet: Reload to try again." };
        return c.child(text(word).key("a11y-empty").font(type_::BODY).color(t.text_secondary));
    }
    if let Some(line) = i.summary() {
        c = c.child(text(line).key("a11y-summary").font(type_::MONO_CAPTION).color(t.text_secondary));
    }
    if i.stale {
        c = c.child(paused_row(t));
    }
    if i.pick {
        c = c.child(
            text("Pick: hover the screen, click an element to select it.")
                .key("a11y-picking")
                .font(type_::LABEL)
                .color(tok::accent(0, true)),
        );
    }
    let rows = i.model.rows();
    if rows.is_empty() {
        let word = if i.model.query().is_empty() { "The device shows no elements." } else { "No element matches." };
        c = c.child(text(word).key("a11y-no-rows").font(type_::LABEL).color(t.text_secondary));
    }
    let mut list = col().key("a11y-tree").w_full().gap(0.0);
    for (n, r) in rows.iter().take(MAX_ROWS).enumerate() {
        list = list.child(tree_row(r, n, t));
    }
    c = c.child(list);
    if rows.len() > MAX_ROWS {
        c = c.child(
            text(format!("{} more rows: search to narrow the tree.", rows.len() - MAX_ROWS))
                .key("a11y-more")
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    }
    c.child(text("SELECTED").font(type_::SECTION).color(t.text_secondary)).child(details(i, t))
}

// ----- scenes -----------------------------------------------------------------------------------

/// A Settings-like frame sized to the screen shown (`w` by `h` device pixels): a heading, a search
/// field, and a list of four rows, one a switch. Android's carries class names and resource ids.
pub fn demo_frame(android: bool, device: &str, w: i32, h: i32) -> ObserveFrame {
    let px = |fx: f32, fy: f32, fw: f32, fh: f32| json!({"x": (fx * w as f32) as i32, "y": (fy * h as f32) as i32, "width": (fw * w as f32) as i32, "height": (fh * h as f32) as i32});
    let ident = |name: &str| if android { format!("com.android.settings:id/{name}") } else { name.to_owned() };
    let class = |c: &str| if android { json!({"class": format!("android.widget.{c}")}) } else { json!({}) };
    let item = |n: usize, label: &str, value: Option<&str>, id: &str, role: &str| {
        let y = 0.24 + 0.075 * n as f32;
        json!({"key": format!("k-item-{n}"), "id": format!("0.2.{n}"), "role": role, "label": label, "value": value,
            "identifier": ident(id), "bounds": px(0.0, y, 1.0, 0.07), "enabled": true, "focusable": true,
            "checked": (role == "switch").then_some(false), "actions": ["tap"], "native": class(if role == "switch" { "Switch" } else { "LinearLayout" }),
            "children": []})
    };
    let root = json!({"key": "k-root", "id": "0", "role": "application", "label": "Settings", "bounds": px(0.0, 0.0, 1.0, 1.0),
    "native": class("FrameLayout"), "children": [
        {"key": "k-title", "id": "0.0", "role": "heading", "label": "Settings", "heading": true, "bounds": px(0.05, 0.06, 0.6, 0.06),
            "native": class("TextView"), "children": []},
        {"key": "k-search", "id": "0.1", "role": "text_field", "label": "Search", "hint": "Search settings", "identifier": ident("search"),
            "bounds": px(0.05, 0.14, 0.9, 0.06), "enabled": true, "focusable": true, "actions": ["tap", "set_text"],
            "native": class("EditText"), "children": []},
        {"key": "k-list", "id": "0.2", "role": "list", "identifier": ident("list"), "bounds": px(0.0, 0.23, 1.0, 0.32),
            "native": class("RecyclerView"), "children": [
                item(0, "Wi-Fi", Some("simee"), "wifi", "list_item"),
                item(1, "Bluetooth", Some("On"), "bluetooth", "list_item"),
                item(2, "Airplane mode", None, "airplane", "switch"),
                item(3, "Display & Brightness", None, "display", "list_item"),
            ]},
    ]});
    let app = if android { "com.android.settings" } else { "com.apple.Preferences" };
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": if android { "android" } else { "ios" }, "device": device, "epoch": "demo",
        "seq": 1, "captured_ns": 0, "device_uptime_ms": 0, "source": if android { "uiautomation" } else { "axserver" }, "read_ms": 18,
        "displays": [{"id": 0, "width": w, "height": h, "scale": 3.0, "rotation": 0}], "focus": null,
        "windows": [{"id": 1, "kind": "app", "app": app, "bounds": px(0.0, 0.0, 1.0, 1.0), "display": 0, "layer": 0,
            "active": true, "focused": true, "pip": false, "hash": "demo", "root": root}]
    }))
    .expect("the demo frame is a frame")
}

/// The demo's frame for the stage's device.
pub fn demo(s: &mut State) {
    let Some(udid) = s.selected.clone() else { return };
    let (w, h) = s.screen_size();
    let android = s.debug.android;
    let frame = demo_frame(android, &udid, w as i32, h as i32);
    let v = serde_json::to_value(&frame).expect("a frame serializes");
    s.debug.a11y.took(&udid, &v);
}

/// `pane-accessibility-search`: "wi-fi" typed in the search.
pub fn search_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Accessibility, false, true);
    s.debug.a11y.search = TextEdit::new("wi-fi");
    s.debug.a11y.sync_query();
}

/// `pane-accessibility-pick`: Pick on, the pointer over the switch, Bluetooth selected.
pub fn pick_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Accessibility, false, true);
    let (w, h) = s.screen_size();
    let i = &mut s.debug.a11y;
    i.pick = true;
    i.model.pick((w / 2) as i32, (0.24 * h as f32 + 0.075 * h as f32 * 1.5) as i32);
    i.model.hover_at((w / 2) as i32, (0.24 * h as f32 + 0.075 * h as f32 * 2.5) as i32);
}

/// The Accessibility pane's headless scenes beside the sidebar's `pane-accessibility` (#671).
pub static SCENES: &[crate::Scene] = &[
    ("pane-accessibility-pick", pick_scene),
    ("pane-accessibility-reader", crate::reader_controls::scene),
    ("pane-accessibility-search", search_scene),
];

#[cfg(test)]
mod tests;
