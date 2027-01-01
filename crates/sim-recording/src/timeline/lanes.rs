//! The timeline's render model (#1066; docs/design/record-playback.md section 7, "Timeline"):
//! what each lane of an open recording draws for the span on screen, one pixel column at a time.
//!
//! - [`View`] is the span on screen and its width: time to x and back, zoom about a point, pan.
//! - [`Data`] is what the lanes draw, read once from a recording's tracks (`recording_events`
//!   pages): events by lane, log times (all and errors), flows and signposts packed into rows, perf
//!   series and attachments; the device lane also has what the device-state track says. It keeps no log text: a million lines are two `Vec<u64>`s.
//! - The lane functions ([`marks`], [`flows`], [`signposts`], [`logs`], [`spark`], [`attachments`]) turn a view
//!   and the data into a bounded number of primitives per column, so drawing costs the width, not
//!   the row count. Logs are counted with two binary searches per column edge; events, flows and
//!   samples visit only the rows that overlap the view, a span once however many columns it covers.
//!   [`super::list`] makes them the shapes a painter draws.
//! - [`hit`] says what is under the pointer (the hover's tooltip and a double-click's target),
//!   [`press`] what a click or a drag does, [`ruler`] where the time axis' labels go, and
//!   [`layout_of`] where each shown lane sits.
//! - [`super::client`] has the lanes of the program that drove the device, one for each of its tracks.

use std::borrow::Cow;
use std::collections::BTreeMap;

use super::Track;
use super::client::{self, ClientLane};
use crate::order::sort_by_key;
use crate::recording::client::{ClientRow, MAX_TRACKS, names};
use crate::recording::device_state::{DeviceStates, Display, Posture, Screen};
use crate::recording::events::{Event, Flow, Sample};
use crate::recording::manifest::{Attachment, Manifest};
use crate::recording::perfetto_export::Signpost;
use sim_core::logview::Level;

/// The narrowest span the view zooms to (or the whole recording, when it is shorter).
pub const MIN_SPAN_NS: u64 = 1_000_000;
/// Wheel points that zoom by 2x: a positive `dy` zooms in about the pointer, a `dx` pans.
pub const WHEEL_POINTS: f64 = 120.0;
/// The widest a view is, in points: every column costs memory, and a width can come from a page.
pub const MAX_WIDTH: f32 = 16_384.0;
/// How far, in points, a press may move and still be a click, and how near the pointer an item
/// is under it.
pub const SLOP: f32 = 4.0;
/// Rows the network and signposts lanes pack overlapping spans into; more at once share the last.
pub const FLOW_ROWS: usize = 3;
/// The perf lane's sparklines, top to bottom.
pub const PERF_METRICS: [&str; 4] = ["frames.fps", "frames.long", "cpu.pct", "mem.footprint"];
/// The time axis' height above the lanes, in points.
pub const RULER_H: f32 = 16.0;
/// The least room between two of the ruler's labels, in points.
pub const RULER_STEP_MIN: f32 = 72.0;

/// A lane's height in points. A client's has as many rows as it needs: [`Data::lane_height`].
pub fn height(track: Track) -> f32 {
    match track {
        Track::Video => 28.0,
        Track::Network | Track::Signposts => 6.0 * FLOW_ROWS as f32,
        Track::Perf => 14.0 * PERF_METRICS.len() as f32,
        _ => 16.0,
    }
}

/// A lane's name, as its header says it. A client's track has its own: [`Data::lane_label`].
pub fn label(track: Track) -> &'static str {
    match track {
        Track::Video => "Video",
        Track::Input => "Input",
        Track::Device => "Device",
        Track::App => "App",
        Track::Network => "Network",
        Track::Logs => "Logs",
        Track::Signposts => "Signposts",
        Track::Perf => "Perf",
        Track::Attachments => "Attachments",
        Track::Markers => "Markers",
        Track::Client(_) => "Client",
    }
}

/// One shown lane's place: `y` from the top of the lanes (under the ruler).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lane {
    pub track: Track,
    pub y: f32,
    pub h: f32,
}

/// The lanes not in `hidden`, in [`Track::ALL`]'s order, stacked with `gap` between them. It knows of no
/// recording, so it has no client's lane.
pub fn layout(hidden: &[Track], gap: f32) -> Vec<Lane> {
    stacked(Track::ALL.into_iter().filter(|t| !hidden.contains(t)).map(|t| (t, height(t))), gap)
}

fn stacked(lanes: impl Iterator<Item = (Track, f32)>, gap: f32) -> Vec<Lane> {
    let mut y = 0.0;
    lanes
        .map(|(track, h)| {
            let lane = Lane { track, y, h };
            y += h + gap;
            lane
        })
        .collect()
}

/// [`layout`] for one recording: a lane that only few recordings have ([`Data::has_lane`]) is left
/// out where there is nothing in it, and the client's tracks have theirs under the others.
pub fn layout_of(data: &Data, hidden: &[Track], gap: f32) -> Vec<Lane> {
    let shown = data.tracks().filter(|t| !hidden.contains(t) && data.has_lane(*t));
    stacked(shown.map(|t| (t, data.lane_height(t))), gap)
}

/// The lane at `y` and how far down it `y` is (0 to 1); none in a gap or past the last.
pub fn lane_at(lanes: &[Lane], y: f32) -> Option<(Track, f32)> {
    lanes.iter().find(|l| y >= l.y && y < l.y + l.h).map(|l| (l.track, (y - l.y) / l.h))
}

