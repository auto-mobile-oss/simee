//! A recording without its video: the manifest, the rows of its tracks, how the device was held, and the
//! playhead.
//!
//! The page fetches. [`Recording::files`] says which files and from where, [`Recording::feed`] takes what
//! came, and [`Recording::finish`] shows it. For a recording that is still being made the page then fetches
//! the manifest again, gives it to [`Recording::update`], and does the same once more: only what is new of
//! each file is fetched, and the rows that were there stay on screen until `finish`.

use serde::Serialize;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_recording::playback::{self, Command, Key};
use sim_recording::recording::device_state::{Display, Posture, Screen as Lit};
use sim_recording::recording::{DeviceDisplay, Manifest, Picture, Screen, State, VideoState};
use sim_recording::rows::{File, Lane, Loader, Rows};
use sim_recording::timeline::{Cursor, Dir, Track, lanes};
use sim_recording::untrusted::{self, Error, MAX_TRACK_BYTES, MAX_TRACKS_BYTES};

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
}

/// What there is of one file.
#[derive(Debug, Default)]
struct Part {
    /// Its number among the files whose rows are shown, when what it had is kept.
    old: Option<usize>,
    /// How many bytes there are, from its start on.
    have: usize,
    /// Those that came since, when there are rows on screen.
    more: Vec<u8>,
    ended: bool,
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
    /// The times that the event and the marker keys step through.
    events: Vec<u64>,
    markers: Vec<u64>,
}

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
    platform: Option<Platform>,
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
    label: &'a str,
    color: Option<&'a str>,
    count: usize,
}

fn side(screen: &Screen) -> Side<'_> {
    Side { name: None, width: screen.width, height: screen.height }
}

fn named_side(d: &DeviceDisplay) -> Side<'_> {
    Side { name: Some(&d.name), width: d.width, height: d.height }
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
fn reading(manifest: &[u8], again: bool) -> Result<Reading> {
    let fault = |e: Error| Fault::new(&e, MANIFEST);
    let manifest = untrusted::manifest(manifest).map_err(fault)?;
    let loader = Loader::new(&manifest).map_err(fault)?;
    let parts = loader.files().iter().map(|_| Part::default()).collect();
    Ok(Reading { manifest, loader, parts, again })
}

impl Reading {
    fn feed(&mut self, file: usize, start: u64, bytes: &[u8]) -> Result<()> {
        let held: usize = self.parts.iter().map(|p| p.more.len()).sum();
        let (Some(f), Some(part)) = (self.loader.files().get(file), self.parts.get_mut(file)) else {
            return Err(Fault::plain(&Error::Missing(format!("the recording has no file {file}"))));
        };
        let path = f.path.clone();
        let fault = |e: Error| Fault::new(&e, &path);
        if start == 0 && self.again && part.have > 0 {
            // It came whole: from a host that knows no ranges, or because it is another file now.
            *part = Part::default();
        } else if start != part.have as u64 {
            return Err(fault(Error::Format(format!("{path}: bytes from {start} on came, and {} is next", part.have))));
        }
        if self.again {
            // The loader has the same limits, and sees these bytes only in the end.
            if part.have.saturating_add(bytes.len()) > MAX_TRACK_BYTES || held.saturating_add(bytes.len()) > MAX_TRACKS_BYTES {
                let (one, all) = (MAX_TRACK_BYTES >> 20, MAX_TRACKS_BYTES >> 20);
                return Err(fault(Error::Limit(format!("{path} is larger than {one} MiB, or all tracks than {all} MiB"))));
            }
            part.more.extend_from_slice(bytes);
        } else {
            self.loader.feed(file, bytes).map_err(fault)?;
        }
        part.have += bytes.len();
        Ok(())
    }

    fn end(&mut self, file: usize) -> Result<()> {
        let Some(part) = self.parts.get_mut(file) else { return Ok(()) };
        // Once: a trace's bytes are gone after it.
        if std::mem::replace(&mut part.ended, true) || self.again {
            return Ok(());
        }
        let path = self.loader.files()[file].path.clone();
        self.loader.end(file).map_err(|e| Fault::new(&e, &path))
    }

    /// Gives the loader the bytes that were kept, then those that came since.
    fn read_again(&mut self, mut old: Vec<Vec<u8>>) -> Result<()> {
        for (i, part) in self.parts.iter_mut().enumerate() {
            let kept = part.old.and_then(|n| old.get_mut(n)).map(std::mem::take).unwrap_or_default();
            let more = std::mem::take(&mut part.more);
            let ended = part.ended || !kept.is_empty();
            let mut read = self.loader.feed(i, &kept).and_then(|()| self.loader.feed(i, &more));
            if ended && read.is_ok() {
                read = self.loader.end(i);
            }
            read.map_err(|e| Fault::new(&e, &self.loader.files()[i].path))?;
        }
        Ok(())
    }
}

