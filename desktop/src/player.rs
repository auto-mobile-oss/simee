//! Playback mode for an opened recording (#1054, docs/design/record-playback.md "The player"):
//! one [`PlaybackSession`] per open recording, holding its [`Cursor`] (the only place its time
//! lives), the transport ([`sim_recording::playback`]) and a decoder thread that hands frames to the
//! canvas. While a session is shown the stage draws its frame where the device's screen was, the
//! live controls are dimmed with the reason ([`LIVE_OFF`]), and the transport sits under the frame.
//!
//! The decoder thread is persistent: it opens the recording (its frame index, events and markers),
//! then decodes what the cursor asks for, the newest request first, and keeps the decoded GOP
//! ([`GopCache`]) so scrubbing within it is a copy and a step forward decodes one frame. What
//! decodes is a [`Source`]: in the window [`ApiSource`], whose [`sim_api::RecordingDecoder`] keeps
//! one decoder open for the session and feeds it a frame at a time; in tests a fake. The decoder
//! is [`recording_codec`]'s: on macOS VideoToolbox (`VtCodec`: H.264, and VP9 where the host
//! registers its decoder), falling back to the host's codec (ffmpeg kept running, or OpenH264)
//! for a stream it can't take (`Preferred`).
//!
//! A frame the decoder hasn't caught up with yet leaves the last one on screen, and the transport
//! says which time is coming: the cursor is the truth, the picture follows.
//!
//! In 3D (#6297, [`solid`]) the decoder thread gives each glass of the device its picture ([`Glass`]) with the frame,
//! and the stage has the compositor's slot in place of the frame ([`scene_of`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use rune::tok::{self, Theme, radius, type_};
use rune::{Drag, El, Key, KeyEvent, Pixels, SurfaceFit, Tx, col, el, row, text};
use serde_json::json;
use sim_core::form_factor::{Kind, Shape};
use sim_core::frame::Frame;
use sim_recording::playback::{self, Command, FrameIndex, GopCache, Plan, Rows};
use sim_recording::recording::events::Event as Recorded;
use sim_recording::recording::touch::{self, Gestures, Style};
use sim_recording::recording::{Manifest, Picture};
use sim_recording::timeline::{Cursor, Dir};

use crate::{Action, State, icons};

pub mod solid;

use solid::{Asked, Cuts, Device, Given, Glass, Screens, Solid};

/// Why the live controls are off while a recording plays.
pub const LIVE_OFF: &str = "Playing a recording: live controls are off";

/// What the transport buttons and keys ask for.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Command(Command),
    /// 3D or flat, whichever isn't shown.
    Toggle3d,
    /// Moves the 3D view's camera.
    Camera(solid::Move),
    /// Leave playback: the stage shows the live device again. The session closes.
    Close,
}

/// What the player needs before its first frame.
#[derive(Clone, Debug, Default)]
pub struct Opened {
    /// The recording's label, else its device's name.
    pub title: String,
    /// The recorded device's kind: the screen's outline.
    pub kind: Option<Kind>,
    pub duration_ns: u64,
    pub index: FrameIndex,
    /// The events track's rows (input, device, app) and its markers, as times.
    pub events: Vec<u64>,
    pub markers: Vec<u64>,
    /// The input track's taps, long presses and swipes, for the touch indicators (#3006).
    pub touches: Gestures,
    /// Where the device's picture lies in the video's frame over time (#6295); none when it is all of it.
    pub pictures: Vec<Picture>,
    /// The device as the 3D view draws it; none without a body for it.
    pub device: Option<Arc<Device>>,
    /// Its screens' own pixels, which the touches are in, also without a body.
    pub screens: Screens,
    /// Why the 3D view doesn't fold or hold it as recorded.
    pub warning: Option<String>,
}

/// What the decoder thread needs to cut a frame into the pictures of the device's glasses.
pub struct Cutter {
    /// The recording's folder, and where the pictures lie in its video.
    pub dir: std::path::PathBuf,
    pub pictures: Vec<Picture>,
    /// Which frame each glass of a foldable shows.
    pub fold: Option<sim_api::RecordedFold>,
}

/// Where a session's frames come from.
pub trait Source: Send + 'static {
    /// Opens the recording. Runs on the decoder thread, before anything is decoded.
    fn open(&mut self) -> Result<Opened, String>;
    /// Decodes frames `from..=to` of `index` (`fresh`: from a keyframe with the decoder reset),
    /// handing each one decoded to `out` in order, `to`'s among them: a one-shot decoder hands
    /// only that one, and a decoder that can't carry on from `from` may start earlier, at the
    /// GOP's keyframe.
    fn decode(&mut self, index: &FrameIndex, from: usize, to: usize, fresh: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String>;
    /// How its frames are cut, asked once it is open; none shows each frame whole.
    fn cutter(&mut self) -> Option<Cutter> {
        None
    }
}

/// A recording's frames through the API in this process: `open_recording` and the frame index
/// read from its files, the events through `recording_events`, and the frames through a
/// [`sim_api::RecordingDecoder`] kept open for the session. A recording that decoder can't read
/// (a WebM codec IVF can't carry) gets each frame from `recording_frame` instead.
pub struct ApiSource {
    id: String,
    decoder: Option<sim_api::RecordingDecoder>,
    cutter: Option<Cutter>,
}

/// Pages of `recording_events` read when a recording opens: 100,000 rows at most.
const EVENT_PAGES: usize = 100;

impl ApiSource {
    pub fn new(id: &str) -> ApiSource {
        ApiSource { id: id.to_owned(), decoder: None, cutter: None }
    }
}

impl Source for ApiSource {
    fn open(&mut self) -> Result<Opened, String> {
        let (dir, manifest) = sim_api::open_recording(&self.id)?;
        let video = manifest.video.as_ref().ok_or("the recording has no video")?;
        let index = playback::read_index(&dir, video)?;
        self.decoder = sim_api::RecordingDecoder::open(&dir, video, recording_codec()).ok();
        let (mut events, mut markers, mut recorded) = (Vec::new(), Vec::new(), Vec::new());
        let mut cursor: Option<String> = None;
        for _ in 0..EVENT_PAGES {
            let mut p = json!({"id": self.id, "track": "events", "limit": 1000});
            if let Some(c) = &cursor {
                p["cursor"] = json!(c);
            }
            // A recording with no events track plays without event steps.
            let Ok(page) = sim_api::call_method(&mut sim_api::Session::default(), "recording_events", &p) else { break };
            let rows = page["rows"].as_array().map_or(&[][..], Vec::as_slice);
            playback::event_times(rows, &mut events, &mut markers);
            recorded.extend(rows.iter().filter_map(|r| serde_json::from_value::<Recorded>(r.clone()).ok()));
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        let kind = manifest.device.platform.zip(manifest.device.form_factor).and_then(|(p, f)| Kind::new(p, f).ok());
        let last = index.times().last().copied().unwrap_or(0);
        let pictures = pictures(&dir, &manifest);
        let mut warning = None;
        // A track that can't be read leaves the hinge at rest, as without one.
        let states = playback::read_device_states(&dir, &manifest.tracks).unwrap_or_else(|why| {
            warning = Some(format!("How the device was held can't be read from this recording: {why}"));
            None
        });
        let states = states.unwrap_or_default();
        let device = Device::of(&manifest.device, states).map(Arc::new);
        let fold = device.as_ref().and_then(|d| {
            let fold = sim_api::RecordedFold::open_with(&dir, &manifest, &d.body, |_| Ok(index.clone()));
            fold.unwrap_or_else(|why| {
                warning.get_or_insert(format!("Drawn as one picture, without the recorded fold: {why}"));
                None
            })
        });
        self.cutter = Some(Cutter { dir, pictures: pictures.clone(), fold });
        Ok(Opened {
            title: manifest.label.clone().unwrap_or_else(|| manifest.device.name.clone()),
            kind,
            duration_ns: manifest.span.t1_ns.max(last),
            index,
            events,
            markers,
            touches: touch::gestures(&recorded),
            pictures,
            device,
            screens: Screens::of(&manifest.device),
            warning,
        })
    }

    fn decode(&mut self, index: &FrameIndex, from: usize, to: usize, fresh: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String> {
        if let Some(d) = &mut self.decoder {
            return d.decode(index, from, to, fresh, out);
        }
        let t_ns = index.get(to).ok_or("no such frame")?.t_ns;
        let answer = sim_api::call_method(&mut sim_api::Session::default(), "recording_frame", &json!({"id": self.id, "t_ns": t_ns}))?;
        let png = answer["png"].as_str().ok_or("recording_frame gave no image")?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(png).map_err(|e| format!("recording_frame's image: {e}"))?;
        out(to, sim_core::frame::decode_png(&bytes)?);
        Ok(())
    }

    fn cutter(&mut self) -> Option<Cutter> {
        self.cutter.take()
    }
}

/// Where the picture lies in the frames that play. The segments go first while they are there, as they do for
/// [`playback::read_index`] and the decoder: also beside a finished WebM, whose layout the manifest has, while
/// somebody holds the recording (#6298).
fn pictures(dir: &std::path::Path, manifest: &Manifest) -> Vec<Picture> {
    if dir.join("video/index.jsonl").is_file() {
        return playback::segment_pictures(dir, manifest).unwrap_or_default();
    }
    manifest.video.as_ref().map_or_else(Vec::new, |v| v.pictures.clone())
}

// ----- the codec -------------------------------------------------------------------------------

/// The codec a recording plays through: VideoToolbox first on macOS, the host's codec for what it
/// can't decode; the host's codec elsewhere.
pub fn recording_codec() -> Box<dyn sim_api::Codec> {
    #[cfg(target_os = "macos")]
    return Box::new(Preferred::new(Box::new(VtCodec::new()), sim_api::host_codec()));
    #[cfg(not(target_os = "macos"))]
    sim_api::host_codec()
}

/// One codec tried first, another for the streams it refuses: a stream whose start fails on the
/// first goes to the second, and so does one that fails on it mid-stream (the failed decode is
/// reported, and the player's next request starts over on the second). Another stream tries the
/// first again, and so does the stream whose fallback can't start (once per start).
#[cfg(any(target_os = "macos", test))]
pub struct Preferred {
    first: Box<dyn sim_api::Codec>,
    fallback: Box<dyn sim_api::Codec>,
    /// The stream started, and whether it runs on the fallback.
    stream: Option<(sim_api::VideoStream, bool)>,
    /// The stream the first codec failed on.
    refused: Option<sim_api::VideoStream>,
}

#[cfg(any(target_os = "macos", test))]
impl Preferred {
    pub fn new(first: Box<dyn sim_api::Codec>, fallback: Box<dyn sim_api::Codec>) -> Preferred {
        Preferred { first, fallback, stream: None, refused: None }
    }

    /// Whether the stream started runs on the fallback.
    pub fn on_fallback(&self) -> bool {
        self.stream.is_some_and(|(_, f)| f)
    }

    fn active(&mut self) -> Result<&mut dyn sim_api::Codec, String> {
        match self.stream {
            Some((_, false)) => Ok(&mut *self.first),
            Some((_, true)) => Ok(&mut *self.fallback),
            None => Err("the decoder isn't started".into()),
        }
    }

    /// A failure on the first codec sends its stream to the fallback from the next start on.
    fn failed(&mut self, e: String) -> String {
        if let Some((stream, false)) = self.stream {
            self.refused = Some(stream);
            self.first.stop();
            self.stream = None;
        }
        e
    }
}

#[cfg(any(target_os = "macos", test))]
impl sim_api::Codec for Preferred {
    fn start(&mut self, stream: sim_api::VideoStream) -> Result<(), String> {
        if self.refused != Some(stream) {
            match self.first.start(stream) {
                Ok(()) => {
                    if self.on_fallback() {
                        self.fallback.stop();
                    }
                    self.stream = Some((stream, false));
                    return Ok(());
                }
                Err(_) => {
                    self.first.stop();
                    self.refused = Some(stream);
                }
            }
        }
        match self.fallback.start(stream) {
            Ok(()) => {
                self.stream = Some((stream, true));
                Ok(())
            }
            Err(fallback_err) => {
                // The fallback can't start (a host without ffmpeg): one more try on the first
                // codec, a fresh decoder, instead of failing the stream for the rest of the
                // session. One try per failed fallback start, so a first codec that keeps
                // failing is asked once a request, never in a loop.
                self.fallback.stop();
                if self.first.start(stream).is_err() {
                    self.first.stop();
                    return Err(fallback_err);
                }
                self.refused = None;
                self.stream = Some((stream, false));
                Ok(())
            }
        }
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        let sent = self.active()?.send(unit, show);
        sent.map_err(|e| self.failed(e))
    }

    fn receive(&mut self) -> Result<Frame, String> {
        let got = self.active()?.receive();
        got.map_err(|e| self.failed(e))
    }

    fn stop(&mut self) {
        self.first.stop();
        self.fallback.stop();
        self.stream = None;
    }
}

/// VideoToolbox through `sim_encode::Decoder`, one persistent session per stream: H.264 access
/// units, and VP9 frames where `vp9` says the host decodes them. Each picture asked for comes back
/// IOSurface-backed and is copied out as RGBA (the frame cache and the canvas hold RGBA frames;
/// handing the surface to the canvas without the copy is a follow-up).
#[cfg(target_os = "macos")]
pub struct VtCodec {
    decoder: Option<(sim_api::VideoStream, sim_encode::Decoder)>,
    shown: std::collections::VecDeque<Frame>,
    /// Whether VideoToolbox decodes VP9 here (a test makes it say no).
    vp9: fn() -> bool,
}

#[cfg(target_os = "macos")]
impl Default for VtCodec {
    fn default() -> VtCodec {
        VtCodec::new()
    }
}

#[cfg(target_os = "macos")]
impl VtCodec {
    pub fn new() -> VtCodec {
        VtCodec::with_vp9(sim_encode::vp9_available)
    }

    fn with_vp9(vp9: fn() -> bool) -> VtCodec {
        VtCodec { decoder: None, shown: Default::default(), vp9 }
    }
}

#[cfg(target_os = "macos")]
impl sim_api::Codec for VtCodec {
    fn start(&mut self, stream: sim_api::VideoStream) -> Result<(), String> {
        use sim_core::ivf::Fourcc;
        if self.decoder.as_ref().is_some_and(|(s, _)| *s == stream) {
            return Ok(());
        }
        self.stop();
        let decoder = match stream.fourcc {
            Fourcc::H264 => sim_encode::Decoder::new(),
            Fourcc::Vp9 if (self.vp9)() => sim_encode::Decoder::vp9(stream.width, stream.height).map_err(|e| e.to_string())?,
            Fourcc::Vp9 => return Err("unsupported: VideoToolbox has no VP9 decoder on this host".into()),
            other => return Err(format!("unsupported: VideoToolbox decoding {other:?}")),
        };
        self.decoder = Some((stream, decoder));
        Ok(())
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        let (_, decoder) = self.decoder.as_mut().ok_or("the decoder isn't started")?;
        let picture = decoder.decode_picture(unit, show).map_err(|e| e.to_string())?;
        if show {
            let picture = picture.ok_or("VideoToolbox gave no picture")?;
            let (width, height) = picture.size();
            let rgba = picture.rgba().map_err(|e| e.to_string())?;
            self.shown.push_back(Frame { width, height, rgba });
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, String> {
        self.shown.pop_front().ok_or_else(|| "no picture was asked for".into())
    }

    fn stop(&mut self) {
        self.decoder = None;
        self.shown.clear();
    }
}

// ----- the decoder thread ---------------------------------------------------------------------

/// What the decoder thread tells the window.
enum Event {
    Opened(Result<Box<Opened>, String>),
    /// `glass`: its pictures for the 3D view, where that was asked for, and `warning`: what is wrong with them.
    Frame {
        index: usize,
        frame: Arc<Frame>,
        glass: Option<Glass>,
        warning: Option<String>,
    },
    Failed {
        index: usize,
        error: String,
    },
}

/// A frame to decode, and whether the 3D view's pictures are wanted with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Want {
    index: usize,
    solid: bool,
}

#[derive(Default)]
struct Inbox {
    /// The newest frame asked for: an older one not yet started is dropped.
    want: Option<Want>,
    quit: bool,
}

#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    ask: Condvar,
    events: Mutex<Vec<Event>>,
    /// Signaled with each event (the tests wait on it; the window is woken instead).
    told: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    fn post(&self, event: Event, wake: &dyn Fn()) {
        lock(&self.events).push(event);
        self.told.notify_all();
        wake();
    }
}

/// The handle on a session's decoder thread. Dropping it ends the thread once its decode in
/// progress (if any) finishes.
struct Decoder {
    shared: Arc<Shared>,
}

impl Decoder {
    fn spawn(mut source: Box<dyn Source>, wake: Box<dyn Fn() + Send>) -> Decoder {
        let shared = Arc::new(Shared::default());
        let inner = shared.clone();
        let spawned = std::thread::Builder::new().name("simee-player".into()).spawn(move || run(&mut *source, &inner, &*wake));
        if let Err(e) = spawned {
            shared.post(Event::Opened(Err(format!("the decoder thread: {e}"))), &|| {});
        }
        Decoder { shared }
    }

    fn want(&self, want: Want) {
        lock(&self.shared.inbox).want = Some(want);
        self.shared.ask.notify_one();
    }

    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *lock(&self.shared.events))
    }

