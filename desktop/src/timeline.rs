//! The timeline of an open recording (#1066; docs/design/record-playback.md section 7,
//! "Timeline"): one lane per track under the playback screen's transport, painted from
//! `sim_recording::timeline::list`, the shapes the web player paints too; the colors are chosen here
//! ([`color`]).
//!
//! - **Lanes**, top to bottom: the video (a filmstrip's place until the player supplies
//!   thumbnails), input (taps as dots, swipes as bars), device events with
//!   the hinge's movements and screen changes, app events and crashes,
//!   network flows (bars colored by status, overlapping flows in rows), logs (density, errors as
//!   ticks), signposts (an iOS collection's intervals in rows; shown when the recording has one), perf sparklines (`frames.fps`, `frames.long`, `cpu.pct`, `mem.footprint`),
//!   attachments (bars), markers and, under them, one lane for each track of the program that drove the
//!   device (#6296: its label and color, or the timeline's own where it has none). Pressing a lane's name hides it; the hidden ones are chips
//!   under the lanes that show them again ([`crate::registry::Prefs`]' `timeline_hidden`).
//! - **Data** is read once on a thread of its own from `recording` and `recording_events` pages
//!   ([`read`]), the device's states from the recording's file; drawing then costs the width, not the row count: each lane is a bounded number of
//!   primitives per pixel column for the span on screen, and the lanes are one memoized canvas
//!   that a hover or a cursor move doesn't rebuild.
//! - **Gestures.** The pointer's item is named in a tooltip. A click on a lane moves the cursor
//!   there and a drag selects a range; any press on the ruler scrubs. Both clear the cursor's
//!   anchor (`Cursor::seek`). The wheel zooms about the pointer and pans sideways; Fit shows the
//!   whole recording again. A double-click on an attachment with a perf record opens it with
//!   `perf_record_open`.
//! - **The host.** The timeline doesn't own the cursor: the recording's
//!   [`crate::player::PlaybackSession`] does, and holds the timeline beside it. A host gives
//!   [`Hooks`]: where its timeline and that cursor are, how to keep a lane hidden, and how to open
//!   an attachment ([`WINDOW`] in the main window, a small host in the tests).

use std::sync::{Arc, Mutex, PoisonError};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, Drag, El, LineCap, Phase, Shape, Tx, Waker, canvas, col, el, memo, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_recording::recording::Manifest;
use sim_recording::recording::client::ClientRow;
use sim_recording::recording::device_state::DeviceStates;
use sim_recording::recording::events::{Event, Flow, Sample};
use sim_recording::recording::perfetto_export::Signpost;
use sim_recording::timeline::lanes::{self, Data, Hit, Lane, Press, RULER_H, Target, Tone, View};
use sim_recording::timeline::list::{self, List, Over, Role};
use sim_recording::timeline::{Cursor, Track};

use crate::State;

/// How the timeline reaches the API: `sim_api::call_method`, or a stand-in in tests.
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// How the timeline gets the device-state track, which `recording_events` hasn't got: from the
/// recording's file ([`states`]), or a stand-in in tests.
pub type States = fn(&Manifest) -> Result<Option<DeviceStates>, String>;

/// The device-state track of a recording on this host.
fn states(manifest: &Manifest) -> Result<Option<DeviceStates>, String> {
    if manifest.tracks.device_state.is_none() {
        return Ok(None);
    }
    let (dir, manifest) = sim_api::open_recording(&manifest.id)?;
    sim_recording::playback::read_device_states(&dir, &manifest.tracks)
}

pub const KEY: &str = "timeline";
pub const LANES_KEY: &str = "timeline-lanes";
pub const HOVER_KEY: &str = "timeline-hover";
pub const FIT_KEY: &str = "timeline-fit";
pub const STATUS_KEY: &str = "timeline-status";

/// The lane names' column, in points.
pub const LABEL_W: f32 = 84.0;
/// Room between lanes, in points.
pub const GAP: f32 = 2.0;
/// The perf lane's sparklines as their names say them, in [`lanes::PERF_METRICS`]' order.
const PERF_NAMES: [&str; 4] = ["fps", "long frames", "cpu %", "memory"];
/// Rows a `recording_events` page asks for (the API's most).
const PAGE: u64 = 1000;

/// The key of a lane's name, which hides it when pressed.
pub fn label_key(track: Track) -> String {
    format!("timeline-label:{}", key_name(track))
}

