//! The frames of an app that runs on the host itself (`host_app`, #6477), in memory it shares with simee.
//!
//! simee makes the memory ([`RunFrames::new`]), a few slots of whole pages, and one socket. The app's process starts with
//! its end of that, and the memory comes through it, as a descriptor with the first line: the sandbox needs no new rule. The app draws into a slot it has and says so. The
//! encoder reads the slot where it is: VideoToolbox through an IOSurface over the same memory, OpenH264's conversion from
//! the memory itself. simee copies no frame.
//!
//! The socket's lines, all numbers in decimal:
//!
//! - to the app, first: `ring <slots> <slot bytes>`, with the memory; then `watch <side> <rate>` when somebody wants
//!   frames, at most `rate` a second, and `watch 0 0` when nobody does; `release <seq>` for each frame whose slot is the app's again.
//! - from the app: `frame <seq> <slot> <width> <height> <age us> <dropped> <copies>`. The slot holds BGRA rows, top row
//!   first, [`stride`] bytes apart, and is simee's until released. `seq` goes up from 1. `age` is how long ago the app's
//!   frame began: a time of the app's own clock would need both to read the same one. `dropped` is how many frames the
//!   app has not drawn, in all, because it had no slot; it never waits for one. `copies` is how often the processor
//!   copied this picture on its way into the slot.
//!
//! `side` is the longest side anybody wants: an app for which a smaller picture is less work may draw one of that size,
//! in the screen's proportions.
//!
//! An app draws nothing while nobody watches, one frame when somebody begins to, and then only what changes: a still
//! screen costs nothing. What the app says isn't trusted: `Table::arrive` holds every line against what is out, and one
//! that doesn't fit ends the run's frames. A slot written while simee reads it is a wrong picture and nothing else.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::SharedMap;

use crate::stream::Source;
use crate::{Error, Result};

/// One drawn into, one waiting, one being encoded: with a slot for each the app always has one to draw into, unless
/// encoding a frame takes longer than drawing two.
pub const SLOTS: usize = 3;

/// A slot is whole pages of the largest size in use (16 KiB on Apple silicon), for an IOSurface to sit on.
const PAGE: usize = 16384;

/// The largest side of a picture, as the emulator's.
const MAX_SIDE: u32 = 8192;

/// The longest line: seven numbers of 20 digits are under it.
const MAX_LINE: u64 = 200;

/// A frame can't have begun longer ago than this: a clock that is off moves a picture by this much at most.
const MAX_AGE: Duration = Duration::from_secs(1);

/// How long the last picture stands when the run has ended, for a recording to be stopped as any other.
const LAST_PICTURE: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(5) };

/// Bytes from one row to the next: a multiple of 64, which Metal asks of a texture over memory.
pub fn stride(width: u32) -> usize {
    (width as usize * 4).next_multiple_of(64)
}

/// The bytes of a slot for pictures as large as `width` by `height`.
fn slot_bytes(width: u32, height: u32) -> Option<usize> {
    let fits = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height);
    fits.then(|| (stride(width) * height as usize).next_multiple_of(PAGE))
}

/// What the app says of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Said {
    seq: u64,
    slot: usize,
    size: (u32, u32),
    age: Duration,
    dropped: u64,
    copies: u64,
}

impl Said {
    fn parse(line: &str) -> Option<Said> {
        let mut words = line.strip_prefix("frame ")?.split(' ').map(|w| w.parse::<u64>().ok());
        let mut next = || words.next()?;
        let (seq, slot) = (next()?, usize::try_from(next()?).ok()?);
        let size = (u32::try_from(next()?).ok()?, u32::try_from(next()?).ok()?);
        let (age, dropped, copies) = (Duration::from_micros(next()?), next()?, next()?);
        words.next().is_none().then_some(Said { seq, slot, size, age, dropped, copies })
    }
}

/// Which slots hold frames simee has, and what the app has told of them.
#[derive(Debug, Default)]
struct Table {
    /// The frame in each slot until it is released.
    out: [Option<u64>; SLOTS],
    last: u64,
    dropped: u64,
    copies: u64,
}