    /// Waits up to `timeout` for an event: for tests, which have no window to wake.
    #[cfg(test)]
    fn wait(&self, timeout: Duration) {
        let events = lock(&self.shared.events);
        if events.is_empty() {
            let _ = self.shared.told.wait_timeout(events, timeout);
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        lock(&self.shared.inbox).quit = true;
        self.shared.ask.notify_one();
    }
}

/// The decoder thread: opens the recording, then serves the newest frame asked for until quit.
fn run(source: &mut dyn Source, shared: &Shared, wake: &dyn Fn()) {
    let opened = source.open();
    let index = opened.as_ref().ok().map(|o| o.index.clone());
    shared.post(Event::Opened(opened.map(Box::new)), wake);
    let Some(index) = index else { return };
    let mut cache: GopCache<Arc<Frame>> = GopCache::new(playback::MAX_HELD_FRAMES);
    let (mut cutter, mut cuts) = (source.cutter(), Cuts::default());
    loop {
        let Want { index: target, solid } = {
            let mut inbox = lock(&shared.inbox);
            loop {
                if inbox.quit {
                    return;
                }
                if let Some(t) = inbox.want.take() {
                    break t;
                }
                inbox = shared.ask.wait(inbox).unwrap_or_else(|p| p.into_inner());
            }
        };
        if !solid {
            cuts.clear();
        }
        // The other glass's picture first: the decoder then goes on from the frame that plays.
        let glass = solid.then(|| cut(source, &index, &mut cache, cutter.as_mut(), &mut cuts, target)).transpose();
        let event = match glass.and_then(|glass| Ok((serve(source, &index, &mut cache, target)?, glass))) {
            Ok((frame, glass)) => {
                let fold = cutter.as_ref().filter(|_| solid).and_then(|c| c.fold.as_ref());
                Event::Frame { index: target, frame, glass, warning: fold.and_then(sim_api::RecordedFold::warning) }
            }
            Err(error) => {
                cache.reset_decoder();
                Event::Failed { index: target, error }
            }
        };
        shared.post(event, wake);
    }
}

/// Frame `target`, from the cache or decoded into it.
fn serve(source: &mut dyn Source, index: &FrameIndex, cache: &mut GopCache<Arc<Frame>>, target: usize) -> Result<Arc<Frame>, String> {
    let (from, fresh) = match cache.plan(index, target) {
        Plan::Copy(i) => return cache.get(i).cloned().ok_or_else(|| "the held frame went".to_owned()),
        Plan::Decode { from, fresh, .. } => (from, fresh),
    };
    let mut got = None;
    source.decode(index, from, target, fresh, &mut |i, frame| {
        cache.set_max_held(playback::held_frames(frame.width, frame.height));
        let frame = Arc::new(frame);
        cache.put(index, i, frame.clone());
        if i == target {
            got = Some(frame);
        }
    })?;
    got.ok_or_else(|| "the decoder gave no frame for that time".to_owned())
}

/// The pictures of the device's glasses at frame `target`. A fold that can't be followed there shows that frame alone.
fn cut(
    source: &mut dyn Source,
    index: &FrameIndex,
    cache: &mut GopCache<Arc<Frame>>,
    cutter: Option<&mut Cutter>,
    cuts: &mut Cuts,
    target: usize,
) -> Result<Glass, String> {
    let Some(Cutter { dir, pictures, fold }) = cutter else {
        return Ok(Glass { live: None, first: serve(source, index, cache, target)?, other: None });
    };
    let t_ns = index.times().get(target).copied().unwrap_or(0);
    let which = fold.as_mut().and_then(|fold| {
        // Every frame comes through the cache, so the fold's search and the player share one decoder.
        let found = fold.which(t_ns, &mut |_, from, to, _, out| {
            for i in from..=to {
                let frame = serve(source, index, cache, i).inspect_err(|_| cache.reset_decoder())?;
                if i + LOOKED_AT >= to {
                    out(i, (*frame).clone());
                }
            }
            Ok(())
        });
        found.ok()
    });
    let mut picture = |i: usize| {
        cuts.get(i, || {
            let frame = serve(source, index, cache, i)?;
            let t_ns = index.times().get(i).copied().unwrap_or(0);
            let whole = playback::picture_at(pictures, t_ns).is_none_or(|p| (p.width, p.height) == (frame.width, frame.height));
            Ok(if whole { frame } else { Arc::new(sim_api::picture_alone(dir, pictures, t_ns, (*frame).clone())) })
        })
    };
    // An older picture that can't be decoded is dark glass; the frame asked for has to be there.
    let other = which.and_then(|w| w.other).and_then(|i| picture(i).ok());
    let first = picture(which.and_then(|w| w.first).unwrap_or(target))?;
    Ok(Glass { live: which.map(|w| w.live), first, other })
}

/// How many frames before the one a fold's search asks for it may look at: `RecordingDecoder::decode`'s contract.
const LOOKED_AT: usize = 8;

// ----- one open recording ---------------------------------------------------------------------

/// One open recording.
pub struct PlaybackSession {
    pub id: String,
    /// `None` until the decoder thread has opened the recording.
    pub opened: Option<Opened>,
    /// Why it didn't open, or why the last frame asked for didn't decode.
    pub error: Option<String>,
    pub cursor: Cursor,
    /// The frame on screen, and its place in the frame index.
    pub pixels: Pixels,
    pub shown: Option<usize>,
    /// The frame last asked of the decoder, and when.
    asked: Option<(Want, Instant)>,
    /// The last frame the decoder couldn't give, and how often it was asked: [`TRIES`] times at most.
    failed: Option<(Want, u32)>,
    /// Where the last tick left the cursor: where it is elsewhere by the next one, somebody moved it.
    ticked: u64,
    /// The frame a seek went to, until it or a later one is there.
    sought: Option<usize>,
    /// What the decoder thread says of the fold's pictures.
    fold_said: Option<String>,
    decoder: Option<Decoder>,
    /// The window's time at the last tick while playing.
    played_at: Option<f64>,
    /// How long each frame asked for took to reach the session: the click-to-frame latency.
    pub frame_times: Vec<Duration>,
    /// The recording's timeline under the transport (#1066): its lanes move this session's cursor.
    pub timeline: Option<crate::timeline::Timeline>,
    /// Its events, log lines and flows as the Events, Logs and Network panes list them (#1056).
    pub recorded: Option<crate::events::Recorded>,
    /// How the touch indicators look, or `None` for none (#3006). On by default; drawn over the
    /// frame on the host, so the recording itself never changes.
    pub touches: Option<Style>,
    /// What the window asks of the 3D view, told before each tick ([`poll`]).
    pub wish: Wish,
    /// The 3D view, from the first time it is shown on.
    pub solid: Option<Solid>,
    /// Whether it shows, as soon as its pictures are there; else why not, where that isn't simply as asked.
    pub shows: Result<(), Option<&'static str>>,
    /// The frame on screen, while 3D shows it and `pixels` still has an older one.
    flat: Option<Arc<Frame>>,
    /// A headless scene's pictures.
    still: Option<Glass>,
    /// The script in the Storyboard pane, for the 3D view's camera.
    pub script: Option<Arc<crate::storyboard::Source>>,
}

/// How often a frame that doesn't decode is asked for while the cursor stays on it: a host too busy the first time
/// may have it the next, and a damaged one never comes.
const TRIES: u32 = 2;

/// What a window asks of the 3D view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wish {
    pub asked: Asked,
    /// The window's compositor can draw it, and draws on a CPU.
    pub supported: bool,
    pub software: bool,
    /// The system asks for less motion.
    pub less_motion: bool,
}

impl PlaybackSession {
    /// Opens recording `id` from `source` on a new decoder thread; `wake` wakes the window when
    /// the thread has something.
    pub fn open(id: &str, source: Box<dyn Source>, wake: Box<dyn Fn() + Send>) -> PlaybackSession {
        PlaybackSession { decoder: Some(Decoder::spawn(source, wake)), ..PlaybackSession::empty(id) }
    }

    fn empty(id: &str) -> PlaybackSession {
        PlaybackSession {
            id: id.to_owned(),
            opened: None,
            error: None,
            cursor: Cursor::new(0),
            pixels: Pixels::new(),
            shown: None,
            asked: None,
            failed: None,
            ticked: 0,
            sought: None,
            fold_said: None,
            decoder: None,
            played_at: None,
            frame_times: Vec::new(),
            timeline: None,
            recorded: None,
            touches: Some(Style::default()),
            wish: Wish::default(),
            solid: None,
            shows: Err(None),
            flat: None,
            still: None,
            script: None,
        }
    }

    /// A headless scene's session: opened, `frame` on screen at `t_ns`, no decoder.
    pub fn fixed(id: &str, opened: Opened, frame: &Frame, t_ns: u64) -> PlaybackSession {
        let mut s = PlaybackSession::empty(id);
        s.cursor = Cursor::new(opened.duration_ns);
        s.cursor.seek(t_ns);
        s.shown = opened.index.frame_at(t_ns);
        s.pixels.set(frame.width, frame.height, frame.rgba.clone());
        s.opened = Some(opened);
        s
    }

    /// Applies a transport command. Returns whether anything changed.
    pub fn command(&mut self, command: Command) -> bool {
        let Some(o) = &self.opened else { return false };
        let rows = Rows { frames: o.index.times(), events: &o.events, markers: &o.markers };
        playback::apply(&mut self.cursor, command, rows)
    }

    /// The frame the cursor is on.
    pub fn wanted(&self) -> Option<usize> {
        self.opened.as_ref().and_then(|o| o.index.frame_at(self.cursor.t_ns))
    }

    /// The time of the frame the cursor wants while the one on screen isn't it yet.
    pub fn behind(&self) -> Option<u64> {
        let want = self.wanted()?;
        (self.shown != Some(want)).then(|| self.opened.as_ref().and_then(|o| o.index.get(want)).map_or(0, |f| f.t_ns))
    }

    /// One window poll at `t` seconds: takes what the decoder gave, moves a playing cursor on by
    /// the time since the last tick, and asks for the frame at the cursor. Returns whether
    /// anything drawn changed.
    pub fn tick(&mut self, t: f64) -> bool {
        let mut changed = false;
        for event in self.decoder.as_ref().map(Decoder::take).unwrap_or_default() {
            changed = true;
            match event {
                Event::Opened(Ok(o)) => {
                    // A session told to play before it opened (a scene's) plays from the start.
                    let playing = self.cursor.playing;
                    self.cursor = Cursor::new(o.duration_ns);
                    self.cursor.playing = playing;
                    self.opened = Some(*o);
                }
                Event::Opened(Err(e)) => self.error = Some(format!("Can't open the recording: {e}")),
                Event::Frame { index, frame, glass, warning } => {
                    // Without glasses the fold wasn't looked at.
                    if glass.is_some() {
                        self.fold_said = warning;
                    }
                    if let (Some(solid), Some(glass)) = (&mut self.solid, glass.filter(|_| self.shows.is_ok())) {
                        solid.show(index, glass);
                    }
                    self.flat = Some(frame);
                    self.shown = Some(index);
                    self.failed = None;
                    self.error = None;
                    if let Some((asked, at)) = self.asked.filter(|(w, _)| w.index == index) {
                        self.frame_times.push(at.elapsed());
                        self.asked = self.asked.filter(|_| asked.index != index);
                    }
                }
                Event::Failed { index, error } => {
                    self.error = Some(format!("Can't show that frame: {error}"));
                    if let Some((want, _)) = self.asked.take_if(|(w, _)| w.index == index) {
                        let before = self.failed.filter(|(w, _)| *w == want).map_or(0, |(_, tries)| tries);
                        self.failed = Some((want, before + 1));
                    }
                }
            }
        }
        self.look_for_a_seek();
        if self.cursor.playing && self.opened.is_some() {
            // Rounded, not cut: the capture clock adds `1/fps` a frame, so a step comes a rounding
            // error short (0.4 - 0.30000000000000004), and cut it would leave a playing cursor a
            // nanosecond before the frame it should show.
            if let Some(before) = self.played_at {
                changed |= self.cursor.advance(((t - before).max(0.0) * 1e9).round() as u64);
            }
            self.played_at = Some(t);
        } else {
            self.played_at = None;
        }
        self.ticked = self.cursor.t_ns;
        changed |= self.arrange(t);
        changed |= self.draw(t);
        self.request();
        changed
    }

    /// Notes a cursor that was moved since the last tick, by whatever moved it, and forgets a seek that is over.
    fn look_for_a_seek(&mut self) {
        let wanted = self.wanted();
        if self.cursor.t_ns != self.ticked {
            (self.ticked, self.sought) = (self.cursor.t_ns, wanted);
        }
        // A loop may have gone back from there meanwhile.
        self.sought = self.sought.filter(|n| self.shown.is_none_or(|shown| shown < *n) && wanted >= Some(*n));
    }

    /// What is wrong with the recorded fold, for the 3D view to say.
    pub fn fold_warning(&self) -> Option<&str> {
        self.fold_said.as_deref().or_else(|| self.opened.as_ref()?.warning.as_deref())
    }

    /// Settles whether the 3D view shows. Flat, it lets go of its pictures.
    fn arrange(&mut self, now: f64) -> bool {
        let Some(o) = &self.opened else { return false };
        let w = self.wish;
        let shows = solid::shows(w.asked, w.supported, w.software, o.device.is_some());
        let changed = shows != self.shows;
        self.shows = shows;
        match (shows, &o.device) {
            (Ok(()), Some(device)) => {
                let solid = self.solid.get_or_insert_with(|| Solid::new(device.clone()));
                solid.set_still(w.less_motion);
                solid.set_script(self.script.as_deref(), now);
                if let (None, Some(shown), Some(still)) = (solid.index(), self.shown, &self.still) {
                    solid.show(shown, still.clone());
                }
            }
            _ => self.solid.iter_mut().for_each(Solid::clear),
        }
        changed
    }

    /// Works out what the 3D view draws at `now`, and sees to it that `pixels` are the frame's while it doesn't show.
    fn draw(&mut self, now: f64) -> bool {
        self.look_for_a_seek();
        let mut changed = false;
        if let (Some(solid), Some(o), Ok(())) = (&mut self.solid, &self.opened, self.shows) {
            let given = Given {
                cursor: self.cursor.t_ns,
                ran: self.cursor.playing && self.sought.is_none(),
                times: o.index.times(),
                pictures: &o.pictures,
                touches: &o.touches,
                style: self.touches.as_ref(),
            };
            changed = solid.update(&given, now);
        }
        if self.played().is_none()
            && let Some(frame) = self.flat.take()
        {
            self.pixels.set(frame.width, frame.height, frame.rgba.clone());
            changed = true;
        }
        changed
    }

    /// What the 3D view draws; none while the flat frame shows.
    pub fn played(&self) -> Option<&simee_scene::gpu::played::Played> {
        self.solid.as_ref().filter(|_| self.shows.is_ok()).and_then(Solid::played)
    }

    /// Moves the 3D view's camera; whether it shows.
    pub fn camera(&mut self, m: solid::Move, now: f64) -> bool {
        self.with_solid(now, |s| s.go(m, now))
    }