/// A view's width: whole points, so that its last column ends where the recording does, from 1 to
/// [`MAX_WIDTH`]. One that isn't a number is 1.
fn whole_points(width: f32) -> f32 {
    if width >= 1.0 { width.floor().min(MAX_WIDTH) } else { 1.0 }
}

/// The span of a recording on screen, `width` points wide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    t0: u64,
    t1: u64,
    width: f32,
    duration: u64,
}

impl View {
    /// The whole recording of `duration_ns` across `width` points, without a fraction and at most
    /// [`MAX_WIDTH`].
    pub fn new(duration_ns: u64, width: f32) -> View {
        let duration = duration_ns.max(1);
        View { t0: 0, t1: duration, width: whole_points(width), duration }
    }

    pub fn t0(&self) -> u64 {
        self.t0
    }

    pub fn t1(&self) -> u64 {
        self.t1
    }

    pub fn span(&self) -> u64 {
        self.t1 - self.t0
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn duration_ns(&self) -> u64 {
        self.duration
    }

    /// Whether the whole recording is on screen.
    pub fn is_whole(&self) -> bool {
        self.t0 == 0 && self.t1 == self.duration
    }

    /// A new width, bounded as [`View::new`]'s is, keeps the span.
    pub fn set_width(&mut self, width: f32) {
        self.width = whole_points(width);
    }

    /// The recording is `duration_ns` long now, as one that is still being made is again and again. A view
    /// of all of it stays one, and any other keeps its span.
    pub fn set_duration(&mut self, duration_ns: u64) {
        let whole = self.is_whole();
        self.duration = duration_ns.max(1);
        if whole { self.fit() } else { self.set(self.t0, self.span()) }
    }

    /// One column per whole point.
    pub fn columns(&self) -> usize {
        self.width as usize
    }

    /// Where `t` is, in points from the left (outside `0..width` when it is off screen).
    pub fn x_of(&self, t: u64) -> f32 {
        // Subtracted as whole numbers: late times lose their last nanoseconds as floats.
        let dt = if t >= self.t0 { (t - self.t0) as f64 } else { -((self.t0 - t) as f64) };
        (dt / self.span() as f64 * f64::from(self.width)) as f32
    }

    /// The time at `x`, clamped to the view.
    pub fn t_at(&self, x: f32) -> u64 {
        let f = (f64::from(x) / f64::from(self.width)).clamp(0.0, 1.0);
        // Past 2^53 ns the float may round up beyond the end.
        self.t0.saturating_add((f * self.span() as f64).round() as u64).min(self.t1)
    }

    /// Column `c`'s start (`c` from 0 to [`View::columns`], the last being the view's end).
    pub fn edge(&self, c: usize) -> u64 {
        self.t0 + (u128::from(self.span()) * c as u128 / self.columns() as u128) as u64
    }

    /// The column `t` is drawn in, when it is on screen.
    pub fn column_of(&self, t: u64) -> Option<usize> {
        let (dt, cols) = (t.checked_sub(self.t0)?, self.columns() as u64);
        // Asked twice for each row on screen, and 128-bit division is slow in WebAssembly.
        (t < self.t1).then(|| match dt.checked_mul(cols) {
            Some(n) => (n / self.span()) as usize,
            None => (u128::from(dt) * u128::from(cols) / u128::from(self.span())) as usize,
        })
    }

    /// The column of `t` clamped to the view.
    pub(super) fn clamp_column(&self, t: u64) -> usize {
        self.column_of(t.clamp(self.t0, self.t1 - 1)).unwrap_or(0)
    }

    fn min_span(&self) -> u64 {
        MIN_SPAN_NS.min(self.duration)
    }

    fn set(&mut self, t0: u64, span: u64) {
        let span = span.clamp(self.min_span(), self.duration);
        self.t0 = t0.min(self.duration - span);
        self.t1 = self.t0 + span;
    }

    /// Zoom by `factor` (over 1 zooms in) keeping the time under `x` under it.
    pub fn zoom(&mut self, factor: f64, x: f32) {
        if !(factor.is_finite() && factor > 0.0) {
            return;
        }
        let frac = (f64::from(x) / f64::from(self.width)).clamp(0.0, 1.0);
        let at = self.t_at(x) as f64;
        // Not `clamp`: of floats it brings 3 KB into the web player's module, to write them when it panics.
        let span = (self.span() as f64 / factor).round().max(self.min_span() as f64).min(self.duration as f64);
        self.set((at - frac * span).round().max(0.0) as u64, span as u64);
    }

    /// Move the content `dx` points right (earlier time comes into view).
    pub fn pan(&mut self, dx: f32) {
        let dt = (f64::from(dx) / f64::from(self.width) * self.span() as f64).round() as i64;
        let t0 = (self.t0 as i64).saturating_sub(dt).max(0) as u64;
        self.set(t0, self.span());
    }

    /// A wheel event at `x`: `dy` zooms ([`WHEEL_POINTS`] for 2x), `dx` pans. Whether it moved.
    pub fn wheel(&mut self, dx: f32, dy: f32, x: f32) -> bool {
        let before = (self.t0, self.t1);
        if dy != 0.0 {
            self.zoom(2f64.powf(f64::from(dy) / WHEEL_POINTS), x);
        }
        if dx != 0.0 {
            self.pan(dx);
        }
        before != (self.t0, self.t1)
    }

    /// Back to the whole recording.
    pub fn fit(&mut self) {
        self.t0 = 0;
        self.t1 = self.duration;
    }

    /// Show `[a, b]` with a little room each side.
    pub fn show_range(&mut self, a: u64, b: u64) {
        let (a, b) = (a.min(b), a.max(b));
        let pad = (b - a) / 20;
        self.set(a.saturating_sub(pad), (b - a).saturating_add(2 * pad));
    }

    /// Pan just enough to bring `t` on screen (a playing cursor the view follows).
    pub fn reveal(&mut self, t: u64) {
        let span = self.span();
        if t < self.t0 {
            self.set(t, span);
        } else if t >= self.t1 {
            self.set(t.saturating_add(1).saturating_sub(span), span);
        }
    }
}

/// How a mark or a flow is colored, mildest first: where several share a column, the worst
/// shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tone {
    Plain,
    Ok,
    Redirect,
    ClientError,
    ServerError,
    /// A call that failed, or a flow with no response.
    Failed,
    Crash,
}