impl Table {
    /// Takes a frame in, if the app may say this: the slot is its own, the picture fits it, and the numbers go up.
    fn arrive(&mut self, said: Said, slot_len: usize) -> std::result::Result<(), String> {
        let Said { seq, slot, size: (w, h), .. } = said;
        let Some(out) = self.out.get_mut(slot) else { return Err(format!("there is no slot {slot}")) };
        if let Some(there) = out {
            return Err(format!("frame {seq} is in slot {slot}, where frame {there} still is"));
        }
        if seq <= self.last {
            return Err(format!("frame {seq} comes after frame {}", self.last));
        }
        if slot_bytes(w, h).is_none_or(|n| n > slot_len) {
            return Err(format!("a {w}x{h} picture doesn't fit a slot of {slot_len} bytes"));
        }
        if said.dropped < self.dropped {
            return Err(format!("{} frames were dropped, and before it was {}", said.dropped, self.dropped));
        }
        *out = Some(seq);
        (self.last, self.dropped, self.copies) = (seq, said.dropped, self.copies.saturating_add(said.copies));
        Ok(())
    }
}

/// What a run's frames have come to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunCounts {
    /// Frames the app drew and handed over.
    pub frames: u64,
    /// Frames the app didn't draw because every slot was still simee's.
    pub dropped: u64,
    /// Frames the app drew that no encoder took: the next one came first.
    pub skipped: u64,
    /// Copies the processor made of whole pictures, over all frames, the app's included.
    pub copies: u64,
}

struct Shared {
    memory: Arc<SharedMap>,
    slot_len: usize,
    /// The socket's write side, until the frames end. Closed then, not only shut down: on macOS an app that is blocked in a
    /// write doesn't hear of a shutdown.
    link: Mutex<Option<UnixStream>>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    table: Table,
    frames: u64,
    skipped: u64,
    /// The newest frame, while somebody watches.
    newest: Option<RunFrame>,
    watchers: Vec<Want>,
    /// Why no more frames come, and since when.
    over: Option<(String, Instant)>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One short line to the app. An app that reads none of them is as good as gone: nothing waits for it.
    fn tell(&self, line: &str) {
        let mut link = self.link.lock().unwrap_or_else(|p| p.into_inner());
        if link.as_mut().is_some_and(|l| l.write_all(line.as_bytes()).is_err()) {
            hang_up(&mut link);
        }
    }

    fn end(&self, why: String) {
        let last = {
            let mut state = self.lock();
            state.over.get_or_insert((why, Instant::now()));
            state.newest.take()
        };
        drop(last); // Not under the lock, which giving a slot back takes.
        hang_up(&mut self.link.lock().unwrap_or_else(|p| p.into_inner()));
        self.changed.notify_all();
    }
}

/// Ends the socket, also for the thread that reads it, which closes its own handle then.
fn hang_up(link: &mut Option<UnixStream>) {
    if let Some(link) = link.take() {
        let _ = link.shutdown(std::net::Shutdown::Both);
    }
}

/// One frame, in the slot the app drew it into. The slot is the app's again when the last handle is dropped.
#[derive(Clone)]
pub struct RunFrame(Arc<Held>);

struct Held {
    shared: Arc<Shared>,
    slot: usize,
    seq: u64,
    size: (u32, u32),
    at: Instant,
    /// Whether an encoder took it.
    taken: AtomicBool,
}

impl Drop for Held {
    fn drop(&mut self) {
        // First, for the app may use the slot as soon as it is told.
        let mut state = self.shared.lock();
        state.table.out[self.slot] = None;
        state.skipped += u64::from(!self.taken.load(Ordering::Relaxed));
        drop(state);
        self.shared.tell(&format!("release {}\n", self.seq));
    }
}

impl RunFrame {
    pub fn seq(&self) -> u64 {
        self.0.seq
    }

    pub fn size(&self) -> (u32, u32) {
        self.0.size
    }

    /// When the app's frame began, on this process's clock.
    pub fn at(&self) -> Instant {
        self.0.at
    }