    /// Changes the 3D view while it shows, and draws it anew at once; whether it shows.
    fn with_solid(&mut self, now: f64, change: impl FnOnce(&mut Solid)) -> bool {
        let shows = self.played().is_some();
        if let Some(solid) = self.solid.as_mut().filter(|_| shows) {
            change(solid);
            self.draw(now);
        }
        shows
    }

    /// Whether the 3D view's camera is on its way, and needs the window to keep ticking.
    pub fn moving(&self, now: f64) -> bool {
        self.played().is_some() && self.solid.as_ref().is_some_and(|s| s.moving(now))
    }

    /// The frame at the cursor, for the view that shows.
    fn want(&self) -> Option<Want> {
        self.wanted().map(|index| Want { index, solid: self.shows.is_ok() })
    }

    /// Whether `want` failed so often that it isn't asked for again until the cursor is on another frame.
    fn gave_up(&self, want: Want) -> bool {
        self.failed.is_some_and(|(w, tries)| w == want && tries >= TRIES)
    }

    /// Asks the decoder for the frame at the cursor, unless it is on screen, already asked for or given up.
    fn request(&mut self) {
        let (Some(want), Some(decoder)) = (self.want(), &self.decoder) else { return };
        if self.failed.is_some_and(|(w, _)| w.index != want.index) {
            // The cursor moved on: what was said of that frame is over too, also where this one is on screen already.
            (self.failed, self.error) = (None, None);
        }
        // One asked for with its glasses' pictures is as good where those aren't wanted any more.
        let coming = |(w, _): (Want, _)| w.index == want.index && w.solid >= want.solid;
        if self.has(want.index) || self.gave_up(want) || self.asked.is_some_and(coming) {
            return;
        }
        decoder.want(want);
        self.asked = Some((want, Instant::now()));
    }

    /// Whether frame `index` is there, in the view that shows.
    fn has(&self, index: usize) -> bool {
        self.shown == Some(index) && (self.shows.is_err() || self.solid.as_ref().is_some_and(|s| s.index() == Some(index)))
    }

    /// Whether the frame for the cursor's time is what the canvas draws (#2163): opened, and the
    /// cursor's frame on screen or known not to decode. A session with no decoder (a fixed scene's)
    /// is always settled. A headless `--settle` capture holds each frame on this
    /// ([`Player::settled`]), so frame N shows the recording at time N however long it decodes.
    pub fn settled(&self) -> bool {
        if self.decoder.is_none() {
            return true;
        }
        if self.opened.is_none() {
            return self.error.is_some();
        }
        self.want().is_none_or(|w| self.has(w.index) || self.gave_up(w))
    }

    /// Whether the window should keep ticking on its own: while playing. (A decode in flight
    /// wakes the window when it lands.)
    pub fn playing(&self) -> bool {
        self.cursor.playing
    }

    /// The screen's outline: the recorded device's.
    pub fn shape(&self) -> Shape {
        self.opened.as_ref().and_then(|o| o.kind).map_or(Shape::Rounded, |k| k.profile().shape)
    }

    #[cfg(test)]
    fn wait(&self, timeout: Duration) {
        if let Some(d) = &self.decoder {
            d.wait(timeout);
        }
    }
}

// ----- the window's sessions ------------------------------------------------------------------

/// What makes a recording's source.
pub type Opener = fn(&str) -> Box<dyn Source>;

/// The window's open recordings, one session each, and the one the stage shows.
#[derive(Default)]
pub struct Player {
    sessions: BTreeMap<String, PlaybackSession>,
    shown: Option<String>,
    /// The API in the window, a fake in tests; none in headless scenes, where nothing opens.
    opener: Option<Opener>,
    waker: Option<rune::Waker>,
    /// 3D or flat, for every recording.
    pub asked: Asked,
}

impl Player {
    /// The live window's player: recordings open through the API, and the decoder threads wake it.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.connect_with(|id| Box::new(ApiSource::new(id)), Some(waker));
    }

    pub(crate) fn connect_with(&mut self, opener: Opener, waker: Option<rune::Waker>) {
        self.opener = Some(opener);
        self.waker = waker;
    }

    /// Opens recording `id` (or shows it, when it is open already) on the stage. False when
    /// nothing can open it (a headless scene).
    pub fn open(&mut self, id: &str) -> bool {
        if !self.sessions.contains_key(id) {
            let Some(opener) = self.opener else { return false };
            let waker = self.waker.clone();
            let wake: Box<dyn Fn() + Send> = Box::new(move || waker.iter().for_each(|w| w()));
            self.sessions.insert(id.to_owned(), PlaybackSession::open(id, opener(id), wake));
        }
        self.shown = Some(id.to_owned());
        true
    }

    /// Puts a session in the window and shows it (headless scenes).
    pub fn show(&mut self, session: PlaybackSession) {
        self.shown = Some(session.id.clone());
        self.sessions.insert(session.id.clone(), session);
    }

    /// Closes the session shown: its decoder thread ends.
    pub fn close(&mut self) {
        if let Some(id) = self.shown.take() {
            self.sessions.remove(&id);
        }
    }

    pub fn shown(&self) -> Option<&PlaybackSession> {
        self.shown.as_ref().and_then(|id| self.sessions.get(id))
    }

    pub fn shown_mut(&mut self) -> Option<&mut PlaybackSession> {
        self.shown.as_ref().and_then(|id| self.sessions.get_mut(id))
    }

    /// Whether a recording can open here: not in a headless scene.
    pub fn can_open(&self) -> bool {
        self.opener.is_some()
    }

    /// Whether the stage shows a recording.
    pub fn showing(&self) -> bool {
        self.shown().is_some()
    }

    /// Whether what the stage draws is settled: the shown session's frame is the cursor's
    /// ([`PlaybackSession::settled`]), or no recording is shown. Sessions not shown don't count.
    pub fn settled(&self) -> bool {
        self.shown().is_none_or(PlaybackSession::settled)
    }
}

/// `Action::OpenRecording`: the Recordings pane's row is selected and the recording plays on the
/// stage.
pub fn open(s: &mut State, id: &str) {
    s.debug.recordings.select(id);
    if s.player.open(id)
        && let Some(p) = s.player.shown_mut()
        && p.timeline.is_none()
    {
        p.timeline = Some(crate::timeline::Timeline::open(id, 0, s.api, s.waker.clone()));
        p.recorded = Some(crate::events::Recorded::open(id, s.api, s.waker.clone()));
    }
}

/// `Action::Playback`, at `now` on the window's clock.
pub fn apply(s: &mut State, op: Op, now: f64) {
    match op {
        Op::Close => s.player.close(),
        Op::Command(c) => {
            if let Some(p) = s.player.shown_mut() {
                p.command(c);
            }
        }
        Op::Toggle3d => {
            let Some(p) = s.player.shown() else { return };
            let asked = if p.shows.is_ok() { Asked::Flat } else { Asked::Solid };
            let has_body = p.opened.as_ref().is_none_or(|o| o.device.is_some());
            if let Err(Some(why)) = solid::shows(asked, s.scene.view3d.supported, false, has_body) {
                s.status = Some(why.into());
                return;
            }
            s.player.asked = asked;
        }
        Op::Camera(m) => {
            if let Some(p) = s.player.shown_mut() {
                p.camera(m, now);
            }
        }
    }
}

/// One window poll: the shown session ticks; a playing one, and one whose camera moves, asks for the next tick.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let wish = Wish {
        asked: s.player.asked,
        supported: s.scene.view3d.supported,
        software: crate::scene::software(),
        less_motion: crate::scene::envfx::reduced(s),
    };
    let script = crate::storyboard::for_recording(s);
    let Some(p) = s.player.shown_mut() else { return false };
    (p.wish, p.script) = (wish, script);
    let changed = p.tick(t);
    if p.playing() || p.moving(t) {
        tx.wake_after(Duration::from_millis(16));
    }
    changed
}

/// The recorded device the window's compositor draws this frame; none gives its GPU memory back.
pub fn scene_of(s: &State) -> Option<simee_scene::gpu::played::Played> {
    s.player.shown().filter(|_| s.visible && on_stage(s))?.played().cloned()
}

/// Whether the stage shows the recording, not a host page or the note that the device is in a pop-out.
fn on_stage(s: &State) -> bool {
    crate::placement::open_page(s).is_none() && !s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u))
}

/// ⌘3 and the view's shortcuts while a recording shows: whether the player took `action`. A recording's device is
/// neither flipped nor spun.
pub fn takes(s: &mut State, action: &Action, now: f64) -> bool {
    use crate::scene::{Command as View3d, Preset};
    if !s.player.showing() {
        return false;
    }
    match action {
        Action::ToggleView3d => apply(s, Op::Toggle3d, now),
        // Out of sight the camera stays as it is.
        Action::View3d(_) if !on_stage(s) => {}
        Action::View3d(View3d::FaceOn) => apply(s, Op::Camera(solid::Move::Look(Preset::Face)), now),
        Action::View3d(View3d::View(view)) => apply(s, Op::Camera(solid::Move::Look(*view)), now),
        Action::View3d(View3d::Flip | View3d::Spin(_)) => {}
        _ => return false,
    }
    true
}

/// The transport's keys while a recording is shown (Escape leaves playback). Shortcuts with ⌘,
/// ⌥ or Ctrl are the window's.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.player.showing() || s.palette.open || k.mods.cmd || k.mods.alt || k.mods.ctrl {
        return false;
    }
    let key = match &k.key {
        Key::Escape => {
            s.actions.push(Action::Playback(Op::Close));
            tx.request_poll();
            return true;
        }
        Key::Left => playback::Key::Left,
        Key::Right => playback::Key::Right,
        Key::Home => playback::Key::Home,
        Key::End => playback::Key::End,
        Key::Text(t) if t == " " => playback::Key::Space,
        Key::Text(t) => {
            let mut chars = t.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    let solid = on_stage(s) && s.player.shown().is_some_and(|p| p.played().is_some());
                    if let Some(m) = solid::move_for(c, k.mods.shift).filter(|_| solid) {
                        s.actions.push(Action::Playback(Op::Camera(m)));
                        tx.request_poll();
                        return true;
                    }
                    playback::Key::Char(c)
                }
                _ => return false,
            }
        }
        _ => return false,
    };
    let Some(command) = playback::command_for(key, k.mods.shift) else { return false };
    s.actions.push(Action::Playback(Op::Command(command)));
    tx.request_poll();
    true
}

// ----- the canvas -----------------------------------------------------------------------------

fn push(op: Op) -> impl Fn(&mut State) + 'static {
    move |s: &mut State| s.actions.push(Action::Playback(op.clone()))
}

fn command(c: Command) -> impl Fn(&mut State) + 'static {
    push(Op::Command(c))
}

/// The stage in playback: what plays and that the live controls are off, the frame at the
/// cursor, the transport, and the timeline with its `hidden` lanes left out.
pub fn canvas(p: &PlaybackSession, hidden: &[sim_recording::timeline::Track], dark: bool, t: Theme) -> El {
    let title = p.opened.as_ref().map_or_else(|| p.id.clone(), |o| o.title.clone());
    let banner = row()
        .key("playback-banner")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            row()
                .key("playback-badge")
                .px(8.0)
                .h(22.0)
                .center_y()
                .radius(radius::SM)
                .fill(tok::accent(0, true))
                .child(text("Playback").font(type_::LABEL).color(rune::Color::WHITE)),
        )
        .child(text(title.clone()).key("playback-title").font(type_::TITLE).color(t.text).truncate())
        .child(el().grow(1.0))
        .child(text(LIVE_OFF).key("playback-live-off").font(type_::LABEL).color(t.text_secondary).truncate())
        .child(crate::debug::icon_button("playback-close", &icons::CLOSE, "Back to the live device (Esc)", false, t, push(Op::Close)));
    let frame = match (&p.error, p.shown) {
        (_, Some(_)) if p.played().is_some() => slot(p, &title),
        (_, Some(_)) => {
            let (w, h) = p.pixels.size();
            let ratio = w as f32 / h.max(1) as f32;
            el().key("playback-frame")
                // An image to UI Automation: named, or Accessibility Insights flags it (#2026).
                .label(format!("Recording frame: {title}"))
                .aspect_fit(ratio)
                .radius(crate::view::screen_radius(p.shape(), 10_000.0))
                .pixels_fit(&p.pixels, SurfaceFit::Fill)
                .children(touch_layer(p))
        }
        (Some(e), None) => text(e.clone()).key("playback-error").font(type_::BODY).color(t.text_secondary).wrap(),
        (None, None) => text("Opening the recording…").key("playback-opening").font(type_::BODY).color(t.text_secondary),
    };
    let stage = col().key("playback-stage").w_full().grow(1.0).min_h(0.0).center().child(frame);
    let mut out = col().key("playback").w_full().grow(1.0).min_h(0.0).gap(10.0).child(banner).child(stage);
    if let Some(e) = p.error.as_ref().filter(|_| p.shown.is_some()) {
        out = out.child(text(e.clone()).key("playback-error").font(type_::LABEL).color(t.text_secondary).truncate());
    }
    if let Some(said) = p.played().and(p.solid.as_ref()).and_then(Solid::said) {
        out = out.child(text(said.to_owned()).key("playback-script").font(type_::LABEL).color(t.text_secondary).truncate());
    }
    if let Some(why) = p.played().and(p.fold_warning()) {
        out = out.child(text(why.to_owned()).key("playback-fold").font(type_::LABEL).color(t.text_secondary).truncate());
    }
    out = out.child(transport(p, t));
    match &p.timeline {
        Some(tl) => out.child(crate::timeline::view(tl, &p.cursor, hidden, t, dark, crate::timeline::WINDOW)),
        None => out,
    }
}

/// The 3D view in the frame's place: the compositor draws the device in it, a drag, a scroll and a pinch move the
/// camera, and the touches lie over it.
fn slot(p: &PlaybackSession, title: &str) -> El {
    let change = |s: &mut State, now: f64, f: &dyn Fn(&mut Solid)| s.player.shown_mut().is_some_and(|p| p.with_solid(now, f));
    let grabbing = p.solid.as_ref().is_some_and(Solid::grabbing);
    let touches = p.solid.as_ref().zip(p.touches.as_ref()).and_then(|(solid, style)| solid.touches(style));
    rune::effect(simee_scene::gpu::played::MARK)
        .key("playback-3d")
        .label(format!("Recording in 3D: {title}"))
        .w_full()
        .h_full()
        .effect_backdrop(true)
        .cursor(if grabbing { rune::Cursor::Grabbing } else { rune::Cursor::Grab })
        .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            let new = s.player.shown_mut().and_then(|p| p.solid.as_mut()).is_some_and(|v| v.resize([r[2], r[3]]));
            if !new {
                tx.live_only();
                return;
            }
            change(s, tx.clock(), &|_| {});
        })
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            let (mods, now) = (tx.mods(), tx.clock());
            change(s, now, &|v| v.drag(d.phase, [d.dx, d.dy], mods, now));
            tx.request_poll();
        })
        .on_wheel(move |s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            let now = tx.clock();
            tx.request_poll();
            change(s, now, &|v| v.wheel(&e, now))
        })
        .on_magnify(move |s: &mut State, e: rune::MagnifyEvent, tx: &mut Tx| {
            let now = tx.clock();
            tx.request_poll();
            change(s, now, &|v| v.magnify(&e, now))
        })
        .children(touches)
}

/// The 3D view's switch, and while it shows the button that lets the camera follow the device again.
fn view_buttons(p: &PlaybackSession, t: Theme) -> Vec<El> {
    let why = match (p.opened.is_some(), p.shows) {
        (false, _) => Some("Opening the recording…"),
        // Slow is no reason not to ask for it.
        (_, Err(Some(why))) if why != solid::SLOW => Some(why),
        _ => None,
    };
    let label = crate::view::view3d_label();
    let cube = crate::view::toggle_button("playback-view3d", &crate::view::CUBE, &label, p.shows.is_ok(), why, t);
    let cube = match p.shows {
        Err(Some(slow)) if why.is_none() => cube.help(format!("{label}. {slow}")),
        _ => cube,
    };
    let mut out = vec![if why.is_some() { cube } else { cube.on_press(push(Op::Toggle3d)) }];
    if let Some(solid) = p.solid.as_ref().filter(|_| p.shows.is_ok()) {
        let label = if solid.has_script() { "Follow the script (C)" } else { "Follow the device (C)" };
        let follow = crate::view::toggle_button("playback-follow", &icons::EYE, label, solid.follows(), None, t);
        out.push(follow.on_press(push(Op::Camera(solid::Move::Follow))));
    }
    out
}

