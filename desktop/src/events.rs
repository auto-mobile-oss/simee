//! The recorded rows of the playing recording (#1056; docs/design/record-playback.md section 7,
//! "One shared cursor"): the Events pane (input, device, app and marker events), and the Logs and
//! Network panes while a recording plays.
//!
//! - **Rows** are read on a thread of their own through `recording_events` pages ([`read`]):
//!   every event; the log lines of every source and the flows, each matching the pane's search
//!   (`q`, applied in the query, so a filtered row still seeks). A list keeps at most
//!   [`MAX_ROWS`] and says so past it.
//! - **One cursor.** The rows highlight the playback session's cursor: its anchored row while the
//!   cursor is at that row's time, else the last row at or before it
//!   (`Cursor::highlighted_among`). A click on a row seeks to it and anchors it; ↑ and ↓ in a
//!   list step its rows. The screen, the timeline and the other panes follow.
//! - **Follow.** While the cursor moves, each list keeps its highlighted row in view, until the
//!   wheel scrolls it by hand: then a Follow chip shows, and pressing it (or a seek from the
//!   list) follows again.
//! - **Live.** The Events pane also lists a device's SDK events from `sdk_events` ([`live`]); with
//!   no recording playing and no device selected, it says how to open or make a recording.

use std::sync::{Arc, Mutex, PoisonError};

use rune::tok::{self, Theme, radius, type_};
use rune::{El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, Waker, col, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::logview::Level;
use sim_recording::recording::Manifest;
use sim_recording::recording::events::{Event, Flow};
use sim_recording::timeline::lanes::{self, Tone};
use sim_recording::timeline::{Cursor, Dir, Follow, Track};

use crate::State;
use crate::timeline::{Call, pages, tone_color};

mod live;

/// The rows a list keeps at most; past them it says the list is cut and the search narrows it.
pub const MAX_ROWS: usize = 200_000;

/// The tracks the Events pane lists, in one time-ordered list.
pub const EVENT_TRACKS: [Track; 4] = [Track::Input, Track::Device, Track::App, Track::Markers];

/// A row's height.
const ROW_H: f32 = 20.0;

/// One of the recorded lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Which {
    Events,
    Logs,
    Network,
}

impl Which {
    pub const ALL: [Which; 3] = [Which::Events, Which::Logs, Which::Network];

    /// The prefix of the list's element keys.
    pub fn prefix(self) -> &'static str {
        match self {
            Which::Events => "rec-events",
            Which::Logs => "rec-logs",
            Which::Network => "rec-network",
        }
    }

    /// The tracks its rows are on.
    pub fn tracks(self) -> &'static [Track] {
        match self {
            Which::Events => &EVENT_TRACKS,
            Which::Logs => &[Track::Logs],
            Which::Network => &[Track::Network],
        }
    }

    /// Whether the pane has a search (applied as the query's `q`).
    pub fn searches(self) -> bool {
        self != Which::Events
    }

    fn noun(self) -> &'static str {
        match self {
            Which::Events => "event",
            Which::Logs => "line",
            Which::Network => "request",
        }
    }
}

/// The key of a list's row `i`.
pub fn row_key(which: Which, i: usize) -> String {
    format!("{}-{i}", which.prefix())
}

/// The key of a list's scroll viewport.
pub fn scroll_key(which: Which) -> String {
    format!("{}-scroll", which.prefix())
}

/// The key of a list's Follow chip.
pub fn follow_key(which: Which) -> String {
    format!("{}-follow", which.prefix())
}

/// One recorded row as a list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub t: u64,
    pub track: Track,
    /// The second column: the event's lane, the line's level, the flow's method.
    pub kind: String,
    pub text: String,
    /// The last column: an event's duration, a flow's status and duration.
    pub tail: String,
    pub tone: Tone,
}

/// What a read of one list gives: its rows by time, a flow for each network row, and whether it
/// stopped at [`MAX_ROWS`].
#[derive(Debug, Default)]
pub struct Read {
    pub rows: Vec<Row>,
    pub flows: Vec<Flow>,
    pub cut: bool,
}