/// The key of a hidden lane's chip, which shows it again.
pub fn hidden_key(track: Track) -> String {
    format!("timeline-hidden:{}", key_name(track))
}

fn key_name(track: Track) -> String {
    if let Track::Client(i) = track { format!("client:{i}") } else { track.name().to_owned() }
}

/// The pointer's item and where the pointer is, in the lanes' points.
#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub hit: Hit,
    pub x: f32,
    pub y: f32,
}

type Loaded = Arc<Mutex<Option<Result<Tracks, String>>>>;

/// What [`read`] finds.
pub struct Tracks {
    pub manifest: Manifest,
    pub data: Data,
    /// Why a part of it is missing.
    pub missing: Option<String>,
}

/// One open recording's timeline: what is on screen and what it draws.
pub struct Timeline {
    pub id: String,
    pub view: View,
    pub data: Arc<Data>,
    /// Bumped when the data or the view changes: the lanes' memo key.
    pub generation: u64,
    pub hover: Option<Hover>,
    /// Why the tracks or some of them can't be read, or that they are being read.
    pub status: Option<String>,
    loaded: Loaded,
}

impl Timeline {
    /// A timeline over data already read (a scene's, a test's), the whole recording `width` wide.
    pub fn new(id: &str, duration_ns: u64, data: Data, width: f32) -> Timeline {
        Timeline {
            id: id.to_owned(),
            view: View::new(duration_ns, width),
            data: Arc::new(data),
            generation: 1,
            hover: None,
            status: None,
            loaded: Arc::default(),
        }
    }

    /// Reads recording `id`'s tracks on a thread of its own; [`Timeline::poll`] takes them.
    pub fn open(id: &str, duration_ns: u64, call: Call, waker: Option<Waker>) -> Timeline {
        let mut tl = Timeline::new(id, duration_ns, Data::default(), 600.0);
        tl.status = Some("Reading the recording's tracks…".into());
        let (slot, id) = (tl.loaded.clone(), id.to_owned());
        let spawned = std::thread::Builder::new().name("simee-timeline-read".into()).spawn(move || {
            let mut session = Session::default();
            let out = read(&mut |method: &str, p: &Value| call(&mut session, method, p), states, &id);
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(out);
            if let Some(w) = waker {
                w();
            }
        });
        if spawned.is_err() {
            tl.status = Some("Can't read the recording's tracks: no thread to read them on".into());
        }
        tl
    }

    /// Takes finished reads; whether anything changed.
    pub fn poll(&mut self) -> bool {
        let Some(out) = self.loaded.lock().unwrap_or_else(PoisonError::into_inner).take() else { return false };
        match out {
            Ok(Tracks { manifest, data, missing }) => {
                let width = self.view.width();
                self.view = View::new(manifest.span.t1_ns.max(self.view.duration_ns()), width);
                self.data = Arc::new(data);
                self.status = missing;
            }
            Err(e) => self.status = Some(format!("Can't read the recording's tracks: {}", e.lines().next().unwrap_or(&e))),
        }
        self.generation += 1;
        true
    }

    fn changed(&mut self) {
        self.generation += 1;
    }
}