/// The touch indicators at the cursor, drawn over the frame (#3006): rings and swipe trails from
/// the recording's input events, nothing when the style is off or no gesture is on screen.
fn touch_layer(p: &PlaybackSession) -> Option<El> {
    let (style, opened) = (p.touches.as_ref()?, p.opened.as_ref()?);
    let (w, h) = p.pixels.size();
    let t_ns = p.shown.and_then(|n| opened.index.times().get(n).copied());
    let picture = t_ns.and_then(|t| playback::picture_at(&opened.pictures, t));
    let since = t_ns.map_or(0, |t| solid::shown_since(&opened.pictures, t));
    let ns = |t| i64::try_from(t).unwrap_or(i64::MAX);
    let marks = opened.touches.marks_since(style, ns(p.cursor.t_ns), ns(since));
    if marks.is_empty() || w == 0 || h == 0 {
        return None;
    }
    let [left, top, width, height] = picture_place(picture, (w, h));
    // The video may be smaller than the screen, whose pixels the touches are in.
    let space = opened.screens.touch_space(None, picture, (width as u32, height as u32));
    let on = |at: [f64; 2]| [left + at[0] as f32 / space.0 * width, top + at[1] as f32 / space.1 * height];
    let [r, g, b] = style.color;
    let base = rune::color::hex(&format!("#{r:02x}{g:02x}{b:02x}")).unwrap_or(rune::Color::WHITE);
    let mut shape = rune::Shape::new().view_box(w as f32, h as f32);
    for m in &marks {
        let color = base.alpha(m.alpha.clamp(0.0, 1.0));
        let line = (w as f32 * 0.004).max(2.0);
        if m.trail.len() > 1 {
            shape = shape.stroke(m.trail.iter().map(|q| on(*q)).collect::<Vec<_>>(), line * 2.0, base.alpha(m.alpha * 0.6));
        }
        let radius = width * m.size / 2.0;
        let [x, y] = on(m.at);
        let ring = (0..=RING_POINTS)
            .map(|i| {
                let a = i as f32 / RING_POINTS as f32 * std::f32::consts::TAU;
                [x + radius * a.cos(), y + radius * a.sin()]
            })
            .collect::<Vec<_>>();
        shape = shape.stroke(ring, line, color);
    }
    Some(rune::canvas(shape).key("playback-touches").role("none").absolute(0.0, 0.0).w_full().h_full().inert())
}

/// Where the device's `picture` lies in a frame `size` pixels large: left, top, width and height. The whole frame for a
/// recording that says nothing, and for a frame already cut to its picture.
fn picture_place(picture: Option<&Picture>, size: (u32, u32)) -> [f32; 4] {
    let rect = picture.and_then(|p| p.rect.as_ref()).filter(|r| (r.width, r.height) != size && r.width > 0 && r.height > 0);
    rect.map_or([0, 0, size.0, size.1], |r| [r.x, r.y, r.width, r.height]).map(|v| v as f32)
}

/// Straight pieces a touch ring is drawn as.
const RING_POINTS: usize = 40;

/// Play and pause, frame steps, speed, loop, the scrubber and the time.
fn transport(p: &PlaybackSession, t: Theme) -> El {
    let c = &p.cursor;
    let ready = p.opened.is_some();
    let button = |key: &str, glyph: &'static rune::Icon, label: &str, cmd: Command| match ready {
        true => crate::debug::icon_button(key, glyph, label, false, t, command(cmd)),
        false => crate::view::toggle_button(key, glyph, label, false, Some("Opening the recording…"), t),
    };
    let (play_glyph, play_label) = if c.playing { (&icons::PAUSE, "Pause (Space)") } else { (&icons::PLAY, "Play (Space)") };
    let looping = crate::view::toggle_button(
        "playback-loop",
        &icons::LOOP,
        "Loop the range (L)",
        c.loop_range,
        (!ready).then_some("Opening the recording…"),
        t,
    );
    let looping = if ready { looping.on_press(command(Command::ToggleLoop)) } else { looping };
    let mut time = format!("{} / {}", playback::clock(c.t_ns), playback::clock(c.duration_ns()));
    if let Some(next) = p.behind().filter(|_| p.shown.is_some()) {
        time.push_str(&format!(" · decoding {}", playback::clock(next)));
    }
    let controls = row()
        .key("transport")
        .gap(6.0)
        .center_y()
        .child(button("playback-step-back", &icons::CHEVRON_LEFT, "Previous frame (←)", Command::Frame(Dir::Back)))
        .child(button("playback-play", play_glyph, play_label, Command::Toggle))
        .child(button("playback-step-forward", &icons::CHEVRON_RIGHT, "Next frame (→)", Command::Frame(Dir::Forward)))
        .child(el().w(8.0))
        .child(button("playback-slower", &icons::MINUS, "Slower ([)", Command::Slower))
        .child(text(playback::speed_label(c.speed)).key("playback-speed").font(type_::MONO_CAPTION).color(t.text).min_w(40.0))
        .child(button("playback-faster", &icons::PLUS, "Faster (])", Command::Faster))
        .child(el().w(8.0))
        .child(looping)
        .child(el().w(8.0))
        .children(view_buttons(p, t))
        .child(el().grow(1.0))
        .child(text(time).key("playback-time").font(type_::MONO_CAPTION).color(t.text_secondary));
    col().key("playback-transport").w_full().gap(6.0).child(scrubber(p, t)).children(range_track(p, t)).child(controls)
}

/// Where `ns` is along the recording, from 0 to 1.
fn along(c: &Cursor, ns: u64) -> f32 {
    (ns as f32 / c.duration_ns().max(1) as f32).clamp(0.0, 1.0)
}

/// The recording's length as a bar, the played part filled. A press or drag seeks.
fn scrubber(p: &PlaybackSession, t: Theme) -> El {
    let c = &p.cursor;
    row()
        .key("playback-scrubber")
        .role("slider")
        .label("Playhead")
        .w_full()
        .h(6.0)
        .radius(3.0)
        .fill(t.control_track)
        .child(el().key("playback-played").h_full().w_frac(along(c, c.t_ns)).radius(3.0).fill(tok::accent(0, true)))
        .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
            let Some(p) = s.player.shown() else { return };
            let at = (d.x / d.w.max(1.0)).clamp(0.0, 1.0) as f64 * p.cursor.duration_ns() as f64;
            s.actions.push(Action::Playback(Op::Command(Command::Seek(at as u64))));
        })
}

/// The selected range under the scrubber, looped or not.
fn range_track(p: &PlaybackSession, t: Theme) -> Option<El> {
    let c = &p.cursor;
    let (start, end) = c.range?;
    let label = format!("Range {} to {}{}", playback::clock(start), playback::clock(end), if c.loop_range { ", looped" } else { "" });
    Some(
        row()
            .key("playback-range-track")
            .w_full()
            .h(3.0)
            .child(el().w_frac(along(c, start)))
            .child(el().key("playback-range").label(label).h_full().w_frac(along(c, end) - along(c, start)).radius(1.5).fill(t.indicator)),
    )
}

// ----- headless scenes ------------------------------------------------------------------------

/// A synthetic recorded screen: a gradient with frame `n`'s counter as a bar of `n` light cells
/// along the top, so a capture shows which frame is on screen.
pub fn counter_frame(width: u32, height: u32, n: usize) -> Frame {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    let cell = (width / 64).max(2);
    for y in 0..height {
        for x in 0..width {
            let lit = y < cell && (x / cell) < n as u32 && x % cell != 0;
            let px = if lit { [255, 255, 255, 255] } else { [(x * 255 / width) as u8, 60, (y * 255 / height) as u8, 255] };
            rgba.extend_from_slice(&px);
        }
    }
    // The counter as data too: the first pixel's red and green are `n`.
    rgba[0] = (n & 0xff) as u8;
    rgba[1] = (n >> 8 & 0xff) as u8;
    Frame { width, height, rgba }
}

/// The counter [`counter_frame`] wrote into a frame.
#[cfg(test)]
pub fn counter_of(rgba: &[u8]) -> usize {
    usize::from(rgba[0]) | usize::from(rgba[1]) << 8
}

/// A recording 12 s long at 10 fps, a keyframe every 2 s, a few events and two markers.
fn scene_opened(kind: Option<Kind>) -> Opened {
    let frames = (0..120u64)
        .map(|n| playback::FrameRef { t_ns: n * 100_000_000, keyframe: n % 20 == 0, loc: playback::Loc::Webm { pts_ns: n * 100_000_000 } })
        .collect();
    Opened {
        title: "Checkout crash".into(),
        kind,
        duration_ns: 12_000_000_000,
        index: FrameIndex::new(frames),
        events: vec![1_200_000_000, 3_400_000_000, 3_400_000_000, 7_800_000_000],
        markers: vec![4_000_000_000, 9_500_000_000],
        touches: Gestures::default(),
        pictures: Vec::new(),
        device: None,
        ..Opened::default()
    }
}

/// The scene's session on the device a scene selected, the cursor at 4.3 s with a range looped.
fn scene_state(s: &mut State) {
    let (w, h) = s.offline_size;
    let kind = s.selected_info().and_then(|d| d.kind());
    let opened = scene_opened(kind);
    let mut session = PlaybackSession::fixed("20261202-101500", opened, &counter_frame(w, h, 43), 4_300_000_000);
    session.cursor.select_range(3_000_000_000, 6_000_000_000);
    session.cursor.loop_range = true;
    s.player.show(session);
}

/// The `playback-late` scene's frame colors (#2163): frame `n` is filled with `LATE_COLORS[n % 6]`,
/// so a capture shows which frame is on screen. `tests/settle_frames.rs` reads them back.
pub const LATE_COLORS: [[u8; 3]; 6] = [[230, 30, 30], [30, 200, 60], [40, 70, 230], [240, 220, 30], [220, 40, 220], [30, 210, 220]];

/// How long the `playback-late` scene's source takes to decode frame `n`, ms: uneven, and longer
/// than a headless frame takes to render, so a capture that doesn't wait shows an older frame.
const LATE_DELAYS_MS: [u64; 5] = [70, 25, 55, 40, 85];

/// A recording decoded late on the session's own decoder thread: it opens after a delay, then
/// decodes each frame in [`LATE_DELAYS_MS`] as a solid [`LATE_COLORS`] fill. 4 s at 10 fps, every
/// frame a keyframe.
struct LateSource {
    size: (u32, u32),
    kind: Option<Kind>,
}

impl Source for LateSource {
    fn open(&mut self) -> Result<Opened, String> {
        std::thread::sleep(Duration::from_millis(LATE_DELAYS_MS[0]));
        let frames = (0..40u64)
            .map(|n| playback::FrameRef { t_ns: n * 100_000_000, keyframe: true, loc: playback::Loc::Webm { pts_ns: n * 100_000_000 } })
            .collect();
        Ok(Opened {
            title: "Late decode".into(),
            kind: self.kind,
            duration_ns: 4_000_000_000,
            index: FrameIndex::new(frames),
            events: Vec::new(),
            markers: Vec::new(),
            touches: Gestures::default(),
            pictures: Vec::new(),
            device: None,
            ..Opened::default()
        })
    }

    fn decode(&mut self, _: &FrameIndex, from: usize, to: usize, _: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String> {
        for n in from..=to {
            std::thread::sleep(Duration::from_millis(LATE_DELAYS_MS[n % LATE_DELAYS_MS.len()]));
            let (width, height) = self.size;
            let rgba = LATE_COLORS[n % LATE_COLORS.len()].into_iter().chain([255]).cycle().take((width * height * 4) as usize).collect();
            out(n, Frame { width, height, rgba });
        }
        Ok(())
    }
}

/// `playback-late` (#2163): a recording playing from 0 s whose frames decode late on a thread of
/// their own, as a real recording's do. A `--frames` or `--video` capture shows frame N's color in
/// frame N only because `--settle` waits on [`Player::settled`].
fn late_scene(s: &mut State) {
    crate::bodies::android_scene(s);
    let kind = s.selected_info().and_then(|d| d.kind());
    let mut session = PlaybackSession::open("late-decode", Box::new(LateSource { size: s.offline_size, kind }), Box::new(|| {}));
    session.cursor.playing = true;
    s.player.show(session);
}

/// A minute on a recorded iPhone Duo for the 3D scenes: it unfolds from 0 to 8 s and is half open at 4.3 s, where a
/// swipe ends; the cover's picture is the last one it had.
fn solid_scene(s: &mut State, asked: Asked) {
    use sim_recording::recording::device_state::DeviceStates;
    crate::bodies::duo_scene(s);
    s.player.asked = asked;
    let rows = [
        r#"{"t":0,"angle":0.0,"moving":true,"display":"outer","screen":"on"}"#,
        r#"{"t":8000000000,"angle":223.3,"display":"inner","screen":"on"}"#,
    ];
    let device = serde_json::from_value(json!({"id": "recorded", "name": "iPhone Duo", "platform": "ios", "form_factor": "foldable",
        "screen": {"width": 1398, "height": 2034, "scale": 3.0},
        "displays": [{"name": "outer", "width": 1398, "height": 2034}, {"name": "inner", "width": 2853, "height": 2007}]}));
    let screens = device.as_ref().map(Screens::of).unwrap_or_default();
    let device = device.ok().and_then(|d| Device::of(&d, DeviceStates::parse(rows.join("\n").as_bytes())));
    let swipe = json!({"t": 3_900_000_000u64, "d": 400_000_000, "track": "input", "type": "swipe", "src": "api",
        "args": {"x1": 1900.0, "y1": 1500.0, "x2": 2500.0, "y2": 700.0}, "ok": true});
    let swipe: Vec<Recorded> = serde_json::from_value(swipe).into_iter().collect();
    let opened = Opened {
        device: device.map(Arc::new),
        screens,
        touches: touch::gestures(&swipe),
        ..scene_opened(s.selected_info().and_then(|d| d.kind()))
    };
    let (inner, outer) = (counter_frame(952, 670, 43), counter_frame(466, 678, 12));
    let mut session = PlaybackSession::fixed("20261202-101500", opened, &inner, 4_300_000_000);
    session.still = Some(Glass { live: Some(sim_body::body::Display::Inner), first: Arc::new(inner), other: Some(Arc::new(outer)) });
    s.player.show(session);
}

use crate::bodies::{android_scene, foldable_scene, watch_scene};

macro_rules! scenes {
    ($($name:literal => $platform:ident, $light:literal;)*) => {
        /// The playback scenes: an Android phone, a foldable and a watch, dark and light.
        pub static SCENES: &[(&str, fn(&mut State))] = &[$(($name, |s| {
            $platform(s);
            s.dark = !$light;
            scene_state(s);
        }),)*];
    };
}

scenes! {
    "playback" => android_scene, false;
    "playback-light" => android_scene, true;
    "playback-foldable" => foldable_scene, false;
    "playback-foldable-light" => foldable_scene, true;
    "playback-watch" => watch_scene, false;
    "playback-watch-light" => watch_scene, true;
}

/// A recorded foldable in 3D (#6297), dark and light, and the same one flat.
pub static SOLID_SCENES: &[crate::Scene] = &[
    ("playback-3d", |s| solid_scene(s, Asked::Solid)),
    ("playback-3d-flat", |s| solid_scene(s, Asked::Flat)),
    ("playback-3d-light", |s| {
        solid_scene(s, Asked::Solid);
        s.dark = false;
    }),
];

/// The scene whose frames decode late (#2163).
pub static LATE_SCENES: &[crate::Scene] = &[("playback-late", late_scene)];

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rune::{Env, Mods, Runtime};

    use super::*;

    /// A recording of `frames` frames 100 ms apart, a keyframe every `gop`, decoded by drawing
    /// each frame's counter; it counts what it was asked to decode.
    struct Fake {
        opened: Opened,
        decoded: Arc<AtomicUsize>,
        fail: bool,
    }

