//! A recording's tracks for a player that fetches bytes itself (#6293): the timeline's lanes, and every row
//! behind them, to show the one that is selected.
//!
//! [`Loader`] says which files to fetch, takes them whole or in pieces, in any order, and becomes [`Rows`].
//! A row is known by its [`Lane`] and its number there, by time: for a lane of the timeline that is its
//! number in [`Items`] too, so [`hit`]'s answer names a row here. A row's text stays in its file's bytes
//! and is read again when it is asked for ([`Rows::detail`]).
//!
//! [`Items`]: crate::timeline::lanes::Items
//! [`hit`]: crate::timeline::lanes::hit
//!
//! A line that isn't a row is counted and skipped, as the torn last one of a recording that was cut off. A
//! signpost trace that can't be read, or is too large, costs its own signposts alone ([`File::problem`]).
//! The files are untrusted: see [`crate::untrusted`].

use std::borrow::Cow;
use std::collections::HashMap;

use serde::Deserialize;
use sim_core::perfetto;

use crate::order::{signed, sort_by_key};
use crate::recording::client::{self, ClientRow};
use crate::recording::device_state::{self, DeviceStates};
use crate::recording::events::{Event, Flow, Sample};
use crate::recording::perfetto_export::{Signpost, signposts_of};
use crate::recording::{Attachment, Manifest, touch};
use crate::timeline::Track;
use crate::timeline::client::{Said, shown};
use crate::timeline::lanes::{Data, FLOW_ROWS, PERF_METRICS};
use crate::untrusted::{self, Error, MAX_FILES, MAX_LINE_BYTES, MAX_ROWS, MAX_TRACE_BYTES, MAX_TRACE_NAME_BYTES, MAX_TRACE_TEXT_BYTES};
use crate::untrusted::{MAX_TRACES_BYTES, MAX_TRACK_BYTES, MAX_TRACKS_BYTES};

type Result<T> = std::result::Result<T, Error>;

/// Rows that are numbered together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    /// A lane of the timeline. [`Track::Video`]'s has no rows, and [`Track::Client`]'s are [`Lane::Client`]'s.
    Track(Track),
    /// `device_state.jsonl`. The timeline's device lane has its changes too.
    State,
    /// A client track, by its place in the manifest's `tracks.client`.
    Client(usize),
}

impl Lane {
    /// The one name of a client's lane, which a [`Track`] names too.
    fn plain(self) -> Lane {
        if let Lane::Track(Track::Client(i)) = self { Lane::Client(i.into()) } else { self }
    }
}

/// What a file's lines are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Events,
    Logs,
    Network,
    Perf,
    State,
    Client(usize),
    /// A Perfetto trace whose slices are the app's signposts.
    Signposts,
}

/// A file to fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Its path in the recording.
    pub path: String,
    /// How many rows the manifest says it has, when it does. A recording that was cut off says 0.
    pub count: Option<u64>,
    /// Lines that were skipped so far: not a row of this simee's, or longer than [`MAX_LINE_BYTES`].
    pub skipped: u32,
    /// Why nothing of it is shown: a signpost trace that is damaged or too large.
    pub problem: Option<Error>,
    kind: Kind,
}

impl File {
    /// Whether it is only ever added to while the recording is made: its bytes stay, and more follow. The perf
    /// samples, a client's track and a signpost trace may be written anew.
    pub fn grows(&self) -> bool {
        matches!(self.kind, Kind::Events | Kind::Logs | Kind::Network | Kind::State)
    }

    /// Whether it is a signpost trace, whose bytes are gone once it was read.
    pub fn is_trace(&self) -> bool {
        self.kind == Kind::Signposts
    }
}

/// What reading a file again takes ([`Rows::into_kept`], [`Loader::keep`]): its bytes, or a trace's signposts.
#[derive(Debug, Default)]
pub struct Kept {
    bytes: Vec<u8>,
    /// What the lines of a client's track say, the last one first.
    said: Vec<(Place, Said)>,
    signposts: Vec<Signpost>,
    problem: Option<Error>,
}

impl From<Vec<u8>> for Kept {
    fn from(bytes: Vec<u8>) -> Kept {
        Kept { bytes, ..Kept::default() }
    }
}

impl Kept {
    /// The file came whole again, as `bytes`. What its lines say is kept up to the first that is another now: a client's
    /// track mostly has new rows at its end, and its texts take a while to redact.
    pub fn anew(mut self, bytes: Vec<u8>) -> Kept {
        let same = self.bytes.iter().zip(&bytes).take_while(|(a, b)| a == b).count();
        self.said.retain(|(at, _)| at.start as usize + at.len as usize <= same);
        Kept { bytes, said: self.said, ..Kept::default() }
    }
}

/// Adds `bytes` to `to`, whose room grows by a quarter: twice what a large file needs is too much in a page's memory.
pub fn append(to: &mut Vec<u8>, bytes: &[u8]) {
    if to.capacity() - to.len() < bytes.len() {
        to.reserve_exact(bytes.len().max(to.len() / 4));
    }
    to.extend_from_slice(bytes);
}

/// Where a row's JSON is.
#[derive(Clone, Copy, Debug)]
struct Place {
    /// The file's place in the list, or [`OWN`], or [`SIGNPOST`] with the signpost's number in `start`.
    file: u32,
    start: u32,
    len: u32,
}

/// The rows that no file has a line for: attachments, and signposts.
const OWN: u32 = u32::MAX;
const SIGNPOST: u32 = u32::MAX - 1;

#[derive(Clone, Copy, Debug)]
struct Row {
    t: u64,
    at: Place,
}

/// A client track's row, with the `end` row that closed it.
#[derive(Clone, Copy, Debug)]
struct ClientSpan {
    t: u64,
    at: Place,
    end: Option<Place>,
}

/// The bytes of a file that were fed so far.
#[derive(Debug, Default)]
struct Text {
    bytes: Vec<u8>,
    /// How many of them were read into rows, and up to where there is no line's end after that.
    read: usize,
    seen: usize,
    /// [`Kept::said`] of the lines that aren't read yet.
    said: Vec<(Place, Said)>,
}

/// One row, for showing it.
#[derive(Clone, Debug, PartialEq)]
pub struct Detail<'a> {
    pub t_ns: u64,
    /// Where it ends, when it lasts.
    pub end_ns: Option<u64>,
    /// What it is in a line, as the timeline says it; `None` for a lane whose rows have no such line.
    pub summary: Option<&'a str>,
    /// The row as its file has it, one JSON object. A client's span or call has in it what its `end` row
    /// said, and its secrets are masked as in the lane. Any text in it is the recording's: show it as text alone.
    pub json: Cow<'a, str>,
}

/// A log line, of which the timeline needs no more. One without a level is a line all the same.
#[derive(Deserialize)]
struct LogHead<'a> {
    t: i64,
    #[serde(borrow, default)]
    lvl: Option<Cow<'a, str>>,
}

/// A log line whose level isn't even text.
#[derive(Deserialize)]
struct LogTime {
    t: i64,
}

/// Where a row is in its lane of the timeline ([`Rows::spot`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    pub t: u64,
    /// `t` itself for an instant.
    pub end: u64,
    /// Which of the lane's `rows` it is drawn in, from the top.
    pub row: usize,
    pub rows: usize,
}