/// One list of the playing recording.
#[derive(Default)]
pub struct List {
    pub rows: Vec<Row>,
    pub times: Vec<u64>,
    /// The network rows' flows, for the detail under the list.
    pub flows: Vec<Flow>,
    pub follow: Follow,
    /// Reading, why it couldn't, or that it is cut.
    pub status: Option<String>,
    /// The search the rows were read with, and whether a read is running.
    pub applied: String,
    pub reading: bool,
    /// The row last scrolled into view while following.
    scrolled: Option<usize>,
    /// Whether it followed when the window last drew it.
    drawn_follow: Option<bool>,
    /// Bumped when the rows change: the rows' memo key.
    pub generation: u64,
}

impl List {
    fn take(&mut self, q: String, read: Result<Read, String>) {
        self.reading = false;
        self.applied = q;
        self.generation += 1;
        self.scrolled = None;
        match read {
            Ok(r) => {
                self.times = r.rows.iter().map(|r| r.t).collect();
                self.status = r.cut.then(|| format!("Showing the first {MAX_ROWS} rows: search to narrow them"));
                self.rows = r.rows;
                self.flows = r.flows;
            }
            Err(e) => {
                self.status = Some(format!("Can't read them: {}", e.lines().next().unwrap_or(&e)));
                self.rows.clear();
                self.times.clear();
                self.flows.clear();
            }
        }
    }

    /// The row the cursor highlights.
    pub fn highlighted(&self, which: Which, cursor: &Cursor) -> Option<usize> {
        cursor.highlighted_among(which.tracks(), &self.times)
    }
}

type Loads = Arc<Mutex<Vec<(Which, String, Result<Read, String>)>>>;

/// The playing recording's three lists, held by its playback session.
pub struct Recorded {
    pub id: String,
    pub events: List,
    pub logs: List,
    pub network: List,
    call: Call,
    waker: Option<Waker>,
    loads: Loads,
}

impl Recorded {
    /// Starts reading recording `id`'s lists, each on a thread of its own.
    pub fn open(id: &str, call: Call, waker: Option<Waker>) -> Recorded {
        let mut r = Recorded::fixed(id, Vec::new(), Vec::new(), Vec::new(), Vec::new());
        r.call = call;
        r.waker = waker;
        for which in Which::ALL {
            r.read(which, "");
        }
        r
    }

    /// Lists already read (a headless scene's, a test's): nothing reads again.
    pub fn fixed(id: &str, events: Vec<Row>, logs: Vec<Row>, network: Vec<Row>, flows: Vec<Flow>) -> Recorded {
        let list = |rows: Vec<Row>, flows: Vec<Flow>| {
            let mut l = List::default();
            l.take(String::new(), Ok(Read { rows, flows, cut: false }));
            l
        };
        Recorded {
            id: id.to_owned(),
            events: list(events, Vec::new()),
            logs: list(logs, Vec::new()),
            network: list(network, flows),
            call: |_, _, _| Err("not reading".into()),
            waker: None,
            loads: Arc::default(),
        }
    }

    pub fn list(&self, which: Which) -> &List {
        match which {
            Which::Events => &self.events,
            Which::Logs => &self.logs,
            Which::Network => &self.network,
        }
    }

    pub fn list_mut(&mut self, which: Which) -> &mut List {
        match which {
            Which::Events => &mut self.events,
            Which::Logs => &mut self.logs,
            Which::Network => &mut self.network,
        }
    }

    /// Reads `which` again with search `q`.
    pub fn read(&mut self, which: Which, q: &str) {
        let list = self.list_mut(which);
        list.reading = true;
        list.status = Some("Reading the recording…".into());
        let (call, loads, waker, id, q) = (self.call, self.loads.clone(), self.waker.clone(), self.id.clone(), q.to_owned());
        let spawned = std::thread::Builder::new().name("simee-recorded-read".into()).spawn(move || {
            let mut session = Session::default();
            let out = read(&mut |m: &str, p: &Value| call(&mut session, m, p), &id, which, &q);
            loads.lock().unwrap_or_else(PoisonError::into_inner).push((which, q, out));
            if let Some(w) = waker {
                w();
            }
        });
        if spawned.is_err() {
            let list = self.list_mut(which);
            list.reading = false;
            list.status = Some("Can't read them: no thread to read on".into());
        }
    }