    fn opened(frames: u64, gop: u64) -> Opened {
        let refs = (0..frames)
            .map(|n| playback::FrameRef {
                t_ns: n * 100_000_000,
                keyframe: n % gop == 0,
                loc: playback::Loc::Webm { pts_ns: n * 100_000_000 },
            })
            .collect();
        Opened {
            title: "fake".into(),
            kind: None,
            duration_ns: frames * 100_000_000,
            index: FrameIndex::new(refs),
            events: vec![250_000_000, 650_000_000],
            markers: vec![900_000_000],
            touches: Gestures::default(),
            pictures: Vec::new(),
            device: None,
            ..Opened::default()
        }
    }

    impl Source for Fake {
        fn open(&mut self) -> Result<Opened, String> {
            if self.fail {
                return Err("no such recording".into());
            }
            Ok(self.opened.clone())
        }

        fn decode(&mut self, _: &FrameIndex, from: usize, to: usize, _: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String> {
            self.decoded.fetch_add(to + 1 - from, Ordering::SeqCst);
            (from..=to).for_each(|i| out(i, counter_frame(8, 8, i)));
            Ok(())
        }
    }

    fn session(opened: Opened) -> (PlaybackSession, Arc<AtomicUsize>) {
        let decoded = Arc::new(AtomicUsize::new(0));
        let fake = Fake { opened, decoded: decoded.clone(), fail: false };
        (PlaybackSession::open("rec", Box::new(fake), Box::new(|| {})), decoded)
    }

    /// Ticks until the frame at the cursor is on screen.
    fn settle(p: &mut PlaybackSession) {
        let deadline = Instant::now() + Duration::from_secs(10);
        p.tick(0.0);
        while (p.opened.is_none() || p.shown != p.wanted()) && p.error.is_none() {
            assert!(Instant::now() < deadline, "the decoder answered");
            p.wait(Duration::from_millis(50));
            p.tick(0.0);
        }
    }

    #[test]
    fn the_decoder_opens_the_recording_and_hands_over_its_first_frame() {
        let (mut p, decoded) = session(opened(30, 10));
        settle(&mut p);
        assert_eq!(p.cursor.duration_ns(), 3_000_000_000);
        assert_eq!(p.shown, Some(0));
        assert_eq!(p.pixels.size(), (8, 8));
        assert_eq!(counter_of(&p.pixels.rgba()), 0);
        assert_eq!(decoded.load(Ordering::SeqCst), 1);
        assert_eq!(p.frame_times.len(), 1, "the frame's time to the canvas is measured");
    }

    /// The scripted seek (#1054): whatever moves the cursor, the frame on screen is the one at
    /// the cursor, by its counter.
    #[test]
    fn after_every_seek_the_frame_on_screen_is_the_one_at_the_cursor() {
        let (mut p, _) = session(opened(60, 10));
        settle(&mut p);
        let script = [
            Command::Seek(1_234_000_000),
            Command::Frame(Dir::Forward),
            Command::Frame(Dir::Forward),
            Command::Frame(Dir::Back),
            Command::Event(Dir::Forward),
            Command::Event(Dir::Back),
            Command::Marker(Dir::Forward),
            Command::Seek(5_950_000_000),
            Command::End,
            Command::Start,
            Command::Seek(3_000_000_000),
        ];
        for c in script {
            p.command(c);
            settle(&mut p);
            let want = p.opened.as_ref().unwrap().index.frame_at(p.cursor.t_ns).unwrap();
            assert_eq!(counter_of(&p.pixels.rgba()), want, "after {c:?} the cursor is at {} ns", p.cursor.t_ns);
            assert_eq!(p.behind(), None);
        }
    }

    #[test]
    fn scrubbing_within_the_decoded_gop_is_a_copy_and_a_step_decodes_one_frame() {
        let (mut p, decoded) = session(opened(40, 20));
        settle(&mut p);
        p.command(Command::Seek(1_500_000_000));
        settle(&mut p);
        assert_eq!(decoded.load(Ordering::SeqCst), 1 + 15, "carrying on from frame 0 to frame 15");
        for t in [200_000_000, 1_100_000_000, 0] {
            p.command(Command::Seek(t));
            settle(&mut p);
        }
        assert_eq!(decoded.load(Ordering::SeqCst), 16, "frames of the decoded GOP are copies");
        p.command(Command::Seek(1_500_000_000));
        settle(&mut p);
        p.command(Command::Frame(Dir::Forward));
        settle(&mut p);
        assert_eq!(decoded.load(Ordering::SeqCst), 17, "the next frame is one more decode");
        assert_eq!(counter_of(&p.pixels.rgba()), 16);
    }

    #[test]
    fn playing_moves_the_cursor_by_the_windows_time_and_the_frames_follow() {
        let (mut p, _) = session(opened(30, 10));
        settle(&mut p);
        p.command(Command::Faster);
        p.command(Command::Toggle);
        p.tick(10.0);
        p.tick(10.5);
        assert_eq!(p.cursor.t_ns, 750_000_000, "half a second at 1.5x");
        settle(&mut p);
        assert_eq!(p.shown, Some(7));
        p.tick(20.0);
        assert!(!p.playing(), "the end pauses");
        assert_eq!(p.cursor.t_ns, 3_000_000_000);
    }

    #[test]
    fn a_recording_that_cant_open_says_why() {
        let fake = Fake { opened: Opened::default(), decoded: Arc::default(), fail: true };
        let mut p = PlaybackSession::open("gone", Box::new(fake), Box::new(|| {}));
        settle(&mut p);
        assert_eq!(p.error.as_deref(), Some("Can't open the recording: no such recording"));
        assert!(!p.command(Command::Toggle), "nothing to play");
    }

    /// A recording whose frame 5 is damaged; it counts how often that one is asked for.
    struct Damaged(Arc<AtomicUsize>);

    impl Source for Damaged {
        fn open(&mut self) -> Result<Opened, String> {
            Ok(opened(30, 1))
        }

        fn decode(&mut self, _: &FrameIndex, from: usize, to: usize, _: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String> {
            if to == 5 {
                self.0.fetch_add(1, Ordering::SeqCst);
                return Err("damaged".into());
            }
            (from..=to).for_each(|i| out(i, counter_frame(8, 8, i)));
            Ok(())
        }
    }

    #[test]
    fn a_frame_that_doesnt_decode_is_tried_twice_and_then_left_until_the_cursor_moves() {
        let asked = Arc::<AtomicUsize>::default();
        let mut p = PlaybackSession::open("rec", Box::new(Damaged(asked.clone())), Box::new(|| {}));
        settle(&mut p);
        for times in [2, 4] {
            p.command(Command::Seek(500_000_000));
            let deadline = Instant::now() + Duration::from_secs(10);
            p.tick(0.0);
            while !p.settled() {
                assert!(Instant::now() < deadline, "the decoder answered");
                p.wait(Duration::from_millis(50));
                p.tick(0.0);
            }
            for _ in 0..5 {
                p.wait(Duration::from_millis(20));
                p.tick(0.0);
            }
            assert_eq!(asked.load(Ordering::SeqCst), times);
            assert_eq!(p.error.as_deref(), Some("Can't show that frame: damaged"));
            p.command(Command::Frame(Dir::Forward));
            until(&mut p);
            assert_eq!(p.shown, Some(6), "the next one comes, and nothing is said any more");
        }
    }

    /// A ring save keeps the GOP before its origin (#1049): its frames are all at 0, and the
    /// screen at 0 is the last of them, decoded from the IDR before the origin.
    #[test]
    fn a_ring_saved_recording_opens_on_the_last_frame_before_its_origin() {
        let mut o = opened(10, 10);
        let refs: Vec<_> = (0..10u64)
            .map(|n| playback::FrameRef {
                t_ns: (n * 100_000_000).saturating_sub(250_000_000),
                keyframe: n == 0,
                loc: playback::Loc::Segment { seq: 1, sample: n as usize },
            })
            .collect();
        o.index = FrameIndex::new(refs);
        let (mut p, decoded) = session(o);
        settle(&mut p);
        assert_eq!((p.shown, counter_of(&p.pixels.rgba())), (Some(2), 2));
        assert_eq!(decoded.load(Ordering::SeqCst), 3, "decoded from the IDR before the origin");
    }

    // ----- in 3D (#6297)

    /// A source whose recording folds: the corpus's Duo, each frame drawn as its counter in the video's size. It notes
    /// each frame decoded.
    struct Folding {
        decoded: Arc<Mutex<Vec<usize>>>,
        cutter: Option<Cutter>,
    }

    fn corpus() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/sim-recording/testdata/recordings/v1/fold-duo")
    }

    impl Source for Folding {
        fn open(&mut self) -> Result<Opened, String> {
            let dir = corpus();
            let manifest =
                Manifest::parse(&std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?).map_err(|e| format!("{e:?}"))?;
            let mut o = opened(65, 10);
            let states = playback::read_device_states(&dir, &manifest.tracks)?.ok_or("no states")?;
            let device = Device::of(&manifest.device, states).ok_or("no body")?;
            let fold = sim_api::RecordedFold::open_with(&dir, &manifest, &device.body, |_| Ok(o.index.clone()))?;
            assert!(fold.is_some(), "the corpus's recording folds");
            o.pictures = pictures(&dir, &manifest);
            o.device = Some(Arc::new(device));
            self.cutter = Some(Cutter { dir, pictures: o.pictures.clone(), fold });
            Ok(o)
        }

        fn decode(&mut self, _: &FrameIndex, from: usize, to: usize, _: bool, out: &mut dyn FnMut(usize, Frame)) -> Result<(), String> {
            for i in from..=to {
                lock(&self.decoded).push(i);
                // The counter in red, all over: also where the picture is cut out.
                out(i, Frame { width: 480, height: 480, rgba: [i as u8, 200, 200, 255].repeat(480 * 480) });
            }
            Ok(())
        }

        fn cutter(&mut self) -> Option<Cutter> {
            self.cutter.take()
        }
    }

    const SOLID: Wish = Wish { asked: Asked::Auto, supported: true, software: false, less_motion: true };

    fn folding() -> (PlaybackSession, Arc<Mutex<Vec<usize>>>) {
        let decoded = Arc::<Mutex<Vec<usize>>>::default();
        let source = Folding { decoded: decoded.clone(), cutter: None };
        let mut p = PlaybackSession::open("fold", Box::new(source), Box::new(|| {}));
        p.wish = SOLID;
        until(&mut p);
        (p, decoded)
    }

    /// Ticks until the view that shows has the cursor's frame.
    fn until(p: &mut PlaybackSession) {
        let deadline = Instant::now() + Duration::from_secs(20);
        p.tick(0.0);
        while !p.settled() {
            assert!(Instant::now() < deadline, "the decoder answered");
            p.wait(Duration::from_millis(50));
            p.tick(0.0);
        }
        assert_eq!(p.error, None);
    }

    /// What the glasses show: the live screen and its frame's number and size, the other's number.
    fn glasses(p: &PlaybackSession) -> (sim_body::body::Display, u8, (u32, u32), Option<u8>) {
        let d = p.played().expect("3D shows");
        let f = d.live.as_ref().expect("a picture");
        (d.glasses.live.display, f.rgba[0], (f.width, f.height), d.other.as_ref().map(|o| o.rgba[0]))
    }

    #[test]
    fn a_recorded_fold_shows_both_screens_pictures_wherever_it_is_sought() {
        use sim_body::body::Display::{Inner, Outer};
        let (mut p, _) = folding();
        assert_eq!(glasses(&p), (Outer, 0, (328, 480), None));
        for (ms, want, hinge) in [
            (3_500, (Inner, 35, (480, 336), Some(19)), 180.0),
            (1_500, (Outer, 15, (328, 480), None), 45.0),
            (6_200, (Outer, 62, (328, 480), Some(59)), 0.0),
            (3_500, (Inner, 35, (480, 336), Some(19)), 180.0),
        ] {
            p.command(Command::Seek(ms * 1_000_000));
            until(&mut p);
            assert_eq!(glasses(&p), want, "at {ms} ms");
            let drawn = p.played().expect("drawn").glasses.hinge;
            assert!((drawn - hinge).abs() < 2.0, "{drawn} at {ms} ms");
        }
    }

    /// The other glass's picture comes from an earlier GOP once, not with every frame.
    #[test]
    fn playing_on_decodes_each_frame_once() {
        let (mut p, decoded) = folding();
        p.command(Command::Seek(3_200_000_000));
        until(&mut p);
        lock(&decoded).clear();
        for _ in 0..6 {
            p.command(Command::Frame(Dir::Forward));
            until(&mut p);
        }
        assert_eq!(*lock(&decoded), [33, 34, 35, 36, 37, 38]);
    }

    /// 2D and 3D in the middle of playback: flat lets go of the pictures and has the same frame, and the camera stays.
    #[test]
    fn the_view_switches_while_it_plays() {
        let (mut p, _) = folding();
        p.command(Command::Seek(3_500_000_000));
        until(&mut p);
        assert!(p.camera(solid::Move::Orbit(60.0, 0.0), 0.0));
        let looks = solid::looks(p.played().expect("drawn"));
        p.wish.asked = Asked::Flat;
        p.tick(0.0);
        assert!(p.played().is_none() && p.solid.as_ref().is_some_and(|s| s.index().is_none()));
        assert_eq!(p.pixels.rgba()[0], 35, "the flat frame is the cursor's, though 3D showed it");
        assert!(!p.camera(solid::Move::Follow, 0.0), "no camera to move");
        p.wish.asked = Asked::Solid;
        p.command(Command::Frame(Dir::Forward));
        until(&mut p);
        assert_eq!(glasses(&p).1, 36);
        assert_eq!(solid::looks(p.played().expect("drawn")), looks);
    }

    /// A seek's frame is late: what is drawn stays one moment, the hinge with its picture.
    #[test]
    fn a_seek_that_loads_keeps_the_picture_and_its_hinge() {
        let (mut p, _) = folding();
        p.command(Command::Seek(3_500_000_000));
        until(&mut p);
        let before = p.played().expect("drawn").glasses;
        p.command(Command::Start);
        // As a tick draws it before the decoder answers.
        p.draw(0.0);
        assert_eq!(p.played().expect("drawn").glasses, before);
        assert_eq!(p.solid.as_ref().and_then(Solid::time), Some(3_500_000_000));
        until(&mut p);
        assert_eq!(p.played().expect("drawn").glasses.hinge, 0.0);
    }

    /// The same while it plays, where a late frame has the hinge go to the end of the one shown.
    #[test]
    fn a_seek_ahead_while_playing_keeps_the_hinge_and_a_late_frame_moves_it_on() {
        let (mut p, _) = folding();
        p.command(Command::Seek(1_500_000_000));
        until(&mut p);
        let time = |p: &PlaybackSession| p.solid.as_ref().and_then(Solid::time);
        p.command(Command::Toggle);
        p.tick(0.0);
        p.command(Command::Seek(3_500_000_000));
        p.draw(0.0);
        assert_eq!(time(&p), Some(1_500_000_000), "the moment before the seek stays");
        // Ticks go on before the decoder has it: the playing cursor moves, the picture doesn't.
        p.look_for_a_seek();
        p.cursor.advance(10_000_000);
        p.ticked = p.cursor.t_ns;
        p.draw(0.01);
        assert_eq!(time(&p), Some(1_500_000_000));
        let deadline = Instant::now() + Duration::from_secs(20);
        while p.shown != Some(35) {
            assert!(Instant::now() < deadline, "the decoder answered");
            p.wait(Duration::from_millis(50));
            p.tick(0.0);
        }
        assert_eq!((p.sought, time(&p)), (None, Some(3_510_000_000)));
        p.cursor.advance(200_000_000);
        p.ticked = p.cursor.t_ns;
        p.draw(0.2);
        assert_eq!(time(&p), Some(3_599_999_999), "played on, its frame is late");
    }

    fn solid_runtime(scene: &str) -> Runtime<State> {
        let scene = SOLID_SCENES.iter().find(|(name, _)| *name == scene).expect("a scene").1;
        let mut s = crate::init();
        s.scene.view3d.supported = true;
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        frames(&mut rt);
        rt
    }