/// Reads a recording's tracks as their files come in.
#[derive(Debug)]
pub struct Loader {
    files: Vec<File>,
    texts: Vec<Text>,
    /// Which client spans and calls wait for their `end`, by track and `id`.
    open: HashMap<(usize, String), usize>,
    touches: touch::Touches,
    /// The metric of each perf row, in the order they came.
    metrics: Vec<u32>,
    metric_ids: HashMap<String, u32>,
    states: Vec<(device_state::Row, Place)>,
    /// All rows, those of no file too, and the bytes of the tracks and of the traces.
    count: usize,
    bytes: usize,
    trace_bytes: usize,
    /// What the traces may still have.
    events_left: usize,
    text_left: usize,
    origin_mono_ns: u64,
    out: Rows,
}

/// A recording's rows, by lane and time.
#[derive(Debug, Default)]
pub struct Rows {
    texts: Vec<Vec<u8>>,
    own: Vec<u8>,
    /// Each with its file's number.
    signposts: Vec<(usize, Signpost)>,
    /// Each file's [`File::problem`].
    problems: Vec<Option<Error>>,
    /// The perf rows of each metric.
    perf: HashMap<String, Vec<u32>>,
    tracks: [Vec<Row>; Track::ALL.len()],
    state: Vec<Row>,
    clients: Vec<Vec<ClientSpan>>,
    client_names: Vec<String>,
    end_ns: i64,
    /// What the timeline draws.
    pub data: Data,
    /// How the device was held.
    pub states: DeviceStates,
    /// The touches to draw over the picture.
    pub gestures: touch::Gestures,
}

fn ns(t: i64) -> u64 {
    t.max(0) as u64
}

impl Loader {
    /// The tracks of `m`, which is best read by [`untrusted::manifest`].
    pub fn new(m: &Manifest) -> Result<Loader> {
        let t = &m.tracks;
        let listed = (t.events.iter().map(|t| (&t.file, Kind::Events, Some(t.count))))
            .chain(t.device_state.iter().map(|t| (&t.file, Kind::State, Some(t.count))))
            .chain(t.network.iter().map(|t| (&t.file, Kind::Network, Some(t.count))))
            .chain(t.perf.iter().map(|t| (&t.file, Kind::Perf, None)))
            .chain(t.client.iter().enumerate().map(|(i, t)| (&t.file, Kind::Client(i), Some(t.count))))
            .chain(t.logs.iter().map(|t| (&t.file, Kind::Logs, Some(t.count))));
        let traces = m.attachments.iter().filter(|a| a.kind == "perfetto" && a.extra.get("source").is_some_and(|s| s == "signposts"));
        let mut files = Vec::new();
        for (path, kind, count) in listed.chain(traces.map(|a| (&a.path, Kind::Signposts, None))) {
            if files.len() >= MAX_FILES {
                return Err(Error::Limit(format!("the recording names more than {MAX_FILES} tracks")));
            }
            files.push(File { path: untrusted::path(path)?.to_owned(), count, skipped: 0, problem: None, kind });
        }
        let out = Rows { clients: vec![Vec::new(); t.client.len()], client_names: client::names(&t.client), ..Rows::default() };
        let mut loader = Loader {
            texts: files.iter().map(|_| Text::default()).collect(),
            files,
            open: HashMap::new(),
            touches: touch::Touches::default(),
            metrics: Vec::new(),
            metric_ids: HashMap::new(),
            states: Vec::new(),
            count: 0,
            bytes: 0,
            trace_bytes: 0,
            events_left: MAX_ROWS,
            text_left: MAX_TRACE_TEXT_BYTES,
            origin_mono_ns: m.clock.origin_mono_ns,
            out,
        };
        loader.out.data.set_clients(m);
        loader.out.data.clients.iter_mut().for_each(|lane| lane.partial = true);
        // The attachments are rows of the manifest itself.
        for a in &m.attachments {
            loader.out.data.push_attachment(a);
            loader.own(a.t0_ns, a)?;
        }
        Ok(loader)
    }

    /// The files to fetch. One that isn't there is left out: its lane is empty.
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// The next bytes of file `file` of [`Loader::files`].
    pub fn feed(&mut self, file: usize, bytes: &[u8]) -> Result<()> {
        let (Some(f), Some(text)) = (self.files.get_mut(file), self.texts.get_mut(file)) else { return Ok(()) };
        if f.kind == Kind::Signposts {
            if f.problem.is_some() {
                return Ok(());
            }
            // A piece that is refused doesn't count: it would cost the other traces their signposts too.
            let all = self.trace_bytes.saturating_add(bytes.len());
            if text.bytes.len().saturating_add(bytes.len()) > MAX_TRACE_BYTES || all > MAX_TRACES_BYTES {
                self.trace_bytes -= std::mem::take(&mut text.bytes).len();
                let (one, all) = (MAX_TRACE_BYTES >> 20, MAX_TRACES_BYTES >> 20);
                f.problem = Some(Error::Limit(format!("{} is larger than {one} MiB, or all signpost traces than {all} MiB", f.path)));
            } else {
                self.trace_bytes = all;
                append(&mut text.bytes, bytes);
            }
            return Ok(());
        }
        self.bytes = fits(f, text, self.bytes, bytes.len())?;
        append(&mut text.bytes, bytes);
        self.read(file, false)
    }

    /// What was kept of file `file` ([`Rows::into_kept`]) or came whole, before anything else of it: the bytes
    /// aren't copied. A trace's signposts are kept as they are.
    pub fn keep(&mut self, file: usize, kept: Kept) -> Result<()> {
        let (Some(f), Some(text)) = (self.files.get_mut(file), self.texts.get_mut(file)) else { return Ok(()) };
        if f.kind == Kind::Signposts {
            self.events_left = self.events_left.saturating_sub(kept.signposts.len());
            let text: usize = kept.signposts.iter().map(|s| s.name.len() + s.category.len()).sum();
            self.text_left = self.text_left.saturating_sub(text);
            let path = f.path.clone();
            self.files[file].problem = kept.problem.or(self.push_signposts(file, &path, kept.signposts).err());
            return Ok(());
        }
        if !text.bytes.is_empty() {
            return self.feed(file, &kept.bytes);
        }
        self.bytes = fits(f, text, self.bytes, kept.bytes.len())?;
        (text.bytes, text.said) = (kept.bytes, kept.said);
        self.read(file, false)
    }

    /// Forgets what came of trace `file` before its end.
    pub fn restart_trace(&mut self, file: usize) {
        if let Some(f) = self.files.get_mut(file).filter(|f| f.kind == Kind::Signposts) {
            f.problem = None;
            self.trace_bytes -= std::mem::take(&mut self.texts[file].bytes).len();
        }
    }

    /// How many bytes of file `file` are here: those of a trace are gone once it was read.
    pub fn file_len(&self, file: usize) -> usize {
        self.texts.get(file).map_or(0, |t| t.bytes.len())
    }

    /// How many rows there are so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// File `file` has come whole. A last line without its line break counts when it is a row.
    pub fn end(&mut self, file: usize) -> Result<()> {
        if let Some(Kind::Client(i)) = self.files.get(file).map(|f| f.kind)
            && let Some(lane) = self.out.data.clients.get_mut(i)
        {
            lane.partial = false;
        }
        self.end_kept(file)
    }