    /// Takes finished reads, and reads a list again whose search changed (`finds`: the Logs and
    /// Network searches) once its last read is done. Whether anything changed.
    pub fn poll(&mut self, finds: &Finds) -> bool {
        let done: Vec<_> = std::mem::take(&mut *self.loads.lock().unwrap_or_else(PoisonError::into_inner));
        let changed = !done.is_empty();
        for (which, q, read) in done {
            self.list_mut(which).take(q, read);
        }
        for which in [Which::Logs, Which::Network] {
            let want = finds.get(which).trim().to_owned();
            let list = self.list(which);
            if !list.reading && list.applied != want {
                self.read(which, &want);
            }
        }
        changed
    }
}

/// The Logs and Network searches while a recording plays, and the list last pressed (its ↑ and
/// ↓), kept by the window.
#[derive(Default)]
pub struct Finds {
    pub logs: TextEdit,
    pub network: TextEdit,
    pub active: Option<Which>,
    /// The Events pane's live source.
    pub live: live::LiveSource,
}

impl Finds {
    fn get(&self, which: Which) -> &str {
        match which {
            Which::Network => &self.network.text,
            _ => &self.logs.text,
        }
    }
}

/// A log line's tone, by its level.
fn level_tone(lvl: &str) -> Tone {
    match Level::of(lvl) {
        Some(Level::Fatal) => Tone::Crash,
        Some(Level::Error) => Tone::Failed,
        Some(Level::Warn) => Tone::Redirect,
        _ => Tone::Plain,
    }
}

/// Reads one list of recording `id`, the rows matching `q` for the Logs and Network lists.
pub fn read(call: &mut dyn FnMut(&str, &Value) -> Result<Value, String>, id: &str, which: Which, q: &str) -> Result<Read, String> {
    let mut out = Read::default();
    let q = Some(q).filter(|q| which.searches() && !q.is_empty());
    match which {
        Which::Events => {
            pages(call, id, "events", None, None, &mut |v| {
                if let Ok(e) = serde_json::from_value::<Event>(v)
                    && let Some(track) = Track::parse(&e.track)
                {
                    let tail = e.d_ns.filter(|d| *d > 0).map(|d| lanes::span_label(d as u64)).unwrap_or_default();
                    out.rows.push(Row {
                        t: e.t.max(0) as u64,
                        track,
                        kind: lanes::label(track).to_owned(),
                        text: e.summary(),
                        tail,
                        tone: Tone::of_event(&e),
                    });
                }
                keep(&mut out)
            })?;
            // A call's row is written when it ends but stamped with its start, so overlapping
            // calls arrive out of order; the cursor's row searches need them by time.
            out.rows.sort_by_key(|r| r.t);
        }
        Which::Logs => {
            let manifest: Manifest = serde_json::from_value(call("recording", &json!({"id": id}))?).map_err(|e| e.to_string())?;
            for log in &manifest.tracks.logs {
                let several = manifest.tracks.logs.len() > 1;
                pages(call, id, "logs", Some(&log.source), q, &mut |v| {
                    let lvl = v["lvl"].as_str().unwrap_or("");
                    let mut text = format!("{}: {}", v["tag"].as_str().unwrap_or(""), v["msg"].as_str().unwrap_or(""));
                    if several {
                        text = format!("[{}] {text}", log.source);
                    }
                    out.rows.push(Row {
                        t: v["t"].as_i64().unwrap_or(0).max(0) as u64,
                        track: Track::Logs,
                        kind: lvl.to_owned(),
                        text,
                        tail: String::new(),
                        tone: level_tone(lvl),
                    });
                    keep(&mut out)
                })?;
                if out.cut {
                    break;
                }
            }
            // Several sources interleave by time.
            out.rows.sort_by_key(|r| r.t);
        }
        Which::Network => {
            let mut flows = Vec::new();
            pages(call, id, "network", None, q, &mut |v| {
                if let Ok(f) = serde_json::from_value::<Flow>(v) {
                    flows.push(f);
                }
                if flows.len() >= MAX_ROWS {
                    out.cut = true;
                }
                !out.cut
            })?;
            // Flows are written as they end: by start time here.
            flows.sort_by_key(|f| f.t);
            out.rows = flows.iter().map(flow_row).collect();
            out.flows = flows;
        }
    }
    Ok(out)
}

