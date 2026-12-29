//! Frame sources for the encoder, each paced by the device's own frame announcements and each
//! stamping a frame's capture instant as it is announced.
//!
//! - [`IosSource`]: the framebuffer `IOSurface`'s frame callback; the picture is the surface
//!   itself, wrapped as a `CVPixelBuffer` (no copy; VideoToolbox converts BGRA on the GPU), or, on
//!   a turned device, a copy VideoToolbox turned upright.
//! - [`AndroidSource`]: emu's display socket and frame ring ([`FrameReader`]: a reader thread
//!   keeps the newest frame), and the picture is that frame copied once into an IOSurface-backed
//!   pool buffer. Under `emu -gpu metal` a frame comes as the IOSurface emu's GPU copied it into,
//!   and the picture wraps it as the iOS source does (no copy); it goes back to emu when the next
//!   frame replaces it. A frame that comes as pixels still takes the copy.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sim_core::duo::{Look, Screen, Step, TURN_RECHECK, TurnHold};
use sim_core::form_factor::FormFactor;
use sim_core::hid::Orientation;
use sim_core::rotation::{Rotation, ios_fallback_interface, ios_upright};
use sim_core::stream::Input;
use sim_coresim::videotoolbox::{PixelBuffer, PixelBufferPool, PixelFormat, PixelRotator};
use sim_coresim::{Device, Display, FrameWatch, ScreenWatch};

use crate::android_frames::{FrameReader, HeldSurface};
use crate::seed_watch::{Gone, LitSeed, Probe, SeedWatcher, no_callback};
use crate::stream::Source;
use crate::{Error, Result};

/// The newest capture instant, set from another thread.
#[derive(Default)]
struct Signal {
    at: Mutex<Option<Instant>>,
    changed: Condvar,
}

impl Signal {
    fn lock(&self) -> MutexGuard<'_, Option<Instant>> {
        self.at.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn post(&self, at: Instant) {
        *self.lock() = Some(at);
        self.changed.notify_one();
    }

