//! A recording without its video: the manifest, the rows of its tracks, how the device was held, and the
//! playhead.
//!
//! The page fetches. [`Recording::files`] says which files and from where, [`Recording::feed`] takes what
//! came, and [`Recording::finish`] shows it. For a recording that is still being made the page then fetches
//! the manifest again, gives it to [`Recording::update`], and does the same once more. Of a file that only
//! grows what is new is fetched; one that may be written anew ([`File::grows`]) comes whole, and until it has,
//! its old rows stay.
//!
//! `finish` reads all rows again after an update, a second or so for a million of them on the thread it is
//! called on: a page that follows a long recording updates it every few seconds, not every frame.

use std::borrow::Cow;

use serde::Serialize;
use sim_core::form_factor::FormFactor;
use sim_core::platform::{Platform, SubPlatform};
use sim_recording::playback::{self, Command, Key};
use sim_recording::recording::device_state::{Display, Posture, Screen as Lit};
use sim_recording::recording::touch::Style;
use sim_recording::recording::{DeviceDisplay, Manifest, Picture, Screen, State, VideoState};
use sim_recording::rows::{self, File, Kept, Lane, Loader, Rows};
use sim_recording::timeline::{Anchor, Cursor, Dir, Track, client, lanes};
use sim_recording::untrusted::{self, Error, MAX_TRACK_BYTES, MAX_TRACKS_BYTES};

use crate::budget::{self, Pool, ROW_BYTES, Share};
use crate::fault::Fault;
use crate::json;

type Result<T> = std::result::Result<T, Fault>;

const MANIFEST: &str = "manifest.json";

/// The displays, postures and screens of [`Recording::state_at`], by number.
pub const DISPLAYS: [Display; 4] = [Display::Outer, Display::Inner, Display::Both, Display::Unknown];
pub const POSTURES: [Posture; 6] = [Posture::Closed, Posture::HalfOpen, Posture::Open, Posture::Flipped, Posture::Tent, Posture::Unknown];
pub const SCREENS: [Lit; 4] = [Lit::On, Lit::Off, Lit::Locked, Lit::Unknown];

/// The files being read.
#[derive(Debug)]
struct Reading {
    /// The recording they are of.
    manifest: Manifest,
    loader: Loader,
    parts: Vec<Part>,
    /// Whether rows are on screen meanwhile. Until there are any, a file is read as it comes in.
    again: bool,
    share: Share,
}

/// What there is of one file.
#[derive(Debug, Default)]
struct Part {
    /// Its number among the files whose rows are shown, and how many bytes it has there.
    old: Option<(usize, usize)>,
    /// Whether what comes follows the old bytes. Else it takes their place, once all of it is there.
    follows: bool,
    /// How many bytes there are, from its start on.
    have: usize,
    /// Those that came since, when there are rows on screen: the loader gets them in the end. A trace's go to it at
    /// once, which reads them when they are all there.
    more: Vec<u8>,
    ended: bool,
}

impl Part {
    /// The most bytes it may have in the end.
    fn most(&self) -> usize {
        if self.follows { self.have } else { self.have.max(self.old.map_or(0, |(_, len)| len)) }
    }
}

/// See the module's comment.
#[derive(Debug)]
pub struct Recording {
    manifest: Manifest,
    rows: Rows,
    /// The files that `rows` are of.
    files: Vec<File>,
    reading: Option<Reading>,
    /// How far the video goes, as the page found out.
    reach_ns: u64,
    cursor: Cursor,
    /// The times that the event and the marker keys step through. The events are those of [`EVENTS`], and at one time
    /// in that order.
    events: Vec<u64>,
    markers: Vec<u64>,
    share: Share,
}

const EVENTS: [Track; 3] = [Track::Input, Track::Device, Track::App];