/// Reads a recording's manifest and every track's pages into the lanes' data.
pub fn read(call: &mut dyn FnMut(&str, &Value) -> Result<Value, String>, states: States, id: &str) -> Result<Tracks, String> {
    let manifest: Manifest = serde_json::from_value(call("recording", &json!({"id": id, "reveal": true}))?).map_err(|e| e.to_string())?;
    let mut data = Data::default();
    for a in &manifest.attachments {
        data.push_attachment(a);
    }
    if manifest.tracks.events.is_some() {
        pages(call, id, "events", None, None, &mut |row| {
            if let Ok(e) = serde_json::from_value::<Event>(row) {
                data.push_event(&e);
            }
            true
        })?;
    }
    // A track that can't be read leaves its rows out, not the whole timeline, and says so.
    let mut missing = None;
    match states(&manifest) {
        Ok(None) => {}
        Ok(Some(states)) => {
            // A line that isn't a row is skipped; the manifest says how many there were.
            let (rows, count) = (states.rows().len() as u64, manifest.tracks.device_state.as_ref().map_or(0, |t| t.count));
            if rows < count {
                missing = Some(format!("Can't read the device's states: {rows} of {count} rows are readable"));
            }
            data.push_device_states(&states);
        }
        Err(e) => missing = Some(format!("Can't read the device's states: {}", e.lines().next().unwrap_or(&e))),
    }
    for log in &manifest.tracks.logs {
        pages(call, id, "logs", Some(&log.source), None, &mut |row| {
            data.push_log(row["t"].as_i64().unwrap_or(0), row["lvl"].as_str().unwrap_or(""));
            true
        })?;
    }
    if manifest.tracks.network.is_some() {
        pages(call, id, "network", None, None, &mut |row| {
            if let Ok(f) = serde_json::from_value::<Flow>(row) {
                data.push_flow(&f);
            }
            true
        })?;
    }
    if manifest.tracks.perf.is_some() {
        pages(call, id, "perf", None, None, &mut |row| {
            if let Ok(s) = serde_json::from_value::<Sample>(row) {
                data.push_sample(&s);
            }
            true
        })?;
    }
    if manifest.attachments.iter().any(|a| a.extra.get("source").is_some_and(|s| s == "signposts")) {
        // A collection's trace that can't be read leaves its lane out, not the whole timeline.
        let _ = pages(call, id, "signposts", None, None, &mut |row| {
            if let Ok(s) = serde_json::from_value::<Signpost>(row) {
                data.push_signpost(&s);
            }
            true
        });
    }
    data.set_clients(&manifest);
    for i in 0..data.clients.len() {
        let track = manifest.tracks.client[i].name.clone();
        if data.clients[i].name != track {
            // A track is asked for by its name, and that is the first one's.
            data.clients[i].cant_read("another track has its name");
            continue;
        }
        let read = pages(call, id, "client", Some(&track), None, &mut |row| {
            if let Ok(r) = serde_json::from_value::<ClientRow>(row) {
                data.push_client(i, &r);
            }
            true
        });
        // Its lane says so.
        if let Err(e) = read {
            data.clients[i].cant_read(&e);
        }
    }
    data.finish();
    Ok(Tracks { manifest, data, missing })
}

/// Every page of one track, oldest first, the rows matching `q` when it is given (the API's
/// filter), until `each` says to stop (false).
pub fn pages(
    call: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    id: &str,
    track: &str,
    source: Option<&str>,
    q: Option<&str>,
    each: &mut dyn FnMut(Value) -> bool,
) -> Result<(), String> {
    let mut cursor: Option<String> = None;
    loop {
        let mut p = json!({"id": id, "track": track, "limit": PAGE});
        if let Some(s) = source {
            p["source"] = json!(s);
        }
        if let Some(q) = q.filter(|q| !q.is_empty()) {
            p["q"] = json!(q);
        }
        if let Some(c) = &cursor {
            p["cursor"] = json!(c);
        }
        let mut page = call("recording_events", &p)?;
        if let Value::Array(rows) = page["rows"].take() {
            for row in rows {
                if !each(row) {
                    return Ok(());
                }
            }
        }
        match page["next_cursor"].as_str() {
            // A cursor that doesn't move on would read the same page forever.
            Some(next) if cursor.as_deref() != Some(next) => cursor = Some(next.to_owned()),
            _ => return Ok(()),
        }
    }
}

/// What the timeline needs of its host.
pub struct Hooks<S> {
    /// The open recording's timeline and its session's cursor, while it is open.
    pub at: fn(&mut S) -> Option<(&mut Timeline, &mut Cursor)>,
    /// Hide a lane (true) or show it again (false), kept in the settings.
    pub hide: fn(&mut S, Track, bool),
    /// Open a perf record (`perf_record_open`) by id.
    pub open: fn(&mut S, &str),
}

impl<S> Clone for Hooks<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Hooks<S> {}

/// A tone's color: the Network pane's status colors, a crash as the Logs pane's fatal.
pub fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Plain => tok::accent(0, true),
        Tone::Ok => tok::accent(4, true),
        Tone::Redirect => tok::accent(3, true),
        Tone::ClientError | Tone::ServerError | Tone::Failed => tok::accent(2, true),
        Tone::Crash => tok::accent(1, true),
    }
}

/// The color of a lane's marks of no particular tone.
fn lane_color(track: Track) -> Color {
    match track {
        Track::Markers => tok::accent(3, true),
        Track::Attachments => tok::accent(1, true),
        _ => tok::accent(0, true),
    }
}