/// Whether to read on: false once [`MAX_ROWS`] are kept.
fn keep(out: &mut Read) -> bool {
    if out.rows.len() >= MAX_ROWS {
        out.cut = true;
    }
    !out.cut
}

/// A flow as the Network list shows it.
pub fn flow_row(f: &Flow) -> Row {
    let t = f.t.max(0) as u64;
    let status = f.status.map_or_else(|| "no response".to_owned(), |s| s.to_string());
    let took = if f.end > f.t { format!(" · {}", lanes::span_label((f.end - f.t) as u64)) } else { String::new() };
    Row {
        t,
        track: Track::Network,
        kind: f.method.clone(),
        text: f.url.clone(),
        tail: format!("{status}{took}"),
        tone: Tone::of_status(f.status),
    }
}

// ----- the window -------------------------------------------------------------------------------

/// The playing session's lists and its cursor.
fn at(s: &mut State) -> Option<(&mut Recorded, &mut Cursor)> {
    let p = s.player.shown_mut()?;
    Some((p.recorded.as_mut()?, &mut p.cursor))
}

/// A click on row `i` of `which`: the cursor goes to it and anchors it, and the list follows.
pub fn seek(s: &mut State, which: Which, i: usize) {
    let Some((r, cursor)) = at(s) else { return };
    let list = r.list_mut(which);
    if let Some(row) = list.rows.get(i) {
        cursor.seek_row(row.track, &list.times, i);
        list.follow.attach();
    }
}

/// ↑ or ↓ in a list: the cursor steps to its previous or next row.
pub fn step(s: &mut State, which: Which, dir: Dir) -> bool {
    let Some((r, cursor)) = at(s) else { return false };
    let list = r.list_mut(which);
    let rows = &list.rows;
    let moved = cursor.step_among(which.tracks(), |l| rows.get(l).map_or(Track::Input, |r| r.track), &list.times, dir);
    if moved {
        list.follow.attach();
    }
    moved
}

/// ↑ and ↓ after a press on a row step that list's rows, while its pane shows and no text field
/// has the keys; before the device list's own arrows.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(which) = s.debug.recordings.finds.active else { return false };
    let pane = match which {
        Which::Events => crate::sidebar::PaneId::Events,
        Which::Logs => crate::sidebar::PaneId::Logs,
        Which::Network => crate::sidebar::PaneId::Network,
    };
    let dir = match k.key {
        Key::Up => Dir::Back,
        Key::Down => Dir::Forward,
        _ => return false,
    };
    if k.mods.cmd || k.mods.alt || k.mods.ctrl || k.mods.shift || tx.focused().is_some() || crate::sidebar::selected(s) != pane {
        return false;
    }
    if step(s, which, dir) {
        tx.request_poll();
    }
    // The list's arrows, even at its ends.
    s.player.showing()
}

/// One window poll: the playing session's finished reads and changed searches, and each
/// following list's highlighted row kept in view. Whether anything changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let finds = std::mem::take(&mut s.debug.recordings.finds);
    let changed = match at(s) {
        Some((r, cursor)) => {
            let mut changed = r.poll(&finds);
            for which in Which::ALL {
                let list = r.list_mut(which);
                // A wheel's detach shows its Follow chip.
                if list.drawn_follow != Some(list.follow.attached()) {
                    list.drawn_follow = Some(list.follow.attached());
                    changed = true;
                }
                let want = list.highlighted(which, cursor);
                if list.follow.attached() && want.is_some() && want != list.scrolled {
                    list.scrolled = want;
                    if let Some(i) = want {
                        tx.scroll_center_in(scroll_key(which), row_key(which, i));
                    }
                }
            }
            changed
        }
        None => false,
    };
    s.debug.recordings.finds = finds;
    let reading = crate::sidebar::on_screen(s) == Some(crate::sidebar::PaneId::Events) && live::source(s) == live::Source::Live;
    let (selected, api, waker) = (s.selected.clone(), s.api, s.waker.clone());
    let source = &mut s.debug.recordings.finds.live;
    if s.booter.is_some() {
        source.auto = true;
    }
    changed | source.poll(selected.as_deref(), reading, api, waker)
}