impl Tone {
    /// Every tone, mildest first, each at its own number.
    pub const ALL: [Tone; 7] = [Tone::Plain, Tone::Ok, Tone::Redirect, Tone::ClientError, Tone::ServerError, Tone::Failed, Tone::Crash];

    /// A flow's tone by its status.
    pub fn of_status(status: Option<u16>) -> Tone {
        match status {
            None => Tone::Failed,
            Some(200..=299) => Tone::Ok,
            Some(300..=399) => Tone::Redirect,
            Some(400..=499) => Tone::ClientError,
            Some(500..) => Tone::ServerError,
            Some(_) => Tone::Plain,
        }
    }

    /// An event's tone: a crash, a failed call, or plain.
    pub fn of_event(e: &Event) -> Tone {
        if e.kind.contains("crash") {
            Tone::Crash
        } else if e.ok == Some(false) {
            Tone::Failed
        } else {
            Tone::Plain
        }
    }
}

/// One row a lane can point at: its span (`end == t` for an instant), tone and one-line text.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub t: u64,
    pub end: u64,
    pub tone: Tone,
    pub text: String,
}

/// One lane's rows, by start time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Items {
    pub items: Vec<Item>,
    /// The longest span, so a query reaches back far enough for rows that started before it.
    longest: u64,
}

impl Items {
    pub(super) fn push(&mut self, item: Item) {
        self.longest = self.longest.max(item.end - item.t);
        self.items.push(item);
    }

    fn finish(&mut self) {
        sort_by_key(&mut self.items, |i| (i.t, 0));
    }

    /// Takes rows whose spans have changed, by start time.
    pub(super) fn set(&mut self, items: Vec<Item>) {
        self.longest = items.iter().map(|i| i.end - i.t).max().unwrap_or(0);
        self.items = items;
    }

    /// The latest time in it.
    fn last(&self) -> u64 {
        self.items.iter().map(|i| i.end).max().unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The rows that may overlap `[t0, t1)`, as an index range: everything starting before `t1`
    /// and no earlier than the longest span before `t0`.
    pub(super) fn around(&self, t0: u64, t1: u64) -> std::ops::Range<usize> {
        let from = t0.saturating_sub(self.longest);
        self.items.partition_point(|i| i.t < from)..self.items.partition_point(|i| i.t < t1)
    }
}

/// An attachment as the lane draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct Attached {
    pub t: u64,
    pub end: u64,
    pub name: String,
    pub kind: String,
    /// The perf store's record: a double-click opens it with `perf_record_open`.
    pub record_id: Option<String>,
}

/// What the lanes draw, read from a recording's tracks. Push rows in any order, then
/// [`Data::finish`].
#[derive(Clone, Debug, Default)]
pub struct Data {
    pub input: Items,
    pub device: Items,
    pub app: Items,
    pub markers: Items,
    pub flows: Items,
    /// Each flow's row in the network lane, by the flow's index.
    pub flow_rows: Vec<u8>,
    /// The intervals and events of the signpost collections attached to the recording (#3305).
    pub signposts: Items,
    /// Each signpost's row in its lane, by its index.
    pub signpost_rows: Vec<u8>,
    pub logs: Vec<u64>,
    /// The error and fatal lines' times, also in `logs`.
    pub log_errors: Vec<u64>,
    /// Each metric's `(t, value)` samples by time.
    pub perf: BTreeMap<String, Vec<(u64, f64)>>,
    pub attachments: Vec<Attached>,
    /// The tracks of the program that drove the device, by [`Track::Client`]'s number.
    pub clients: Vec<ClientLane>,
    /// The recording's end, and whether its manifest may be behind its rows.
    end_ns: u64,
    growing: bool,
}

pub(super) fn ns(t: i64) -> u64 {
    t.max(0) as u64
}

impl Data {
    /// An events-track row, into its lane (`input`, `device`, `app` or `marker`).
    pub fn push_event(&mut self, e: &Event) {
        let lane = match e.track.as_str() {
            "input" => &mut self.input,
            "device" => &mut self.device,
            "app" => &mut self.app,
            "marker" => &mut self.markers,
            _ => return,
        };
        let t = ns(e.t);
        lane.push(Item { t, end: t + ns(e.d_ns.unwrap_or(0)), tone: Tone::of_event(e), text: e.summary() });
    }

