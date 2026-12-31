//! The timeline of an open recording (#1066; docs/design/record-playback.md section 7,
//! "Timeline"): one lane per track under the playback screen's transport, drawn from
//! `sim_recording::timeline::lanes`.
//!
//! - **Lanes**, top to bottom: the video (a filmstrip's place until the player supplies
//!   thumbnails), input (taps as dots, swipes as bars), device events, app events and crashes,
//!   network flows (bars colored by status, overlapping flows in rows), logs (density, errors as
//!   ticks), signposts (an iOS collection's intervals in rows; shown when the recording has one), perf sparklines (`frames.fps`, `frames.long`, `cpu.pct`, `mem.footprint`),
//!   attachments (bars) and markers. Pressing a lane's name hides it; the hidden ones are chips
//!   under the lanes that show them again ([`crate::registry::Prefs`]' `timeline_hidden`).
//! - **Data** is read once on a thread of its own from `recording` and `recording_events` pages
//!   ([`read`]); drawing then costs the width, not the row count: each lane is a bounded number of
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
use sim_recording::recording::events::{Event, Flow, Sample};
use sim_recording::recording::perfetto_export::Signpost;
use sim_recording::timeline::lanes::{self, Data, Glyph, Hit, Lane, Press, RULER_H, Target, Tone, View};
use sim_recording::timeline::{Cursor, Track};

use crate::State;

/// How the timeline reaches the API: `sim_api::call_method`, or a stand-in in tests.
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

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
    format!("timeline-label:{}", track.name())
}

/// The key of a hidden lane's chip, which shows it again.
pub fn hidden_key(track: Track) -> String {
    format!("timeline-hidden:{}", track.name())
}

/// The pointer's item and where the pointer is, in the lanes' points.
#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub hit: Hit,
    pub x: f32,
    pub y: f32,
}

type Loaded = Arc<Mutex<Option<Result<(Manifest, Data), String>>>>;