fn row_el(r: &Row, key: String, lit: bool, t: Theme) -> El {
    let color = if r.tone == Tone::Plain { t.text_secondary } else { tone_color(r.tone) };
    let line = row()
        .key(key)
        .role("button")
        .w_full()
        .h(ROW_H)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .child(text(lanes::clock(r.t, 1_000_000)).font(type_::MONO_CAPTION).color(t.text_secondary).min_w(64.0))
        .child(text(r.kind.clone()).font(type_::MONO_CAPTION).color(color).min_w(56.0))
        .child(text(r.text.clone()).font(type_::MONO_CAPTION).color(t.text).truncate().grow(1.0).min_w(0.0))
        .child(text(r.tail.clone()).font(type_::MONO_CAPTION).color(t.text_secondary));
    if lit { line.fill(tok::accent(0, true).alpha(0.22)) } else { line }
}

/// A recorded list: its search, its count and Follow chip, the rows, and a flow's detail.
fn list_el(s: &State, which: Which, t: Theme) -> El {
    let mut c = col().key(format!("{}-pane", which.prefix())).w_full().h_full().gap(6.0);
    let Some(p) = s.player.shown() else { return c };
    let Some(r) = p.recorded.as_ref() else {
        return c.child(text("Reading the recording…".to_owned()).font(type_::LABEL).color(t.text_secondary));
    };
    let list = r.list(which);
    if which.searches() {
        let field = rune::text_input(
            if which == Which::Logs { &s.debug.recordings.finds.logs } else { &s.debug.recordings.finds.network },
            type_::MONO_CAPTION,
        )
        .key(format!("{}-search", which.prefix()))
        .label(format!("Search the recorded {}s", which.noun()))
        .placeholder(if which == Which::Logs { "Search tag and message" } else { "Search method and URL" }, t.text_secondary)
        .single_line()
        .color(t.text)
        .w_full()
        .h(24.0)
        .px(4.0)
        .radius(radius::SM)
        .fill(t.control_off);
        let field = match which {
            Which::Logs => field.on_edit(|s: &mut State| &mut s.debug.recordings.finds.logs),
            _ => field.on_edit(|s: &mut State| &mut s.debug.recordings.finds.network),
        };
        c = c.child(field);
    }
    let n = list.rows.len();
    let mut head = row().w_full().gap(8.0).center_y().child(
        text(format!("{n} recorded {}{}", which.noun(), if n == 1 { "" } else { "s" }))
            .key(format!("{}-count", which.prefix()))
            .font(type_::LABEL)
            .color(t.text_secondary)
            .grow(1.0),
    );
    if !list.follow.attached() {
        head = head.child(
            text("Follow".to_owned())
                .key(follow_key(which))
                .role("button")
                .help("Scroll with the playhead again")
                .font(type_::LABEL)
                .color(tok::accent(0, true))
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.hover)
                .on_press(move |s: &mut State| {
                    if let Some((r, _)) = at(s) {
                        let list = r.list_mut(which);
                        list.follow.attach();
                        list.scrolled = None;
                    }
                }),
        );
    }
    c = c.child(head);
    if let Some(status) = &list.status {
        c = c.child(text(status.clone()).key(format!("{}-status", which.prefix())).font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if n == 0 {
        if !list.reading {
            let none = match (which, list.applied.is_empty()) {
                (Which::Events, _) => "The recording has no input, device, app or marker events".to_owned(),
                (_, true) => format!("The recording has no {}s", which.noun()),
                (_, false) => format!("No recorded {} matches “{}”", which.noun(), list.applied),
            };
            c = c.child(text(none).key(format!("{}-none", which.prefix())).font(type_::BODY).color(t.text_secondary).wrap());
        }
        return c;
    }
    let lit = list.highlighted(which, &p.cursor);
    let version = (list.generation, lit, s.dark, which.prefix());
    let rows = col()
        .key(which.prefix())
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            n,
            ROW_H,
            move |_: &State, i| std::borrow::Cow::Owned(row_key(which, i)),
            move |s: &State, i| {
                let t = tok::theme(s.dark);
                let Some(r) = s.player.shown().and_then(|p| p.recorded.as_ref()) else { return col() };
                let Some(row) = r.list(which).rows.get(i) else { return col() };
                row_el(row, row_key(which, i), lit == Some(i), t).on_press(move |s: &mut State| {
                    seek(s, which, i);
                    // ↑ and ↓ step the list from here.
                    s.debug.recordings.finds.active = Some(which);
                })
            },
        )
        .virtual_rows_version(memo_hash(&version));
    let scroll =
        col().key(scroll_key(which)).w_full().grow(1.0).min_h(0.0).child(rows).scroll(ScrollSpec { stick_bottom: false }).on_wheel(
            move |s: &mut State, _: rune::WheelEvent, tx: &mut Tx| {
                // A scroll by hand: the list stops following until Follow (or a seek from it).
                if let Some((r, _)) = at(s) {
                    r.list_mut(which).follow.detach();
                    tx.request_poll();
                }
                false
            },
        );
    c = c.child(scroll);
    if which == Which::Network
        && let Some(f) = lit.and_then(|i| list.flows.get(i))
    {
        c = c.child(flow_detail(f, t));
    }
    c
}