/// The lanes `tl` shows with `hidden` left out.
pub fn laid_out(tl: &Timeline, hidden: &[Track]) -> Vec<Lane> {
    lanes::layout_of(&tl.data, hidden, GAP)
}

/// The list's sizes here.
fn theme() -> list::Theme {
    list::Theme { gap: GAP, ..Default::default() }
}

/// The color of a lane's marks of no particular tone: a client's track may have its own.
fn own_color(data: &Data, track: Track) -> Color {
    data.client(track).and_then(|c| c.color).map_or_else(|| lane_color(track), |[r, g, b]| Color::srgb_u8(r, g, b))
}

/// A shape's color.
fn color(role: Role, data: &Data, t: Theme) -> Color {
    let marked = |track, tone| if tone == Tone::Plain { own_color(data, track) } else { tone_color(tone) };
    match role {
        Role::Ruler => t.separator,
        Role::Tick | Role::Video => t.separator.alpha(0.35),
        Role::Divider => t.separator.alpha(0.5),
        Role::Label | Role::AttachmentName => t.text_secondary,
        Role::Dot(track, tone) => marked(track, tone),
        Role::Bar(track, tone) => marked(track, tone).alpha(0.85),
        Role::Lines => t.text_secondary.alpha(0.55),
        Role::Error => tone_color(Tone::Failed),
        Role::Spread(i) => tok::accent(i, true).alpha(0.5),
        Role::Metric(i) => tok::accent(i, true),
        Role::Attachment => lane_color(Track::Attachments).alpha(0.45),
        Role::AttachmentStart => lane_color(Track::Attachments),
        Role::Range => tok::accent(0, true).alpha(0.16),
        Role::Pointer => t.text_secondary.alpha(0.6),
        Role::Playhead => tok::accent(0, true),
    }
}

/// The list's shapes but its texts, which are elements of their own.
fn paint(list: &List, data: &Data, t: Theme) -> Shape {
    let [w, h] = list.size;
    let mut shape = Shape::with_capacity(list.shapes.len()).view_box(w, h);
    for s in &list.shapes {
        let color = color(s.role(), data, t);
        shape = match s {
            list::Shape::Rect { at, .. } => shape.rect(*at, color),
            list::Shape::Line { from, to, width, .. } => shape.line(*from, *to, *width, LineCap::Butt, color),
            list::Shape::Mark { from, to, width, .. } => shape.line(*from, *to, *width, LineCap::Round, color),
            list::Shape::Path { points, width, .. } => shape.stroke(&list.points[points.clone()], *width, color),
            list::Shape::Text { .. } => shape,
        };
    }
    shape
}