    /// The device-state track, into the device lane: a bar for each movement of the hinge
    /// (`hinge 0° → 180°, open`) and a dot for each other change. The first row says how the
    /// device was, which isn't a change. Where it couldn't be read is a bar too.
    pub fn push_device_states(&mut self, states: &DeviceStates) {
        let rows = states.rows();
        let unknown = |start: u64, end: u64| Item { t: start, end, tone: Tone::Plain, text: "device state unknown".into() };
        if let [only] = rows
            && only.state.unknown
        {
            self.device.push(unknown(ns(only.t), ns(only.t)));
        }
        // The row the hinge's movement began at.
        let mut began = rows.first().filter(|r| r.state.moving);
        for (i, pair) in rows.windows(2).enumerate() {
            let [before, now] = pair else { continue };
            let t = ns(now.t);
            let (was, is) = (&before.state, &now.state);
            let mut dot = |text: String| self.device.push(Item { t, end: t, tone: Tone::Plain, text });
            if let Some(display) = is.display.filter(|_| was.display.is_some() && was.display != is.display) {
                dot(match display {
                    Display::Outer => "outer screen shows".into(),
                    Display::Inner => "inner screen shows".into(),
                    Display::Both => "both screens show".into(),
                    Display::Unknown => "another screen shows".into(),
                });
            }
            if let Some(turn) = is.rotation.filter(|_| was.rotation.is_some() && was.rotation != is.rotation) {
                dot(format!("rotation {turn}°"));
            }
            if let Some(screen) = is.screen.filter(|_| was.screen.is_some() && was.screen != is.screen) {
                dot(match screen {
                    Screen::On => "screen on".into(),
                    Screen::Off => "screen off".into(),
                    Screen::Locked => "screen locked".into(),
                    Screen::Unknown => "screen changed".into(),
                });
            }
            let last = i + 2 == rows.len();
            if was.unknown || (is.unknown && last) {
                let start = if was.unknown { ns(before.t) } else { t };
                self.device.push(unknown(start, t));
            }
            // A movement is one bar, made where the hinge rests, isn't read any more or the track ends.
            if is.moving && !last {
                began = began.or(Some(now));
                continue;
            }
            let (t, is) = if is.unknown { (ns(before.t), was) } else { (t, is) };
            let (from, start) = began.take().map_or((was, t), |b| (&b.state, ns(b.t)));
            let posture = is.posture.filter(|_| from.posture.is_some() && from.posture != is.posture).map(Posture::label);
            let text = match (from.angle, is.angle, posture) {
                (Some(a), Some(b), Some(p)) if a != b => format!("hinge {a:.0}° → {b:.0}°, {p}"),
                (Some(a), Some(b), None) if a != b => format!("hinge {a:.0}° → {b:.0}°"),
                (_, _, Some(p)) => p.to_owned(),
                (_, _, None) => continue,
            };
            self.device.push(Item { t: start, end: t, tone: Tone::Plain, text });
        }
    }

    /// A log line's time and `lvl`.
    pub fn push_log(&mut self, t: i64, lvl: &str) {
        self.logs.push(ns(t));
        if Level::of(lvl).is_some_and(|l| l >= Level::Error) {
            self.log_errors.push(ns(t));
        }
    }

    pub fn push_flow(&mut self, f: &Flow) {
        let t = ns(f.t);
        let status = f.status.map_or_else(|| "no response".to_owned(), |s| s.to_string());
        let text = format!("{} {} · {status}", f.method, f.url);
        self.flows.push(Item { t, end: ns(f.end).max(t), tone: Tone::of_status(f.status), text });
    }

    pub fn push_signpost(&mut self, s: &Signpost) {
        let t = ns(s.t);
        let still = if s.open { " (still open)" } else { "" };
        let text = format!("{} · {}{still}", s.name, s.category);
        self.signposts.push(Item { t, end: s.end.map_or(t, ns).max(t), tone: Tone::Plain, text });
    }

    pub fn push_sample(&mut self, s: &Sample) {
        if s.v.is_finite() {
            self.perf.entry(s.m.clone()).or_default().push((ns(s.t), s.v));
        }
    }

    pub fn push_attachment(&mut self, a: &Attachment) {
        self.attachments.push(Attached {
            t: a.t0_ns,
            end: a.t1_ns.max(a.t0_ns),
            name: a.name.clone(),
            kind: a.kind.clone(),
            record_id: a.record_id.clone(),
        });
    }

    /// A lane for each client track of `m`, before their rows are pushed: the first
    /// [`MAX_TRACKS`], the most a recording of simee's has.
    pub fn set_clients(&mut self, m: &Manifest) {
        let tracks = &m.tracks.client[..m.tracks.client.len().min(MAX_TRACKS)];
        self.clients = tracks.iter().zip(names(tracks)).map(|(track, name)| ClientLane::new(track, name)).collect();
        self.end_ns = m.end_ns();
        self.growing = m.state.is_live();
    }

    /// A row of client track `track` (its place in the manifest), in the file's order. False when it is an
    /// `end` that closes nothing.
    pub fn push_client(&mut self, track: usize, row: &ClientRow) -> bool {
        self.push_said(track, row, None)
    }

    /// [`Data::push_client`] with what the row says, when that is known ([`ClientLane::into_said`]).
    pub(crate) fn push_said(&mut self, track: usize, row: &ClientRow, said: Option<client::Said>) -> bool {
        self.clients.get_mut(track).is_none_or(|lane| lane.push(row, said))
    }

    /// Where the recording ends, for what was never closed: as [`Data::set_clients`]'s manifest says, or
    /// with the last row of one that is still being made. Known once [`Data::finish`] has run.
    pub fn end_ns(&self) -> u64 {
        self.end_ns
    }