    fn offset(&self) -> usize {
        self.0.slot * self.0.shared.slot_len
    }

    /// The picture where it is, in the shared memory: BGRA rows, [`stride`] bytes apart.
    pub fn bytes(&self) -> &[u8] {
        let (w, h) = self.0.size;
        &self.0.shared.memory.as_slice()[self.offset()..][..stride(w) * h as usize]
    }
}

/// The first line, and the memory with it.
fn send_ring(link: &UnixStream, memory: &File, slot_len: usize) -> std::io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    let mut room = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut with = SendAncillaryBuffer::new(&mut room);
    let handles = [memory.as_fd()];
    with.push(SendAncillaryMessage::ScmRights(&handles));
    let line = format!("ring {SLOTS} {slot_len}\n");
    // Into an empty socket: it takes a short line whole.
    sendmsg(link, &[std::io::IoSlice::new(line.as_bytes())], &mut with, SendFlags::empty())?;
    Ok(())
}

/// A run's frames, for whoever wants them.
pub struct RunFrames {
    shared: Arc<Shared>,
    reader: Option<JoinHandle<()>>,
}

impl RunFrames {
    /// Memory for pictures up to `width` by `height`, and the app's end of the socket, which its process starts with.
    /// The frames end when that closes, so nobody here keeps it.
    pub fn new(width: u32, height: u32) -> Result<(RunFrames, UnixStream)> {
        let failed = |e: std::io::Error| Error::Source(format!("memory for a run's frames: {e}"));
        let slot_len = slot_bytes(width, height).ok_or_else(|| Error::InvalidInput(format!("a {width}x{height} screen")))?;
        let (map, memory) = SharedMap::unnamed(slot_len * SLOTS).map_err(failed)?;
        let (link, theirs) = UnixStream::pair().map_err(failed)?;
        link.set_write_timeout(Some(Duration::from_millis(100))).map_err(failed)?;
        send_ring(&link, &memory, slot_len).map_err(failed)?;
        let lines = link.try_clone().map_err(failed)?;
        let shared = Arc::new(Shared {
            memory: Arc::new(map),
            slot_len,
            link: Mutex::new(Some(link)),
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let (to, name) = (shared.clone(), "run-frames".to_owned());
        let reader = std::thread::Builder::new().name(name).spawn(move || read(&to, lines)).map_err(failed)?;
        Ok((RunFrames { shared, reader: Some(reader) }, theirs))
    }

    /// Waits for the app's first picture, having it draw one. False when the run ends or `canceled` says so first.
    pub fn first(&self, canceled: &dyn Fn() -> bool) -> bool {
        let _watching = Watching::new(&self.shared, Want::default());
        let mut state = self.shared.lock();
        while state.frames == 0 {
            if state.over.is_some() || canceled() {
                return false;
            }
            state = self.shared.changed.wait_timeout(state, Duration::from_millis(50)).map_or_else(|p| p.into_inner().0, |(s, _)| s);
        }
        true
    }

    pub fn counts(&self) -> RunCounts {
        let state = self.shared.lock();
        RunCounts { frames: state.frames, dropped: state.table.dropped, skipped: state.skipped, copies: state.table.copies }
    }
}

impl Drop for RunFrames {
    fn drop(&mut self) {
        self.shared.end("the run has ended".into());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Reads the app's lines until it is gone or says what it can't.
fn read(shared: &Arc<Shared>, link: UnixStream) {
    let mut lines = BufReader::new(link);
    let mut line = String::new();
    let why = loop {
        line.clear();
        match (&mut lines).take(MAX_LINE).read_line(&mut line) {
            Ok(0) | Err(_) => break "the app's process has ended".to_owned(),
            Ok(_) => {}
        }
        let now = Instant::now();
        let Some(said) = line.strip_suffix('\n').and_then(Said::parse) else {
            break format!("the app's frames: not a line of theirs: {:?}", line.chars().take(80).collect::<String>());
        };
        let before = {
            let mut state = shared.lock();
            if state.over.is_some() {
                return;
            }
            if let Err(e) = state.table.arrive(said, shared.slot_len) {
                break format!("the app's frames: {e}");
            }
            state.frames += 1;
            let at = now.checked_sub(said.age.min(MAX_AGE)).unwrap_or(now);
            let frame = RunFrame(Arc::new(Held {
                shared: shared.clone(),
                slot: said.slot,
                seq: said.seq,
                size: said.size,
                at,
                taken: AtomicBool::new(false),
            }));
            // One that was on its way when the last watcher left goes straight back.
            if state.watchers.is_empty() { Some(frame) } else { state.newest.replace(frame) }
        };
        drop(before);
        shared.changed.notify_all();
    };
    shared.end(why);
}

/// Somebody who wants the frames: while one is there, the app draws.
struct Watching(Arc<Shared>, Want);

/// What a watcher has use for: no longer side and no higher rate.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Want {
    side: u32,
    fps: u32,
}

impl Default for Want {
    fn default() -> Want {
        Want { side: MAX_SIDE, fps: 60 }
    }
}

/// What all the watchers together have use for, as the app is told.
fn watch_line(all: &[Want]) -> String {
    let most = |of: fn(&Want) -> u32| all.iter().map(of).max().unwrap_or(0);
    format!("watch {} {}\n", most(|w| w.side), most(|w| w.fps))
}

impl Watching {
    fn new(shared: &Arc<Shared>, want: Want) -> Watching {
        let mut state = shared.lock();
        let before = watch_line(&state.watchers);
        state.watchers.push(want);
        let now = watch_line(&state.watchers);
        if now != before {
            shared.tell(&now);
        }
        drop(state);
        Watching(shared.clone(), want)
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let last = {
            let mut state = self.0.lock();
            let before = watch_line(&state.watchers);
            if let Some(i) = state.watchers.iter().position(|w| *w == self.1) {
                state.watchers.swap_remove(i);
            }
            let now = watch_line(&state.watchers);
            if now != before {
                self.0.tell(&now);
            }
            if !state.watchers.is_empty() {
                return;
            }
            state.newest.take()
        };
        drop(last);
    }
}

/// A run as a source for the encoder, one more beside a device's screen.
pub struct RunSource {
    frames: Arc<RunFrames>,
    watching: Watching,
    /// The frame the encoder is reading.
    current: Option<RunFrame>,
    /// The newest frame `wait` or `picture` has told of.
    told: Option<u64>,
    taken_at: Option<Instant>,
    /// Frames a newer one replaced before `wait` told of them.
    unreported: u64,
    #[cfg(target_os = "macos")]
    surfaces: [Option<Wrapped>; SLOTS],
}

impl RunSource {
    /// For an encoder of `max_size` (the longest side; none: the screen's own) and `fps`.
    pub fn new(frames: Arc<RunFrames>, max_size: Option<u32>, fps: u32) -> RunSource {
        let all = Want::default();
        let want = Want { side: max_size.map_or(all.side, |m| m.clamp(1, all.side)), fps: fps.clamp(1, all.fps) };
        let watching = Watching::new(&frames.shared, want);
        RunSource {
            frames,
            watching,
            current: None,
            told: None,
            taken_at: None,
            unreported: 0,
            #[cfg(target_os = "macos")]
            surfaces: Default::default(),
        }
    }

    pub fn counts(&self) -> RunCounts {
        self.frames.counts()
    }

    fn wait_newer(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        let shared = &self.watching.0;
        let mut state = shared.lock();
        loop {
            if let Some(frame) = state.newest.as_ref().filter(|f| self.told.is_none_or(|t| f.seq() > t)) {
                self.unreported += self.told.map_or(0, |t| frame.seq() - t - 1);
                self.told = Some(frame.seq());
                return Ok(Some(frame.at()));
            }
            let now = Instant::now();
            // A recording is stopped after its run: until then the last picture stands.
            let ends = state.over.as_ref().map(|(_, since)| *since + LAST_PICTURE);
            if let Some((why, _)) = state.over.as_ref().filter(|_| ends.is_some_and(|e| now >= e)) {
                return Err(Error::Source(why.clone()));
            }
            if now >= deadline {
                return Ok(None);
            }
            let until = ends.map_or(deadline, |e| e.min(deadline));
            state = shared.changed.wait_timeout(state, until - now).map_or_else(|p| p.into_inner().0, |(s, _)| s);
        }
    }

    #[cfg(test)]
    fn newest_taken(&self) -> RunFrame {
        self.current.as_ref().expect("a picture was taken").clone()
    }

    /// The newest frame, if it isn't the current one.
    fn newer(&mut self) -> Option<RunFrame> {
        let have = self.current.as_ref().map_or(0, RunFrame::seq);
        let frame = self.watching.0.lock().newest.clone().filter(|f| f.seq() > have)?;
        self.unreported += self.told.map_or(0, |t| frame.seq() - t);
        self.told = Some(frame.seq());
        self.taken_at = Some(frame.at());
        frame.0.taken.store(true, Ordering::Relaxed);
        Some(frame)
    }
}

/// A slot as VideoToolbox takes it, made once for each size.
#[cfg(target_os = "macos")]
struct Wrapped {
    size: (u32, u32),
    surface: sim_coresim::MemorySurface<SharedMap>,
    buffer: sim_coresim::videotoolbox::PixelBuffer,
}

#[cfg(target_os = "macos")]
impl RunSource {
    /// Has the slot's surface show `frame`.
    fn wrap(&mut self, frame: &RunFrame) -> Result<()> {
        let failed = |e: sim_coresim::Error| Error::Source(format!("a run's frame as a surface: {e}"));
        let (slot, size) = (&mut self.surfaces[frame.0.slot], frame.size());
        if slot.as_ref().is_none_or(|w| w.size != size) {
            let memory = frame.0.shared.memory.clone();
            let surface = sim_coresim::MemorySurface::new(memory, frame.offset(), size, stride(size.0)).map_err(failed)?;
            let buffer = sim_coresim::videotoolbox::PixelBuffer::wrap_surface(surface.surface()).map_err(failed)?;
            *slot = Some(Wrapped { size, surface, buffer });
        }
        if let Some(wrapped) = slot {
            wrapped.surface.changed();
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl Source for RunSource {
    type Picture = sim_coresim::videotoolbox::PixelBuffer;

    fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        self.wait_newer(deadline)
    }

    fn picture(&mut self) -> Result<Option<&Self::Picture>> {
        if let Some(frame) = self.newer() {
            self.wrap(&frame)?;
            // The last one's slot goes back here: the encoder is done with a picture by the next call.
            self.current = Some(frame);
        }
        Ok(self.current.as_ref().and_then(|f| self.surfaces[f.0.slot].as_ref()).map(|w| &w.buffer))
    }

    fn take_captured(&mut self) -> Option<Instant> {
        self.taken_at.take()
    }

    fn take_unreported(&mut self) -> u64 {
        std::mem::take(&mut self.unreported)
    }
}

#[cfg(not(target_os = "macos"))]
impl crate::i420::Pixels for RunFrame {
    fn raster(&self) -> crate::i420::Raster<'_> {
        let (width, height) = self.size();
        crate::i420::Raster { data: self.bytes(), width, height, stride: stride(width), order: crate::i420::PixelOrder::Bgra }
    }
}

#[cfg(not(target_os = "macos"))]
impl Source for RunSource {
    type Picture = RunFrame;

    fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        self.wait_newer(deadline)
    }

    fn picture(&mut self) -> Result<Option<&RunFrame>> {
        if let Some(frame) = self.newer() {
            self.current = Some(frame);
        }
        Ok(self.current.as_ref())
    }

    fn take_captured(&mut self) -> Option<Instant> {
        self.taken_at.take()
    }

    fn take_unreported(&mut self) -> u64 {
        std::mem::take(&mut self.unreported)
    }
}

#[cfg(test)]
#[path = "run_frames_tests.rs"]
mod tests;