fn memo_hash(v: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// The highlighted flow's request, response and timing.
fn flow_detail(f: &Flow, t: Theme) -> El {
    let line = |label: &str, value: String| {
        row()
            .w_full()
            .gap(8.0)
            .child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary).min_w(72.0))
            .child(text(value).font(type_::MONO_CAPTION).color(t.text).wrap().grow(1.0).min_w(0.0))
    };
    let mut c = col()
        .key("rec-network-detail")
        .w_full()
        .gap(3.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .fill(t.hover)
        .child(line("Request", format!("{} {}", f.method, f.url)))
        .child(line("Status", f.status.map_or_else(|| "no response".to_owned(), |s| s.to_string())))
        .child(line("Started", lanes::clock(f.t.max(0) as u64, 1_000_000)));
    if f.end > f.t {
        c = c.child(line("Took", lanes::span_label((f.end - f.t) as u64)));
    }
    if let Some(ttfb) = f.ttfb_ms {
        c = c.child(line("First byte", format!("{ttfb:.0} ms")));
    }
    c = c.child(line("Sent", format!("{} B", f.bytes_out))).child(line("Received", format!("{} B", f.bytes_in)));
    if let Some(v) = &f.http_version {
        c = c.child(line("Protocol", v.clone()));
    }
    for (k, v) in &f.headers {
        c = c.child(line(k, v.clone()));
    }
    c
}