/// One open recording's timeline: what is on screen and what it draws.
pub struct Timeline {
    pub id: String,
    pub view: View,
    pub data: Arc<Data>,
    /// Bumped when the data or the view changes: the lanes' memo key.
    pub generation: u64,
    pub hover: Option<Hover>,
    /// Why the tracks can't be read, or that they are being read.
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
            let out = read(&mut |method: &str, p: &Value| call(&mut session, method, p), &id);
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
            Ok((manifest, data)) => {
                let width = self.view.width();
                self.view = View::new(manifest.span.t1_ns.max(self.view.duration_ns()), width);
                self.data = Arc::new(data);
                self.status = None;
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
pub fn read(call: &mut dyn FnMut(&str, &Value) -> Result<Value, String>, id: &str) -> Result<(Manifest, Data), String> {
    let manifest: Manifest = serde_json::from_value(call("recording", &json!({"id": id}))?).map_err(|e| e.to_string())?;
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
    data.finish();
    Ok((manifest, data))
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

/// The lanes `tl` shows with `hidden` left out: the signposts lane only when the recording has a
/// collection, which is an iOS one and rare.
pub fn laid_out(tl: &Timeline, hidden: &[Track]) -> Vec<Lane> {
    let mut out = hidden.to_vec();
    if tl.data.signposts.is_empty() {
        out.push(Track::Signposts);
    }
    lanes::layout(&out, GAP)
}

/// The lanes' height under the ruler.
fn lanes_h(layout: &[Lane]) -> f32 {
    layout.last().map_or(0.0, |l| l.y + l.h)
}

/// Draws one event lane's glyphs.
fn glyphs(mut shape: Shape, glyphs: &[Glyph], top: f32, row_h: f32, track: Track) -> Shape {
    for g in glyphs {
        let y = top + f32::from(g.row) * row_h;
        let color = if g.tone == Tone::Plain { lane_color(track) } else { tone_color(g.tone) };
        if g.bar {
            let w = (g.c1 - g.c0 + 1) as f32;
            shape = shape.rect([g.c0 as f32, y + row_h * 0.25, w, (row_h * 0.5).max(2.0)], color.alpha(0.85));
        } else {
            let x = g.c0 as f32 + 0.5;
            let r = if g.count > 1 { 3.5 } else { 2.5 };
            shape = shape.line([x, y + row_h / 2.0], [x, y + row_h / 2.0], r * 2.0, LineCap::Round, color);
        }
    }
    shape
}

/// The lanes as one canvas: the ruler's ticks, each shown lane's marks and the lane rules. What
/// moves with the pointer or the cursor is drawn over it apart ([`marks_over`]).
fn lanes_canvas(tl: &Timeline, layout: &[Lane], t: Theme) -> El {
    let v = &tl.view;
    let w = v.columns() as f32;
    let h = RULER_H + lanes_h(layout);
    let mut shape = Shape::new().view_box(w, h);
    let (ticks, _) = lanes::ruler(v);
    for (x, _) in &ticks {
        shape = shape.line([*x, RULER_H - 5.0], [*x, h], 1.0, LineCap::Butt, t.separator.alpha(0.35));
    }
    shape = shape.line([0.0, RULER_H - 0.5], [w, RULER_H - 0.5], 1.0, LineCap::Butt, t.separator);
    let d = &tl.data;
    for lane in layout {
        let top = RULER_H + lane.y;
        if lane.y > 0.0 {
            shape = shape.line([0.0, top - GAP / 2.0], [w, top - GAP / 2.0], 1.0, LineCap::Butt, t.separator.alpha(0.5));
        }
        shape = match lane.track {
            // The filmstrip's place: a band the player's thumbnails will fill.
            Track::Video => shape.rect([0.0, top + 3.0, w, lane.h - 6.0], t.separator.alpha(0.35)),
            Track::Input | Track::Device | Track::App | Track::Markers => {
                let items = d.items(lane.track).map(|i| lanes::marks(v, i)).unwrap_or_default();
                glyphs(shape, &items, top, lane.h, lane.track)
            }
            Track::Network => glyphs(shape, &lanes::flows(v, d), top, lane.h / lanes::FLOW_ROWS as f32, Track::Network),
            Track::Signposts => glyphs(shape, &lanes::signposts(v, d), top, lane.h / lanes::FLOW_ROWS as f32, Track::Signposts),
            Track::Logs => {
                let density = lanes::logs(v, d);
                for c in 0..density.counts.len() {
                    let level = density.level(c);
                    if level > 0.0 {
                        let bh = (lane.h - 2.0) * level;
                        shape = shape.rect([c as f32, top + lane.h - 1.0 - bh, 1.0, bh], t.text_secondary.alpha(0.55));
                    }
                    if density.errors[c] > 0 {
                        shape =
                            shape.line([c as f32 + 0.5, top], [c as f32 + 0.5, top + lane.h], 1.0, LineCap::Butt, tone_color(Tone::Failed));
                    }
                }
                shape
            }
            Track::Perf => {
                let row_h = lane.h / lanes::PERF_METRICS.len() as f32;
                for (i, metric) in lanes::PERF_METRICS.iter().enumerate() {
                    let sp = lanes::spark(v, d, metric);
                    let (y0, ih) = (top + i as f32 * row_h + 1.5, row_h - 3.0);
                    let y = |f: f32| y0 + ih * (1.0 - f);
                    let color = tok::accent(i, true);
                    let mut line = Vec::new();
                    for (c, col) in sp.cols.iter().enumerate() {
                        let Some([lo, hi, last]) = *col else { continue };
                        let x = c as f32 + 0.5;
                        if hi > lo {
                            shape = shape.line([x, y(lo)], [x, y(hi)], 1.0, LineCap::Butt, color.alpha(0.5));
                        }
                        line.push([x, y(last)]);
                    }
                    shape = match line.len() {
                        0 => shape,
                        1 => shape.line(line[0], line[0], 3.0, LineCap::Round, color),
                        _ => shape.stroke(line, 1.5, color),
                    };
                }
                shape
            }
            Track::Attachments => {
                for b in lanes::attachments(v, d) {
                    let bw = (b.c1 - b.c0 + 1) as f32;
                    shape = shape.rect([b.c0 as f32, top + 3.0, bw, lane.h - 6.0], lane_color(Track::Attachments).alpha(0.45));
                    shape = shape.line(
                        [b.c0 as f32 + 0.5, top + 3.0],
                        [b.c0 as f32 + 0.5, top + lane.h - 3.0],
                        1.0,
                        LineCap::Butt,
                        lane_color(Track::Attachments),
                    );
                }
                shape
            }
        };
    }
    let mut out = el().size(w, h).radius(radius::SM).fill(t.hover).child(canvas(shape).size(w, h).inert());
    for (x, label) in ticks {
        if x + 2.0 < w - 24.0 {
            out = out.child(text(label).font(type_::LABEL).color(t.text_secondary).absolute(x + 3.0, 0.0).inert());
        }
    }
    out
}

/// What the pointer and the cursor put over the lanes: the selected range, the hover line and
/// the playhead.
fn marks_over(tl: &Timeline, cursor: &Cursor, h: f32, t: Theme) -> Shape {
    let v = &tl.view;
    let w = v.columns() as f32;
    let mut shape = Shape::new().view_box(w, h);
    if let Some((a, b)) = cursor.range {
        let (x0, x1) = (v.x_of(a).clamp(0.0, w), v.x_of(b).clamp(0.0, w));
        if x1 > x0 {
            shape = shape.rect([x0, 0.0, (x1 - x0).max(1.0), h], tok::accent(0, true).alpha(0.16));
        }
    }
    if let Some(hv) = &tl.hover {
        shape = shape.line([hv.x, 0.0], [hv.x, h], 1.0, LineCap::Butt, t.text_secondary.alpha(0.6));
    }
    let x = v.x_of(cursor.t_ns);
    if (0.0..=w).contains(&x) {
        shape = shape.line([x, 0.0], [x, h], 1.5, LineCap::Butt, tok::accent(0, true));
        shape = shape.line([x, 2.0], [x, RULER_H - 4.0], 6.0, LineCap::Round, tok::accent(0, true));
    }
    shape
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
    let h = RULER_H + lanes_h(&layout);
    let w = tl.view.columns() as f32;
    let hidden_bits: u16 = hidden.iter().fold(0, |b, t| b | 1 << Track::ALL.iter().position(|a| a == t).unwrap_or(0));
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
        .child(canvas(marks_over(tl, cursor, h, t)).size(w, h).absolute(0.0, 0.0).inert())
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
            text((names.label)(track).to_owned()).font(type_::LABEL).color(t.text_secondary).h(lane.h).center_y()
        };
        lane_names = lane_names.child(
            name.key(label_key(track))
                .role("button")
                .label(format!("Hide the {} lane", (names.label)(track)))
                .help(format!("Hide the {} lane", (names.label)(track)))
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
        for &track in hidden.iter().filter(|&&t| t != Track::Signposts || !tl.data.signposts.is_empty()) {
            chips = chips.child(
                text(format!("+ {}", (names.label)(track)))
                    .key(hidden_key(track))
                    .role("button")
                    .help(format!("Show the {} lane", (names.label)(track)))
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