/// What a key did ([`Recording::press`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// It isn't one of the player's.
    None = 0,
    Done = 1,
    /// It asks for the frame before or after, which only the video can find. The playhead is paused.
    FrameBefore = 2,
    FrameAfter = 3,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Info<'a> {
    id: &'a str,
    label: Option<&'a str>,
    device: &'a str,
    device_id: &'a str,
    platform: Option<Platform>,
    sub_platform: Option<SubPlatform>,
    form_factor: Option<FormFactor>,
    runtime: Option<&'a str>,
    state: State,
    live: bool,
    duration_ns: u64,
    screen: Option<Side<'a>>,
    displays: Vec<Side<'a>>,
    video: Option<VideoInfo<'a>>,
    warnings: &'a [String],
}

#[derive(Serialize)]
struct Side<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    width: u32,
    height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale: Option<f64>,
}

#[derive(Serialize)]
struct Chosen {
    lane: &'static str,
    row: usize,
}

#[derive(Serialize)]
struct VideoInfo<'a> {
    state: VideoState,
    width: u32,
    height: u32,
    pictures: Vec<PictureInfo<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PictureInfo<'a> {
    t_ns: u64,
    display: Option<&'a str>,
    width: u32,
    height: u32,
    /// x, y, width and height in the video's frame; `None` when the whole frame is the picture.
    rect: Option<[u32; 4]>,
}

#[derive(Serialize)]
struct FileInfo<'a> {
    path: &'a str,
    count: Option<u64>,
    have: usize,
    skipped: u32,
    problem: Option<Problem>,
}

#[derive(Serialize)]
struct Problem {
    code: &'static str,
    message: String,
}

#[derive(Serialize)]
struct LaneInfo<'a> {
    name: String,
    label: Cow<'a, str>,
    color: Option<String>,
    /// A client's number in [`crate::pack::RoleInfo::client`].
    client: Option<usize>,
    count: usize,
}

fn side(screen: &Screen) -> Side<'_> {
    Side { name: None, width: screen.width, height: screen.height, scale: Some(screen.scale) }
}

fn named_side(d: &DeviceDisplay) -> Side<'_> {
    Side { name: Some(&d.name), width: d.width, height: d.height, scale: None }
}

fn picture(p: &Picture) -> PictureInfo<'_> {
    let rect = p.rect.as_ref().map(|r| [r.x, r.y, r.width, r.height]);
    PictureInfo { t_ns: p.t_ns, display: p.display.as_deref(), width: p.width, height: p.height, rect }
}

fn listed(files: &[File], have: impl Fn(usize) -> usize) -> String {
    let info = files.iter().enumerate().map(|(i, f)| FileInfo {
        path: &f.path,
        count: f.count,
        have: have(i),
        skipped: f.skipped,
        problem: f.problem.as_ref().map(|p| Problem { code: p.kind(), message: p.to_string() }),
    });
    json(&info.collect::<Vec<_>>())
}

/// Reads `manifest` and what it says there is.
fn reading(manifest: &[u8], again: bool, pool: &'static Pool) -> Result<Reading> {
    let fault = |e: Error| Fault::new(&e, MANIFEST);
    let manifest = untrusted::manifest(manifest).map_err(fault)?;
    let loader = Loader::new(&manifest).map_err(fault)?;
    let parts = loader.files().iter().map(|_| Part::default()).collect();
    Ok(Reading { manifest, loader, parts, again, share: Share::new(pool) })
}

fn not_read() -> Fault {
    Fault::plain(&Error::Missing("no file is being read: update the recording first".into()))
}

/// Does `read` with file `file` of `loader`, and keeps the first error.
fn note(first: &mut Result<()>, loader: &mut Loader, file: usize, read: impl FnOnce(&mut Loader) -> std::result::Result<(), Error>) {
    if let Err(e) = read(loader)
        && first.is_ok()
    {
        *first = Err(Fault::new(&e, &loader.files()[file].path));
    }
}