    /// [`Loader::end`] for what was kept of a file that hasn't come again: there may be more of it by now.
    pub fn end_kept(&mut self, file: usize) -> Result<()> {
        if self.files.get(file).is_some_and(|f| f.kind == Kind::Signposts) {
            let bytes = std::mem::take(&mut self.texts[file].bytes);
            if self.files[file].problem.is_none() {
                self.files[file].problem = self.read_trace(file, &self.files[file].path.clone(), &bytes).err();
            }
            return Ok(());
        }
        let read = self.read(file, true);
        if let Some(text) = self.texts.get_mut(file) {
            text.bytes.shrink_to_fit();
        }
        read
    }

    fn read(&mut self, file: usize, last: bool) -> Result<()> {
        let Some(kind) = self.files.get(file).map(|f| f.kind).filter(|k| *k != Kind::Signposts) else { return Ok(()) };
        let mut text = std::mem::take(&mut self.texts[file]);
        let mut done = Ok(());
        while done.is_ok() && text.read < text.bytes.len() {
            let from = text.seen.max(text.read);
            let end = match text.bytes[from..].iter().position(|&b| b == b'\n') {
                Some(n) => from + n,
                None if last => text.bytes.len(),
                None => {
                    text.seen = text.bytes.len();
                    break;
                }
            };
            let line = &text.bytes[text.read..end];
            if !line.trim_ascii().is_empty() {
                // A file has at most `MAX_TRACK_BYTES`, so both fit.
                let at = Place { file: file as u32, start: text.read as u32, len: line.len() as u32 };
                while text.said.last().is_some_and(|(of, _)| of.start < at.start) {
                    text.said.pop();
                }
                // A row that went on since is no row now: what it said isn't asked for.
                let said = text.said.pop_if(|(of, _)| of.start == at.start).map(|(_, said)| said);
                if line.len() <= MAX_LINE_BYTES && self.row(kind, line, at, said).is_some() {
                    done = self.counted();
                } else {
                    // One that is no row; an `end` of nothing is one.
                    if let Kind::Client(i) = kind
                        && (line.len() > MAX_LINE_BYTES || serde_json::from_slice::<ClientRow>(line).is_err())
                        && let Some(lane) = self.out.data.clients.get_mut(i)
                    {
                        lane.unread += 1;
                    }
                    self.files[file].skipped += 1;
                }
            }
            text.read = end + 1;
        }
        self.texts[file] = text;
        done
    }

    fn counted(&mut self) -> Result<()> {
        self.count += 1;
        if self.count > MAX_ROWS {
            return Err(Error::Limit(format!("the recording has more than {MAX_ROWS} rows")));
        }
        Ok(())
    }

    /// Puts one line into its lane; `None` when it isn't a row. `said` is what a client's says, when that is known.
    fn row(&mut self, kind: Kind, line: &[u8], at: Place, said: Option<Said>) -> Option<()> {
        let out = &mut self.out;
        let (track, t) = match kind {
            Kind::Events => {
                let e: Event = serde_json::from_slice(line).ok()?;
                let track = match e.track.as_str() {
                    "input" => Track::Input,
                    "device" => Track::Device,
                    "app" => Track::App,
                    "marker" => Track::Markers,
                    _ => return None,
                };
                out.data.push_event(&e);
                let t = e.t;
                self.touches.push(&e);
                (track, t)
            }
            Kind::Logs => {
                let (t, lvl) = match serde_json::from_slice::<LogHead<'_>>(line) {
                    Ok(l) => (l.t, l.lvl),
                    Err(_) => (serde_json::from_slice::<LogTime>(line).ok()?.t, None),
                };
                out.data.push_log(t, &lvl.unwrap_or_default());
                (Track::Logs, t)
            }
            Kind::Network => {
                let f: Flow = serde_json::from_slice(line).ok()?;
                out.data.push_flow(&f);
                (Track::Network, f.t)
            }
            Kind::Perf => {
                let s: Sample = serde_json::from_slice(line).ok()?;
                out.data.push_sample(&s);
                let next = self.metric_ids.len() as u32;
                self.metrics.push(*self.metric_ids.entry(s.m).or_insert(next));
                (Track::Perf, s.t)
            }
            Kind::State => {
                self.states.push((serde_json::from_slice(line).ok()?, at));
                return Some(());
            }
            Kind::Client(i) => {
                let r: ClientRow = serde_json::from_slice(line).ok()?;
                let lane = out.clients.get_mut(i)?;
                // The timeline's lane joins them the same way, in the same order.
                out.data.push_said(i, &r, said);
                // As `client::join` pairs them; it joins the two when the row is shown.
                if r.kind == "end" {
                    let started = r.id.and_then(|id| self.open.remove(&(i, id))).and_then(|n| lane.get_mut(n));
                    started?.end = Some(at);
                    return Some(());
                }
                if let (true, Some(id)) = (r.open, r.id) {
                    self.open.insert((i, id), lane.len());
                }
                lane.push(ClientSpan { t: ns(r.at.unwrap_or(r.t)), at, end: None });
                return Some(());
            }
            Kind::Signposts => return None,
        };
        out.tracks[track.index()].push(Row { t: ns(t), at });
        Some(())
    }

    /// Adds an attachment's row, which no file has a line for.
    fn own(&mut self, t: u64, row: &Attachment) -> Result<()> {
        self.counted()?;
        let start = self.out.own.len();
        serde_json::to_writer(&mut self.out.own, row).map_err(|e| Error::Format(e.to_string()))?;
        // They come from a manifest, which is far smaller than what 32 bits count.
        let at = Place { file: OWN, start: start as u32, len: (self.out.own.len() - start) as u32 };
        self.out.tracks[Track::Attachments.index()].push(Row { t, at });
        Ok(())
    }

    /// The signposts of one trace: all of them, or none and why. Those from before the recording are left out,
    /// as in the desktop.
    fn read_trace(&mut self, file: usize, path: &str, bytes: &[u8]) -> Result<()> {
        // Its names, tracks and clocks are kept while it is read, as many as there are events for them.
        let limits =
            perfetto::Limits { events: self.events_left, text: self.text_left, name: MAX_TRACE_NAME_BYTES, entries: self.events_left };
        let events = perfetto::track_events(bytes, &limits).map_err(|e| match e {
            perfetto::Refused::NotATrace => Error::Format(format!("{path}: {e}")),
            perfetto::Refused::TooLarge(_) => Error::Limit(format!("{path}: {e}")),
        })?;
        self.events_left -= events.len();
        self.text_left -= events.iter().map(|e| e.name.len() + e.categories.first().map_or(0, |c| c.len())).sum::<usize>();
        let mut signposts = signposts_of(&events, self.origin_mono_ns);
        signposts.retain(|s| s.t >= 0);
        self.push_signposts(file, path, signposts)
    }

    fn push_signposts(&mut self, file: usize, path: &str, signposts: Vec<Signpost>) -> Result<()> {
        if self.count + signposts.len() > MAX_ROWS {
            return Err(Error::Limit(format!("{path}: the recording has more than {MAX_ROWS} rows with its signposts")));
        }
        self.count += signposts.len();
        for s in signposts {
            self.out.data.push_signpost(&s);
            let at = Place { file: SIGNPOST, start: self.out.signposts.len() as u32, len: 0 };
            self.out.tracks[Track::Signposts.index()].push(Row { t: ns(s.t), at });
            self.out.signposts.push((file, s));
        }
        Ok(())
    }

    /// The rows of what was fed.
    pub fn finish(self) -> Rows {
        let Loader { files, texts, touches, metrics, metric_ids, mut states, mut out, .. } = self;
        let mut perf: Vec<(u64, u32)> = out.tracks[Track::Perf.index()].iter().map(|r| r.t).zip(metrics).collect();
        sort_by_key(&mut perf, |(t, _)| (*t, 0));
        let mut by_id = vec![Vec::new(); metric_ids.len()];
        for (row, (_, id)) in perf.into_iter().enumerate() {
            by_id[id as usize].push(row as u32);
        }
        out.perf = metric_ids.into_iter().map(|(name, id)| (name, std::mem::take(&mut by_id[id as usize]))).collect();
        sort_by_key(&mut states, |(row, _)| (signed(row.t), 0));
        out.state = states.iter().map(|(row, at)| Row { t: ns(row.t), at: *at }).collect();
        out.states = DeviceStates::new(states.into_iter().map(|(row, _)| row).collect());
        // What the device-state track adds to the device lane, each beside the row that says it.
        let events = out.data.device.len();
        out.data.push_device_states(&out.states);
        for item in &out.data.device.items[events..] {
            let row = |t: u64| out.state.partition_point(|r| r.t <= t).checked_sub(1);
            let unknown = |i: &usize| out.states.rows().get(*i).is_some_and(|r| r.state.unknown);
            let from = row(item.t).filter(unknown).or_else(|| row(item.end));
            if let Some(from) = from.and_then(|i| out.state.get(i)) {
                out.tracks[Track::Device.index()].push(Row { t: item.t, at: from.at });
            }
        }
        out.data.finish();
        out.end_ns = i64::try_from(out.data.end_ns()).unwrap_or(i64::MAX);
        // Stable, as the lanes' own sort: a lane's items and its rows keep the same numbers.
        out.tracks.iter_mut().for_each(|lane| sort_by_key(lane, |r| (r.t, 0)));
        out.clients.iter_mut().for_each(|lane| sort_by_key(lane, |r| (r.t, 0)));
        out.gestures = touches.finish();
        out.texts = texts.into_iter().map(|t| t.bytes).collect();
        out.problems = files.into_iter().map(|f| f.problem).collect();
        out
    }
}