    fn wait(&self, deadline: Instant) -> Option<Instant> {
        let mut at = self.lock();
        loop {
            if let Some(t) = at.take() {
                return Some(t);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            at = self.changed.wait_timeout(at, deadline - now).map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
    }
}

/// What [`SeedWatcher`] reads off an iOS device's screen: its callback signal and surface seed.
struct IosProbe {
    display: Display,
    /// An iPhone Duo's inner screen, and which of the two is lit.
    inner: Option<(Display, LitSeed)>,
    signal: Arc<Signal>,
    /// Counts the screens' property changes: the interface turned, so there is a new picture though
    /// no pixel may have changed.
    turns: Arc<AtomicU32>,
}

impl IosProbe {
    fn turns(&self) -> u32 {
        self.turns.load(Ordering::Acquire)
    }

    /// The screen shown, and which it is.
    fn shown(&self) -> (&Display, Screen) {
        match &self.inner {
            Some((inner, lit)) if lit.shown() == Screen::Inner => (inner, Screen::Inner),
            _ => (&self.display, Screen::Outer),
        }
    }

    fn screen(&self, screen: Screen) -> &Display {
        self.inner.as_ref().filter(|_| screen == Screen::Inner).map_or(&self.display, |(inner, _)| inner)
    }
}

impl Probe for IosProbe {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn seed(&mut self) -> Option<u32> {
        let turns = self.turns();
        let seed = |d: &Display| d.surface_handle().map(|s| s.seed());
        let outer = &self.display;
        let seed = match &mut self.inner {
            Some((inner, lit)) => lit.look(seed(outer), seed(inner), || (outer.lit(), inner.lit())),
            None => seed(outer),
        };
        seed.map(|s| s.wrapping_add(turns))
    }

    fn wait_signal(&mut self, deadline: Instant) -> Option<Instant> {
        self.signal.wait(deadline)
    }

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The count of turns seen, the screen shown and its frames' size: while they stay, so does the turn.
type TurnKey = (u32, Screen, (u32, u32));

/// The screen and turn an iPhone Duo's pictures show. A fold changes the interface orientation both
/// screens report before or after they swap, so [`TurnHold`] says when a turn read counts, as in the
/// desktop's view (#3054): without it a fold shows sideways for up to half a second.
#[derive(Default)]
struct Facing {
    shown: Option<(Screen, Rotation)>,
    hold: TurnHold,
}

impl Facing {
    /// The screen and turn to show, with `screen` in use and `read` its turn as read now.
    fn look(&mut self, screen: Screen, read: Rotation, now: Instant) -> (Screen, Rotation) {
        let (look, shown) = match self.shown {
            None => (Look::First, (screen, read)),
            Some(shown) => (if shown.0 == screen { Look::Same } else { Look::Swap }, shown),
        };
        let next = match self.hold.look(look, shown.1, read, now) {
            Step::Keep | Step::Wait => shown,
            Step::Turn(turn) => (screen, turn),
        };
        self.shown = Some(next);
        next
    }
}

/// Which way an iOS device's interface faces, as `screenshot` turns by it.
struct Upright {
    device: Device,
    device_type_id: String,
    form_factor: Option<FormFactor>,
    /// Told of each turn, one watch a screen. Empty where the runtime can't tell: the turn is then
    /// read at every picture.
    watches: Vec<ScreenWatch>,
    /// The last turn read, and what it was read for.
    read: Option<(TurnKey, Rotation)>,
    /// The interface orientation last read, for a screen that stops saying.
    interface: Option<Orientation>,
}

impl Upright {
    /// How far the frames of `display`, `raw` pixels as stored, turn clockwise to show upright.
    /// `at` is the count of turns seen and the screen shown.
    fn turn(&mut self, display: &Display, raw: (u32, u32), (turns, screen): (u32, Screen)) -> Rotation {
        let key = (turns, screen, raw);
        if let Some((_, turn)) = self.read.filter(|(at, _)| *at == key && !self.watches.is_empty()) {
            return turn;
        }
        let ui = display.ui_orientation();
        let (device, form_factor, last) = (&self.device, self.form_factor, self.interface);
        let turn = ios_upright(&self.device_type_id, form_factor, raw, ui, || {
            ios_fallback_interface(form_factor, device.orientation().ok().flatten(), last, None)
        });
        self.interface = ui.or(last);
        self.read = Some((key, turn));
        turn
    }
}

/// An iOS device's screen, upright: its main display or, on an iPhone Duo, whichever of its two is
/// lit, turned the way its interface faces, as `screenshot` turns it. Keep it on the thread that
/// made the device's `Context`.
pub struct IosSource {
    watcher: SeedWatcher<IosProbe>,
    _watches: Vec<FrameWatch>,
    upright: Upright,
    /// Made at the first turned picture; most devices stay in portrait.
    rotator: Option<PixelRotator>,
    /// The last turned picture.
    turned: Option<PixelBuffer>,
    /// What an iPhone Duo shows through folds and turns.
    facing: Facing,
    /// The surface the current pixel buffer wraps, by address (a rotation brings a new one).
    surface: Option<(usize, sim_coresim::Surface, PixelBuffer)>,
    /// A surface has been seen; one that is gone after that means the device went away.
    seen_surface: bool,
}

/// Whether the device went away: it had a surface and now has none.
fn device_gone(seen_surface: bool, has_surface: bool) -> bool {
    seen_surface && !has_surface
}

impl IosSource {
    /// Follows `device`'s screen by its frame callback, and by its surface seed where the callback
    /// doesn't fire (or can't be registered). The surface already on screen counts as the first
    /// frame. On an iPhone Duo the pictures come from the lit screen and follow folds (#3055). The
    /// screens differ in size, so a swap changes the pictures' size, as a turn does.
    pub fn new(device: Device) -> Result<IosSource> {
        let (display, inner) = device.builtin_displays().map_err(|e| Error::Source(e.to_string()))?;
        let signal = Arc::new(Signal::default());
        let watch_all = || {
            std::iter::once(&display)
                .chain(&inner)
                .map(|d| {
                    let s = signal.clone();
                    d.watch_frames(move || s.post(Instant::now()))
                })
                .collect::<std::result::Result<Vec<_>, _>>()
        };
        let watches = if no_callback() {
            sim_core::serve_log::info(
                "sim_encode",
                "simee: SIMEE_ENCODE_NO_CALLBACK is set; no frame callback, following the surface seed",
            );
            Vec::new()
        } else {
            match watch_all() {
                Ok(w) => w,
                Err(e) => {
                    sim_core::serve_log::info("sim_encode", &format!("simee: no frame callback ({e}); following the surface seed"));
                    Vec::new()
                }
            }
        };
        let seen_surface = display.surface().is_some() || inner.as_ref().is_some_and(|d| d.surface().is_some());
        let turns = Arc::new(AtomicU32::new(0));
        let turn_watches = std::iter::once(&display)
            .chain(&inner)
            .map(|d| {
                let (turns, signal) = (turns.clone(), signal.clone());
                d.watch_screen_with(move || {
                    turns.fetch_add(1, Ordering::AcqRel);
                    signal.post(Instant::now());
                })
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap_or_default();
        let info = device.info();
        let upright = Upright {
            device,
            device_type_id: info.device_type_id,
            form_factor: info.form_factor,
            watches: turn_watches,
            read: None,
            interface: None,
        };
        let inner = inner.map(|d| (d, LitSeed::default()));
        let watcher = SeedWatcher::new(IosProbe { display, inner, signal, turns }, !watches.is_empty(), seen_surface);
        Ok(IosSource {
            watcher,
            _watches: watches,
            upright,
            rotator: None,
            turned: None,
            facing: Facing::default(),
            surface: None,
            seen_surface,
        })
    }

    /// Whether any of the device's screens has a surface.
    fn has_surface(&self) -> bool {
        let probe = self.watcher.probe();
        std::iter::once(&probe.display).chain(probe.inner.as_ref().map(|(d, _)| d)).any(|d| d.surface_handle().is_some())
    }
}

impl Source for IosSource {
    type Picture = PixelBuffer;

    fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        // A turn or a swap held back is looked at again soon, though no new frame may come.
        let holding = self.facing.hold.holding();
        let until = if holding { deadline.min(Instant::now() + TURN_RECHECK) } else { deadline };
        let gone = |Gone| Error::Source("the display has no surface any more (the device went away)".into());
        let frame = self.watcher.wait(until).map_err(gone)?;
        Ok(frame.or_else(|| holding.then(Instant::now)))
    }

    fn picture(&mut self) -> Result<Option<&PixelBuffer>> {
        let probe = self.watcher.probe();
        let (display, screen) = probe.shown();
        let mut shown = (display.surface_handle(), None);
        if let (Some(surface), Some(_)) = (&shown.0, &probe.inner) {
            let read = self.upright.turn(display, surface.size(), (probe.turns(), screen));
            let (keep, turn) = self.facing.look(screen, read, Instant::now());
            let kept = if keep == screen { None } else { probe.screen(keep).surface_handle() };
            shown = match kept {
                Some(old) => (Some(old), Some(turn)),
                None => (shown.0, Some(if keep == screen { turn } else { read })),
            };
        }
        let (Some(surface), held) = shown else {
            return if device_gone(self.seen_surface, self.has_surface()) {
                Err(Error::Source("the display has no surface any more (the device went away)".into()))
            } else {
                Ok(None)
            };
        };
        self.seen_surface = true;
        let addr = surface.as_raw() as usize;
        if self.surface.as_ref().is_none_or(|(a, _, _)| *a != addr) {
            let buffer = PixelBuffer::wrap_surface(&surface).map_err(|e| Error::Source(e.to_string()))?;
            self.surface = Some((addr, surface, buffer));
        }
        let Some((_, _, stored)) = &self.surface else { return Ok(None) };
        let probe = self.watcher.probe();
        let (display, screen) = probe.shown();
        let turn = held.unwrap_or_else(|| self.upright.turn(display, stored.size(), (probe.turns(), screen)));
        if turn == Rotation::Deg0 {
            self.turned = None;
            return Ok(Some(stored));
        }
        let rotator = self.rotator.get_or_insert_with(PixelRotator::default);
        self.turned = Some(rotator.turned(stored, turn).map_err(|e| Error::Source(e.to_string()))?);
        Ok(self.turned.as_ref())
    }
}

/// A running AVD's display (`<avd>/simee/display.sock`), frames through the shared ring.
pub struct AndroidSource {
    reader: FrameReader,
    pool: Option<PixelBufferPool>,
    current: Option<PixelBuffer>,
    /// The emulator's surface `current` wraps, if it does: released when `current` is replaced
    /// (the encoder is done with a picture by the next `picture` call).
    held: Option<HeldSurface>,
    /// Frames that came as surfaces, and as pixels.
    pub surfaces: u64,
    pub copied: u64,
    /// What the last `picture` call that took a frame saw, until the stream loop reads it.
    taken_at: Option<Instant>,
    unreported: u64,
}

impl AndroidSource {
    /// Connects to the AVD in `avd_dir` and asks for frames at most `max_width` pixels wide (0:
    /// full size; emu shrinks by a whole factor, `ceil(width / max_width)`).
    pub fn connect(avd_dir: &Path, max_width: u32) -> Result<AndroidSource> {
        Ok(AndroidSource {
            reader: FrameReader::connect(avd_dir, max_width)?,
            pool: None,
            current: None,
            held: None,
            surfaces: 0,
            copied: 0,
            taken_at: None,
            unreported: 0,
        })
    }

    /// The device's own display size (what input coordinates are in), once a frame has arrived.
    pub fn device_size(&self) -> Option<(u32, u32)> {
        self.reader.device_size()
    }

    /// A second write handle on the connection, for sending input lines from another thread.
    pub fn input_link(&self) -> Result<UnixStream> {
        self.reader.input_link()
    }

    /// Sends one input line (a touch, a key) on the display connection.
    pub fn input(&mut self, input: &Input) -> Result<()> {
        self.reader.input(input)
    }
}

impl Source for AndroidSource {
    type Picture = PixelBuffer;

    fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
        self.reader.wait(deadline)
    }

    fn picture(&mut self) -> Result<Option<&PixelBuffer>> {
        if let Some(frame) = self.reader.take() {
            self.unreported = frame.unreported;
            self.taken_at = Some(frame.at);
            let (w, h) = (frame.width, frame.height);
            if let Some(held) = frame.surface {
                // The emulator's surface itself, wrapped: no copy (VideoToolbox converts BGRA).
                let wrapped = match PixelBuffer::wrap_surface(&held.surface) {
                    Ok(w) => w,
                    Err(e) => {
                        // One that can't be wrapped goes back (dropped), and the stream goes on
                        // with pixels from the next frame; the last picture stands until then.
                        sim_core::serve_log::info(
                            "sim_encode",
                            &format!("simee: an emulator surface can't be encoded ({e}); taking frames as pixels"),
                        );
                        self.reader.stop_surfaces();
                        return Ok(self.current.as_ref());
                    }
                };
                self.current = Some(wrapped);
                // The last picture's surface goes back only after the new one replaced it.
                self.held = Some(held);
                self.surfaces += 1;
                return Ok(self.current.as_ref());
            }
            if self.pool.as_ref().is_none_or(|p| p.size() != (w, h)) {
                self.pool = Some(PixelBufferPool::new(w, h, PixelFormat::Rgba).map_err(|e| Error::Source(e.to_string()))?);
            }
            let pool = self.pool.as_ref().ok_or_else(|| Error::Source("no pool".into()))?;
            let filled = pool.fill(&frame.rgba, w as usize * 4);
            self.reader.recycle(frame.rgba);
            self.current = Some(filled.map_err(|e| Error::Source(e.to_string()))?);
            self.held = None;
            self.copied += 1;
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
mod tests {
    use super::*;

    #[test]
    fn a_fold_never_shows_a_screen_at_the_other_ones_turn() {
        use sim_core::duo::{SWAP_WAIT, TURN_HOLD};
        let (start, ms) = (Instant::now(), Duration::from_millis);
        let (outer, inner) = ((Screen::Outer, Rotation::Deg0), (Screen::Inner, Rotation::Deg90));
        let mut f = Facing::default();
        assert_eq!(f.look(outer.0, outer.1, start), outer);
        // Unfolding: the new turn is read 300 ms before the inner screen lights.
        assert_eq!(f.look(Screen::Outer, Rotation::Deg90, start + ms(10)), outer);
        assert!(f.hold.holding(), "looked at again though no frame comes");
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(310)), inner);
        assert!(!f.hold.holding());
        // Folding: the outer screen lights first, and its turn follows.
        assert_eq!(f.look(Screen::Outer, Rotation::Deg90, start + ms(1000)), inner, "until the read settles");
        assert_eq!(f.look(Screen::Outer, Rotation::Deg0, start + ms(1050)), outer);
        // A swap whose turn stays, and a turn with no fold, show a little later.
        assert_eq!(f.look(Screen::Inner, Rotation::Deg0, start + ms(2000)), outer);
        assert_eq!(f.look(Screen::Inner, Rotation::Deg0, start + ms(2000) + SWAP_WAIT), (Screen::Inner, Rotation::Deg0));
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(3000)), (Screen::Inner, Rotation::Deg0));
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(3000) + TURN_HOLD), inner);
    }