#[cfg(test)]
thread_local! {
    /// How often this thread drew the lanes.
    static DRAWN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The lanes as one canvas, with the ruler's labels. What moves with the pointer or the cursor is
/// drawn over it apart ([`marks_over`]).
fn lanes_canvas(tl: &Timeline, layout: &[Lane], t: Theme) -> El {
    #[cfg(test)]
    DRAWN.with(|n| n.set(n.get() + 1));
    let mut list = List::default();
    list.draw(&tl.view, &tl.data, layout, &theme());
    let [w, h] = list.size;
    let mut out = el().size(w, h).radius(radius::SM).fill(t.hover).child(canvas(paint(&list, &tl.data, t)).size(w, h).inert());
    for s in list.shapes {
        if let list::Shape::Text { at: [x, y, room, _], text: label, role } = s {
            let mut label = text(label).font(type_::LABEL).color(color(role, &tl.data, t)).absolute(x, y).inert();
            // What a lane says may be longer than there is room; a tick's time never is.
            if y >= RULER_H {
                label = label.max_w(room).truncate();
            }
            out = out.child(label);
        }
    }
    out
}

/// What the pointer and the cursor put over the lanes: the selected range, the hover line and
/// the playhead.
fn marks_over(tl: &Timeline, cursor: &Cursor, layout: &[Lane], t: Theme) -> Shape {
    let mut list = List::default();
    let over = Over { t_ns: cursor.t_ns, range: cursor.range, pointer: tl.hover.as_ref().map(|hv| hv.x) };
    list.draw_over(&tl.view, &over, layout, &theme());
    paint(&list, &tl.data, t)
}

/// The pointer at `(x, y)` in the lanes' points: the item under it, if it is over a lane.
fn hover_at(tl: &Timeline, layout: &[Lane], x: f32, y: f32) -> Option<Hover> {
    let (track, fy) = lanes::lane_at(layout, y - RULER_H)?;
    Some(Hover { hit: lanes::hit(&tl.view, &tl.data, track, x, fy), x, y })
}

fn on_drag<S>(s: &mut S, d: &Drag, hidden: &[Track], hooks: Hooks<S>) {
    let mut open = None;
    {
        let Some((tl, cursor)) = (hooks.at)(s) else { return };
        let layout = laid_out(tl, hidden);
        let scrub = d.start_y < RULER_H;
        match (d.phase, lanes::press(&tl.view, d.start_x, d.x, scrub)) {
            (Phase::Down, Press::Seek(t)) if scrub => cursor.seek(t),
            (Phase::Down, _) => {}
            (Phase::Move, Press::Seek(t)) if scrub => cursor.seek(t),
            (Phase::Move, Press::Select(a, b)) => cursor.select_range(a, b),
            (Phase::Move, Press::Seek(_)) => {}
            (Phase::Up, _) if d.cancelled() => {}
            (Phase::Up, Press::Seek(t)) => {
                if !scrub
                    && d.clicks >= 2
                    && let Some(Hover { hit: Hit { target: Target::Attachment(i), .. }, .. }) = hover_at(tl, &layout, d.x, d.y)
                {
                    open = tl.data.attachments.get(i).and_then(|a| a.record_id.clone());
                }
                cursor.seek(t);
            }
            (Phase::Up, Press::Select(a, b)) => cursor.select_range(a, b),
        }
        tl.hover = hover_at(tl, &layout, d.x, d.y);
    }
    if let Some(record) = open {
        (hooks.open)(s, &record);
    }
}

/// The timeline of `tl` with `cursor`, its hidden lanes left out, in the `dark` or light theme
/// `t`, reaching its host through `hooks`.
pub fn view<S: 'static>(tl: &Timeline, cursor: &Cursor, hidden: &[Track], t: Theme, dark: bool, hooks: Hooks<S>) -> El {
    view_named(tl, cursor, hidden, t, dark, hooks, Names::RECORDING)
}

/// How a host names the lanes: a recording's own, or its own (the Storyboard's camera lane is
/// the input lane's place), and whether hidden lanes have chips to bring them back.
#[derive(Clone, Copy)]
pub struct Names {
    pub label: fn(Track) -> &'static str,
    pub chips: bool,
}

impl Names {
    /// A recording's lanes, hidden ones with their chips.
    pub const RECORDING: Names = Names { label: lanes::label, chips: true };
}