/// How many bytes the tracks have with `more` for `file`, when that is allowed.
fn fits(file: &File, text: &Text, all: usize, more: usize) -> Result<usize> {
    if text.bytes.len().saturating_add(more) > MAX_TRACK_BYTES {
        return Err(Error::Limit(format!("{} is larger than {} MiB", file.path, MAX_TRACK_BYTES >> 20)));
    }
    Some(all.saturating_add(more))
        .filter(|all| *all <= MAX_TRACKS_BYTES)
        .ok_or_else(|| Error::Limit(format!("the tracks come to more than {} MiB", MAX_TRACKS_BYTES >> 20)))
}

impl Rows {
    /// How many bytes of file `file` of [`Loader::files`] are kept: none of a signpost trace.
    pub fn file_len(&self, file: usize) -> usize {
        self.texts.get(file).map_or(0, Vec::len)
    }

    /// What is kept of the files, by their number: a recording that has grown is read again from this and what
    /// came after it.
    pub fn into_kept(self) -> Vec<Kept> {
        let Rows { texts, problems, signposts, clients, data, .. } = self;
        let mut kept: Vec<Kept> =
            texts.into_iter().zip(problems).map(|(bytes, problem)| Kept { bytes, problem, ..Kept::default() }).collect();
        // A lane's rows and the spans here have the same numbers.
        for ((own, end), span) in data.clients.into_iter().zip(clients).flat_map(|(lane, spans)| lane.into_said().zip(spans)) {
            let said = &mut kept[span.at.file as usize].said;
            said.push((span.at, own));
            if let (Some(text), Some(at)) = (end, span.end) {
                said.push((at, Said { text, id: None }));
            }
        }
        kept.iter_mut().for_each(|k| sort_by_key(&mut k.said, |(at, _)| (u64::from(u32::MAX - at.start), 0)));
        for (file, s) in signposts {
            kept[file].signposts.push(s);
        }
        kept
    }

    /// Where the timeline draws a row, or where it would be: that of a metric without a line of its own has the whole
    /// lane. `None` when there is no such row.
    pub fn spot(&self, track: Track, row: usize) -> Option<Spot> {
        let t = self.time(Lane::Track(track), row)?;
        let mut spot = Spot { t, end: t, row: 0, rows: 1 };
        if let Some(item) = self.data.items(track).and_then(|i| i.items.get(row)) {
            spot.end = item.end;
        }
        if let Some(rows) = self.data.rows(track) {
            (spot.row, spot.rows) = (rows.get(row).copied().map_or(0, usize::from), FLOW_ROWS);
        }
        if let Some(lane) = self.data.client(track) {
            (spot.row, spot.rows) = (lane.row(row).into(), lane.row_count().into());
        }
        match track {
            Track::Attachments => spot.end = self.data.attachments.get(row).map_or(t, |a| a.end),
            Track::Perf => {
                let of = |m: &&str| self.perf.get(*m).is_some_and(|rows| rows.binary_search(&(row as u32)).is_ok());
                if let Some(metric) = PERF_METRICS.iter().position(of) {
                    (spot.row, spot.rows) = (metric, PERF_METRICS.len());
                }
            }
            _ => {}
        }
        Some(spot)
    }

    /// Every lane that can have rows, in the timeline's order, then the state's and the clients'.
    pub fn lanes(&self) -> impl Iterator<Item = Lane> {
        let tracks = Track::ALL.into_iter().filter(|t| *t != Track::Video).map(Lane::Track);
        tracks.chain([Lane::State]).chain((0..self.clients.len()).map(Lane::Client))
    }

    /// The lane's name for a program: the track's, `state`, or `client:<name>`.
    pub fn name(&self, lane: Lane) -> String {
        match lane.plain() {
            Lane::Track(t) => t.name().to_owned(),
            Lane::State => "state".to_owned(),
            Lane::Client(i) => format!("client:{}", self.client_names.get(i).map_or("", String::as_str)),
        }
    }

    /// The lane of a [`Rows::name`].
    pub fn lane(&self, name: &str) -> Option<Lane> {
        match name.strip_prefix("client:") {
            Some(client) => self.client_names.iter().position(|n| n == client).map(Lane::Client),
            None if name == "state" => Some(Lane::State),
            None => Track::parse(name).map(Lane::Track),
        }
    }

    /// The times of a lane's rows, ascending: what [`crate::timeline::Cursor`] steps through.
    pub fn times(&self, lane: Lane) -> Vec<u64> {
        match lane.plain() {
            Lane::Track(t) => self.track(t).iter().map(|r| r.t).collect(),
            Lane::State => self.state.iter().map(|r| r.t).collect(),
            Lane::Client(i) => self.clients.get(i).into_iter().flatten().map(|r| r.t).collect(),
        }
    }