    fn last_ns(&self) -> u64 {
        let own = [&self.input, &self.device, &self.app, &self.markers, &self.flows, &self.signposts].map(Items::last);
        let samples = self.perf.values().filter_map(|s| s.last()).map(|&(t, _)| t);
        let clients = self.clients.iter().map(ClientLane::last_ns);
        own.into_iter().chain(self.logs.last().copied()).chain(samples).chain(clients).max().unwrap_or(0)
    }

    /// Sorts every lane and packs the flows, the signposts and the clients' spans into rows.
    pub fn finish(&mut self) {
        for lane in [&mut self.input, &mut self.device, &mut self.app, &mut self.markers, &mut self.flows, &mut self.signposts] {
            lane.finish();
        }
        self.logs.sort_unstable();
        self.log_errors.sort_unstable();
        for s in self.perf.values_mut() {
            sort_by_key(s, |&(t, _)| (t, 0));
        }
        sort_by_key(&mut self.attachments, |a| (a.t, 0));
        self.flow_rows = packed(&self.flows);
        self.signpost_rows = packed(&self.signposts);
        if self.growing {
            self.end_ns = self.end_ns.max(self.last_ns());
        }
        for lane in &mut self.clients {
            lane.finish(self.end_ns);
        }
    }

    /// The rows a lane's items are packed into, for the lanes that pack them.
    pub(crate) fn rows(&self, track: Track) -> Option<&[u8]> {
        match track {
            Track::Network => Some(&self.flow_rows),
            Track::Signposts => Some(&self.signpost_rows),
            _ => None,
        }
    }

    /// Whether the recording has `track`'s lane. Every one has them all but the signposts, which are
    /// an iOS collection's and rare, and the clients'.
    pub fn has_lane(&self, track: Track) -> bool {
        match track {
            Track::Signposts => !self.signposts.is_empty(),
            Track::Client(_) => self.client(track).is_some_and(|c| c.listed),
            _ => true,
        }
    }

    /// Every track there may be a lane for, top to bottom.
    pub fn tracks(&self) -> impl Iterator<Item = Track> {
        Track::ALL.into_iter().chain((0..self.clients.len()).filter_map(|i| u8::try_from(i).ok()).map(Track::Client))
    }

    /// A client track's lane.
    pub fn client(&self, track: Track) -> Option<&ClientLane> {
        if let Track::Client(i) = track { self.clients.get(usize::from(i)) } else { None }
    }

    /// The lane's name for a program, and never to show: the track's, or `client:<name>` by [`names`].
    pub fn lane_name(&self, track: Track) -> Cow<'static, str> {
        self.client(track).map_or(track.name().into(), |c| format!("client:{}", c.name).into())
    }

    /// The track of a [`Data::lane_name`].
    pub fn lane_named(&self, name: &str) -> Option<Track> {
        match name.strip_prefix("client:") {
            Some(name) => self.tracks().find(|t| self.client(*t).is_some_and(|c| c.name == name)),
            None => Track::parse(name),
        }
    }

    /// The lane's name as its header says it: a client's track has a label of its own.
    pub fn lane_label(&self, track: Track) -> &str {
        self.client(track).map_or(label(track), |c| &c.label)
    }

    /// A lane's height in points.
    pub fn lane_height(&self, track: Track) -> f32 {
        self.client(track).map_or(height(track), ClientLane::height)
    }

    /// The rows of a lane that has a line of text for each.
    pub fn items(&self, track: Track) -> Option<&Items> {
        match track {
            Track::Input => Some(&self.input),
            Track::Device => Some(&self.device),
            Track::App => Some(&self.app),
            Track::Markers => Some(&self.markers),
            Track::Network => Some(&self.flows),
            Track::Signposts => Some(&self.signposts),
            Track::Client(_) => self.client(track).map(|c| &c.items),
            _ => None,
        }
    }
}

/// Greedy packing of spans by start: each takes the first row free at its start, else the one
/// freeing soonest.
fn packed(items: &Items) -> Vec<u8> {
    let mut ends = [0u64; FLOW_ROWS];
    let mut used = [false; FLOW_ROWS];
    items
        .items
        .iter()
        .map(|f| {
            let row = (0..FLOW_ROWS)
                .find(|&r| !used[r] || ends[r] <= f.t)
                .unwrap_or_else(|| (0..FLOW_ROWS).min_by_key(|&r| ends[r]).unwrap_or(0));
            used[row] = true;
            ends[row] = ends[row].max(f.end.max(f.t + 1));
            row as u8
        })
        .collect()
}

/// A dot (an instant) or a bar (a span) over columns `c0..=c1`, in sub-row `row`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub c0: usize,
    pub c1: usize,
    pub row: u8,
    pub tone: Tone,
    /// Rows drawn in it.
    pub count: u32,
    pub bar: bool,
}

/// Columns of worst tone and count, run together into glyphs.
pub(super) fn runs(cells: &[Option<(Tone, u32)>], row: u8, bar: bool, merge: bool, out: &mut Vec<Glyph>) {
    for (c, cell) in cells.iter().enumerate() {
        let Some((tone, count)) = *cell else { continue };
        match out.last_mut() {
            Some(g) if merge && g.bar == bar && g.row == row && g.tone == tone && g.c1 + 1 == c => {
                g.c1 = c;
                g.count = g.count.saturating_add(count);
            }
            _ => out.push(Glyph { c0: c, c1: c, row, tone, count, bar }),
        }
    }
}