/// [`view`] with the host's lane names.
pub fn view_named<S: 'static>(tl: &Timeline, cursor: &Cursor, hidden: &[Track], t: Theme, dark: bool, hooks: Hooks<S>, names: Names) -> El {
    let layout = laid_out(tl, hidden);
    let h = list::height(&layout, &theme());
    let w = tl.view.columns() as f32;
    let hidden_bits = hidden.iter().fold(0u32, |b, t| b | 1u32.checked_shl(t.index() as u32).unwrap_or(0));
    let key = (tl.id.clone(), tl.generation, tl.view.t0(), tl.view.t1(), w.to_bits(), dark, hidden_bits);
    let base = memo(format!("timeline-lanes:{}", tl.id), key, || lanes_canvas(tl, &layout, t));
    let hidden_list = hidden.to_vec();
    let hidden_move = hidden.to_vec();
    let mut stage = el()
        .key(LANES_KEY)
        .role("img")
        .label("Timeline: the recording's tracks over time")
        .size(w, h)
        .radius(radius::SM)
        .child(base)
        .child(canvas(marks_over(tl, cursor, &layout, t)).size(w, h).absolute(0.0, 0.0).inert())
        .on_drag(move |s: &mut S, d: &mut Drag, _: &mut Tx| on_drag(s, d, &hidden_list, hooks))
        .on_pointer_move_local(move |s: &mut S, p: rune::PointerEvent, _: &mut Tx| {
            if let Some((tl, _)) = (hooks.at)(s) {
                let layout = laid_out(tl, &hidden_move);
                tl.hover = hover_at(tl, &layout, p.x, p.y);
            }
        })
        .on_hover_change(move |s: &mut S, inside: bool, _: &mut Tx| {
            if let (false, Some((tl, _))) = (inside, (hooks.at)(s)) {
                tl.hover = None;
            }
        })
        .on_wheel(move |s: &mut S, e: rune::WheelEvent, _: &mut Tx| {
            if let Some((tl, _)) = (hooks.at)(s)
                && tl.view.wheel(e.dx, e.dy, e.x)
            {
                tl.hover = None;
                tl.changed();
            }
            true
        });
    if let Some(hv) = &tl.hover {
        // Monospaced: about 7.2 points a character, and the padding.
        let tip_w = hv.hit.text.chars().count() as f32 * 7.2 + 12.0;
        let left = (hv.x + 10.0).min((w - tip_w).max(0.0));
        let top = if hv.y + 34.0 > h { (hv.y - 28.0).max(0.0) } else { hv.y + 12.0 };
        stage = stage.child(
            text(hv.hit.text.clone())
                .key(HOVER_KEY)
                .font(type_::MONO_CAPTION)
                .color(Color::WHITE)
                .absolute(left, top)
                .px(6.0)
                .py(3.0)
                .radius(radius::SM)
                .fill(Color::BLACK.alpha(0.75))
                .inert(),
        );
    }
    // A client's track has its own name; the host names the others.
    let name_of = |track| if tl.data.client(track).is_some() { tl.data.lane_label(track) } else { (names.label)(track) };
    let mut lane_names = col().w(LABEL_W).pt(RULER_H).gap(GAP);
    for lane in &layout {
        let track = lane.track;
        let name = if track == Track::Perf {
            // Each sparkline's name in its line's color.
            let mut metrics = col().h(lane.h);
            for (i, m) in PERF_NAMES.iter().enumerate() {
                metrics = metrics.child(
                    text((*m).to_owned()).font(type_::LABEL).color(tok::accent(i, true)).h(lane.h / PERF_NAMES.len() as f32).center_y(),
                );
            }
            metrics
        } else {
            let name = text(name_of(track).to_owned()).font(type_::LABEL).color(t.text_secondary).h(lane.h).center_y();
            // A client's label may be longer than the column is wide.
            if tl.data.client(track).is_some() { name.max_w(LABEL_W - 4.0).truncate() } else { name }
        };
        lane_names = lane_names.child(
            name.key(label_key(track))
                .role("button")
                .label(format!("Hide the {} lane", name_of(track)))
                .help(format!("Hide the {} lane", name_of(track)))
                .on_press(move |s: &mut S| (hooks.hide)(s, track, true)),
        );
    }
    let span = format!("{}–{}", lanes::clock(tl.view.t0(), tl.view.span() / 100 + 1), lanes::clock(tl.view.t1(), tl.view.span() / 100 + 1));
    let mut head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text("Timeline".to_owned()).font(type_::SECTION).color(t.text_secondary))
        .child(text(span).key("timeline-span").font(type_::MONO_CAPTION).color(t.text_secondary).grow(1.0));
    if !tl.view.is_whole() {
        head = head.child(
            text("Fit".to_owned())
                .key(FIT_KEY)
                .role("button")
                .help("Show the whole recording")
                .font(type_::LABEL)
                .color(tok::accent(0, true))
                .on_press(move |s: &mut S| {
                    if let Some((tl, _)) = (hooks.at)(s) {
                        tl.view.fit();
                        tl.changed();
                    }
                }),
        );
    }
    let mut out = col().key(KEY).w_full().gap(4.0).child(head);
    if let Some(status) = &tl.status {
        out = out.child(text(status.clone()).key(STATUS_KEY).font(type_::LABEL).color(t.text_secondary).wrap());
    }
    out = out.child(row().w_full().child(lane_names).child(el().grow(1.0).min_w(0.0).h(h).child(stage).on_layout(
        move |s: &mut S, r: [f32; 4]| {
            if let Some((tl, _)) = (hooks.at)(s)
                && (tl.view.width() - r[2].floor()).abs() >= 1.0
            {
                tl.view.set_width(r[2].floor());
                tl.changed();
            }
        },
    )));
    if names.chips && !hidden.is_empty() {
        let mut chips = row().w_full().gap(6.0).pl(LABEL_W).child(text("Hidden:".to_owned()).font(type_::LABEL).color(t.text_secondary));
        for &track in hidden.iter().filter(|&&t| tl.data.has_lane(t)) {
            chips = chips.child(
                text(format!("+ {}", name_of(track)))
                    .key(hidden_key(track))
                    .role("button")
                    .help(format!("Show the {} lane", name_of(track)))
                    .font(type_::LABEL)
                    .color(tok::accent(0, true))
                    .px(6.0)
                    .py(2.0)
                    .radius(radius::SM)
                    .fill(t.hover)
                    .on_press(move |s: &mut S| (hooks.hide)(s, track, false)),
            );
        }
        out = out.child(chips);
    }
    out
}