impl Recording {
    /// The recording of a `manifest.json`. It has no rows until its files were read.
    pub fn new(manifest: &[u8]) -> Result<Recording> {
        let reading = reading(manifest, false)?;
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
        })
    }

    /// The manifest as it is now, of a recording that has grown. What is shown stays as it is until
    /// [`Recording::finish`]; what an earlier update still waited for is forgotten.
    pub fn update(&mut self, manifest: &[u8]) -> Result<()> {
        let shown = !self.files.is_empty();
        let mut next = reading(manifest, shown)?;
        if next.manifest.id != self.manifest.id {
            return Err(Fault::new(&Error::Changed(format!("{MANIFEST} is another recording's now")), MANIFEST));
        }
        // The perf samples may be written anew when the recording stops, with what was missing among them.
        let perf = next.manifest.tracks.perf.as_ref().map(|t| t.file.as_str());
        // A manifest may name one file twice: each has bytes of its own.
        let mut taken = vec![false; self.files.len()];
        for (part, file) in next.parts.iter_mut().zip(next.loader.files()).filter(|(_, f)| Some(f.path.as_str()) != perf) {
            let Some(old) = self.files.iter().zip(&taken).position(|(f, taken)| !taken && f.path == file.path) else { continue };
            taken[old] = true;
            // A trace's bytes aren't kept: it is fetched again.
            let have = self.rows.file_len(old);
            *part = Part { old: (have > 0).then_some(old), have, ..Part::default() };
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

    /// The bytes of file `file` from `start` on: the next ones, or all of it from 0 again.
    pub fn feed(&mut self, file: usize, start: u64, bytes: &[u8]) -> Result<()> {
        match &mut self.reading {
            Some(r) => r.feed(file, start, bytes),
            None => Err(Fault::plain(&Error::Missing("no file is being read: update the recording first".into()))),
        }
    }

    /// File `file` has come whole. One that isn't there is never ended, and its lane is empty.
    pub fn end(&mut self, file: usize) -> Result<()> {
        self.reading.as_mut().map_or(Ok(()), |r| r.end(file))
    }

    /// Shows the rows of what came. When it fails, those that were read by then are shown.
    pub fn finish(&mut self) -> Result<()> {
        let Some(mut r) = self.reading.take() else { return Ok(()) };
        let read = if r.again { r.read_again(std::mem::take(&mut self.rows).into_bytes()) } else { Ok(()) };
        self.files = r.loader.files().to_vec();
        self.manifest = r.manifest;
        self.rows = r.loader.finish();
        let times = |t| self.rows.times(Lane::Track(t));
        self.events = [Track::Input, Track::Device, Track::App].into_iter().flat_map(times).collect();
        self.events.sort_unstable();
        self.markers = times(Track::Markers);
        self.resize();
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
        if duration != self.cursor.duration_ns() {
            let was = self.cursor.clone();
            self.cursor = Cursor::new(duration);
            self.cursor.seek(was.t_ns);
            if let Some((a, b)) = was.range {
                self.cursor.select_range(a, b);
            }
            self.cursor.loop_range = was.loop_range && self.cursor.range.is_some();
            (self.cursor.speed, self.cursor.playing) = (was.speed, was.playing);
        }
    }

    /// What the recording says of itself: `{id, label, device, platform, formFactor, runtime, state, live, durationNs,
    /// screen: {width, height}, displays: [{name, width, height}], video: {state, width, height, pictures: [{tNs,
    /// display, width, height, rect}]}, warnings}`.
    pub fn info(&self) -> String {
        let m = &self.manifest;
        json(&Info {
            id: &m.id,
            label: m.label.as_deref(),
            device: &m.device.name,
            platform: m.device.platform,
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

    /// `[{name, label, color, count}]`: every lane that can have rows.
    pub fn lanes(&self) -> String {
        let info = self.rows.lanes().map(|lane| {
            let client = |i: usize| self.manifest.tracks.client.get(i);
            let (label, color) = match lane {
                Lane::Track(t) => (lanes::label(t), None),
                Lane::State => ("State", None),
                Lane::Client(i) => {
                    (client(i).map_or("", |c| c.label.as_deref().unwrap_or(&c.name)), client(i).and_then(|c| c.color.as_deref()))
                }
            };
            LaneInfo { name: self.rows.name(lane), label, color, count: self.rows.count(lane) }
        });
        json(&info.collect::<Vec<_>>())
    }

    fn lane(&self, name: &str) -> Result<Lane> {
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

    /// `{tNs, endNs, summary, row}` of one row; `row` is what its file says.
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