pub(super) fn worst(cell: &mut Option<(Tone, u32)>, tone: Tone) {
    *cell = Some(match *cell {
        Some((t, n)) => (t.max(tone), n + 1),
        None => (tone, 1),
    });
}

/// Which spans cover each column: a span adds one where it begins and takes it away after its end,
/// by tone, so it costs the same however wide it is.
pub(super) struct Cover {
    /// One more than the columns, for the ends in the last one.
    steps: Vec<[i64; Tone::ALL.len()]>,
}

impl Cover {
    pub(super) fn new(cols: usize) -> Cover {
        Cover { steps: vec![[0; Tone::ALL.len()]; cols + 1] }
    }

    /// A span over columns `c0..=c1`.
    pub(super) fn add(&mut self, c0: usize, c1: usize, tone: Tone) {
        self.steps[c0][tone as usize] += 1;
        self.steps[c1 + 1][tone as usize] -= 1;
    }

    /// Each column's worst tone and how many spans cover it.
    pub(super) fn cells(&self) -> Vec<Option<(Tone, u32)>> {
        let mut open = [0i64; Tone::ALL.len()];
        self.steps[..self.steps.len() - 1]
            .iter()
            .map(|step| {
                open.iter_mut().zip(step).for_each(|(n, d)| *n += d);
                let worst = open.iter().rposition(|&n| n > 0)?;
                Some((Tone::ALL[worst], u32::try_from(open.iter().sum::<i64>()).unwrap_or(u32::MAX)))
            })
            .collect()
    }
}

/// An event lane: a dot per column with instants in it, and bars where spans (a swipe) cover
/// columns, adjacent ones of one tone run together. At most two glyphs a column.
pub fn marks(view: &View, items: &Items) -> Vec<Glyph> {
    let cols = view.columns();
    let mut dots = vec![None; cols];
    let mut bars = Cover::new(cols);
    for i in &items.items[items.around(view.t0, view.t1)] {
        if i.end > i.t {
            if i.end <= view.t0 {
                continue;
            }
            bars.add(view.clamp_column(i.t), view.clamp_column(i.end - 1), i.tone);
        } else if let Some(c) = view.column_of(i.t) {
            worst(&mut dots[c], i.tone);
        }
    }
    let mut out = Vec::new();
    runs(&bars.cells(), 0, true, true, &mut out);
    runs(&dots, 0, false, false, &mut out);
    out
}

/// The network lane: per row, the columns flows cover colored by the worst status among them,
/// run together. At most [`FLOW_ROWS`] glyphs a column.
pub fn flows(view: &View, data: &Data) -> Vec<Glyph> {
    spans(view, &data.flows, &data.flow_rows)
}

/// The signposts lane: per row, the columns intervals and events cover, run together.
pub fn signposts(view: &View, data: &Data) -> Vec<Glyph> {
    spans(view, &data.signposts, &data.signpost_rows)
}

/// A lane of spans packed into `rows`.
fn spans(view: &View, items: &Items, rows: &[u8]) -> Vec<Glyph> {
    let cols = view.columns();
    let mut covers: [Cover; FLOW_ROWS] = std::array::from_fn(|_| Cover::new(cols));
    let range = items.around(view.t0, view.t1);
    for (i, f) in items.items[range.clone()].iter().enumerate() {
        if f.end < view.t0 || (f.end == view.t0 && f.end > f.t) {
            continue;
        }
        let row = usize::from(rows.get(range.start + i).copied().unwrap_or(0)).min(FLOW_ROWS - 1);
        let last = if f.end > f.t { f.end - 1 } else { f.t };
        covers[row].add(view.clamp_column(f.t), view.clamp_column(last), f.tone);
    }
    let mut out = Vec::new();
    for (row, cover) in covers.iter().enumerate() {
        runs(&cover.cells(), row as u8, true, true, &mut out);
    }
    out
}

/// The logs lane: lines per column, errors per column and the busiest column's count.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Density {
    pub counts: Vec<u32>,
    pub errors: Vec<u32>,
    pub max: u32,
}

impl Density {
    /// Column `c`'s bar height, 0 to 1, on a log scale so a lone line still shows beside a burst.
    pub fn level(&self, c: usize) -> f32 {
        let n = self.counts.get(c).copied().unwrap_or(0);
        if n == 0 || self.max == 0 { 0.0 } else { ((1.0 + n as f32).ln() / (1.0 + self.max as f32).ln()).max(0.15) }
    }
}

/// How many of `times` fall in each column: one binary search per column edge.
fn per_column(view: &View, times: &[u64]) -> Vec<u32> {
    let cols = view.columns();
    let mut at = times.partition_point(|&t| t < view.edge(0));
    (1..=cols)
        .map(|c| {
            let edge = view.edge(c);
            let next = at + times[at..].partition_point(|&t| t < edge);
            let n = (next - at) as u32;
            at = next;
            n
        })
        .collect()
}

/// The logs lane for the view: density and error ticks, costing two binary searches per column
/// whatever the line count.
pub fn logs(view: &View, data: &Data) -> Density {
    let counts = per_column(view, &data.logs);
    let errors = per_column(view, &data.log_errors);
    let max = counts.iter().copied().max().unwrap_or(0);
    Density { counts, errors, max }
}