// ----- in the window -----------------------------------------------------------------------------

/// The shown recording's timeline and its playback session's cursor: the one playback time.
fn window_at(s: &mut State) -> Option<(&mut Timeline, &mut Cursor)> {
    let p = s.player.shown_mut()?;
    Some((p.timeline.as_mut()?, &mut p.cursor))
}

/// `perf_record_open` on a thread; its outcome comes back as the status line. The Performance
/// pane's record markers open through it too.
pub fn open_record(s: &mut State, record: &str) {
    s.status = Some(format!("Opening perf record {record}…"));
    let (call, outbox, id) = (s.api, s.outbox.clone(), record.to_owned());
    let spawned = std::thread::Builder::new().name("simee-perf-open".into()).spawn(move || {
        let record = id;
        outbox.post(match call(&mut Session::default(), "perf_record_open", &json!({"id": record})) {
            Ok(_) => format!("Opened perf record {record}"),
            Err(e) => format!("Can't open perf record {record}: {}", e.lines().next().unwrap_or(&e)),
        });
    });
    if spawned.is_err() {
        s.status = Some(format!("Can't open perf record {record}: no thread to open it on"));
    }
}

/// The main window's hooks: the shown [`crate::player::PlaybackSession`]'s timeline and cursor.
pub const WINDOW: Hooks<State> = Hooks { at: window_at, hide: crate::registry::hide_lane, open: open_record };

/// Takes the shown recording's finished reads.
pub fn poll(s: &mut State) -> bool {
    s.player.shown_mut().and_then(|p| p.timeline.as_mut()).is_some_and(Timeline::poll)
}

/// `timeline`: a minute of a recorded checkout playing on the stage, its timeline under the
/// transport, the cursor at the crash, a range around it selected and the pointer on the crash.
pub fn scene(s: &mut State) {
    use sim_recording::playback::{FrameIndex, FrameRef, Loc};
    crate::bodies::android_scene(s);
    let (duration, data) = fixture();
    let (w, h) = s.offline_size;
    let frames = (0..duration / 100_000_000)
        .map(|n| FrameRef { t_ns: n * 100_000_000, keyframe: n % 20 == 0, loc: Loc::Webm { pts_ns: n * 100_000_000 } })
        .collect();
    let opened = crate::player::Opened {
        screens: sim_recording::recording::touch::Screens::default(),
        title: "Checkout crash".into(),
        kind: s.selected_info().and_then(|d| d.kind()),
        duration_ns: duration,
        index: FrameIndex::new(frames),
        events: data.input.items.iter().map(|i| i.t).collect(),
        markers: data.markers.items.iter().map(|i| i.t).collect(),
        touches: Default::default(),
        pictures: Vec::new(),
    };
    let crash = 47_000_000_000;
    let mut session = crate::player::PlaybackSession::fixed("20261201-110000", opened, &crate::player::counter_frame(w, h, 47), crash);
    session.cursor.select_range(42_000_000_000, 50_000_000_000);
    let mut timeline = Timeline::new(&session.id, duration, data, 760.0);
    let layout = laid_out(&timeline, &[]);
    let app = layout.iter().find(|l| l.track == Track::App).map_or(0.0, |l| l.y + l.h / 2.0);
    timeline.hover = hover_at(&timeline, &layout, timeline.view.x_of(crash), RULER_H + app);
    session.timeline = Some(timeline);
    s.player.show(session);
}

// ----- the fixture the scene and the tests draw -------------------------------------------------