    #[test]
    fn the_stage_shows_the_recorded_device_in_3d_until_it_is_switched_or_closed() {
        let mut rt = solid_runtime("playback-3d");
        assert!(info(&rt, "playback-3d").is_some() && info(&rt, "playback-frame").is_none());
        assert!(info(&rt, "playback-touches").is_some(), "the swipe lies on the glass");
        assert!(scene_of(&rt.state).is_some());
        rt.state.visible = false;
        assert!(scene_of(&rt.state).is_none(), "a hidden window draws nothing");
        rt.state.visible = true;
        let (x, y) = rt.find("playback-view3d").expect("the switch");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(&mut rt);
        assert!(info(&rt, "playback-3d").is_none() && info(&rt, "playback-frame").is_some());
        assert!(scene_of(&rt.state).is_none() && info(&rt, "playback-follow").is_none());
        // ⌘3 is the player's while a recording shows; the live view's own setting stays.
        let on = rt.state.scene.view3d.on;
        rt.key(KeyEvent { key: Key::Command('3'), mods: Mods { cmd: true, ..Mods::default() } });
        frames(&mut rt);
        assert!(info(&rt, "playback-3d").is_some());
        assert_eq!(rt.state.scene.view3d.on, on);
        assert!(info(&rt, "playback-fold").is_none());
        rt.update(|s, _| s.player.shown_mut().expect("shown").fold_said = Some("2 frames couldn't be decoded".into()));
        frames(&mut rt);
        assert!(info(&rt, "playback-fold").is_some(), "a damaged fold is said under the picture");
        rt.state.player.close();
        frames(&mut rt);
        assert!(scene_of(&rt.state).is_none());
    }

    /// The stage says that the device is in a pop-out: the recording behind it draws nothing and holds no GPU memory.
    #[test]
    fn a_popped_out_device_covers_the_recording() {
        let mut rt = solid_runtime("playback-3d");
        assert!(scene_of(&rt.state).is_some());
        let udid = rt.state.selected.clone().expect("a device");
        rt.update(|s, _| s.actions.push(Action::PopOut(udid.clone())));
        frames(&mut rt);
        rt.state.selected = Some(udid);
        frames(&mut rt);
        assert!(info(&rt, "popped-placeholder").is_some() && info(&rt, "playback-3d").is_none());
        assert!(scene_of(&rt.state).is_none());
    }

    /// The Storyboard pane's script moves the camera while the pane is the one on screen.
    #[test]
    fn the_storyboards_script_moves_the_recordings_camera() {
        let mut rt = solid_runtime("playback-3d");
        rt.state.storyboard.put(r#"[{"yaw": -33.0, "duration_ms": 0}]"#);
        let scripted = |rt: &Runtime<State>| rt.state.player.shown().and_then(|p| p.solid.as_ref()).is_some_and(Solid::has_script);
        let yaw = |rt: &Runtime<State>| solid::looks(rt.state.player.shown().and_then(|p| p.played()).expect("drawn"))[0].round();
        crate::sidebar::select(&mut rt.state, crate::sidebar::PaneId::Storyboard, crate::panes::Cause::Button);
        (0..3).for_each(|_| frames(&mut rt));
        assert!(scripted(&rt));
        assert_eq!(yaw(&rt), -33.0);
        crate::sidebar::select(&mut rt.state, crate::sidebar::PaneId::Logs, crate::panes::Cause::Button);
        (0..3).for_each(|_| frames(&mut rt));
        assert!(!scripted(&rt));
        assert_ne!(yaw(&rt), -33.0);
    }

    #[test]
    fn keys_move_the_camera_and_c_follows_again() {
        let mut rt = solid_runtime("playback-3d");
        let follows = |rt: &Runtime<State>| rt.state.player.shown().and_then(|p| p.solid.as_ref()).is_some_and(Solid::follows);
        let key = |rt: &mut Runtime<State>, c: &str| {
            rt.key(KeyEvent { key: Key::Text(c.into()), mods: Mods::default() });
            (0..3).for_each(|_| frames(rt));
        };
        assert!(follows(&rt));
        // Behind a host page no key moves it.
        crate::placement::toggle_page(&mut rt.state, crate::sidebar::PaneId::Tooling);
        assert!(crate::placement::open_page(&rt.state).is_some() && scene_of(&rt.state).is_none());
        key(&mut rt, "5");
        rt.key(KeyEvent { key: Key::Command('5'), mods: Mods { cmd: true, ..Mods::default() } });
        frames(&mut rt);
        assert!(follows(&rt));
        crate::placement::toggle_page(&mut rt.state, crate::sidebar::PaneId::Tooling);
        key(&mut rt, "5");
        assert!(!follows(&rt));
        let yaw = solid::looks(rt.state.player.shown().and_then(|p| p.played()).expect("drawn"))[0];
        assert!(yaw.abs() > 90.0, "from behind: {yaw}");
        key(&mut rt, "c");
        assert!(follows(&rt));
    }

    // ----- in the window

    fn fake_opener(_: &str) -> Box<dyn Source> {
        Box::new(Fake { opened: opened(30, 10), decoded: Arc::default(), fail: false })
    }

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        frames(&mut rt);
        rt
    }

    fn frames(rt: &mut Runtime<State>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// The keys of the stage toolbar's device buttons.
    fn toolbar(rt: &Runtime<State>) -> Vec<String> {
        let all = rt.elements();
        let Some(controls) = all.iter().position(|e| e.key.as_deref() == Some("controls")) else { return Vec::new() };
        all.iter()
            .filter(|e| e.parent == Some(controls) && e.role == "button")
            .filter_map(|e| e.key.clone())
            .filter(|k| k.ends_with("-button") && k != "boot-button" && k != "view3d-button")
            .collect()
    }

    /// An element on screen (not one playing its exit).
    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    /// Frames until the shown session's frame is the cursor's.
    fn until_shown(rt: &mut Runtime<State>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            rt.frame(1.0 / 60.0);
            let p = rt.state.player.shown().expect("a session is shown");
            if p.opened.is_some() && p.shown == p.wanted() {
                return;
            }
            assert!(Instant::now() < deadline, "the frame came");
            p.wait(Duration::from_millis(20));
        }
    }

    #[test]
    fn touch_indicators_follow_the_cursor_and_the_style() {
        let tap = sim_recording::recording::events::Event {
            t: 400_000_000,
            d_ns: None,
            track: "input".into(),
            kind: "tap".into(),
            src: "api".into(),
            args: json!({"x": 4, "y": 4}),
            ok: None,
        };
        let mut o = opened(10, 5);
        o.touches = touch::gestures(&[tap]);
        let mut session = PlaybackSession::fixed("r", o, &counter_frame(8, 8, 1), 450_000_000);
        assert!(touch_layer(&session).is_some(), "a ring while the tap fades");
        session.cursor.seek(300_000_000);
        assert!(touch_layer(&session).is_none(), "nothing before the tap");
        session.cursor.seek(2_000_000_000);
        assert!(touch_layer(&session).is_none(), "nothing once it has faded");
        session.cursor.seek(450_000_000);
        session.touches = None;
        assert!(touch_layer(&session).is_none(), "off from the script");
    }

    #[test]
    fn touch_marks_lie_on_the_picture_not_on_the_bars_beside_it() {
        let rect = |x, y, width, height| Some(sim_recording::recording::Rect { x, y, width, height, ..Default::default() });
        let picture = |t_ns, width, height, rect| Picture { t_ns, width, height, rect, ..Default::default() };
        assert_eq!(picture_place(None, (880, 1280)), [0.0, 0.0, 880.0, 1280.0], "a recording that says nothing");
        let whole = picture(0, 880, 1280, rect(0, 0, 880, 1280));
        assert_eq!(picture_place(Some(&whole), (880, 1280)), [0.0, 0.0, 880.0, 1280.0]);
        let turned = picture(1, 1280, 880, rect(0, 338, 880, 604));
        assert_eq!(picture_place(Some(&turned), (880, 1280)), [0.0, 338.0, 880.0, 604.0], "turned, and shrunk to fit");
        assert_eq!(picture_place(Some(&turned), (880, 604)), [0.0, 0.0, 880.0, 604.0], "a frame without its bars");
    }

    /// #6298: a held recording keeps its segments beside the WebM, and it is the segments that play.
    #[test]
    fn touch_marks_go_by_the_segments_while_they_play() {
        let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/sim-recording/testdata/recordings/v1");
        let (webm, segments) = (corpus.join("fold-duo"), corpus.join("fold-duo-segments"));
        // One recording in both forms; the manifest is what a transcode leaves, here of a picture that didn't fit.
        let mut manifest = Manifest::parse(&std::fs::read(webm.join("manifest.json")).unwrap()).unwrap();
        let video = manifest.video.as_mut().unwrap();
        let (width, height) = (video.pictures[1].width, video.pictures[1].height);
        let rect = video.pictures[1].rect.as_mut().unwrap();
        (rect.width, rect.height) = (width / 2, height / 2);
        let bars = [rect.x, rect.y, rect.width, rect.height].map(|v| v as f32);
        let place = |dir: &std::path::Path| picture_place(Some(&pictures(dir, &manifest)[1]), (width, height));
        assert_eq!(place(&segments), [0.0, 0.0, width as f32, height as f32], "a segment holds the picture alone");
        assert_eq!(place(&webm), bars, "the WebM's own layout");
    }

    /// The corpus's Duo is recorded 480 pixels wide, and its touches are in the screens' own pixels.
    #[test]
    fn a_flat_touch_lies_where_it_was_made_on_a_picture_smaller_than_the_screen() {
        let dir = corpus();
        let manifest = Manifest::parse(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        let (screens, pictures) = (Screens::of(&manifest.device), pictures(&dir, &manifest));
        let inner = pictures.iter().find(|p| p.display.as_deref() == Some("inner")).expect("it unfolds");
        let [_, _, w, h] = picture_place(Some(inner), (480, 480));
        assert_eq!((w, h), (480.0, 336.0));
        let space = screens.touch_space(None, Some(inner), (w as u32, h as u32));
        let x = 1997.0 / space.0 * w;
        assert!((x - 1997.0 / 2853.0 * 480.0).abs() < 1.0, "{x} of 480, in {space:?}");
        let outer = screens.touch_space(None, Some(&pictures[0]), (328, 480));
        assert_eq!(outer, (1398.0, 2034.0), "each screen has its own");
        // One screen, held on its side: the same pixels the other way round.
        let phone = serde_json::from_value(json!({"id": "x", "screen": {"width": 1206, "height": 2622, "scale": 3.0}})).expect("a device");
        assert_eq!(Screens::of(&phone).touch_space(None, None, (1280, 588)), (2622.0, 1206.0));
        assert_eq!(Screens::default().touch_space(None, None, (8, 8)), (8.0, 8.0), "a recording that says nothing");
    }

    #[test]
    fn the_canvas_lays_the_touch_layer_over_the_frame_and_the_script_can_turn_it_off() {
        fn tapped(_: &str) -> Box<dyn Source> {
            let mut o = opened(30, 10);
            let tap = sim_recording::recording::events::Event {
                t: 0,
                d_ns: None,
                track: "input".into(),
                kind: "tap".into(),
                src: "api".into(),
                args: json!({"x": 4, "y": 4}),
                ok: None,
            };
            o.touches = touch::gestures(&[tap]);
            Box::new(Fake { opened: o, decoded: Arc::default(), fail: false })
        }
        let mut rt = runtime(crate::bodies::android_scene);
        rt.update(|s, _| {
            s.player.connect_with(tapped, None);
            s.actions.push(Action::OpenRecording("20261202-101500".into()));
        });
        until_shown(&mut rt);
        assert!(info(&rt, "playback-touches").is_some(), "a ring over the frame at the tap");
        rt.update(|s, _| {
            if let Some(p) = s.player.shown_mut() {
                p.touches = None;
            }
        });
        frames(&mut rt);
        assert!(info(&rt, "playback-touches").is_none(), "off: no layer");
    }

    #[test]
    fn opening_a_recording_puts_the_stage_in_playback_with_the_live_controls_off() {
        let mut rt = runtime(crate::bodies::android_scene);
        assert!(info(&rt, "device-screen").is_some(), "the live screen first");
        let live = toolbar(&rt);
        rt.update(|s, _| {
            s.player.connect_with(fake_opener, None);
            s.actions.push(Action::OpenRecording("20261202-101500".into()));
        });
        until_shown(&mut rt);
        assert!(info(&rt, "device-screen").is_none(), "the recording's frame takes the screen's place");
        assert!(info(&rt, "playback-frame").is_some());
        assert_eq!(info(&rt, "playback-live-off").and_then(|e| e.text).as_deref(), Some(LIVE_OFF));
        // Every live control still there is dimmed with the reason.
        let mut dimmed = 0;
        for key in &live {
            if let Some(b) = info(&rt, key) {
                assert_eq!(b.help.as_deref(), Some(LIVE_OFF), "{key}");
                dimmed += 1;
            }
        }
        assert!(dimmed > 0, "the toolbar's controls are shown, dimmed: {live:?}");
        assert!(info(&rt, crate::record::BAR_KEY).is_none(), "no record button over a recording");
        // Escape goes back to the live device.
        rt.key(KeyEvent::from(Key::Escape));
        frames(&mut rt);
        assert!(!rt.state.player.showing());
        assert!(info(&rt, "device-screen").is_some());
    }

    #[test]
    fn transport_keys_and_buttons_drive_the_cursor() {
        let mut rt = runtime(crate::bodies::android_scene);
        rt.update(|s, _| {
            s.player.connect_with(fake_opener, None);
            s.actions.push(Action::OpenRecording("r".into()));
        });
        until_shown(&mut rt);
        let t = |rt: &Runtime<State>| rt.state.player.shown().unwrap().cursor.t_ns;
        rt.key(KeyEvent::from(Key::Right));
        until_shown(&mut rt);
        assert_eq!(t(&rt), 100_000_000);
        rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } });
        until_shown(&mut rt);
        assert_eq!(t(&rt), 250_000_000, "⇧→ is the next event");
        rt.key(KeyEvent::from(Key::Text("m".into())));
        until_shown(&mut rt);
        assert_eq!(t(&rt), 900_000_000, "M is the next marker");
        rt.key(KeyEvent::from(Key::Text("]".into())));
        frames(&mut rt);
        assert_eq!(info(&rt, "playback-speed").and_then(|e| e.text).as_deref(), Some("1.5×"));
        let (x, y) = rt.find("playback-step-back").expect("the step button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        until_shown(&mut rt);
        assert_eq!(t(&rt), 800_000_000);
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        frames(&mut rt);
        assert!(rt.state.player.shown().unwrap().playing(), "Space plays");
        assert_eq!(info(&rt, "playback-play").and_then(|e| e.label).as_deref(), Some("Pause (Space)"));
        // A press on the scrubber seeks.
        let bar = info(&rt, "playback-scrubber").expect("the scrubber").rect;
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        rt.pointer_down(bar[0] + bar[2] * 0.5, bar[1] + bar[3] / 2.0);
        rt.pointer_up(bar[0] + bar[2] * 0.5, bar[1] + bar[3] / 2.0);
        until_shown(&mut rt);
        let half = t(&rt);
        assert!((1_400_000_000..=1_600_000_000).contains(&half), "{half}");
    }

    #[test]
    fn without_an_opener_nothing_plays() {
        let mut rt = runtime(crate::bodies::android_scene);
        rt.update(|s, _| s.actions.push(Action::OpenRecording("r".into())));
        frames(&mut rt);
        assert!(!rt.state.player.showing());
        assert!(info(&rt, "device-screen").is_some());
    }

    #[test]
    fn the_playback_scenes_show_the_frame_and_the_transport() {
        for (name, scene) in SCENES {
            let rt = runtime(*scene);
            for key in ["playback-frame", "playback-transport", "playback-live-off", "playback-scrubber", "playback-range"] {
                assert!(info(&rt, key).is_some(), "{name}: {key}");
            }
            assert_eq!(info(&rt, "playback-time").and_then(|e| e.text).as_deref(), Some("0:04.30 / 0:12.00"), "{name}");
        }
    }