    pub fn count(&self, lane: Lane) -> usize {
        match lane.plain() {
            Lane::Track(t) => self.track(t).len(),
            Lane::State => self.state.len(),
            Lane::Client(i) => self.clients.get(i).map_or(0, Vec::len),
        }
    }

    pub fn time(&self, lane: Lane, row: usize) -> Option<u64> {
        match lane.plain() {
            Lane::Track(t) => self.track(t).get(row).map(|r| r.t),
            Lane::State => self.state.get(row).map(|r| r.t),
            Lane::Client(i) => self.clients.get(i)?.get(row).map(|r| r.t),
        }
    }

    /// The last row at or before `t_ns`.
    pub fn row_at(&self, lane: Lane, t_ns: u64) -> Option<usize> {
        let upto = match lane.plain() {
            Lane::Track(t) => self.track(t).partition_point(|r| r.t <= t_ns),
            Lane::State => self.state.partition_point(|r| r.t <= t_ns),
            Lane::Client(i) => self.clients.get(i)?.partition_point(|r| r.t <= t_ns),
        };
        upto.checked_sub(1)
    }

    /// The row nearest to `t_ns`, the earlier of two: for a lane that draws counts, not rows.
    pub fn nearest(&self, lane: Lane, t_ns: u64) -> Option<usize> {
        let before = self.row_at(lane, t_ns);
        let after = before.map_or(0, |i| i + 1);
        let far = |i: usize| Some((self.time(lane, i)?.abs_diff(t_ns), i));
        [before.and_then(far), far(after)].into_iter().flatten().min().map(|(_, i)| i)
    }

    /// The perf lane's row nearest to `t_ns` with a sample of `metric`, the earlier of two: the lane draws a line
    /// for each metric.
    pub fn nearest_sample(&self, metric: &str, t_ns: u64) -> Option<usize> {
        let rows = self.perf.get(metric)?;
        let far = |i: usize| Some((self.time(Lane::Track(Track::Perf), *rows.get(i)? as usize)?.abs_diff(t_ns), i));
        let after = rows.partition_point(|&r| self.time(Lane::Track(Track::Perf), r as usize).is_some_and(|t| t <= t_ns));
        let (_, i) = [after.checked_sub(1).and_then(far), far(after)].into_iter().flatten().min()?;
        rows.get(i).map(|&r| r as usize)
    }

