//! A recorded fold in the 3D scene (#6295): `scene_record` and `scene_render` of a foldable's
//! recording take the hinge's angle from its device-state track (`device_state.jsonl`) and give each
//! glass the picture its screen showed (`video.pictures`), so the body folds as the device did.
//!
//! [`Fold::open`] reads the two, and [`Fold::at`] says what one time draws: the frame of each glass by
//! `sim_body::screen_hold::Replay`, and where they lie by `sim_body::scene::glasses`. One decoder stays open
//! for them (`RecordingDecoder`), so a search through a stretch of black frames decodes it once, and the next
//! frame of a take is one more. The WebM's bars are cut off, as `recording_frame` does.
//!
//! A recording without the track or without the pictures has no [`Fold`]: it is drawn as one picture
//! on the glass of its shape. So is one whose video doesn't say which screen it shows
//! ([`screens`]): a picture on the wrong glass is worse.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use sim_api_record::{RecordingDecoder, SHOWN_BEFORE, cut_out, host_codec};
use sim_body::body::{Body, Display};
use sim_body::scene::camera;
use sim_body::scene::describe::{self, Ask, Solved};
use sim_body::scene::glasses::{Glasses, Held};
use sim_body::screen_hold::{BLANK_STEP, MAX_LOOKS, Replay, Sign};
use sim_core::frame::{Frame, Frame16};
use sim_recording::playback::{FrameIndex, picture_at, read_device_states, read_index, same_shape, segment_pictures};
use sim_recording::recording::device_state::{DeviceStates, Screen};
use sim_recording::recording::{DeviceDisplay, Manifest, Picture, Video};

use crate::methods::Session;

/// The most frames decoded on the way to the one asked for before the caller is asked whether to go on.
const SEEK: usize = 16;
/// Frames held for the next picture: each glass's, and those the search for one went through.
const HELD: usize = 4;
/// What a call ended by its caller says.
pub(crate) const CANCELED: &str = "canceled: the caller gave up while the recording was read";

/// What the body's glasses show in one picture.
#[derive(Clone, Default)]
pub struct Shown {
    /// Both glasses of a fold and the hinge's angle (the pose's isn't read); none draws `live` on
    /// the glass of its shape.
    pub glasses: Option<Glasses>,
    /// The live screen's picture; none is dark glass.
    pub live: Option<Arc<Frame>>,
    /// The last picture of the screen that isn't live.
    pub other: Option<Arc<Frame>>,
}

impl Shown {
    /// One picture, for the screen of its shape.
    pub(crate) fn one(live: Option<Arc<Frame>>) -> Shown {
        Shown { live, ..Shown::default() }
    }

    pub(crate) fn solve(&self, a: &Ask, camera: camera::Camera, turn: camera::Turn) -> Result<Solved, String> {
        match &self.glasses {
            Some(g) => describe::solve_glasses(a, g, camera, turn),
            None => describe::solve_with(a, camera, turn),
        }
    }

    /// The software picture of `a`, solved by [`Shown::solve`].
    pub(crate) fn render(&self, a: &Ask, s: &Solved, transparent: bool, ss: Option<u32>) -> Frame {
        let live = self.live.as_deref();
        match &self.glasses {
            Some(g) => describe::render_glasses(a, s, g, live, self.other.as_deref(), transparent, ss),
            None => describe::render_with(a, s, live, transparent, ss),
        }
    }

    /// [`Shown::render`] at 16 bits a channel.
    pub(crate) fn render_deep(&self, a: &Ask, s: &Solved, ss: Option<u32>) -> Frame16 {
        let live = self.live.as_deref();
        match &self.glasses {
            Some(g) => describe::render_glasses_deep(a, s, g, live, self.other.as_deref(), false, ss),
            None => describe::render_deep(a, s, live, false, ss),
        }
    }
}

/// Which frame each glass shows at a time ([`Fold::which`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Which {
    /// The screen in use.
    pub live: Display,
    /// The live glass's frame, by its place in the index; none is dark glass.
    pub first: Option<usize>,
    /// The other glass's: the last it showed.
    pub other: Option<usize>,
}