    /// Click-to-frame seek latency through the window's real source (#1054): a recording made from
    /// an H.264 stream (`SIMEE_BENCH_H264`, Annex B with access unit delimiters, e.g. ffmpeg's
    /// `-x264-params aud=1:keyint=60`) cut into 2 s segments under `SIMEE_PERF_DIR`, then random
    /// seeks and frame steps timed from the command to the frame on screen. Decodes through the
    /// window's source: the persistent decoder (the host's ffmpeg kept running, or OpenH264).
    /// `cargo test --release seek_latency -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn seek_latency() {
        let Ok(h264) = std::env::var("SIMEE_BENCH_H264") else {
            eprintln!("SKIP: set SIMEE_BENCH_H264 and SIMEE_PERF_DIR");
            return;
        };
        let perf = std::path::PathBuf::from(std::env::var("SIMEE_PERF_DIR").expect("SIMEE_PERF_DIR"));
        let id = bench_recording(&std::fs::read(h264).expect("the stream"), &perf.join("recordings"));
        let mut p = PlaybackSession::open(&id, Box::new(ApiSource::new(&id)), Box::new(|| {}));
        settle(&mut p);
        assert!(p.error.is_none(), "{:?}", p.error);
        let duration = p.cursor.duration_ns();
        let timed = |p: &mut PlaybackSession, c: Command| {
            let start = Instant::now();
            p.command(c);
            settle(p);
            assert!(p.error.is_none(), "{:?}", p.error);
            start.elapsed()
        };
        let (mut seeks, mut steps) = (Vec::new(), Vec::new());
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..40 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            seeks.push(timed(&mut p, Command::Seek((x >> 11) % duration.max(1))));
            steps.push(timed(&mut p, Command::Frame(Dir::Forward)));
        }
        let ms = |mut v: Vec<Duration>, q: f64| {
            v.sort();
            v[((v.len() - 1) as f64 * q).round() as usize].as_secs_f64() * 1000.0
        };
        let (w, h) = p.pixels.size();
        println!("recording {id}: {} frames, {w}x{h}, {:.1} s", p.opened.as_ref().unwrap().index.len(), duration as f64 / 1e9);
        println!("seek (random time): p50 {:.1} ms, p95 {:.1} ms, n={}", ms(seeks.clone(), 0.5), ms(seeks, 0.95), 40);
        println!("step (next frame):  p50 {:.1} ms, p95 {:.1} ms, n={}", ms(steps.clone(), 0.5), ms(steps, 0.95), 40);
    }

    /// A finished recording of `stream`'s access units at 30 fps, cut at an IDR every 2 s or more.
    fn bench_recording(stream: &[u8], root: &std::path::Path) -> String {
        use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
        use sim_recording::recording::{Clock, Device, Origin, RecordingStore, State as RecState, Video};
        // Access units start at an access unit delimiter (NAL type 9).
        let starts: Vec<usize> =
            (0..stream.len().saturating_sub(4)).filter(|&i| stream[i..i + 4] == [0, 0, 0, 1] && stream[i + 4] & 0x1f == 9).collect();
        let aus: Vec<&[u8]> = starts.iter().zip(starts.iter().skip(1).chain([&stream.len()])).map(|(&a, &b)| &stream[a..b]).collect();
        let nals = |au: &[u8]| -> Vec<Vec<u8>> {
            let at: Vec<usize> = (0..au.len().saturating_sub(3)).filter(|&i| au[i..i + 3] == [0, 0, 1]).map(|i| i + 3).collect();
            at.iter()
                .zip(at.iter().skip(1).map(|&e| e - 3).chain([au.len()]))
                .map(|(&a, b)| au[a..b].strip_suffix(&[0]).unwrap_or(&au[a..b]).to_vec())
                .collect()
        };
        let idr = |au: &[u8]| nals(au).iter().any(|n| n[0] & 0x1f == 5);
        let first = nals(aus[0]);
        let sps = first.iter().find(|n| n[0] & 0x1f == 7).expect("an SPS").clone();
        let pps = first.iter().find(|n| n[0] & 0x1f == 8).expect("a PPS").clone();
        let (w, h) = sim_recording::fmp4::sps_size(&sps).expect("the SPS's size");
        let clock = Clock::start("CLOCK_MONOTONIC", 1_000_000_000, 1_700_000_000_000_000_000);
        let device =
            serde_json::from_value::<Device>(json!({"id": "bench", "name": "Bench", "platform": "android", "form_factor": "phone"}))
                .unwrap();
        let store = RecordingStore::new(root);
        let made = store.create(device, Origin::default(), clock).expect("a recording");
        let id = made.manifest.id.clone();
        let video_dir = made.dir.join("video");
        std::fs::create_dir_all(&video_dir).unwrap();
        let mut mux = Fmp4Muxer::new(w as u16, h as u16, TIMESCALE);
        std::fs::write(video_dir.join("init.mp4"), mux.init(&sps, &pps).unwrap()).unwrap();
        let at = |n: usize| n as u64 * 1_000_000_000 / 30;
        let (mut index, mut seq, mut start) = (String::new(), 1u32, 0usize);
        for end in 1..=aus.len() {
            if end < aus.len() && !(idr(aus[end]) && end - start >= 60) {
                continue;
            }
            let samples: Vec<Sample<'_>> = (start..end).map(|n| Sample { annexb: aus[n], pts_ns: at(n), keyframe: idr(aus[n]) }).collect();
            std::fs::write(video_dir.join(format!("seg-{seq:06}.m4s")), mux.segment(&samples, seq).unwrap().media).unwrap();
            index.push_str(&format!("{}\n", json!({"seq": seq, "t_ns": at(start)})));
            (seq, start) = (seq + 1, end);
        }
        std::fs::write(video_dir.join("index.jsonl"), index).unwrap();
        store
            .update("bench", &id, |m| {
                let mut v: Video = serde_json::from_value(json!({"state": "segments", "codec": "h264"})).unwrap();
                (v.width, v.height) = (w, h);
                m.video = Some(v);
                m.span.t1_ns = at(aus.len());
                m.state = RecState::Complete;
            })
            .unwrap();
        id
    }

    // ----- the window's source: the recording's files through `sim_api::RecordingDecoder`

    /// A codec that decodes a fixture access unit to its counter frame (the number in its last
    /// slice), counting what it is fed.
    struct CounterCodec {
        fed: Arc<AtomicUsize>,
        shown: std::collections::VecDeque<Frame>,
    }

    impl sim_api::Codec for CounterCodec {
        fn start(&mut self, _: sim_api::VideoStream) -> Result<(), String> {
            Ok(())
        }

        fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
            self.fed.fetch_add(1, Ordering::SeqCst);
            let at = unit.windows(4).rposition(|w| w == [0, 0, 0, 1]).ok_or("no slice")?;
            if show {
                self.shown.push_back(counter_frame(8, 8, usize::from(unit[at + 6]) | usize::from(unit[at + 7]) << 8));
            }
            Ok(())
        }

        fn receive(&mut self) -> Result<Frame, String> {
            self.shown.pop_front().ok_or_else(|| "no picture was asked for".into())
        }

        fn stop(&mut self) {}
    }

    /// A recording's directory read the way [`ApiSource`] reads one, decoded by [`CounterCodec`].
    struct Files {
        dir: std::path::PathBuf,
        video: sim_recording::recording::Video,
        fed: Arc<AtomicUsize>,
        decoder: Option<sim_api::RecordingDecoder>,
        /// The codec to decode with; [`CounterCodec`] when none.
        codec: Option<Box<dyn sim_api::Codec>>,
    }

    impl Source for Files {
        fn open(&mut self) -> Result<Opened, String> {
            let index = playback::read_index(&self.dir, &self.video)?;
            let codec = match self.codec.take() {
                Some(c) => c,
                None => Box::new(CounterCodec { fed: self.fed.clone(), shown: Default::default() }),
            };
            self.decoder = Some(sim_api::RecordingDecoder::open(&self.dir, &self.video, codec)?);
            let duration_ns = index.times().last().copied().unwrap_or(0) + 100_000_000;
            Ok(Opened {
                title: "ring".into(),
                kind: None,
                duration_ns,
                index,
                events: vec![],
                markers: vec![],
                touches: Gestures::default(),
                pictures: Vec::new(),
                device: None,
                ..Opened::default()
            })
        }

        fn decode(
            &mut self,
            index: &FrameIndex,
            from: usize,
            to: usize,
            fresh: bool,
            out: &mut dyn FnMut(usize, Frame),
        ) -> Result<(), String> {
            self.decoder.as_mut().ok_or("not open")?.decode(index, from, to, fresh, out)
        }
    }

    /// A ring save's `video/` (#1049): 60 frames 100 ms apart on the ring's clock, an IDR every
    /// 10, 20 to a segment, and the origin 650 ms in, so frames 0 to 6 predate it.
    fn ring_saved(dir: &std::path::Path) -> sim_recording::recording::Video {
        use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
        const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
        const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];
        let annexb = |nals: &[&[u8]]| -> Vec<u8> { nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect() };
        let au = |n: u64| {
            let slice = [if n.is_multiple_of(10) { 0x65 } else { 0x41 }, 0x88, n as u8, (n >> 8) as u8, 0x80];
            if n.is_multiple_of(10) { annexb(&[&SPS, &PPS, &slice]) } else { annexb(&[&slice]) }
        };
        let video = dir.join("video");
        std::fs::create_dir_all(&video).unwrap();
        let mut mux = Fmp4Muxer::new(96, 160, TIMESCALE);
        std::fs::write(video.join("init.mp4"), mux.init(&SPS, &PPS).unwrap()).unwrap();
        let mut index = String::new();
        for seq in 0..3u64 {
            let aus: Vec<Vec<u8>> = (seq * 20..seq * 20 + 20).map(au).collect();
            let samples: Vec<Sample<'_>> =
                aus.iter().zip(seq * 20..).map(|(a, n)| Sample { annexb: a, pts_ns: n * 100_000_000, keyframe: n % 10 == 0 }).collect();
            std::fs::write(video.join(format!("seg-{seq:06}.m4s")), mux.segment(&samples, seq as u32 + 1).unwrap().media).unwrap();
            index.push_str(&format!("{}\n", json!({"seq": seq, "t_ns": (seq * 2_000_000_000).saturating_sub(650_000_000)})));
        }
        std::fs::write(video.join("index.jsonl"), index).unwrap();
        serde_json::from_value(json!({"state": "segments", "codec": "h264", "width": 96, "height": 160, "tfdt_base_ns": 650_000_000}))
            .unwrap()
    }

    /// The decoder handoff on a ring save: the session's thread asks the recording's decoder, the
    /// decoder feeds the codec one frame at a time, and after every move of the cursor the frame
    /// on screen is the cursor's, by its counter. The time mapping is `tfdt - video.tfdt_base_ns`.
    #[test]
    fn the_recordings_decoder_hands_over_the_cursors_frame_on_a_ring_save() {
        let dir = std::env::temp_dir().join(format!("simee-player-ring-{}", std::process::id()));
        let video = ring_saved(&dir);
        let fed = Arc::new(AtomicUsize::new(0));
        let files = Files { dir: dir.clone(), video, fed: fed.clone(), decoder: None, codec: None };
        let mut p = PlaybackSession::open("ring", Box::new(files), Box::new(|| {}));
        settle(&mut p);
        assert_eq!(p.error, None);
        let index = &p.opened.as_ref().unwrap().index;
        assert_eq!(&index.times()[..8], [0, 0, 0, 0, 0, 0, 0, 50_000_000], "frames before the origin are at 0");
        assert_eq!((p.shown, counter_of(&p.pixels.rgba())), (Some(6), 6), "the screen at 0 is the last frame before the origin");
        assert_eq!(fed.load(Ordering::SeqCst), 7, "decoded from the IDR before the origin");
        p.command(Command::Frame(Dir::Forward));
        settle(&mut p);
        assert_eq!((counter_of(&p.pixels.rgba()), fed.load(Ordering::SeqCst)), (7, 8), "a step forward feeds one frame");
        let script = [
            Command::Seek(1_234_000_000),
            Command::Frame(Dir::Forward),
            Command::Frame(Dir::Back),
            Command::Seek(250_000_000),
            Command::Seek(4_050_000_000),
            Command::End,
            Command::Start,
            Command::Seek(2_000_000_000),
        ];
        for c in script {
            p.command(c);
            settle(&mut p);
            assert_eq!(p.error, None);
            let want = p.opened.as_ref().unwrap().index.frame_at(p.cursor.t_ns).unwrap();
            assert_eq!(counter_of(&p.pixels.rgba()), want, "after {c:?} the cursor is at {} ns", p.cursor.t_ns);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ----- the codec: VideoToolbox first, the host's codec for what it refuses (#1055)

    /// A codec that refuses at `start` or, after `sends_ok` units, at `send`; it counts starts.
    struct Refusing {
        starts: Arc<AtomicUsize>,
        sends_ok: Option<usize>,
        sent: usize,
    }

    impl sim_api::Codec for Refusing {
        fn start(&mut self, _: sim_api::VideoStream) -> Result<(), String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.sends_ok.is_none() { Err("unsupported: injected".into()) } else { Ok(()) }
        }

        fn send(&mut self, _: &[u8], _: bool) -> Result<(), String> {
            self.sent += 1;
            if self.sends_ok.is_some_and(|n| self.sent > n) { Err("injected decode failure".into()) } else { Ok(()) }
        }

        fn receive(&mut self) -> Result<Frame, String> {
            Err("injected: no picture".into())
        }

        fn stop(&mut self) {}
    }

    /// A codec for the retry tests: `never_starts` refuses every start; `fail_sends_in_run` makes
    /// the first run (the first start's) fail its send number `n` (0-based), later runs succeed.
    struct Flaky {
        starts: Arc<AtomicUsize>,
        fail_sends_in_run: Option<usize>,
        run: usize,
        sent: usize,
        never_starts: bool,
    }

    impl sim_api::Codec for Flaky {
        fn start(&mut self, _: sim_api::VideoStream) -> Result<(), String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.never_starts {
                return Err("injected: can't start".into());
            }
            self.run += 1;
            self.sent = 0;
            Ok(())
        }

        fn send(&mut self, _: &[u8], _: bool) -> Result<(), String> {
            let n = self.sent;
            self.sent += 1;
            if self.run == 1 && self.fail_sends_in_run == Some(n) { Err("injected decode failure".into()) } else { Ok(()) }
        }

        fn receive(&mut self) -> Result<Frame, String> {
            Err("injected: no picture".into())
        }

        fn stop(&mut self) {}
    }

    fn ring_session(name: &str, codec: Box<dyn sim_api::Codec>) -> (PlaybackSession, Arc<AtomicUsize>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("simee-player-{name}-{}", std::process::id()));
        let video = ring_saved(&dir);
        let fed = Arc::new(AtomicUsize::new(0));
        let files = Files { dir: dir.clone(), video, fed: fed.clone(), decoder: None, codec: Some(codec) };
        (PlaybackSession::open(name, Box::new(files), Box::new(|| {})), fed, dir)
    }

    #[test]
    fn a_stream_the_first_codec_refuses_plays_on_the_fallback() {
        let starts = Arc::new(AtomicUsize::new(0));
        let fed = Arc::new(AtomicUsize::new(0));
        let first = Box::new(Refusing { starts: starts.clone(), sends_ok: None, sent: 0 });
        let fallback = Box::new(CounterCodec { fed: fed.clone(), shown: Default::default() });
        let (mut p, _, dir) = ring_session("refused", Box::new(Preferred::new(first, fallback)));
        settle(&mut p);
        assert_eq!(p.error, None);
        assert_eq!(counter_of(&p.pixels.rgba()), 6, "the fallback's frame");
        assert!(fed.load(Ordering::SeqCst) > 0, "the fallback decoded");
        for t in [1_234_000_000, 4_050_000_000] {
            p.command(Command::Seek(t));
            settle(&mut p);
            assert_eq!(counter_of(&p.pixels.rgba()), p.wanted().unwrap());
        }
        assert_eq!(starts.load(Ordering::SeqCst), 1, "a refused stream isn't offered to the first codec again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_decode_failing_on_the_first_codec_moves_the_stream_to_the_fallback() {
        let starts = Arc::new(AtomicUsize::new(0));
        let fed = Arc::new(AtomicUsize::new(0));
        let first = Box::new(Refusing { starts: starts.clone(), sends_ok: Some(2), sent: 0 });
        let fallback = Box::new(CounterCodec { fed: fed.clone(), shown: Default::default() });
        let mut codec = Preferred::new(first, fallback);
        let stream = sim_api::VideoStream { fourcc: sim_core::ivf::Fourcc::H264, width: 96, height: 160 };
        use sim_api::Codec as _;
        codec.start(stream).expect("starts on the first");
        assert!(!codec.on_fallback());
        assert!(codec.send(b"a", false).is_ok() && codec.send(b"b", false).is_ok());
        assert!(codec.send(b"c", true).is_err(), "the failure is reported");
        codec.stop();
        codec.start(stream).expect("starts again");
        assert!(codec.on_fallback(), "the stream that failed goes to the fallback");
        // And through the player: the first request fails, the player asks again and the fallback answers.
        let first = Box::new(Refusing { starts: starts.clone(), sends_ok: Some(1), sent: 0 });
        let fallback = Box::new(CounterCodec { fed: fed.clone(), shown: Default::default() });
        let (mut p, _, dir) = ring_session("failing", Box::new(Preferred::new(first, fallback)));
        let deadline = Instant::now() + Duration::from_secs(10);
        p.tick(0.0);
        while p.opened.is_none() || p.shown != p.wanted() {
            assert!(Instant::now() < deadline, "the fallback answered");
            p.wait(Duration::from_millis(50));
            p.tick(0.0);
        }
        assert_eq!((p.shown, counter_of(&p.pixels.rgba())), (Some(6), 6));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fallback_that_cannot_start_gives_the_stream_back_to_the_first_codec() {
        use sim_api::Codec as _;
        let stream = sim_api::VideoStream { fourcc: sim_core::ivf::Fourcc::H264, width: 96, height: 160 };
        let first_starts = Arc::new(AtomicUsize::new(0));
        let fallback_starts = Arc::new(AtomicUsize::new(0));
        // The first codec takes the stream and fails one send (a transient error); the fallback never starts.
        let first = Box::new(Flaky { starts: first_starts.clone(), fail_sends_in_run: Some(0), run: 0, sent: 0, never_starts: false });
        let fallback = Box::new(Flaky { starts: fallback_starts.clone(), fail_sends_in_run: None, run: 0, sent: 0, never_starts: true });
        let mut codec = Preferred::new(first, fallback);
        codec.start(stream).unwrap();
        assert!(codec.send(b"a", true).is_err(), "the transient error is reported");
        // The next request: the fallback can't start, the first codec gets a fresh decoder.
        codec.stop();
        codec.start(stream).expect("retried on the first codec");
        assert!(!codec.on_fallback());
        assert!(codec.send(b"b", true).is_ok(), "the next frame decodes on the first codec");
        assert_eq!((first_starts.load(Ordering::SeqCst), fallback_starts.load(Ordering::SeqCst)), (2, 1), "one retry");
        // A first codec that keeps failing is tried once per start, not in a loop.
        let first = Box::new(Flaky { starts: first_starts.clone(), fail_sends_in_run: None, run: 0, sent: 0, never_starts: true });
        let fallback = Box::new(Flaky { starts: fallback_starts.clone(), fail_sends_in_run: None, run: 0, sent: 0, never_starts: true });
        let mut codec = Preferred::new(first, fallback);
        let before = first_starts.load(Ordering::SeqCst);
        assert!(codec.start(stream).is_err());
        assert_eq!(first_starts.load(Ordering::SeqCst) - before, 2, "the initial try and one retry");
    }

    #[test]
    fn a_working_fallback_is_still_used_after_a_first_codec_error() {
        use sim_api::Codec as _;
        let stream = sim_api::VideoStream { fourcc: sim_core::ivf::Fourcc::H264, width: 96, height: 160 };
        let first_starts = Arc::new(AtomicUsize::new(0));
        let fallback_starts = Arc::new(AtomicUsize::new(0));
        let first = Box::new(Flaky { starts: first_starts.clone(), fail_sends_in_run: Some(0), run: 0, sent: 0, never_starts: false });
        let fallback = Box::new(Flaky { starts: fallback_starts.clone(), fail_sends_in_run: None, run: 0, sent: 0, never_starts: false });
        let mut codec = Preferred::new(first, fallback);
        codec.start(stream).unwrap();
        assert!(codec.send(b"a", true).is_err());
        codec.stop();
        codec.start(stream).unwrap();
        assert!(codec.on_fallback(), "the fallback takes the stream");
        assert_eq!((first_starts.load(Ordering::SeqCst), fallback_starts.load(Ordering::SeqCst)), (1, 1), "no retry of the first");
    }

    #[test]
    fn the_counter_survives_a_round_trip() {
        for n in [0, 7, 255, 256, 1234] {
            assert_eq!(counter_of(&counter_frame(40, 20, n).rgba), n);
        }
    }

    // ----- VideoToolbox on recordings ffmpeg made (#1055; macOS)

    #[cfg(target_os = "macos")]
    mod vt {
        use std::io::Write;
        use std::path::{Path, PathBuf};
        use std::process::{Command as Process, Stdio};

        use super::*;

        const W: u32 = 128;
        const H: u32 = 96;
        const FRAMES: usize = 20;
        const GOP: usize = 5;

        /// Frame `n`'s solid color: far from every other frame's.
        fn color(n: usize) -> [u8; 3] {
            [(16 + n * 11) as u8, (230 - n * 9) as u8, (40 + (n * 53) % 170) as u8]
        }

        /// The frame on screen, by its center pixel's color (checked to be near that frame's).
        fn frame_on_screen(p: &PlaybackSession) -> usize {
            assert_eq!(p.pixels.size(), (W, H));
            let rgba = p.pixels.rgba();
            let at = ((H / 2 * W + W / 2) * 4) as usize;
            let px = [rgba[at], rgba[at + 1], rgba[at + 2]];
            let d = |c: [u8; 3]| (0..3).map(|i| (i32::from(c[i]) - i32::from(px[i])).pow(2)).sum::<i32>();
            let n = (0..FRAMES).min_by_key(|&n| d(color(n))).expect("frames");
            assert!((0..3).all(|i| px[i].abs_diff(color(n)[i]) <= 12), "pixel {px:?} near frame {n}'s {:?}", color(n));
            n
        }

        fn ffmpeg() -> Option<PathBuf> {
            let env = std::env::var_os("SIMEE_FFMPEG").map(PathBuf::from);
            let path = std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).map(|d| d.join("ffmpeg")).collect::<Vec<_>>())
                .unwrap_or_default();
            env.into_iter().chain([PathBuf::from("/opt/homebrew/bin/ffmpeg")]).chain(path).find(|p| p.is_file())
        }

        /// The fixture's frames through ffmpeg with `args`, written to `out`; false (with a SKIP
        /// line) when ffmpeg or its encoder is missing.
        fn encode(args: &[&str], out: &Path) -> bool {
            let Some(ffmpeg) = ffmpeg() else {
                eprintln!("SKIP: no ffmpeg (set SIMEE_FFMPEG)");
                return false;
            };
            let size = format!("{W}x{H}");
            let mut child = Process::new(ffmpeg)
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-s",
                    &size,
                    "-r",
                    "10",
                    "-i",
                    "pipe:0",
                ])
                .args(args)
                .arg(out)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("ffmpeg starts");
            let mut stdin = child.stdin.take().expect("stdin");
            for n in 0..FRAMES {
                let px: Vec<u8> = (0..W * H).flat_map(|_| color(n)).collect();
                stdin.write_all(&px).expect("ffmpeg reads the frames");
            }
            drop(stdin);
            let done = child.wait_with_output().expect("ffmpeg runs");
            if !done.status.success() {
                eprintln!("SKIP: ffmpeg {args:?}: {}", String::from_utf8_lossy(&done.stderr).trim());
            }
            done.status.success()
        }

        fn temp(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("simee-player-vt-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("video")).unwrap();
            dir
        }

        /// A recording of ffmpeg's H.264 as a take writes one: `init.mp4` from the first IDR's SPS
        /// and PPS, two segments of 10 frames, `index.jsonl`.
        fn h264_recording(dir: &Path) -> Option<sim_recording::recording::Video> {
            use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
            let stream_path = dir.join("fixture.h264");
            let keyint = format!("keyint={GOP}:min-keyint={GOP}:scenecut=0:aud=1");
            if !encode(&["-c:v", "libx264", "-bf", "0", "-pix_fmt", "yuv420p", "-x264-params", &keyint, "-f", "h264"], &stream_path) {
                return None;
            }
            let stream = std::fs::read(&stream_path).unwrap();
            // Access units at their delimiters (type 9), each NAL behind a 4-byte start code.
            let mut aus: Vec<Vec<u8>> = Vec::new();
            let mut nals: Vec<&[u8]> = Vec::new();
            let at: Vec<usize> = (0..stream.len().saturating_sub(3)).filter(|&i| stream[i..i + 3] == [0, 0, 1]).map(|i| i + 3).collect();
            for (k, &a) in at.iter().enumerate() {
                let mut b = at.get(k + 1).map_or(stream.len(), |&n| n - 3);
                while b > a && stream[b - 1] == 0 {
                    b -= 1;
                }
                nals.push(&stream[a..b]);
            }
            for nal in &nals {
                if nal[0] & 0x1f == 9 || aus.is_empty() {
                    aus.push(Vec::new());
                }
                let au = aus.last_mut().unwrap();
                au.extend_from_slice(&[0, 0, 0, 1]);
                au.extend_from_slice(nal);
            }
            assert_eq!(aus.len(), FRAMES, "one access unit per frame");
            let sps = nals.iter().find(|n| n[0] & 0x1f == 7).expect("an SPS");
            let pps = nals.iter().find(|n| n[0] & 0x1f == 8).expect("a PPS");
            let video = dir.join("video");
            let mut mux = Fmp4Muxer::new(W as u16, H as u16, TIMESCALE);
            std::fs::write(video.join("init.mp4"), mux.init(sps, pps).unwrap()).unwrap();
            let mut index = String::new();
            for seq in 0..2usize {
                let samples: Vec<Sample<'_>> = (seq * 10..seq * 10 + 10)
                    .map(|n| Sample { annexb: &aus[n], pts_ns: n as u64 * 100_000_000, keyframe: n % GOP == 0 })
                    .collect();
                std::fs::write(video.join(format!("seg-{:06}.m4s", seq + 1)), mux.segment(&samples, seq as u32 + 1).unwrap().media)
                    .unwrap();
                index.push_str(&format!("{}\n", json!({"seq": seq + 1, "t_ns": seq as u64 * 1_000_000_000})));
            }
            std::fs::write(video.join("index.jsonl"), index).unwrap();
            Some(serde_json::from_value(json!({"state": "segments", "codec": "h264", "width": W, "height": H})).unwrap())
        }

        /// A transcoded recording: ffmpeg's VP9 in `video.webm`.
        fn vp9_recording(dir: &Path) -> Option<sim_recording::recording::Video> {
            let g = GOP.to_string();
            let args = [
                "-c:v",
                "libvpx-vp9",
                "-g",
                &g,
                "-keyint_min",
                &g,
                "-crf",
                "10",
                "-b:v",
                "0",
                "-auto-alt-ref",
                "0",
                "-lag-in-frames",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "webm",
            ];
            if !encode(&args, &dir.join("video.webm")) {
                return None;
            }
            std::fs::remove_dir_all(dir.join("video")).unwrap();
            Some(serde_json::from_value(json!({"state": "webm", "codec": "vp9", "file": "video.webm", "width": W, "height": H})).unwrap())
        }

        fn play(name: &str, dir: &Path, video: sim_recording::recording::Video, codec: Box<dyn sim_api::Codec>) -> PlaybackSession {
            let files = Files { dir: dir.to_owned(), video, fed: Arc::default(), decoder: None, codec: Some(codec) };
            let mut p = PlaybackSession::open(name, Box::new(files), Box::new(|| {}));
            settle(&mut p);
            assert_eq!(p.error, None);
            p
        }

        /// Every frame stepped through in order, then seeks into other GOPs: the frame on screen is
        /// the cursor's, by its color.
        fn steps_and_seeks(p: &mut PlaybackSession) {
            assert_eq!(p.opened.as_ref().unwrap().index.len(), FRAMES);
            assert_eq!(frame_on_screen(p), 0);
            for n in 1..FRAMES {
                p.command(Command::Frame(Dir::Forward));
                settle(p);
                assert_eq!(p.error, None);
                assert_eq!(frame_on_screen(p), n, "step to frame {n}");
            }
            for t in [1_300_000_000, 250_000_000, 1_950_000_000, 1_000_000_000, 700_000_000, 0] {
                p.command(Command::Seek(t));
                settle(p);
                assert_eq!(p.error, None);
                let want = p.wanted().unwrap();
                assert_eq!(want, (t / 100_000_000) as usize);
                assert_eq!(frame_on_screen(p), want, "the seek to {t} ns");
            }
        }

        #[test]
        fn videotoolbox_plays_an_h264_recording_from_its_segments() {
            let dir = temp("h264");
            let Some(video) = h264_recording(&dir) else { return };
            let mut p = play("vt-h264", &dir, video, Box::new(VtCodec::new()));
            steps_and_seeks(&mut p);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn videotoolbox_plays_a_vp9_webm() {
            if !sim_encode::vp9_available() {
                eprintln!("SKIP: VideoToolbox has no VP9 decoder here");
                return;
            }
            let dir = temp("vp9");
            let Some(video) = vp9_recording(&dir) else { return };
            let mut p = play("vt-vp9", &dir, video, Box::new(VtCodec::new()));
            steps_and_seeks(&mut p);
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A codec standing in for the host's ffmpeg: each picture is solid in frame `n`'s color,
        /// `n` the units since the last VP9 keyframe (right within the first GOP); it counts what
        /// it decoded.
        struct Stand {
            fed: Arc<AtomicUsize>,
            n: usize,
            shown: std::collections::VecDeque<Frame>,
        }

        impl sim_api::Codec for Stand {
            fn start(&mut self, _: sim_api::VideoStream) -> Result<(), String> {
                Ok(())
            }

            fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
                if unit[0] >> 6 == 0b10 && unit[0] & 0b0000_1100 == 0 {
                    self.n = 0;
                }
                self.fed.fetch_add(1, Ordering::SeqCst);
                if show {
                    let [r, g, b] = color(self.n);
                    let rgba = (0..W * H).flat_map(|_| [r, g, b, 255]).collect();
                    self.shown.push_back(Frame { width: W, height: H, rgba });
                }
                self.n += 1;
                Ok(())
            }

            fn receive(&mut self) -> Result<Frame, String> {
                self.shown.pop_front().ok_or_else(|| "nothing asked".into())
            }

            fn stop(&mut self) {
                self.shown.clear();
            }
        }

        /// With VP9 made unavailable to VideoToolbox, the WebM plays on the fallback codec.
        #[test]
        fn without_vp9_in_videotoolbox_the_webm_plays_on_the_fallback() {
            let dir = temp("vp9-fallback");
            let Some(video) = vp9_recording(&dir) else { return };
            let fed = Arc::new(AtomicUsize::new(0));
            let fallback = Box::new(Stand { fed: fed.clone(), n: 0, shown: Default::default() });
            let codec = Preferred::new(Box::new(VtCodec::with_vp9(|| false)), fallback);
            let p = play("vt-fallback", &dir, video, Box::new(codec));
            assert_eq!(frame_on_screen(&p), 0);
            assert!(fed.load(Ordering::SeqCst) > 0, "the fallback decoded the WebM");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn videotoolbox_refuses_vp9_when_the_host_has_no_decoder() {
            use sim_api::Codec as _;
            let stream = sim_api::VideoStream { fourcc: sim_core::ivf::Fourcc::Vp9, width: W, height: H };
            let err = VtCodec::with_vp9(|| false).start(stream).expect_err("refused");
            assert!(err.starts_with("unsupported:"), "{err}");
            let h264 = sim_api::VideoStream { fourcc: sim_core::ivf::Fourcc::H264, width: W, height: H };
            assert!(VtCodec::with_vp9(|| false).start(h264).is_ok(), "H.264 still decodes");
        }
    }
}