impl Reading {
    /// File `file`, when `more` bytes for it are allowed.
    fn room(&self, file: usize, more: usize) -> Result<&File> {
        let (Some(f), Some(part)) = (self.loader.files().get(file), self.parts.get(file)) else {
            return Err(Fault::plain(&Error::Missing(format!("the recording has no file {file}"))));
        };
        let fault = |e: Error| Fault::new(&e, &f.path);
        self.share.pool().room(more).map_err(fault)?;
        if self.again && !f.is_trace() {
            // The loader has the same limits, and sees these bytes only in the end.
            let tracks = self.parts.iter().zip(self.loader.files()).filter(|(_, f)| !f.is_trace());
            let all: usize = tracks.map(|(p, _)| p.most()).sum();
            if part.have.saturating_add(more) > MAX_TRACK_BYTES || all.saturating_add(more) > MAX_TRACKS_BYTES {
                let (one, all) = (MAX_TRACK_BYTES >> 20, MAX_TRACKS_BYTES >> 20);
                return Err(fault(Error::Limit(format!("{} is larger than {one} MiB, or all tracks than {all} MiB", f.path))));
            }
        }
        Ok(f)
    }

    fn feed(&mut self, file: usize, start: u64, bytes: &[u8]) -> Result<()> {
        let f = self.room(file, bytes.len())?;
        let (path, trace) = (f.path.clone(), f.is_trace());
        let fault = |e: Error| Fault::new(&e, &path);
        let part = &mut self.parts[file];
        if part.ended {
            return Err(fault(Error::Format(format!("{path}: more bytes came after its end"))));
        }
        if start == 0 && self.again && part.have > 0 {
            // It comes whole: from a host that knows no ranges, or because it is another file now.
            *part = Part { old: part.old, ..Part::default() };
            self.loader.restart_trace(file);
        } else if start != part.have as u64 {
            return Err(fault(Error::Format(format!("{path}: bytes from {start} on came, and {} is next", part.have))));
        }
        let fed = if trace || !self.again {
            self.loader.feed(file, bytes)
        } else {
            rows::append(&mut part.more, bytes);
            Ok(())
        };
        // Of a file with too many rows the bytes are there all the same.
        part.have = if trace || self.again { part.have + bytes.len() } else { self.loader.file_len(file) };
        self.count();
        fed.map_err(fault)
    }

    /// Takes what it has of the page's memory.
    fn count(&mut self) {
        let files = 0..self.parts.len();
        let bytes: usize = files.map(|i| self.loader.file_len(i) + self.parts[i].more.len()).sum();
        self.share.set(bytes + self.loader.count() * ROW_BYTES);
    }

    fn end(&mut self, file: usize) -> Result<()> {
        let Some(part) = self.parts.get_mut(file) else { return Ok(()) };
        let f = &self.loader.files()[file];
        // Once: a trace's bytes are gone after it.
        if std::mem::replace(&mut part.ended, true) || (self.again && !f.is_trace()) {
            return Ok(());
        }
        let path = f.path.clone();
        let ended = self.loader.end(file).map_err(|e| Fault::new(&e, &path));
        self.count();
        ended
    }

    /// Gives the loader what was kept and what came since. A file that can't be read doesn't cost the others theirs;
    /// the first one's error is returned.
    fn read_again(&mut self, mut old: Vec<Kept>) -> Result<()> {
        let mut first = Ok(());
        let mut new: Vec<(usize, Kept)> = Vec::new();
        // First what there was: when there are too many rows now, it is the new ones that are left out.
        for (i, part) in self.parts.iter_mut().enumerate() {
            let kept = part.old.and_then(|(n, _)| old.get_mut(n)).map(std::mem::take);
            let trace = self.loader.files()[i].is_trace();
            let more = std::mem::take(&mut part.more);
            match kept {
                // Some of it came, or none: what there was is still the best there is.
                Some(kept) if !part.ended && !part.follows && (trace || part.old.is_some_and(|(_, len)| len > 0)) => {
                    self.loader.restart_trace(i);
                    note(&mut first, &mut self.loader, i, |l| l.keep(i, kept));
                }
                Some(kept) if part.follows => {
                    note(&mut first, &mut self.loader, i, |l| l.keep(i, kept));
                    new.push((i, more.into()));
                }
                _ if trace => {}
                kept => new.push((i, kept.unwrap_or_default().anew(more))),
            }
        }
        for (i, more) in new {
            note(&mut first, &mut self.loader, i, |l| l.keep(i, more));
        }
        for (i, part) in self.parts.iter().enumerate() {
            if (part.ended || part.old.is_some()) && !self.loader.files()[i].is_trace() {
                note(&mut first, &mut self.loader, i, |l| if part.ended { l.end(i) } else { l.end_kept(i) });
            }
        }
        self.count();
        first
    }
}