    #[test]
    fn a_surface_that_was_there_and_is_gone_means_the_device_went_away() {
        assert!(device_gone(true, false));
        assert!(!device_gone(true, true));
        assert!(!device_gone(false, false), "not rendered yet is not gone");
        assert!(!device_gone(false, true));
    }

    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, Sender};
    use std::time::Duration;

    use sim_core::stream::{FrameHeader, NO_SURFACES, Record};
    use sim_coresim::{Surface, SurfaceOutbox};

    /// An emulator under `-gpu metal`, faked. Once the client has said `hello`, each `go` sends
    /// the next of `frames`: a new IOSurface of `surface` size to the port the client named
    /// (`surfaces <name>`), then its record for a frame of `record` size; after the client said
    /// `surfaces -`, the frame's pixels on the socket instead. The lines the client sends after
    /// `hello` come out of `lines`. Without a `surfaces` line it sends nothing. Removes its
    /// directory on drop.
    struct FakeMetalEmu {
        dir: std::path::PathBuf,
        go: Sender<()>,
        lines: Receiver<Input>,
        ids: Arc<Mutex<Vec<u32>>>,
    }

    impl Drop for FakeMetalEmu {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fake_metal_emu(name: &str, record: (u32, u32), surface: (u32, u32), frames: u32) -> FakeMetalEmu {
        // Short (SUN_LEN), as the frame reader's own fake does.
        let dir = std::path::PathBuf::from("/tmp").join(format!("simee-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = emu_avd::state_dir(&dir);
        std::fs::create_dir_all(&state).expect("state dir");
        let listener = UnixListener::bind(state.join("display.sock")).expect("bind");
        let (go, go_rx) = std::sync::mpsc::channel::<()>();
        let (tx, lines) = std::sync::mpsc::channel();
        let ids = Arc::new(Mutex::new(Vec::new()));
        let made = ids.clone();
        std::thread::spawn(move || {
            let Ok((conn, _)) = listener.accept() else { return };
            let mut out = conn.try_clone().expect("clone");
            let mut input = BufReader::new(conn).lines();
            let mut port = None;
            for line in input.by_ref() {
                let Ok(line) = line else { return };
                if let Some(Input::Surfaces(n)) = Input::parse(&line) {
                    port = SurfaceOutbox::look_up(&n).ok();
                }
                if line.starts_with("hello") {
                    break;
                }
            }
            let Some(port) = port else { return };
            // Surfaces off (`surfaces -`) is set before the line is passed on, so a `go` sent after
            // the test saw it sends pixels.
            let off = Arc::new(AtomicBool::new(false));
            let o = off.clone();
            std::thread::spawn(move || {
                for line in input {
                    let Some(i) = line.ok().and_then(|l| Input::parse(&l)) else { return };
                    if i == Input::Surfaces(NO_SURFACES.into()) {
                        o.store(true, Ordering::Relaxed);
                    }
                    let _ = tx.send(i);
                }
            });
            let mut held = Vec::new();
            for seq in 0..frames {
                if go_rx.recv().is_err() {
                    return;
                }
                let header = FrameHeader::new(record.0, record.1, record.0, record.1, u64::from(seq)).expect("header");
                let msg = if off.load(Ordering::Relaxed) {
                    let mut msg = header.encode().to_vec();
                    msg.extend(vec![0x80; header.len as usize]);
                    msg
                } else {
                    let s = Surface::new_bgra(surface.0, surface.1).expect("surface");
                    made.lock().expect("ids").push(s.id());
                    port.send(&s, seq).expect("send");
                    held.push(s);
                    Record::Surface { header, seq }.encode().to_vec()
                };
                if out.write_all(&msg).is_err() {
                    return;
                }
            }
            // Holds the connection (and the surfaces) until the test ends.
            while go_rx.recv().is_ok() {}
        });
        FakeMetalEmu { dir, go, lines, ids }
    }

    fn picture_after(source: &mut AndroidSource, frames: u64) -> (u32, u32, [u8; 4]) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while source.surfaces + source.copied < frames {
            assert!(Instant::now() < deadline, "no frame");
            if source.wait(deadline).expect("wait").is_some() {
                let _ = source.picture().expect("picture");
            }
        }
        let p = source.current.as_ref().expect("a picture");
        let (w, h) = p.size();
        (w, h, p.fourcc())
    }

    #[test]
    fn an_emulators_surfaces_are_wrapped_without_a_copy_and_given_back_when_replaced() {
        let emu = fake_metal_emu("vt-surf", (64, 32), (64, 32), 2);
        let mut source = AndroidSource::connect(&emu.dir, 0).expect("connect");
        emu.go.send(()).expect("go");
        assert_eq!(picture_after(&mut source, 1), (64, 32, *b"BGRA"));
        assert_eq!((source.surfaces, source.copied), (1, 0));
        let first = emu.ids.lock().expect("ids")[0];
        assert_eq!(source.held.as_ref().map(|h| h.surface.id()), Some(first), "the emulator's surface, not a copy");
        assert!(source.pool.is_none(), "no pool: nothing to copy into");
        assert!(emu.lines.recv_timeout(Duration::from_millis(50)).is_err(), "held while it's the picture");
        // The next frame goes only now, so the first was the picture: it replaces it, and the
        // first goes back.
        emu.go.send(()).expect("go");
        picture_after(&mut source, 2);
        assert_eq!(emu.lines.recv_timeout(Duration::from_secs(5)), Ok(Input::Release(0)));
        assert_eq!(source.device_size(), Some((64, 32)));
    }

    #[test]
    fn a_surface_that_isnt_its_records_frame_goes_back_and_frames_come_as_pixels() {
        // The record says 64x32; the surface is 32x16 (a confused or forged sender).
        let emu = fake_metal_emu("vt-bad", (64, 32), (32, 16), 2);
        let mut source = AndroidSource::connect(&emu.dir, 0).expect("connect");
        emu.go.send(()).expect("go");
        let lines: Vec<Input> = (0..2).filter_map(|_| emu.lines.recv_timeout(Duration::from_secs(5)).ok()).collect();
        assert!(lines.contains(&Input::Release(0)), "given back: {lines:?}");
        assert!(lines.contains(&Input::Surfaces(NO_SURFACES.into())), "surfaces off: {lines:?}");
        // The stream lives on, on pixels.
        emu.go.send(()).expect("go");
        assert_eq!(picture_after(&mut source, 1), (64, 32, *b"BGRA"));
        assert_eq!((source.surfaces, source.copied), (0, 1));
    }

    #[test]
    fn frames_that_come_as_pixels_still_take_the_copy() {
        let display = crate::android_frames::tests::fake_display("vt-px", (8, 4), 1, Duration::ZERO);
        let mut source = AndroidSource::connect(&display.dir, 0).expect("connect");
        display.go();
        assert_eq!(picture_after(&mut source, 1), (8, 4, *b"BGRA"));
        assert_eq!((source.surfaces, source.copied), (0, 1));
        assert!(source.held.is_none());
    }
}