/// How a recording says its device was held at `t_ns`: the hinge's angle on the line to the next row while it moves, and
/// where the device couldn't be read or didn't say it, the last one it said (none before that); and whether the screen is on.
pub fn held_at(states: &DeviceStates, t_ns: u64) -> Held {
    let t = i64::try_from(t_ns).unwrap_or(i64::MAX);
    let rows = states.rows();
    let rows = &rows[..rows.partition_point(|r| r.t <= t)];
    let now = states.at(t).and_then(|r| r.state.angle);
    let before = || rows.iter().rev().find_map(|r| r.state.angle);
    Held { angle: now.or_else(before), on: rows.last().is_none_or(|r| r.state.screen != Some(Screen::Off)) }
}

/// Takes each decoded frame, by its place in the index.
type Out<'a> = &'a mut dyn FnMut(usize, Frame);
/// Decodes frames `from..=to` of the index, as [`RecordingDecoder::decode`] does: the pictures of `to` and of the
/// [`SHOWN_BEFORE`] before it are handed out. The flag: nothing decoded before carries on to `from`.
type Decode<'a> = &'a mut dyn FnMut(&FrameIndex, usize, usize, bool, Out<'_>) -> Result<(), String>;

/// A foldable's recording, read for the scene.
pub struct Fold {
    body: Arc<Body>,
    states: DeviceStates,
    pictures: Vec<Picture>,
    replay: Replay<Display>,
    dir: PathBuf,
    index: FrameIndex,
    /// The frame the decoder is at.
    next: Option<usize>,
    /// Whether a frame is blank, for those looked at.
    blank: HashMap<usize, bool>,
    /// The last few frames read, newest last.
    held: Vec<(usize, Arc<Frame>)>,
    /// How many frames looked at couldn't be decoded, and why the first couldn't.
    failed: Option<(usize, String)>,
}

impl Fold {
    /// The fold in the recording in `dir`. None for a body without two screens, and for a recording
    /// without the track or without pictures. An error says why one that has both is drawn without
    /// its fold.
    pub fn open(dir: &Path, manifest: &Manifest, body: &Arc<Body>) -> Result<Option<Fold>, String> {
        Fold::open_with(dir, manifest, body, |video| read_index(dir, video))
    }

    /// [`Fold::open`] with the frames a caller has read already, by whose places it then names them.
    pub fn open_with(
        dir: &Path,
        manifest: &Manifest,
        body: &Arc<Body>,
        index: impl FnOnce(&Video) -> Result<FrameIndex, String>,
    ) -> Result<Option<Fold>, String> {
        let two = body.fold.is_some() && [Display::Outer, Display::Inner].iter().all(|d| body.screen(*d).is_some());
        let Some(video) = manifest.video.as_ref().filter(|_| two) else { return Ok(None) };
        let Some(states) = read_device_states(dir, &manifest.tracks)?.filter(|s| !s.rows().is_empty()) else { return Ok(None) };
        // The manifest's are the WebM's once there is one: while the segments are there the frames are theirs.
        let pictures = if dir.join("video/index.jsonl").is_file() { segment_pictures(dir, manifest)? } else { video.pictures.clone() };
        if pictures.is_empty() {
            return Ok(None);
        }
        let shown = screens(&pictures, &manifest.device.displays, body)
            .ok_or("the recording doesn't say which of the two screens its video shows")?;
        let signs = states.rows().iter().map(|r| Sign {
            t: u64::try_from(r.t).unwrap_or(0),
            moving: r.state.moving,
            on: r.state.screen != Some(Screen::Off),
        });
        let replay = Replay::new(shown, signs);
        let index = index(video)?;
        if index.is_empty() {
            return Err("the recording's video has no frame".into());
        }
        let (body, dir) = (body.clone(), dir.to_owned());
        let (blank, held) = (HashMap::new(), Vec::new());
        Ok(Some(Fold { body, states, pictures, replay, dir, index, next: None, blank, held, failed: None }))
    }

    /// The hinge's angle at `t`, within the body's range: on the line to the next row while it moves,
    /// and where the device couldn't be read or didn't say it, the last one it said. None before that.
    pub fn angle(&self, t: u64) -> Option<f32> {
        self.held(t).hinge(&self.body, None)
    }

    fn held(&self, t: u64) -> Held {
        held_at(&self.states, t)
    }

    /// What the glasses show at `t`, the hinge at `script`'s angle where the caller moves it
    /// (`sim_body::scene::record::Pose::hinge`) and else at the recorded one.
    pub fn at(&mut self, t: u64, script: Option<f32>, decode: Decode<'_>) -> Result<Shown, String> {
        let Which { live, first, other } = self.which(t, decode)?;
        let first = first.map(|i| self.frame(i, decode)).transpose()?;
        let other = other.map(|i| self.frame(i, decode)).transpose()?;
        // Dark glass still lies the way its picture would.
        let size = |f: &Arc<Frame>| (f.width, f.height);
        let picture = picture_at(&self.pictures, t).map(|p| (p.width, p.height));
        let shape = first.as_ref().map(size).or(picture).ok_or("the recording's video has no picture")?;
        let held = self.held(t);
        let glasses = Glasses::new(&self.body, (live, shape), other.as_ref().map(size), held.hinge(&self.body, script), held.on)
            .ok_or_else(|| format!("{} has no {} screen", self.body.name, describe::display_name(live)))?;
        Ok(Shown { glasses: Some(glasses), live: first, other })
    }

    /// Which frame each glass shows at `t`, for a caller that keeps the frames itself. It decodes only where frames may be
    /// blank: in a posture change, each of them once.
    pub fn which(&mut self, t: u64, decode: Decode<'_>) -> Result<Which, String> {
        let live = self.replay.live(t, self.index.times()).ok_or("the recording's video shows no screen")?;
        let off = if live == Display::Inner { Display::Outer } else { Display::Inner };
        Ok(Which { live, first: self.glass(live, t, decode)?, other: self.glass(off, t, decode)? })
    }

    /// The frame `display`'s glass shows at `t`; none is dark glass.
    fn glass(&mut self, display: Display, t: u64, decode: Decode<'_>) -> Result<Option<usize>, String> {
        // Each turn notes the verdict of every frame it wanted, and `Replay::frame` looks back over so many only.
        loop {
            let shown = self.replay.frame(display, t, self.index.times(), |i| self.blank.get(&i).copied());
            let Some(wanted) = shown.wanted else { return Ok(shown.frame) };
            self.look(wanted, decode)?;
        }
    }

    /// What to say of the frames that couldn't be decoded.
    pub fn warning(&self) -> Option<String> {
        let (count, why) = self.failed.as_ref()?;
        Some(format!("{count} frames of the recording's fold couldn't be decoded, so a screen may show an older picture: {why}"))
    }

    /// Notes whether each frame to `wanted` is blank, from the start of its GOP or the last one noted in it (as many
    /// as are looked back over), and holds the last that isn't: the one to show.
    fn look(&mut self, wanted: usize, decode: Decode<'_>) -> Result<(), String> {
        let from = self.index.gop(wanted).start.max(wanted.saturating_sub(MAX_LOOKS));
        let first = (from..wanted).rev().find(|i| self.blank.contains_key(i)).map_or(from, |noted| noted + 1);
        let (mut seen, mut lit) = (Vec::new(), None);
        let read = self.run(first, wanted, decode, &mut |i, f| {
            let (w, h) = (f.width as usize, f.height as usize);
            let blank = !sim_core::duo::lit(&f.rgba, w, h, w * 4, BLANK_STEP);
            seen.push((i, blank));
            if !blank {
                lit = Some((i, f));
            }
        });
        self.blank.extend(seen);
        if let Some((i, f)) = lit {
            self.hold(i, f);
        }
        match read {
            // No decoder, or no one to decode for: no other frame is read either.
            Err(e) if e.starts_with("unsupported") || e == CANCELED => Err(e),
            // What can't be decoded gives way like a blank one, and is said (a damaged frame and a host too
            // busy to decode it look the same from here).
            Err(e) => {
                let unread: Vec<_> = (first..=wanted).filter(|i| !self.blank.contains_key(i)).collect();
                self.failed.get_or_insert((0, e)).0 += unread.len();
                self.blank.extend(unread.into_iter().map(|i| (i, true)));
                Ok(())
            }
            Ok(()) => {
                self.blank.entry(wanted).or_insert(true);
                Ok(())
            }
        }
    }

    /// Frame `i` of the video.
    fn frame(&mut self, i: usize, decode: Decode<'_>) -> Result<Arc<Frame>, String> {
        if let Some(at) = self.held.iter().position(|(k, _)| *k == i) {
            let entry = self.held.remove(at);
            self.held.push(entry);
        } else {
            let mut got = None;
            self.run(i, i, decode, &mut |_, f| got = Some(f))?;
            self.hold(i, got.ok_or("the recording's video has no such frame")?);
        }
        self.held.last().map(|(_, f)| f.clone()).ok_or_else(|| "no frame".to_owned())
    }

    fn hold(&mut self, i: usize, frame: Frame) {
        self.held.retain(|(k, _)| *k != i);
        if self.held.len() == HELD {
            self.held.remove(0);
        }
        self.held.push((i, Arc::new(frame)));
    }

    /// Hands `out` the frames `first..=last` of one GOP, a few decoded at a time so a caller can give up between.
    fn run(&mut self, first: usize, last: usize, decode: Decode<'_>, out: Out<'_>) -> Result<(), String> {
        let start = self.index.gop(last).start;
        // The decoder carries on from where it is, in this GOP.
        let on = self.next.take().filter(|next| (start..=first).contains(next));
        let (mut from, mut fresh) = (on.unwrap_or(start), on.is_none());
        // Each frame from `first` on is handed out; on the way there only as many as the decoder shows of a step.
        let step = |from: usize| last.min(first.max(from) + SHOWN_BEFORE).min(from + SEEK);
        let mut to = step(from);
        let (dir, pictures, times) = (&self.dir, &self.pictures, self.index.times());
        loop {
            decode(&self.index, from, to, fresh, &mut |i, f| {
                if i >= first {
                    out(i, alone(dir, pictures, times.get(i).copied().unwrap_or(0), f));
                }
            })?;
            if to == last {
                self.next = Some(last + 1);
                return Ok(());
            }
            (from, fresh) = (to + 1, false);
            to = step(from);
        }
    }
}

/// The picture in the frame at `t_ns`, without the WebM's bars around it.
pub fn alone(dir: &Path, pictures: &[Picture], t_ns: u64, frame: Frame) -> Frame {
    let Some(p) = picture_at(pictures, t_ns).filter(|p| (p.width, p.height) != (frame.width, frame.height)) else { return frame };
    // The transcode ended since the segments were read: the decoder has gone over to the WebM, whose bars
    // only the manifest of now knows, and whose times are whole milliseconds.
    let now = || {
        let manifest = Manifest::parse(&std::fs::read(dir.join("manifest.json")).ok()?).ok()?;
        picture_at(&manifest.video?.pictures, t_ns.saturating_add(500_000))?.rect.clone()
    };
    let rect = p.rect.clone().or_else(now);
    rect.and_then(|r| cut_out(&frame, &r)).unwrap_or(frame)
}

/// From when on the video shows which screen; none when one of its pictures doesn't say.
///
/// The manifest's name for it, as docs/recording-format.md has it. A recording that doesn't list the
/// device's screens (`device.displays`) can't name a picture by its shape: the body has the sizes of
/// both, so the same rule is applied to them, the one screen of the picture's shape.
fn screens(pictures: &[Picture], displays: &[DeviceDisplay], body: &Body) -> Option<Vec<(u64, Display)>> {
    let by_shape = |p: &Picture| {
        let mut fits = body.screens.iter().filter(|s| same_shape(s.px, (p.width, p.height)));
        fits.next().filter(|_| fits.next().is_none()).map(|s| s.display)
    };
    let named = |p: &Picture| match p.display.as_deref() {
        Some("outer") => Some(Display::Outer),
        Some("inner") => Some(Display::Inner),
        None if displays.is_empty() => by_shape(p),
        _ => None,
    };
    pictures.iter().map(|p| Some((p.t_ns, named(p)?))).collect()
}

/// A recording a scene shows.
pub(crate) struct Tape {
    id: String,
    /// None when it is drawn as one picture.
    pub fold: Option<Fold>,
    /// Where the fold's frames come from, opened for the first of them.
    decoder: Option<RecordingDecoder>,
    video: Option<Video>,
}

impl Tape {
    /// Recording `id` for a scene of `device`, drawn as `body`: refused for another device's. A fold
    /// that can't be drawn goes in `warnings`.
    pub fn open(s: &mut Session, id: &str, device: &str, body: &Arc<Body>, warnings: &mut Vec<String>) -> Result<Tape, String> {
        let manifest = call(s, "recording", &json!({"id": id}))?;
        recording_of(&manifest, id, device)?;
        let mut video = None;
        let open = |(dir, manifest): (PathBuf, Manifest)| {
            let fold = Fold::open(&dir, &manifest, body);
            video = manifest.video;
            fold
        };
        let fold = files(id).and_then(open).unwrap_or_else(|why| {
            warnings.push(format!("recording {id} is drawn as one picture, without its fold: {why}"));
            None
        });
        Ok(Tape { id: id.to_owned(), fold, decoder: None, video })
    }

    /// The recording's frame at or before `t_ns` on its clock.
    pub fn frame(&self, s: &mut Session, t_ns: u64) -> Result<Frame, String> {
        let shot = call(s, "recording_frame", &json!({"id": self.id, "t_ns": t_ns}))?;
        crate::scene_view::decode(&shot)
    }

    /// The recorded hinge's angle at `t_ns` ([`Fold::angle`]).
    pub fn angle(&self, t_ns: u64) -> Option<f32> {
        self.fold.as_ref()?.angle(t_ns)
    }

    /// What the glasses show at `t_ns` ([`Fold::at`]), or [`CANCELED`] once `ended` says so; none for a recording
    /// drawn as one picture.
    pub fn fold_at(&mut self, t_ns: u64, script: Option<f32>, ended: &dyn Fn() -> bool) -> Option<Result<Shown, String>> {
        let fold = self.fold.as_mut()?;
        let (dir, video, decoder) = (fold.dir.clone(), &self.video, &mut self.decoder);
        Some(fold.at(t_ns, script, &mut |index, from, to, fresh, out| {
            if ended() {
                return Err(CANCELED.into());
            }
            let decoder = match decoder {
                Some(d) => d,
                None => {
                    let video = video.as_ref().ok_or("the recording has no video")?;
                    decoder.insert(open_decoder(&dir, video)?)
                }
            };
            decoder.decode(index, from, to, fresh, out)
        }))
    }
}

/// The decoder of the recording in `dir`, `video` being what its manifest said. The transcode may have ended since:
/// then its files are the ones the manifest names now.
fn open_decoder(dir: &Path, video: &Video) -> Result<RecordingDecoder, String> {
    RecordingDecoder::open(dir, video, host_codec()).or_else(|e| {
        let now = std::fs::read(dir.join("manifest.json")).ok().and_then(|m| Manifest::parse(&m).ok()?.video);
        RecordingDecoder::open(dir, now.as_ref().ok_or(e)?, host_codec())
    })
}

/// Refuses a recording (its `manifest`, as `recording` answers it) of a device other than `device`.
pub(crate) fn recording_of(manifest: &Value, id: &str, device: &str) -> Result<(), String> {
    match manifest["device"]["id"].as_str() {
        Some(of) if of != device => Err(format!("recording {id} is of {of}, not {device}: a take shows its own device's frames")),
        _ => Ok(()),
    }
}

#[cfg(test)]
thread_local! {
    /// A test's own recordings, read on its thread in place of the process's.
    pub(crate) static RECORDINGS: std::cell::RefCell<Option<sim_api_record::testing::Recording>> = const { std::cell::RefCell::new(None) };
}

/// One of the methods that read a recording.
fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    #[cfg(test)]
    if let Some(answer) = RECORDINGS.with_borrow(|r| r.as_ref().map(|r| r.call(method, p))) {
        return answer;
    }
    crate::methods::dispatch(s, method, p)
}

/// The recording's directory and manifest.
fn files(id: &str) -> Result<(std::path::PathBuf, Manifest), String> {
    #[cfg(test)]
    if let Some(answer) = RECORDINGS.with_borrow(|r| r.as_ref().map(|r| r.open(id))) {
        return answer;
    }
    crate::record::open_recording(id)
}

// The tests drive sessions built by `methods::tests`, which need Unix sockets.
#[cfg(all(test, unix))]
pub(crate) mod tests;