    /// Everything about one row.
    pub fn detail(&self, lane: Lane, row: usize) -> Option<Detail<'_>> {
        let (t, at) = match lane.plain() {
            Lane::Track(track) => self.track(track).get(row).map(|r| (r.t, r.at))?,
            Lane::State => self.state.get(row).map(|r| (r.t, r.at))?,
            Lane::Client(i) => {
                let said = self.data.clients.get(i).and_then(|c| c.items.items.get(row));
                return self.client(self.clients.get(i)?.get(row)?, said.map(|item| item.text.as_str()));
            }
        };
        let json = match at.file {
            SIGNPOST => serde_json::to_string(&self.signposts.get(at.start as usize)?.1).ok()?.into(),
            _ => String::from_utf8_lossy(self.bytes(at)?),
        };
        let mut detail = Detail { t_ns: t, end_ns: None, summary: None, json };
        if let Lane::Track(track) = lane {
            if let Some(item) = self.data.items(track).and_then(|items| items.items.get(row)) {
                detail.end_ns = (item.end > item.t).then_some(item.end);
                detail.summary = Some(&item.text);
            } else if track == Track::Attachments
                && let Some(a) = self.data.attachments.get(row)
            {
                detail.end_ns = (a.end > a.t).then_some(a.end);
                detail.summary = Some(&a.name);
            }
        }
        Some(detail)
    }

    fn track(&self, track: Track) -> &[Row] {
        self.tracks.get(track.index()).map_or(&[], Vec::as_slice)
    }

    fn client<'a>(&'a self, span: &ClientSpan, summary: Option<&'a str>) -> Option<Detail<'a>> {
        let read = |at: Place| serde_json::from_slice::<ClientRow>(self.bytes(at)?).ok();
        let rows = [Some(span.at), span.end].into_iter().flatten().filter_map(read);
        let joined = client::join(rows, self.end_ns).into_iter().next()?;
        let json = shown(&joined.row)?;
        // At most the recording's end, as in the lane: one that was closed after it has its length in the row.
        let end = joined.end.map(|end| ns(end.min(self.end_ns.max(joined.t))));
        Some(Detail { t_ns: ns(joined.t), end_ns: end, summary, json: json.into() })
    }

    fn bytes(&self, at: Place) -> Option<&[u8]> {
        let bytes = if at.file == OWN { &self.own } else { self.texts.get(at.file as usize)? };
        bytes.get(at.start as usize..)?.get(..at.len as usize)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::{Value, json};

    use super::*;
    use crate::recording::{Attachment, ClientTrack, Clock, Device, DeviceStateTrack, EventsTrack, Origin};

    /// The rows of a recording with these files.
    fn load(files: &[(Kind, &str)]) -> (Rows, Vec<File>) {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.span.t1_ns = 1_000;
        for (kind, _) in files {
            match kind {
                Kind::Events => m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), ..Default::default() }),
                Kind::State => m.tracks.device_state = Some(DeviceStateTrack { file: "device_state.jsonl".into(), ..Default::default() }),
                Kind::Client(i) => {
                    m.tracks.client.push(ClientTrack { name: format!("c{i}"), file: format!("client/c{i}.jsonl"), ..Default::default() })
                }
                other => panic!("{other:?}"),
            }
        }
        let mut l = Loader::new(&m).unwrap();
        for i in 0..l.files().len() {
            let text = files.iter().find(|(kind, _)| *kind == l.files()[i].kind).unwrap().1;
            l.feed(i, text.as_bytes()).unwrap();
            l.end(i).unwrap();
        }
        let files = l.files().to_vec();
        (l.finish(), files)
    }

    #[test]
    fn a_change_of_the_devices_state_is_a_row_of_the_device_lane_beside_its_calls() {
        let events = r#"{"t":300,"track":"device","type":"rotate","src":"api"}
{"t":100,"track":"device","type":"fold","src":"api"}
{"t":150,"track":"weather","type":"rain","src":"api"}"#;
        let state = r#"{"t":0,"angle":0.0,"display":"outer"}
{"t":200,"angle":0.0,"display":"outer","moving":true}
{"t":400,"angle":180.0,"display":"inner"}
{"t":500,"unknown":true}
{"t":600,"angle":180.0,"display":"inner"}"#;
        let (rows, files) = load(&[(Kind::Events, events), (Kind::State, state)]);
        assert_eq!(files.iter().map(|f| f.skipped).collect::<Vec<_>>(), [1, 0]);
        let lane = Lane::Track(Track::Device);
        let items = &rows.data.device.items;
        assert_eq!(items.len(), rows.count(lane));
        let said: Vec<_> = (0..rows.count(lane))
            .map(|i| {
                let d = rows.detail(lane, i).unwrap();
                assert_eq!((d.t_ns, d.summary), (items[i].t, Some(items[i].text.as_str())));
                let v: Value = serde_json::from_str(&d.json).unwrap();
                (d.t_ns, d.summary.unwrap().split(' ').next().unwrap(), v["t"].as_u64().unwrap())
            })
            .collect();
        // The movement is shown by the row it ended with, a stretch that wasn't read by the one that says so.
        assert_eq!(said, [(100, "fold", 100), (200, "hinge", 400), (300, "rotate", 300), (400, "inner", 400), (500, "device", 500)]);
        assert_eq!((rows.count(Lane::State), rows.time(Lane::State, 3)), (5, Some(500)));
        assert_eq!(rows.states.at(300).unwrap().state.angle, Some(90.0));
    }

    #[test]
    fn a_clients_span_is_shown_with_what_its_end_said() {
        let a = r#"{"t":10,"kind":"call","id":"1","open":true,"title":"tap","args":{"x":1}}
{"t":20,"kind":"point","title":"seen"}
{"t":30,"kind":"end","id":"1","ok":true,"result":"done"}
{"t":40,"kind":"span","id":"1","open":true,"title":"again"}
{"t":45,"kind":"end","id":"none"}"#;
        let b = r#"{"t":50,"at":5,"kind":"text","role":"user","body":"late"}
{"t":50,"kind":"end","id":"1"}"#;
        let (rows, files) = load(&[(Kind::Client(0), a), (Kind::Client(1), b)]);
        assert_eq!(files.iter().map(|f| f.skipped).collect::<Vec<_>>(), [1, 1], "an end of nothing");
        let first = rows.lane("client:c0").unwrap();
        assert_eq!((rows.name(first), rows.times(first)), ("client:c0".into(), vec![10, 20, 40]));
        let call = rows.detail(first, 0).unwrap();
        let v: Value = serde_json::from_str(&call.json).unwrap();
        assert_eq!((call.t_ns, call.end_ns), (10, Some(30)));
        assert_eq!((&v["result"], &v["ok"], &v["args"], v.get("open")), (&json!("done"), &json!(true), &json!({"x": 1}), None));
        assert_eq!(call.summary, Some("tap"));
        assert_eq!(rows.detail(first, 2).unwrap().end_ns, Some(1_000), "never closed: to the recording's end");
        let second = rows.lane("client:c1").unwrap();
        assert_eq!((rows.time(second, 0), rows.detail(second, 0).unwrap().t_ns), (Some(5), 5), "the client's own time");
        assert_eq!((rows.lane("client:c2"), rows.lane("nothing")), (None, None));
        assert!(rows.lanes().all(|l| rows.lane(&rows.name(l)) == Some(l)));
        // The timeline's lane is the same one.
        let same = Lane::Track(Track::Client(0));
        assert_eq!((rows.name(same), rows.times(same), rows.count(same)), ("client:c0".into(), vec![10, 20, 40], 3));
        assert_eq!((rows.detail(same, 0), rows.time(same, 2)), (rows.detail(first, 0), Some(40)));
        assert_eq!((rows.row_at(same, 25), rows.nearest(same, 35)), (Some(1), Some(2)));
        assert_eq!(rows.data.lane_name(Track::Client(1)), rows.name(second));
        let ends: Vec<_> = rows.data.clients[0].items.items.iter().map(|i| i.end).collect();
        assert_eq!((ends, &rows.data.clients[0].note), (vec![30, 20, 1_000], &None), "an end of nothing isn't damage");
    }

    #[test]
    fn a_clients_row_is_redacted_like_its_lane() {
        let track = r#"{"t":1,"kind":"call","title":"get","args":{"api_key":"hunter2","url":"https://h.test"},"error":"token=hunter2"}
{"t":2,"kind":"text","role":"password","body":"hunter2"}
{"t":3,"kind":"text","role":"user","body":"pass\u0000word=hunter2"}
{"t":4,"kind":"text","role":"user","body":"two\nlines"}"#;
        let (rows, _) = load(&[(Kind::Client(0), track)]);
        let row = |i| rows.detail(Lane::Client(0), i).unwrap().json.into_owned();
        for i in 0..3 {
            assert!(!row(i).contains("hunter2") && row(i).contains("[redacted]"), "{}", row(i));
        }
        assert!(row(0).contains(r#""url":"https://h.test""#));
        assert_eq!(row(3), r#"{"body":"two\nlines","kind":"text","role":"user","t":4}"#);
    }

    #[test]
    fn a_clients_lane_says_which_of_its_lines_cant_be_read() {
        let long = format!("{{\"t\":30,\"kind\":\"text\",\"body\":\"{}\"}}", "x".repeat(MAX_LINE_BYTES));
        let torn = format!("{{\"t\":10,\"kind\":\"point\",\"title\":\"a\"}}\nnot a row\n{long}\n{{\"t\":40,\"ki");
        let (rows, files) = load(&[(Kind::Client(0), &torn), (Kind::Client(1), "{\"t\":5,\"kind\":\"point\"}\n")]);
        assert_eq!(files[0].skipped, 3);
        let notes: Vec<_> = rows.data.clients.iter().map(|c| c.note.as_deref()).collect();
        assert_eq!(notes, [Some("Can't read 3 of this track's 4 rows"), None]);
        assert_eq!(rows.count(Lane::Client(0)), 1);
    }

    #[test]
    fn a_clients_lane_is_filled_once_from_what_was_kept_and_what_came_after() {
        let text = concat!(
            "{\"t\":10,\"kind\":\"span\",\"id\":\"a\",\"open\":true,\"title\":\"run\"}\nnot a row\n",
            "{\"t\":20,\"kind\":\"call\",\"d\":5,\"title\":\"tap\"}\n{\"t\":22,\"kind\":\"text\",\"body\":\"hello\"}\n",
            "{\"t\":50,\"kind\":\"end\",\"id\":\"a\",\"ok\":false,\"error\":\"no\"}\n{\"t\":60,\"kind\":\"point\",\"title\":\"last\"}\n"
        );
        let (whole, _) = load(&[(Kind::Client(0), text)]);
        let lane = |rows: &Rows| format!("{:?}", rows.data.clients);
        assert_eq!(whole.data.clients[0].note.as_deref(), Some("Can't read 1 of this track's 6 rows"));
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.span.t1_ns = 1_000;
        m.tracks.client = vec![ClientTrack { name: "c0".into(), file: "client/c0.jsonl".into(), ..Default::default() }];
        // Wherever the first part ends, in a line too, and however often it is read again.
        for cut in 0..=text.len() {
            let mut kept = Kept::default();
            for part in [&text[..cut], "", &text[cut..], ""] {
                let mut l = Loader::new(&m).unwrap();
                l.keep(0, kept).unwrap();
                l.feed(0, part.as_bytes()).unwrap();
                l.end(0).unwrap();
                let rows = l.finish();
                if rows.file_len(0) == text.len() {
                    assert_eq!(lane(&rows), lane(&whole), "{cut}");
                }
                kept = rows.into_kept().remove(0);
            }
        }
        // The part of the lane each is drawn in: the marks above, a call under the span that it is in.
        let spots = [0, 1, 2].map(|row| whole.spot(Track::Client(0), row).map(|s| (s.t, s.end, s.row, s.rows)).unwrap());
        assert_eq!(spots, [(10, 50, 1, 4), (20, 25, 2, 4), (22, 22, 0, 4)]);
        assert_eq!(whole.spot(Track::Client(0), 9), None);
    }

    /// A track that comes whole again costs the redaction of its new lines, and says what it does when it is read for the
    /// first time.
    #[test]
    fn what_the_lines_of_a_client_say_is_redacted_once() {
        use crate::timeline::client::tests::SAID;
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.span.t1_ns = 1_000;
        m.tracks.client = vec![ClientTrack { name: "c0".into(), file: "client/c0.jsonl".into(), ..Default::default() }];
        let read = |kept: Kept| {
            let before = SAID.get();
            let mut l = Loader::new(&m).unwrap();
            l.keep(0, kept).unwrap();
            l.end(0).unwrap();
            (l.finish(), SAID.get() - before)
        };
        let shown = |rows: &Rows| format!("{:?} {:?}", rows.data.clients, rows.clients);
        let lines = [
            r#"{"t":50,"kind":"span","id":"token=abc","open":true,"title":"password=hunter2"}"#,
            r#"{"t":20,"kind":"call","d":5,"title":"tap","ok":false,"error":"no"}"#,
            "not a row",
            r#"{"t":10,"kind":"text","role":"user","body":"hello"}"#,
            r#"{"t":60,"kind":"end","id":"token=abc","error":"late"}"#,
            r#"{"t":70,"kind":"point","title":"last"}"#,
        ];
        let file = |lines: &[&str]| lines.iter().flat_map(|l| [l.as_bytes(), b"\n"]).flatten().copied().collect::<Vec<u8>>();
        let (whole, said) = read(file(&lines).into());
        assert_eq!(said, 5);
        // As it is, in the order of the file again although the lane's is another, and with more rows than before.
        assert_eq!(read(read(file(&lines).into()).0.into_kept().remove(0)).1, 0);
        for n in 0..=lines.len() {
            let (rows, first) = read(file(&lines[..n]).into());
            let (rows, more) = read(rows.into_kept().remove(0).anew(file(&lines)));
            assert_eq!((first + more, shown(&rows)), (5, shown(&whole)), "{n}");
            // And once more, from what was kept of both.
            let (rows, none) = read(rows.into_kept().remove(0).anew(file(&lines)));
            assert_eq!((none, shown(&rows)), (0, shown(&whole)), "{n}");
        }
        // Another file: nothing of the old one is said of it, wherever the two part.
        let old = file(&lines);
        for at in 0..old.len() {
            let mut new = old.clone();
            new[at] = if new[at] == b'1' { b'2' } else { b'1' };
            for new in [new, old[..at].to_vec(), [&old[..at], b" \n".as_slice(), &old[at..]].concat()] {
                let (rows, _) = read(read(old.clone().into()).0.into_kept().remove(0).anew(new.clone()));
                assert_eq!(shown(&rows), shown(&read(new.into()).0), "{at}");
            }
        }
    }

    #[test]
    fn rows_are_missing_only_from_a_track_that_has_come_whole() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.client = vec![ClientTrack { name: "c0".into(), file: "client/c0.jsonl".into(), count: 3, ..Default::default() }];
        let note = |fed: &[u8], end: fn(&mut Loader)| {
            let mut l = Loader::new(&m).unwrap();
            l.feed(0, fed).unwrap();
            end(&mut l);
            l.finish().data.clients.remove(0).note
        };
        let row = b"{\"t\":1,\"kind\":\"point\"}\n";
        assert_eq!((note(b"", |_| ()), note(row, |_| ())), (None, None));
        assert_eq!(note(row, |l| l.end_kept(0).unwrap()), None, "there may be more by now");
        assert_eq!(note(row, |l| l.end(0).unwrap()).as_deref(), Some("Can't read 2 of this track's 3 rows"));
        let torn = [row.as_slice(), b"no row\n"].concat();
        assert_eq!(note(&torn, |_| ()).as_deref(), Some("Can't read 1 of this track's 2 rows"));
    }

    #[test]
    fn what_was_kept_is_read_again_without_a_copy_and_bytes_grow_by_a_quarter() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), ..Default::default() });
        let row = b"{\"t\":5,\"track\":\"app\",\"type\":\"launch\",\"src\":\"api\"}\n";
        let mut l = Loader::new(&m).unwrap();
        l.feed(0, &row[..20]).unwrap();
        l.feed(0, &row[20..]).unwrap();
        l.end(0).unwrap();
        let mut kept = l.finish().into_kept();
        let at = kept[0].bytes.as_ptr();
        let mut l = Loader::new(&m).unwrap();
        l.keep(0, std::mem::take(&mut kept[0])).unwrap();
        assert_eq!((l.texts[0].bytes.as_ptr(), l.file_len(0), l.count()), (at, row.len(), 1));
        l.feed(0, row).unwrap();
        assert_eq!(l.finish().count(Lane::Track(Track::App)), 2);

        let mut bytes = Vec::new();
        for _ in 0..1_000 {
            append(&mut bytes, &[0; 100]);
            assert!(bytes.capacity() <= bytes.len() + bytes.len() / 4 + 100, "{}", bytes.capacity());
        }
        assert_eq!(bytes.len(), 100_000);
    }

    #[test]
    fn the_row_at_a_time_and_the_nearest_one() {
        let state: String = [10, 20, 20, 40].iter().map(|t| format!("{{\"t\":{t}}}\n")).collect();
        let (rows, _) = load(&[(Kind::State, &state)]);
        let at = |t| (rows.row_at(Lane::State, t), rows.nearest(Lane::State, t));
        assert_eq!([at(0), at(10), at(20), at(30), at(31), at(99)].map(|a| a.0), [None, Some(0), Some(2), Some(2), Some(2), Some(3)]);
        assert_eq!([at(0), at(10), at(20), at(30), at(31), at(99)].map(|a| a.1), [Some(0), Some(0), Some(2), Some(2), Some(3), Some(3)]);
        let empty = Rows::default();
        assert_eq!((empty.nearest(Lane::State, 5), empty.nearest(Lane::Client(3), 5), empty.detail(Lane::State, 0)), (None, None, None));
    }

    /// A protobuf field: a number, and bytes.
    fn int(field: u8, v: u32) -> Vec<u8> {
        let mut out = vec![field << 3];
        push_varint(&mut out, v as usize);
        out
    }

    fn sub(field: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![field << 3 | 2];
        push_varint(&mut out, body.len());
        [out, body.to_vec()].concat()
    }

    fn push_varint(out: &mut Vec<u8>, mut v: usize) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    /// A trace of instants named `name`, which it has once.
    fn trace(name: &[u8], times: &[u32]) -> Vec<u8> {
        let interned = sub(12, &sub(2, &[int(1, 7), sub(2, name)].concat()));
        let events = times.iter().map(|&t| sub(1, &[int(8, t), int(10, 1), sub(11, &[int(9, 3), int(10, 7)].concat())].concat()));
        [vec![sub(1, &[int(10, 1), interned].concat())], events.collect()].concat().concat()
    }

    /// A recording with these traces, and a state row.
    fn traced(traces: &[Vec<u8>], origin_mono_ns: u64) -> (Rows, Vec<File>) {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", origin_mono_ns, 0));
        m.tracks.device_state = Some(DeviceStateTrack { file: "device_state.jsonl".into(), ..Default::default() });
        let source: crate::recording::Extra = [("source".to_owned(), json!("signposts"))].into();
        let attached =
            |_| Attachment { path: "attachments/s".into(), kind: "perfetto".into(), extra: source.clone(), ..Default::default() };
        m.attachments = traces.iter().map(attached).collect();
        let mut l = Loader::new(&m).unwrap();
        l.feed(0, b"{\"t\":1}\n").unwrap();
        for (i, bytes) in traces.iter().enumerate() {
            l.feed(i + 1, bytes).unwrap();
            l.end(i + 1).unwrap();
        }
        let files = l.files().to_vec();
        (l.finish(), files)
    }

    const SIGNPOSTS: Lane = Lane::Track(Track::Signposts);

    fn problems(files: &[File]) -> Vec<Option<&str>> {
        files[1..].iter().map(|f| f.problem.as_ref().map(Error::kind)).collect()
    }

    /// As the desktop: the track the timeline reads starts with the recording.
    #[test]
    fn signposts_from_before_the_recording_are_left_out() {
        let (rows, files) = traced(&[trace(b"draw", &[5, 90, 100, 150])], 100);
        assert_eq!((rows.times(SIGNPOSTS), problems(&files)), (vec![0, 50], vec![None]));
        assert_eq!(rows.data.signposts.len(), 2);
        let v: Value = serde_json::from_str(&rows.detail(SIGNPOSTS, 1).unwrap().json).unwrap();
        assert_eq!((&v["t"], &v["name"]), (&json!(50), &json!("draw")));
    }

    #[test]
    fn a_trace_that_is_damaged_or_too_large_costs_its_own_signposts() {
        let empty_events = sub(1, &[int(8, 1), [0x5a, 0].repeat(MAX_ROWS + 1)].concat());
        let long_name = trace(&vec![1; MAX_TRACE_NAME_BYTES + 1], &[1; 63]);
        let start = std::time::Instant::now();
        let (rows, files) = traced(&[b"no trace".to_vec(), empty_events, long_name, trace(b"draw", &[7])], 0);
        assert_eq!(problems(&files), [Some("format"), Some("limit"), Some("limit"), None]);
        assert_eq!((rows.times(SIGNPOSTS), rows.count(Lane::State)), (vec![7], 1));
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }

    /// Ten attachments may name one trace, and it may have one long name for all its events.
    #[test]
    fn the_text_of_all_traces_is_limited_together() {
        let half = trace(&vec![1; MAX_TRACE_NAME_BYTES], &vec![1; MAX_TRACE_TEXT_BYTES / MAX_TRACE_NAME_BYTES / 2]);
        let (rows, files) = traced(&vec![half; 10], 0);
        assert_eq!(problems(&files)[..3], [None, None, Some("limit")]);
        assert_eq!(rows.count(SIGNPOSTS), MAX_TRACE_TEXT_BYTES / MAX_TRACE_NAME_BYTES);
        let kept: usize = rows.signposts.iter().map(|(_, s)| s.name.len()).sum();
        assert!(kept <= MAX_TRACE_TEXT_BYTES && rows.own.len() < 10_000, "no copy of the text as JSON: {kept}, {}", rows.own.len());
    }

    #[test]
    fn a_log_line_without_a_level_is_a_line() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.logs.push(crate::recording::LogTrack { file: "logs/x.jsonl".into(), ..Default::default() });
        let mut l = Loader::new(&m).unwrap();
        l.feed(0, b"{\"t\":1,\"msg\":\"a\"}\n{\"t\":2,\"lvl\":null}\n{\"t\":3,\"lvl\":4}\n{\"t\":4,\"lvl\":\"E\"}\n{\"lvl\":\"E\"}\n")
            .unwrap();
        assert_eq!(l.files()[0].skipped, 1, "one without a time");
        let rows = l.finish();
        assert_eq!((rows.data.logs, rows.data.log_errors), (vec![1, 2, 3, 4], vec![4]));
    }

    #[test]
    fn a_metrics_nearest_sample_is_its_own() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.perf = Some(crate::recording::PerfTrack { file: "perf.jsonl".into(), ..Default::default() });
        let mut l = Loader::new(&m).unwrap();
        for (t, metric) in [(30, "cpu"), (10, "cpu"), (11, "mem"), (29, "mem"), (12, "mem")] {
            l.feed(0, format!("{{\"t\":{t},\"m\":\"{metric}\",\"v\":1}}\n").as_bytes()).unwrap();
        }
        let rows = l.finish();
        let at = |metric, t| rows.nearest_sample(metric, t).map(|i| rows.time(Lane::Track(Track::Perf), i).unwrap());
        assert_eq!([at("cpu", 0), at("cpu", 12), at("cpu", 20), at("cpu", 21), at("cpu", 99)], [10, 10, 10, 30, 30].map(Some));
        assert_eq!([at("mem", 12), at("mem", 28), at("none", 1)], [Some(12), Some(29), None]);
    }

    #[test]
    fn a_manifest_that_names_too_many_tracks_is_refused() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.client = vec![ClientTrack { name: "c".into(), file: "client/c.jsonl".into(), ..Default::default() }; MAX_FILES + 1];
        assert_eq!(Loader::new(&m).unwrap_err().kind(), "limit");
    }

    /// A file that is too large, or has too many rows, is an error before it is kept.
    #[test]
    fn the_limits_hold() {
        let mut m = Manifest::new("rec-1".into(), Device::default(), Origin::default(), Clock::start("x", 0, 0));
        m.tracks.device_state = Some(DeviceStateTrack { file: "device_state.jsonl".into(), ..Default::default() });
        m.attachments.push(Attachment {
            name: "s".into(),
            path: "attachments/s".into(),
            kind: "perfetto".into(),
            extra: [("source".to_owned(), json!("signposts"))].into(),
            ..Default::default()
        });
        let mut l = Loader::new(&m).unwrap();
        assert_eq!(l.files().iter().map(|f| f.kind).collect::<Vec<_>>(), [Kind::State, Kind::Signposts]);
        let part = vec![b' '; MAX_TRACE_BYTES / 2 + 1];
        l.feed(1, &part).unwrap();
        l.feed(1, &part).unwrap();
        l.end(1).unwrap();
        assert_eq!(l.files()[1].problem.as_ref().map(Error::kind), Some("limit"), "it costs its own signposts alone");
        assert_eq!(l.trace_bytes, 0, "what was refused leaves the others their share");
        l.count = MAX_ROWS - 1;
        l.feed(0, b"{\"t\":1}\n").unwrap();
        assert_eq!(l.feed(0, b"{\"t\":1}\n").unwrap_err().kind(), "limit");

        // A line that is too long is skipped, and the next one read.
        let mut l = Loader::new(&m).unwrap();
        let mut long = b"{\"t\":1,\"state\":\"".to_vec();
        long.resize(MAX_LINE_BYTES, b'x');
        long.extend_from_slice(b"\"}\n{\"t\":2}\n");
        l.feed(0, &long).unwrap();
        assert_eq!((l.files()[0].skipped, l.finish().times(Lane::State)), (1, vec![2]));

        m.tracks.device_state = Some(DeviceStateTrack { file: "../x".into(), ..Default::default() });
        assert_eq!(Loader::new(&m).unwrap_err().kind(), "format");
    }
}