impl Recording {
    /// The recording of a `manifest.json`. It has no rows until its files were read.
    pub fn new(manifest: &[u8]) -> Result<Recording> {
        Recording::within(manifest, &budget::ALL)
    }

    fn within(manifest: &[u8], pool: &'static Pool) -> Result<Recording> {
        let reading = reading(manifest, false, pool)?;
        let manifest = reading.manifest.clone();
        let cursor = Cursor::new(manifest.span.t1_ns);
        Ok(Recording {
            manifest,
            rows: Rows::default(),
            files: Vec::new(),
            reading: Some(reading),
            reach_ns: 0,
            cursor,
            events: Vec::new(),
            markers: Vec::new(),
            share: Share::new(pool),
        })
    }

    /// The manifest as it is now, of a recording that has grown. What is shown stays as it is until
    /// [`Recording::finish`]; what an earlier update still waited for is forgotten.
    pub fn update(&mut self, manifest: &[u8]) -> Result<()> {
        let shown = !self.files.is_empty();
        let mut next = reading(manifest, shown, self.share.pool())?;
        if next.manifest.id != self.manifest.id {
            return Err(Fault::new(&Error::Changed(format!("{MANIFEST} is another recording's now")), MANIFEST));
        }
        // A manifest may name one file twice: each has bytes of its own.
        let mut taken = vec![false; self.files.len()];
        for (part, file) in next.parts.iter_mut().zip(next.loader.files()) {
            let Some(old) = self.files.iter().zip(&taken).position(|(f, taken)| !taken && f.path == file.path) else { continue };
            taken[old] = true;
            let len = self.rows.file_len(old);
            let follows = file.grows() && len > 0;
            *part = Part { old: Some((old, len)), follows, have: if follows { len } else { 0 }, ..Part::default() };
        }
        self.reading = Some(next);
        Ok(())
    }

    /// `[{path, count, have, skipped, problem}]`: the files to fetch, each from byte `have` on. Its place in the
    /// list is its number.
    pub fn files(&self) -> String {
        match &self.reading {
            Some(r) => listed(r.loader.files(), |i| r.parts[i].have),
            None => listed(&self.files, |i| self.rows.file_len(i)),
        }
    }

    /// The path of file `file`, when `more` bytes for it are allowed: to ask before they are copied.
    pub fn room(&self, file: usize, more: usize) -> Result<&str> {
        self.reading().and_then(|r| r.room(file, more)).map(|f| f.path.as_str())
    }

    fn reading(&self) -> Result<&Reading> {
        self.reading.as_ref().ok_or_else(not_read)
    }

    /// The bytes of file `file` from `start` on: the next ones, or after an update all of it from 0 again.
    pub fn feed(&mut self, file: usize, start: u64, bytes: &[u8]) -> Result<()> {
        match &mut self.reading {
            Some(r) => r.feed(file, start, bytes),
            None => Err(not_read()),
        }
    }

    /// File `file` has come whole. One that isn't there is never ended: its lane is empty, or as it was before an
    /// update.
    pub fn end(&mut self, file: usize) -> Result<()> {
        self.reading.as_mut().map_or(Ok(()), |r| r.end(file))
    }

    /// Shows the rows of what came. It fails with the first file's error when some couldn't be read: the rows of the
    /// others are shown, and those of that one as far as they go.
    pub fn finish(&mut self) -> Result<()> {
        let Some(mut r) = self.reading.take() else { return Ok(()) };
        let chosen = self.chosen_among();
        let read = if r.again { r.read_again(std::mem::take(&mut self.rows).into_kept()) } else { Ok(()) };
        self.files = r.loader.files().to_vec();
        self.manifest = r.manifest;
        self.rows = r.loader.finish();
        self.share = r.share;
        self.events = EVENTS.into_iter().flat_map(|t| self.rows.times(Lane::Track(t))).collect();
        self.events.sort_unstable();
        self.markers = self.rows.times(Lane::Track(Track::Markers));
        self.resize();
        self.choose_again(chosen);
        read
    }