/// One metric's sparkline: per column its samples' least, greatest and last value scaled to 0
/// (`lo`) to 1 (`hi`), `None` where the column has no sample.
#[derive(Clone, Debug, PartialEq)]
pub struct Spark {
    pub metric: String,
    pub lo: f64,
    pub hi: f64,
    pub cols: Vec<Option<[f32; 3]>>,
}

/// The sparkline of `metric` over the view, scaled to the values on screen.
pub fn spark(view: &View, data: &Data, metric: &str) -> Spark {
    let cols = view.columns();
    let mut out = Spark { metric: metric.to_owned(), lo: 0.0, hi: 0.0, cols: vec![None; cols] };
    let Some(samples) = data.perf.get(metric) else { return out };
    let a = samples.partition_point(|&(t, _)| t < view.t0);
    let b = samples.partition_point(|&(t, _)| t < view.t1);
    let shown = &samples[a..b];
    if shown.is_empty() {
        return out;
    }
    let (lo, hi) = shown.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(_, v)| (lo.min(v), hi.max(v)));
    // Halved first: the whole range of an f64 doesn't fit in one. A range too small to halve is flat.
    let range = hi / 2.0 - lo / 2.0;
    let scale = |v: f64| if range > 0.0 { ((v / 2.0 - lo / 2.0) / range) as f32 } else { 0.5 };
    let mut raw: Vec<Option<[f64; 3]>> = vec![None; cols];
    for &(t, v) in shown {
        let c = view.clamp_column(t);
        raw[c] = Some(match raw[c] {
            Some([mn, mx, _]) => [mn.min(v), mx.max(v), v],
            None => [v, v, v],
        });
    }
    out.lo = lo;
    out.hi = hi;
    out.cols = raw.into_iter().map(|c| c.map(|[mn, mx, last]| [scale(mn), scale(mx), scale(last)])).collect();
    out
}

/// An attachment's bar: columns `c0..=c1`, its index in [`Data::attachments`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub c0: usize,
    pub c1: usize,
    pub index: usize,
}

/// The attachments lane's most bars for each column of the view. Only a recording made to have a
/// great many attachments comes to it.
pub const MAX_BARS: usize = 4;

/// The attachments lane: a bar for each that overlaps the view, by start time, later ones on top.
/// Of several over the very same columns it is the latest: zooming in tells them apart. At most
/// [`MAX_BARS`] times the columns, the longest first. [`hit`] finds these and no others.
pub fn attachments(view: &View, data: &Data) -> Vec<Bar> {
    let mut bars = BTreeMap::new();
    for (i, a) in data.attachments.iter().enumerate().filter(|(_, a)| a.t < view.t1 && (a.end > view.t0 || a.t >= view.t0)) {
        bars.insert((view.clamp_column(a.t), view.clamp_column(a.end.max(a.t + 1) - 1)), i);
    }
    let mut bars: Vec<Bar> = bars.into_iter().map(|((c0, c1), index)| Bar { c0, c1, index }).collect();
    let most = MAX_BARS * view.columns();
    if bars.len() > most {
        sort_by_key(&mut bars, |b| (!((b.c1 - b.c0) as u64), 0));
        bars.truncate(most);
    }
    sort_by_key(&mut bars, |b| (b.index as u64, 0));
    bars
}

/// What a lane's item under the pointer is.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A time with nothing on it.
    Time,
    /// Row `.1` of an event lane, the network lane, the signposts lane or a client's: its number in
    /// [`Data::items`].
    Row(Track, usize),
    /// Log lines in a column.
    Logs { lines: u32, errors: u32 },
    /// A sample of a metric.
    Sample(String),
    /// Attachment `.0` of [`Data::attachments`].
    Attachment(usize),
}

/// What is under the pointer: the time a click there seeks to, the tooltip and the target.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub track: Track,
    pub t: u64,
    pub text: String,
    pub target: Target,
}

/// A time as the timeline writes it, `m:ss` with as many decimals as `step` needs.
pub fn clock(t: u64, step: u64) -> String {
    let decimals = match step {
        s if s >= 1_000_000_000 => 0,
        s if s >= 100_000_000 => 1,
        s if s >= 10_000_000 => 2,
        s if s >= 1_000_000 => 3,
        _ => 6,
    };
    let secs = t / 1_000_000_000;
    let mut out = format!("{}:{:02}", secs / 60, secs % 60);
    if decimals > 0 {
        let frac = t % 1_000_000_000 / 10u64.pow(9 - decimals);
        out.push_str(&format!(".{frac:0w$}", w = decimals as usize));
    }
    out
}