/// The Events pane: the selected device's live SDK events or the playing recording's events,
/// else how to get some.
pub fn events_body(s: &State, t: Theme) -> El {
    let c =
        col().key("panel-events").w_full().h_full().gap(6.0).child(crate::sidebar::header(crate::sidebar::PaneId::Events, Vec::new(), t));
    let src = live::source(s);
    if s.player.shown().is_none() && src == live::Source::Recording {
        return c.child(
            text("Events show here while a recording plays: open one from Recordings, or record this device with the record button under its screen.".to_owned())
                .key("rec-events-empty")
                .font(type_::BODY)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    let c = c.child(live::source_bar(s, t));
    c.child(if src == live::Source::Live { live::list_el(s, t) } else { list_el(s, Which::Events, t) })
}

/// The Logs or Network pane's body while a recording plays, when one does.
pub fn playing_body(s: &State, which: Which, t: Theme) -> Option<El> {
    s.player.shown()?;
    let pane = if which == Which::Logs { crate::sidebar::PaneId::Logs } else { crate::sidebar::PaneId::Network };
    Some(col().w_full().h_full().gap(6.0).child(crate::sidebar::header(pane, Vec::new(), t)).child(list_el(s, which, t)))
}

// ----- the scenes' recording --------------------------------------------------------------------

/// The `timeline` scene's minute as the three lists: its events, log lines and flows.
pub fn fixture(id: &str) -> Recorded {
    let (_, data) = crate::timeline::fixture();
    let mut events: Vec<Row> = Vec::new();
    for track in EVENT_TRACKS {
        let Some(items) = data.items(track) else { continue };
        for i in &items.items {
            let tail = if i.end > i.t { lanes::span_label(i.end - i.t) } else { String::new() };
            events.push(Row { t: i.t, track, kind: lanes::label(track).to_owned(), text: i.text.clone(), tail, tone: i.tone });
        }
    }
    events.sort_by_key(|r| r.t);
    let tags = ["ActivityManager", "OkHttp", "CartViewModel", "Choreographer", "CheckoutFragment"];
    let errors = data.log_errors.clone();
    let logs = data
        .logs
        .iter()
        .step_by(7)
        .enumerate()
        .map(|(n, &t)| {
            let error = errors.binary_search(&t).is_ok();
            let (lvl, msg) = if error {
                ("E", "java.lang.IllegalStateException: cart is empty at checkout")
            } else if n % 13 == 0 {
                ("W", "Skipped 31 frames! The application may be doing too much work on its main thread.")
            } else {
                ("I", "GET https://api.example.test/v1/items (200, 2048 B)")
            };
            Row {
                t,
                track: Track::Logs,
                kind: lvl.into(),
                text: format!("{}: {msg}", tags[n % tags.len()]),
                tail: String::new(),
                tone: level_tone(lvl),
            }
        })
        .collect();
    let (mut flows, mut network) = (Vec::new(), Vec::new());
    for i in &data.flows.items {
        let (method, rest) = i.text.split_once(' ').unwrap_or(("GET", &i.text));
        let (url, status) = rest.rsplit_once(" · ").unwrap_or((rest, ""));
        let f = Flow {
            t: i.t as i64,
            end: i.end as i64,
            method: method.into(),
            url: url.into(),
            status: status.parse().ok(),
            bytes_in: 2048,
            bytes_out: 128,
            ttfb_ms: Some(40.0),
            http_version: Some("h2".into()),
            headers: [("content-type".to_owned(), "application/json".to_owned())].into(),
        };
        network.push(flow_row(&f));
        flows.push(f);
    }
    Recorded::fixed(id, events, logs, network, flows)
}

/// `playback-<pane>`: the timeline scene with the pane open beside the playing screen.
fn pane_scene(s: &mut State, pane: crate::sidebar::PaneId, dark: bool) {
    crate::timeline::scene(s);
    s.dark = dark;
    s.prefs.current.pane = Some(pane);
    s.debug.pane = Some(pane);
    if let Some(p) = s.player.shown_mut() {
        p.recorded = Some(fixture(&p.id));
    }
}

/// `sdk-events`: the Events pane on a device with the SDK's events, a gap row among them.
fn live_scene(s: &mut State, dark: bool) {
    crate::demo(s);
    s.dark = dark;
    s.prefs.current.pane = Some(crate::sidebar::PaneId::Events);
    s.debug.pane = Some(crate::sidebar::PaneId::Events);
    let device = s.selected.clone().unwrap_or_default();
    s.debug.recordings.finds.live = live::LiveSource::fixed(&device, live::fixture_feed());
}

/// The Events, Logs and Network panes beside the playing screen, dark and light.
pub static SCENES: [crate::Scene; 8] = [
    ("playback-events", |s| pane_scene(s, crate::sidebar::PaneId::Events, true)),
    ("playback-events-light", |s| pane_scene(s, crate::sidebar::PaneId::Events, false)),
    ("playback-logs", |s| pane_scene(s, crate::sidebar::PaneId::Logs, true)),
    ("playback-logs-light", |s| pane_scene(s, crate::sidebar::PaneId::Logs, false)),
    ("playback-network", |s| pane_scene(s, crate::sidebar::PaneId::Network, true)),
    ("playback-network-light", |s| pane_scene(s, crate::sidebar::PaneId::Network, false)),
    ("sdk-events", |s| live_scene(s, true)),
    ("sdk-events-light", |s| live_scene(s, false)),
];

#[cfg(test)]
mod tests;