    /// The video goes on to `t_ns`, which may be past what the manifest says.
    pub fn reach(&mut self, t_ns: u64) {
        self.reach_ns = self.reach_ns.max(t_ns);
        self.resize();
    }

    /// Gives the playhead the recording's length. While it is made the manifest is behind the rows.
    fn resize(&mut self) {
        let mut duration = self.manifest.span.t1_ns.max(self.reach_ns);
        if self.manifest.state.is_live() {
            let last = |lane| self.rows.count(lane).checked_sub(1).and_then(|n| self.rows.time(lane, n));
            duration = self.rows.lanes().filter_map(last).fold(duration, u64::max);
        }
        self.cursor.set_duration(duration);
    }

    /// What the recording says of itself: `{id, label, device, deviceId, platform, subPlatform, formFactor, runtime, state,
    /// live, durationNs, screen: {width, height, scale}, displays: [{name, width, height}], video: {state, width, height, pictures: [{tNs,
    /// display, width, height, rect}]}, warnings}`.
    pub fn info(&self) -> String {
        let m = &self.manifest;
        json(&Info {
            id: &m.id,
            label: m.label.as_deref(),
            device: &m.device.name,
            device_id: &m.device.id,
            platform: m.device.platform,
            sub_platform: m.device.sub_platform,
            form_factor: m.device.form_factor,
            runtime: m.device.runtime.as_deref(),
            state: m.state,
            live: m.state.is_live(),
            duration_ns: self.cursor.duration_ns(),
            screen: m.device.screen.as_ref().map(side),
            displays: m.device.displays.iter().map(named_side).collect(),
            video: m.video.as_ref().map(|v| VideoInfo {
                state: v.state,
                width: v.width,
                height: v.height,
                pictures: v.pictures.iter().map(picture).collect(),
            }),
            warnings: &m.warnings,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn rows(&self) -> &Rows {
        &self.rows
    }

    // ----- rows

    /// `[{name, label, color, client, count}]`: every lane that can have rows.
    pub fn lanes(&self) -> String {
        let info = self.rows.lanes().map(|lane| {
            let (label, track) = match lane {
                Lane::Track(t) => (lanes::label(t).into(), None),
                Lane::State => ("State".into(), None),
                Lane::Client(i) => {
                    let track = self.manifest.tracks.client.get(i);
                    (track.map(client::label).unwrap_or_default().into(), track.map(|t| (i, t)))
                }
            };
            LaneInfo {
                name: self.rows.name(lane),
                label,
                color: track.and_then(|(_, t)| client::color(t)),
                client: track.map(|(i, _)| i),
                count: self.rows.count(lane),
            }
        });
        json(&info.collect::<Vec<_>>())
    }

    /// The lane of a name of [`Recording::lanes`].
    pub fn lane(&self, name: &str) -> Result<Lane> {
        self.rows.lane(name).ok_or_else(|| Fault::plain(&Error::Missing(format!("the recording has no lane {name:?}"))))
    }

    pub fn count(&self, lane: &str) -> Result<usize> {
        Ok(self.rows.count(self.lane(lane)?))
    }

    pub fn time(&self, lane: &str, row: usize) -> Result<Option<u64>> {
        Ok(self.rows.time(self.lane(lane)?, row))
    }

    /// The last row at or before `t_ns`.
    pub fn row_at(&self, lane: &str, t_ns: u64) -> Result<Option<usize>> {
        Ok(self.rows.row_at(self.lane(lane)?, t_ns))
    }

    /// The row nearest to `t_ns`.
    pub fn nearest(&self, lane: &str, t_ns: u64) -> Result<Option<usize>> {
        Ok(self.rows.nearest(self.lane(lane)?, t_ns))
    }

    /// `{tNs, endNs, summary, row}` of one row; `row` is what its file says, a client's with its secrets masked.
    pub fn row(&self, lane: &str, row: usize) -> Result<Option<String>> {
        let detail = self.rows.detail(self.lane(lane)?, row);
        // The row is JSON as it is: it was read as such.
        let text = |d: sim_recording::rows::Detail<'_>| {
            format!("{{\"tNs\":{},\"endNs\":{},\"summary\":{},\"row\":{}}}", d.t_ns, json(&d.end_ns), json(&d.summary), d.json)
        };
        Ok(detail.map(text))
    }

    /// `[since, angle, moving, display, posture, rotation, screen, unknown]` at `t_ns`, with NaN for what isn't
    /// known, and [`DISPLAYS`], [`POSTURES`] and [`SCREENS`] by number. `since` is later than `t_ns` before the
    /// first row. Empty when the recording doesn't say how the device was held.
    pub fn state_at(&self, t_ns: u64) -> Vec<f64> {
        fn place<T: PartialEq>(all: &[T], one: Option<T>) -> f64 {
            one.and_then(|one| all.iter().position(|a| *a == one)).map_or(f64::NAN, |i| i as f64)
        }
        let flag = |on: bool| f64::from(u8::from(on));
        let Some(row) = self.rows.states.at(i64::try_from(t_ns).unwrap_or(i64::MAX)) else { return Vec::new() };
        let s = row.state;
        vec![
            row.t as f64,
            s.angle.unwrap_or(f64::NAN),
            flag(s.moving),
            place(&DISPLAYS, s.display),
            place(&POSTURES, s.posture),
            s.rotation.map_or(f64::NAN, f64::from),
            place(&SCREENS, s.screen),
            flag(s.unknown),
        ]
    }

    // ----- pictures

    fn pictures(&self) -> &[Picture] {
        self.manifest.video.as_ref().map_or(&[], |v| &v.pictures)
    }

    /// Which of [`Recording::info`]'s pictures the frame at `frame_t_ns` shows; `None` when the manifest has none:
    /// the frame is the picture.
    pub fn picture_at(&self, frame_t_ns: u64) -> Option<usize> {
        let all = self.pictures();
        let found = playback::picture_at(all, frame_t_ns)?;
        all.iter().position(|p| std::ptr::eq(p, found))
    }

    /// The time of the frame that `display`'s glass has at `t_ns`: `t_ns` itself while it is the one in use, else
    /// just before the picture went to another. `None` when it hasn't shown one.
    pub fn glass_at(&self, display: &str, t_ns: u64) -> Option<u64> {
        playback::glass_at(self.pictures(), display, t_ns).map(|end| end.map_or(t_ns, |end| end.saturating_sub(1)))
    }

    /// The touches to draw on the picture at `t_ns`, one after another: `[u, v, ru, rv, alpha, n]`, a ring's middle and its
    /// two radii as shares of the picture's width and height, how opaque it is, and `n` points of a trail, `u` and `v`
    /// each. A swipe has a trail, from where it began.
    pub fn touches(&self, t_ns: u64) -> Vec<f64> {
        let marks = self.rows.gestures.marks(&Style::default(), i64::try_from(t_ns).unwrap_or(i64::MAX));
        let device = &self.manifest.device;
        let picture = playback::picture_at(self.pictures(), t_ns);
        // The picture may be smaller than the screen, whose pixels the touches are in.
        let own = picture.and_then(|p| device.displays.iter().find(|d| p.display.as_ref() == Some(&d.name))).map(|d| (d.width, d.height));
        let shown = picture.map(|p| (p.width, p.height)).or(self.manifest.video.as_ref().map(|v| (v.width, v.height)));
        let Some((mut w, mut h)) = own.or(device.screen.as_ref().map(|s| (s.width, s.height))).or(shown).filter(|s| s.0 > 0 && s.1 > 0)
        else {
            return Vec::new();
        };
        if shown.is_some_and(|s| (s.0 > s.1) != (w > h)) {
            (w, h) = (h, w);
        }
        let (w, h) = (f64::from(w), f64::from(h));
        let mut out = Vec::new();
        for m in marks {
            let radius = f64::from(m.size) / 2.0;
            out.extend([m.at[0] / w, m.at[1] / h, radius, radius * w / h, f64::from(m.alpha), m.trail.len() as f64]);
            out.extend(m.trail.iter().flat_map(|p| [p[0] / w, p[1] / h]));
        }
        out
    }

    // ----- the playhead

    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    pub fn play(&mut self) {
        self.cursor.play();
    }

    pub fn pause(&mut self) {
        self.cursor.pause();
    }

    pub fn seek(&mut self, t_ns: u64) {
        self.cursor.seek(t_ns);
    }

    pub fn set_rate(&mut self, rate: f64) {
        self.cursor.set_speed(rate);
    }

    /// Moves the playhead by `wall_ns` of the clock on the wall while it plays; whether it moved.
    pub fn advance(&mut self, wall_ns: u64) -> bool {
        self.cursor.advance(wall_ns)
    }

    /// Selects from one time to another; no time between them clears it.
    pub fn select_range(&mut self, a: u64, b: u64) {
        self.cursor.select_range(a, b);
    }

    /// `[start, end]` of the selected range; empty without one.
    pub fn range(&self) -> Vec<f64> {
        self.cursor.range.map_or_else(Vec::new, |(a, b)| vec![a as f64, b as f64])
    }

    /// `{lane, row}`: the row that a key stepped to, of several at one time the one that it is. `None` once the playhead
    /// has moved from it otherwise.
    pub fn chosen(&self) -> Option<String> {
        self.chosen_among().map(|(lane, row, _)| json(&Chosen { lane: lane.name(), row }))
    }

    /// The first row of a lane at `t`, and how many there are at that time.
    fn at(&self, track: Track, t: u64) -> (usize, usize) {
        let lane = Lane::Track(track);
        let upto = |t: Option<u64>| t.and_then(|t| self.rows.row_at(lane, t)).map_or(0, |i| i + 1);
        let first = upto(t.checked_sub(1));
        (first, upto(Some(t)) - first)
    }

    /// The row the playhead is anchored on: its lane, its number there and its place among those at that time.
    fn chosen_among(&self) -> Option<(Track, usize, usize)> {
        let anchor = self.cursor.anchor?;
        let (lanes, times): (&[Track], _) =
            if anchor.track == Track::Markers { (&[Track::Markers], &self.markers) } else { (&EVENTS, &self.events) };
        let t = *times.get(anchor.line)?;
        let mut place = anchor.line - times.partition_point(|&at| at < t);
        for &lane in lanes {
            let (first, count) = self.at(lane, t);
            if place < count {
                return Some((lane, first + place, place));
            }
            place -= count;
        }
        None
    }

    /// Anchors the playhead on the row it was on before the rows were read again, whose number may be another now.
    fn choose_again(&mut self, chosen: Option<(Track, usize, usize)>) {
        let Some((lane, _, place)) = chosen.filter(|_| self.cursor.anchor.is_some()) else { return };
        let t = self.cursor.t_ns;
        self.cursor.anchor = (place < self.at(lane, t).1).then(|| {
            let (track, times) = if lane == Track::Markers { (lane, &self.markers) } else { (Track::Input, &self.events) };
            let before: usize = EVENTS.into_iter().take_while(|l| *l != lane && lane != Track::Markers).map(|l| self.at(l, t).1).sum();
            Anchor { track, line: times.partition_point(|&at| at < t) + before + place }
        });
    }

    /// Does what the player's key `key` (its DOM name) asks of the playhead.
    pub fn press(&mut self, key: &str, shift: bool) -> Pressed {
        let mut chars = key.chars();
        let key = match key {
            " " => Key::Space,
            "ArrowLeft" => Key::Left,
            "ArrowRight" => Key::Right,
            "Home" => Key::Home,
            "End" => Key::End,
            _ => match (chars.next(), chars.next()) {
                (Some(c), None) => Key::Char(c),
                _ => return Pressed::None,
            },
        };
        match playback::command_for(key, shift) {
            None => Pressed::None,
            Some(Command::Frame(dir)) => {
                self.cursor.pause();
                if dir == Dir::Back { Pressed::FrameBefore } else { Pressed::FrameAfter }
            }
            Some(command) => {
                playback::apply(&mut self.cursor, command, playback::Rows { frames: &[], events: &self.events, markers: &self.markers });
                Pressed::Done
            }
        }
    }
}

#[cfg(test)]
mod tests;