/// The item of `track` under `x` (and `fy`, 0 to 1 down the lane, for a packed lane's row and
/// the perf lane's metric): the nearest within [`SLOP`] points, else just the time.
pub fn hit(view: &View, data: &Data, track: Track, x: f32, fy: f32) -> Hit {
    let t = view.t_at(x);
    let step = (view.span() / view.columns() as u64).max(1);
    let (lo, hi) = (view.t_at(x - SLOP), view.t_at(x + SLOP).saturating_add(1));
    let at = |text: String, target| Hit { track, t, text, target };
    let time = || Hit { track, t, text: clock(t, step), target: Target::Time };
    match track {
        Track::Video => at(format!("Frame at {}", clock(t, step)), Target::Time),
        Track::Input | Track::Device | Track::App | Track::Markers | Track::Network | Track::Signposts => {
            let Some(items) = data.items(track) else { return time() };
            let rows = data.rows(track);
            let want_row = rows.map(|_| ((fy.clamp(0.0, 0.999) * FLOW_ROWS as f32) as u8).min(FLOW_ROWS as u8 - 1));
            let range = items.around(lo, hi);
            let near = items.items[range.clone()]
                .iter()
                .enumerate()
                .map(|(i, it)| (range.start + i, it))
                .filter(|(i, it)| it.end.max(it.t) >= lo && want_row.is_none_or(|r| rows.and_then(|rows| rows.get(*i)) == Some(&r)))
                .min_by_key(|(_, it)| if t < it.t { it.t - t } else { t.saturating_sub(it.end) });
            let Some((i, it)) = near else { return time() };
            let others = items.items[range].iter().filter(|o| o.end.max(o.t) >= lo).count().saturating_sub(1);
            let mut text = format!("{} · {}", it.text, clock(it.t, step));
            if it.end > it.t {
                text.push_str(&format!(" for {}", span_label(it.end - it.t)));
            }
            if others > 0 && rows.is_none() {
                text.push_str(&format!(" (+{others} near)"));
            }
            let seek = if it.t <= t && t <= it.end { t } else { it.t };
            Hit { track, t: seek, text, target: Target::Row(track, i) }
        }
        Track::Client(_) => match data.client(track) {
            Some(lane) => client::hit(view, lane, track, x, fy).unwrap_or_else(time),
            None => time(),
        },
        Track::Logs => {
            let lines = (data.logs.partition_point(|&l| l < hi) - data.logs.partition_point(|&l| l < lo)) as u32;
            let errors = (data.log_errors.partition_point(|&l| l < hi) - data.log_errors.partition_point(|&l| l < lo)) as u32;
            if lines == 0 {
                return time();
            }
            let what = match (lines, errors) {
                (1, 0) => "1 line".to_owned(),
                (n, 0) => format!("{n} lines"),
                (n, e) => format!("{n} lines, {e} error{}", if e == 1 { "" } else { "s" }),
            };
            at(format!("{what} · {}–{}", clock(lo, step), clock(hi, step)), Target::Logs { lines, errors })
        }
        Track::Perf => {
            let metric = PERF_METRICS[((fy.clamp(0.0, 0.999) * PERF_METRICS.len() as f32) as usize).min(PERF_METRICS.len() - 1)];
            let Some(samples) = data.perf.get(metric) else { return at(format!("{metric}: no samples"), Target::Time) };
            let i = samples.partition_point(|&(s, _)| s <= t);
            let near = [i.checked_sub(1), (i < samples.len()).then_some(i)].into_iter().flatten().min_by_key(|&j| samples[j].0.abs_diff(t));
            match near {
                Some(j) => {
                    at(format!("{metric} {} · {}", value_label(samples[j].1), clock(samples[j].0, step)), Target::Sample(metric.to_owned()))
                }
                None => at(format!("{metric}: no samples"), Target::Time),
            }
        }
        Track::Attachments => {
            // Of the bars there are, the one on top.
            let bars = attachments(view, data).into_iter().rev();
            let found = bars.filter_map(|b| Some((b.index, data.attachments.get(b.index)?))).find(|(_, a)| a.t <= hi && a.end >= lo);
            let Some((i, a)) = found else { return time() };
            let mut text = format!("{} ({}) · {}–{}", a.name, a.kind, clock(a.t, step), clock(a.end, step));
            if a.record_id.is_some() {
                text.push_str(" · double-click to open");
            }
            at(text, Target::Attachment(i))
        }
    }
}

/// A span as a tooltip says it: `850 ms`, `2.5 s`.
pub fn span_label(ns: u64) -> String {
    match ns {
        n if n >= 1_000_000_000 => format!("{:.1} s", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{} ms", n / 1_000_000),
        n => format!("{} µs", n / 1_000),
    }
}

fn value_label(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{v:.0}") } else { format!("{v:.2}") }
}

/// What a press on the lanes does when it lifts (or, for a range, while it moves).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// Move the cursor there (and clear its anchor).
    Seek(u64),
    /// Select the range between the two times.
    Select(u64, u64),
}

/// A press from `start_x` now at `x`: on the ruler (`scrub`) it seeks wherever it is; on a lane a
/// press that stays within [`SLOP`] is a click that seeks, and one that moves further selects.
pub fn press(view: &View, start_x: f32, x: f32, scrub: bool) -> Press {
    if scrub || (x - start_x).abs() <= SLOP { Press::Seek(view.t_at(x)) } else { Press::Select(view.t_at(start_x), view.t_at(x)) }
}

/// The time axis: a label every round step (1, 2 or 5 times a power of ten nanoseconds) at least
/// [`RULER_STEP_MIN`] points apart, as `(x, label)`, and the step.
pub fn ruler(view: &View) -> (Vec<(f32, String)>, u64) {
    let want = (view.span() as f64 * f64::from(RULER_STEP_MIN) / f64::from(view.width)).max(1.0);
    let mut step = 1u64;
    'find: for p in 0..19 {
        for m in [1u64, 2, 5] {
            let s = m * 10u64.pow(p);
            if s as f64 >= want {
                step = s;
                break 'find;
            }
        }
        step = 10u64.pow(p + 1);
    }
    // Near the last nanosecond there is there may be no next tick.
    let mut next = view.t0.div_ceil(step).checked_mul(step);
    let mut out = Vec::new();
    while let Some(t) = next.filter(|t| *t <= view.t1) {
        out.push((view.x_of(t), clock(t, step)));
        next = t.checked_add(step);
    }
    (out, step)
}

#[cfg(test)]
mod tests;