/// A minute of a recorded checkout: taps and swipes, a launch and a crash, flows of every
/// status, a log burst with errors, perf series, a Perfetto attachment and two markers.
pub fn fixture() -> (u64, Data) {
    use sim_recording::recording::manifest::Attachment;
    const S: i64 = 1_000_000_000;
    const MS: i64 = 1_000_000;
    let mut d = Data::default();
    let ev = |t: i64, d_ns: Option<i64>, track: &str, kind: &str, args: Value, ok: Option<bool>| Event {
        t,
        d_ns,
        track: track.into(),
        kind: kind.into(),
        src: "desktop".into(),
        args,
        ok,
    };
    for i in 0..24 {
        let t = 2 * S + i * 2_300 * MS;
        d.push_event(&ev(t, None, "input", "tap", json!({"x": 120 + i * 7, "y": 640}), Some(true)));
    }
    for t in [9, 23, 41] {
        d.push_event(&ev(t * S, Some(450 * MS), "input", "swipe", json!({"from": [200, 900], "to": [200, 300]}), Some(true)));
    }
    d.push_event(&ev(S, None, "app", "launch", json!({"bundle": "com.example.shop"}), Some(true)));
    d.push_event(&ev(47 * S, None, "app", "crash", json!({"bundle": "com.example.shop"}), None));
    d.push_event(&ev(48 * S, None, "app", "launch", json!({"bundle": "com.example.shop"}), Some(true)));
    d.push_event(&ev(15 * S, None, "device", "rotate", json!({"orientation": "landscape"}), Some(true)));
    d.push_event(&ev(30 * S, None, "device", "network_shape", json!({"profile": "3g"}), Some(false)));
    let mut mark = ev(12 * S, None, "marker", "marker", json!({"label": "cart"}), None);
    d.push_event(&mark);
    mark.t = 44 * S;
    mark.args = json!({"label": "checkout"});
    d.push_event(&mark);
    let statuses = [Some(200), Some(200), Some(304), Some(200), Some(404), Some(200), Some(500), None, Some(200), Some(201)];
    for i in 0..40i64 {
        let t = S + i * 1_400 * MS;
        let status = statuses[(i % statuses.len() as i64) as usize];
        d.push_flow(&Flow {
            t,
            end: t + 300 * MS + (i % 5) * 400 * MS,
            method: if i % 4 == 0 { "POST" } else { "GET" }.into(),
            url: format!("https://api.example.test/v1/items/{i}"),
            status,
            bytes_in: 2048,
            bytes_out: 128,
            ttfb_ms: Some(40.0),
            http_version: Some("h2".into()),
            headers: Default::default(),
        });
    }
    for i in 0..6000i64 {
        // A steady trickle, a burst around the crash and a quieter tail.
        let t = (i * 9_700 * MS / 1000) % (60 * S);
        let near_crash = (t - 47 * S).abs() < 2 * S;
        // Quieter stretches between busy ones.
        if (t / S) % 9 < 3 && i % 4 != 0 {
            continue;
        }
        let lvl = if near_crash && i % 9 == 0 {
            "E"
        } else if i % 211 == 0 {
            "W"
        } else {
            "I"
        };
        d.push_log(t, lvl);
        if near_crash {
            d.push_log(t + 50 * MS, "D");
        }
    }
    for s in 0..60i64 {
        let t = s * S;
        let janky = (44..48).contains(&s);
        for (m, v) in [
            ("frames.fps", if janky { 38.0 } else { 59.0 + (s % 3) as f64 * 0.5 }),
            ("frames.long", if janky { 6.0 } else { (s % 7 == 0) as i64 as f64 }),
            ("cpu.pct", 30.0 + (s % 10) as f64 * 3.0 + if janky { 35.0 } else { 0.0 }),
            ("mem.footprint", 180e6 + s as f64 * 1.5e6),
        ] {
            d.push_sample(&Sample { t, m: m.into(), v });
        }
    }
    d.push_attachment(&Attachment {
        name: "checkout.perfetto-trace".into(),
        path: "attachments/checkout.perfetto-trace".into(),
        kind: "perfetto".into(),
        t0_ns: 40 * S as u64,
        t1_ns: 50 * S as u64,
        record_id: Some("r-checkout".into()),
        extra: Default::default(),
    });
    d.finish();
    (60 * S as u64, d)
}

/// The timeline's headless scenes (#1066).
pub static SCENES: &[crate::Scene] = &[
    ("timeline", scene),
    ("timeline-light", |s| {
        scene(s);
        s.dark = false;
    }),
];

#[cfg(test)]
mod tests;
