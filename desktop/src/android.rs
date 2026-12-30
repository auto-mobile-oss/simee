//! A live Android device: frames from its display socket (`<avd>/simee/display.sock`) stream into
//! a [`Pixels`], which wakes only the window showing it; touches and key taps go back as stream
//! lines. Frames come through the emulator's shared frame ring (only a 32-byte notice per frame
//! crosses the socket; the pixels are read from the ring straight into the buffer handed to
//! `Pixels`), or on the socket from an emulator without one. The emulator runs in its own process,
//! so a crashed guest can't take the window down.
//! While the window is hidden the frame stream pauses: the emulator is told to stop sending
//! (`hello 0`, so it stops scaling frames for us too) and the frame thread reads nothing past the
//! frames already on its way, then waits on a quiet socket; shown again, it asks for frames and
//! the emulator sends its newest at once, if it has one newer than the last it sent.
//! Switched away from, a screen pauses the same way and keeps its last frame in its `Pixels`;
//! resumed, the window shows that frame at once and the emulator's newest replaces it.
//! A turned device's frames arrive as the panel lies, with how far to turn them (the stream's
//! `rotates`): the view turns them as it draws, on the GPU, so no frame is turned on the CPU,
//! here or in the emulator. Touches go back in the upright screen's pixels, which emu maps onto
//! the panel.
//! On macOS an emulator that renders into IOSurfaces (`emu -gpu metal`) hands each full-size frame
//! over as its surface instead (`surfaces <name>`, `sim_encode::SurfaceLink`): the frame thread
//! wraps it and presents it into [`Screen::native`] zero-copy, holds it until a newer frame
//! replaces it and Rune has let go of it (drawn, its GPU reads done: `PixelBuffer::on_release`),
//! then releases it to the emulator; a frame that comes as pixels (a downscaled
//! stream) clears the surface and shows in `pixels` again. The view draws the surface over the
//! pixels ([`crate::view::android_screen`]): the pixels' source is what wakes the window showing
//! the screen, wherever it moved. What needs pixels (the color picker's snapshot) takes a one-shot
//! copy of the held surface ([`Screen::capture`]). `SIMEE_ANDROID_SURFACES=0` asks for pixels only.
//! Each frame shown from a surface is counted ([`Screen::frames_zero_copy`], the HUD's
//! `zero-copy` rate), and the frame thread says on stderr when a screen's frames change path.
//! The window's boots start emu with `-gpu metal` when the settings ask (`android_gpu_metal`,
//! [`boot_flags`]); without it emu renders into its ring and every frame comes as pixels.
//! What the socket doesn't carry (typing with shift, rotation, the hinge, screenshots) goes over
//! the console through `sim-android`, on the screen's console worker: a console session can take
//! seconds on a busy emulator, and the window never waits for one.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use emu_proto::frame_trace::{self, Stage};
use rune::Pixels;
use sim_android::display::Next;
use sim_core::gesture::Phase;
use sim_core::hid::{KeyStroke, linux_keycode};
use sim_core::rotation::Rotation;
use sim_core::stream::Input;

use crate::work::{Outcome, Worker};

/// How the console worker finds its device: looked up again for every job (on the worker's
/// thread), so an AVD started or restarted elsewhere since the screen connected is the one the
/// job drives, never a copy that still says "not running".
pub type Lookup = Box<dyn Fn() -> Result<sim_android::Device, String> + Send>;

/// The lookup of AVD `udid`: an exact name loads just that AVD and the running-instance files.
pub fn lookup(backend: sim_android::Android, udid: String) -> Lookup {
    Box::new(move || backend.device(&udid))
}

/// Strokes queued for the console at most; more typed while a stalled emulator holds the queue
/// are dropped.
pub const STROKE_LIMIT: usize = 256;

/// The strokes of the newest console stroke job, until the worker starts it (`None` then).
type QueuedStrokes = Arc<Mutex<Option<Vec<KeyStroke>>>>;

pub struct Screen {
    pub udid: String,
    pub avd_dir: PathBuf,
    pub pixels: Pixels,
    /// The newest frame when the emulator sent it as an IOSurface (macOS, `emu -gpu metal`),
    /// presented zero-copy; empty while frames come as pixels. Its waker wakes `pixels`' source.
    pub native: rune::NativeSurface,
    /// Whether the newest frame is the surface in `native` (else it is in `pixels`).
    on_surface: Arc<AtomicBool>,
    /// The surface `native` shows, the emulator's until this and Rune's hold on it both drop
    /// (`release <seq>`).
    #[cfg(target_os = "macos")]
    held: Arc<Mutex<Option<Arc<sim_encode::HeldSurface>>>>,
    link: Arc<Mutex<sim_android::display::Display>>,
    device: Arc<(AtomicU32, AtomicU32)>,
    /// Quarter turns clockwise that show the latest frame upright.
    turn: Arc<AtomicU32>,
    alive: Arc<AtomicBool>,
    /// None while paused: dropping the worker drops its queued jobs, and the one running posts
    /// nothing, so a device that isn't shown never reports.
    console: Option<Worker<Lookup>>,
    /// The last job queued on `console`, when it is a stroke job: strokes typed behind it join
    /// it (one console session) instead of queuing a session each.
    tail: Mutex<Option<QueuedStrokes>>,
    max_width: u32,
    /// Whether the window shows the screen (what the last `hello` asked for).
    shown: AtomicBool,
    /// Frames read so far.
    read: Arc<AtomicU64>,
    /// Frames of those shown zero-copy from the emulator's surface: each a readback and a copy
    /// into `pixels` that didn't happen.
    zero_copy: Arc<AtomicU64>,
    /// The ring reader's `superseded` and `torn` counts: frames announced but not read (a newer
    /// one was already announced, or the slot was overwritten first).
    lost: Arc<(AtomicU64, AtomicU64)>,
    /// The emulator's number of the frame last handed to `pixels`, and of the last one the view
    /// was built with (the frame trace's `Shown`).
    handed: Arc<AtomicU64>,
    shown_frame: AtomicU64,
    /// The frame trace lane the connection stamps on (`Frames::trace_lane`): `Handed` and
    /// `Shown` go on it too, so two devices' frames with one number keep separate times.
    trace_lane: u16,
    /// The display socket's input version the emulator advertises
    /// ([`sim_core::stream::ADVERTISED_INPUT_KEY`]); 1, the oldest, until the window reads it.
    input_version: AtomicU32,
}

/// How Rune turns a surface frame upright while sampling it: `turn` quarter turns clockwise,
/// as [`Screen::rotation`] says the panel lies (Rune's `El::rotate` turns clockwise too).
#[cfg(target_os = "macos")]
pub fn orient(turn: Rotation) -> rune::native_surface::Orient {
    use rune::native_surface::Orient;
    match turn {
        Rotation::Deg0 => Orient::UP,
        Rotation::Deg90 => Orient::ROTATE_90_CW,
        Rotation::Deg180 => Orient::ROTATE_180,
        Rotation::Deg270 => Orient::ROTATE_270_CW,
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The display socket's `key` lines for `strokes`, when it can carry all of them: it taps one key
/// at a time, so a stroke with shift (or a key without a Linux keycode) needs the console.
pub fn display_keys(strokes: &[KeyStroke]) -> Option<Vec<String>> {
    strokes.iter().map(|s| if s.shift { None } else { linux_keycode(s.usage).map(|c| c.to_string()) }).collect()
}

/// The device screen's height in the window, in points: the window is fitted to it.
pub const SCREEN_POINTS: f32 = 760.0;

/// Pixels the device screen's height covers on a Retina display (2 per point).
const SCREEN_PIXELS: u32 = 1520;

/// The widest frame to ask emu for, for a device of `size` pixels. emu shrinks frames by a whole
/// factor (`ceil(width / max_width)`), so this asks for the largest factor that still leaves at
/// least the pixels the view shows on the device's shorter side, whichever way it's turned, and
/// never shrinks a device that's smaller than that. A fixed 1080 shrank a 2560-wide tablet
/// threefold to 853 px, and the window stretched it back to about 2400.
pub fn stream_max_width((w, h): (u32, u32)) -> u32 {
    let factor = (w.min(h) / SCREEN_PIXELS).max(1);
    w.max(h).max(1).div_ceil(factor)
}

/// Whether a window asks emulators for their frames as IOSurfaces: yes unless
/// `SIMEE_ANDROID_SURFACES` is `0` (pixels only, for comparing the two paths). Only macOS has them.
pub fn surfaces_wanted() -> bool {
    surfaces_from(std::env::var("SIMEE_ANDROID_SURFACES").ok().as_deref())
}

fn surfaces_from(value: Option<&str>) -> bool {
    cfg!(target_os = "macos") && value.is_none_or(|v| v.trim() != "0")
}

/// Whether the window's Android boots start emu with `-gpu metal` (the settings'
/// `android_gpu_metal`, set at start and when the Settings window changes it).
static GPU_METAL: AtomicBool = AtomicBool::new(false);

/// Makes the window's Android boots from now on start emu with `-gpu metal` (`on`) or with its
/// default renderer. An emulator running already keeps the renderer it started with.
pub fn set_gpu_metal(on: bool) {
    GPU_METAL.store(on, Ordering::Relaxed);
}

/// The flags the window's Android boots add to emu's command line ([`set_gpu_metal`]).
pub fn boot_flags() -> &'static [&'static str] {
    boot_flags_for(GPU_METAL.load(Ordering::Relaxed), cfg!(target_os = "macos"))
}

/// The renderer in [`boot_flags`], as the API's `boot` takes it in `gpu`.
pub fn boot_gpu() -> Option<&'static str> {
    boot_flags().last().copied()
}

/// `-gpu metal` when the setting is `on` and the host is macOS, the only host with emu's Metal
/// renderer (whose frames are the IOSurfaces this window shows zero-copy); none otherwise.
fn boot_flags_for(on: bool, macos: bool) -> &'static [&'static str] {
    if on && macos { &["-gpu", "metal"] } else { &[] }
}

/// The stderr line a screen's frame thread writes when its frames change path: to surfaces
/// (zero-copy) or back to pixels. Once per change, never per frame.
fn path_line(udid: &str, zero_copy: bool) -> String {
    if zero_copy {
        format!("simee: {udid}: frames now zero-copy from the emulator's IOSurfaces")
    } else {
        format!("simee: {udid}: frames now as pixels (read back and copied)")
    }
}

/// The screen the main window's stage draws: none when it is out in a pop-out or the Android Auto
/// head unit shows in its place.
#[cfg_attr(feature = "hot", allow(dead_code))]
fn on_stage(s: &crate::State) -> Option<&Screen> {
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    s.screen.as_ref().filter(|_| !popped && s.car_view().is_none())
}

/// With the frame trace on, stamps [`Stage::Presented`] for each device frame the main window put
/// on the display (#3858): the frame a drawn window frame held, once Rune reports that window
/// frame presented (Metal's presented handler on macOS), through [`frame_trace::Presenter`]. The
/// frame is read as the draw ends, so one handed over in the microseconds between the upload and
/// that read is counted with this draw rather than the next. Off, the app is returned as it was:
/// no presented handler is attached to any frame. Pop-outs aren't counted.
#[cfg_attr(feature = "hot", allow(dead_code))]
pub fn trace_presented(app: rune::App<crate::State>) -> rune::App<crate::State> {
    if !frame_trace::enabled() {
        return app;
    }
    let presenter = std::rc::Rc::new(std::cell::RefCell::new(frame_trace::Presenter::default()));
    let (encoded, drew) = (presenter.clone(), presenter.clone());
    app.on_frame_encoded(move |f| {
        if f.outcome() == rune::FrameOutcome::Drawn {
            encoded.borrow_mut().encoded(f.seq());
        }
    })
    .on_frame_drawn(move |rt| {
        if let Some((lane, frame)) = on_stage(&rt.state).map(Screen::handed_frame) {
            drew.borrow_mut().drew(lane, frame);
        }
    })
    .on_frame_presented(move |f| {
        let at = f.presented_at();
        if let Some((lane, frame)) = presenter.borrow_mut().presented(f.seq(), at.is_some())
            && let (Some(trace), Some(at)) = (frame_trace::get(), at)
        {
            let ago = u64::try_from(std::time::Instant::now().saturating_duration_since(at).as_nanos()).unwrap_or(u64::MAX);
            trace.mark_lane_at(lane, frame, Stage::Presented, sim_hostclock::mono_ns().saturating_sub(ago));
        }
    })
}

impl Screen {
    /// [`Screen::open`] asking for pixels only: what the tests' fake emulators send.
    #[cfg(test)]
    pub fn connect(udid: &str, avd_dir: PathBuf, max_width: u32, console: Worker<Lookup>) -> Result<Screen, String> {
        Screen::open(udid, avd_dir, max_width, console, false)
    }

    /// Connects and asks for frames at most `max_width` pixels wide, and with `surfaces` (macOS)
    /// for full-size frames as the emulator's IOSurfaces too, shown zero-copy in
    /// [`Screen::native`]. Console work for the device goes to `console`.
    pub fn open(udid: &str, avd_dir: PathBuf, max_width: u32, console: Worker<Lookup>, surfaces: bool) -> Result<Screen, String> {
        let mut display = sim_android::display::Display::connect(&avd_dir)?;
        display.request_shared()?;
        display.request_rotation()?;
        #[cfg(target_os = "macos")]
        let mut link = if surfaces { sim_encode::SurfaceLink::ask(&mut display)? } else { None };
        #[cfg(not(target_os = "macos"))]
        let _ = surfaces;
        display.send(&Input::Hello { max_width })?;
        let mut frames = sim_android::display::Frames::new(display.try_clone()?).with_fallback(display.try_clone()?);
        let trace_lane = frames.trace_lane();
        frame_trace::name_lane(trace_lane, udid);
        let (pixels, device, alive) = (Pixels::new(), Arc::new((AtomicU32::new(0), AtomicU32::new(0))), Arc::new(AtomicBool::new(true)));
        let read = Arc::new(AtomicU64::new(0));
        let zero_copy = Arc::new(AtomicU64::new(0));
        #[cfg(target_os = "macos")]
        let zc = zero_copy.clone();
        let name = udid.to_owned();
        let lost = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));
        let l = lost.clone();
        let turn = Arc::new(AtomicU32::new(0));
        let (p, d, a, r, t) = (pixels.clone(), device.clone(), alive.clone(), read.clone(), turn.clone());
        let handed = Arc::new(AtomicU64::new(0));
        let h = handed.clone();
        let native = rune::NativeSurface::new();
        // A surface frame wakes whichever window draws this screen, through the pixels drawn
        // under it (`view::android_screen`): no waker to move when the screen moves windows.
        let source = pixels.source.clone();
        native.set_waker(Arc::new(move || source.notify()));
        let on_surface = Arc::new(AtomicBool::new(false));
        let (n, os) = (native.clone(), on_surface.clone());
        #[cfg(target_os = "macos")]
        let held: Arc<Mutex<Option<Arc<sim_encode::HeldSurface>>>> = Arc::default();
        #[cfg(target_os = "macos")]
        let hs = held.clone();
        std::thread::Builder::new()
            .name("simee-android-frames".into())
            .spawn(move || {
                // Frames are drawn as fast as this thread reads them: not behind a compile's
                // default-class threads (unverified on the desktop: not measured).
                sim_android::display::prioritize_frame_thread();
                // Only the newest announced frame (the window shows nothing older). Hidden, the
                // thread keeps reading: emu sends nothing after `hello 0` but the frames already
                // on its way (one sent before it read the line, one in flight), so it reads those
                // and then blocks on a quiet socket. It has to read them all: emu counts each as
                // sent and, shown again, sends only a newer one, so a guest that went still on
                // the last of them would otherwise stay stale (#567), and nothing says how many
                // there are or when the last one comes.
                // Each frame is read into the buffer the previous one came back in, so a steady
                // stream allocates nothing per frame (`spare` is empty only for the first frame,
                // or while Rune is still copying the previous one out).
                let mut spare = Vec::new();
                // What the view reads with a frame (its size, its turn, whether it's a surface)
                // is stored before the frame is presented: presenting wakes the window, and a
                // window woken first would draw the new frame with the old size or turn (#957)
                // and not wake again until the next frame.
                let publish = |header: &sim_core::stream::FrameHeader, frames: &sim_android::display::Frames<_>| {
                    r.fetch_add(1, Ordering::Relaxed);
                    l.0.store(frames.superseded, Ordering::Relaxed);
                    l.1.store(frames.torn, Ordering::Relaxed);
                    d.0.store(header.device_width, Ordering::Relaxed);
                    d.1.store(header.device_height, Ordering::Relaxed);
                    t.store(frames.rotation.quarters(), Ordering::Relaxed);
                };
                while a.load(Ordering::Relaxed)
                    && let Ok(next) = frames.newest_into(&mut spare, || true)
                {
                    let header = match next {
                        Next::Pixels(header) => {
                            publish(&header, &frames);
                            // Pixels again (a downscaled stream): the surface goes, back to the
                            // emulator once Rune let go of it.
                            if os.swap(false, Ordering::Relaxed) {
                                eprintln!("{}", path_line(&name, false));
                                n.clear();
                                #[cfg(target_os = "macos")]
                                drop(lock(&hs).take());
                            }
                            spare = p.replace(header.width, header.height, std::mem::take(&mut spare));
                            header
                        }
                        #[cfg(target_os = "macos")]
                        Next::Surface { header, seq } => {
                            let Some(surface) = link.as_mut().and_then(|l| l.take(&header, seq)) else { continue };
                            let surface = Arc::new(surface);
                            let shown = crate::surface::wrap(&surface.surface).and_then(|buffer| {
                                publish(&header, &frames);
                                let was = os.swap(true, Ordering::Relaxed);
                                // Rune's hold: it lets go once the frame is replaced or cleared and
                                // every GPU read of it is done (#2756), not merely when a newer
                                // frame arrives, so the emulator never writes a surface mid-draw.
                                let rune_hold = surface.clone();
                                let buffer = buffer.on_release(move || drop(rune_hold));
                                // Not shown: the surface that was showing (if one was) still is.
                                // Turned as the panel lies while Rune samples it (#2758), with
                                // the frame's own rotation, so a frame and its turn never part.
                                n.push_oriented(buffer, header.frame, orient(frames.rotation))
                                    .inspect_err(|_| os.store(was, Ordering::Relaxed))
                            });
                            if let Err(e) = shown {
                                dlog!("simee: an emulator surface can't be shown ({e}); taking frames as pixels");
                                drop(surface);
                                if let Some(l) = link.as_mut() {
                                    l.stop();
                                }
                                continue;
                            }
                            // The one it replaced goes back to the emulator once Rune let go of it.
                            if lock(&hs).replace(surface).is_none() {
                                eprintln!("{}", path_line(&name, true));
                            }
                            zc.fetch_add(1, Ordering::Relaxed);
                            header
                        }
                        // Never asked for off macOS.
                        #[cfg(not(target_os = "macos"))]
                        Next::Surface { .. } => continue,
                    };
                    // Stamped before `handed` moves: `mark_shown` takes the frame from `handed`,
                    // so its `Shown` stamp can never come before this frame's `Handed`.
                    frame_trace::mark_lane(trace_lane, header.frame, Stage::Handed);
                    h.store(header.frame, Ordering::Release);
                }
                a.store(false, Ordering::Relaxed);
            })
            .map_err(|e| e.to_string())?;
        let tail = Mutex::new(None);
        let link = Arc::new(Mutex::new(display));
        Ok(Screen {
            udid: udid.to_owned(),
            avd_dir,
            pixels,
            native,
            on_surface,
            #[cfg(target_os = "macos")]
            held,
            link,
            device,
            turn,
            alive,
            console: Some(console),
            tail,
            max_width,
            shown: AtomicBool::new(true),
            read,
            zero_copy,
            lost,
            handed,
            shown_frame: AtomicU64::new(0),
            trace_lane,
            input_version: AtomicU32::new(1),
        })
    }

    /// Switched away from: stops the stream as a hidden window does and drops the console work
    /// still queued. The last frame stays in `pixels`, the connection and frame thread stay up.
    pub fn pause(&mut self) {
        self.set_visible(false);
        self.console = None;
        *lock(&self.tail) = None;
    }

    /// Shown again: console work goes to `console`, and while the window is `visible` the
    /// emulator sends its newest frame at once (the last one shows until it lands). Something is
    /// sent either way (`hello 0` while hidden keeps the stream paused): the write is what finds
    /// an emulator that went away while this screen was paused.
    pub fn resume(&mut self, console: Worker<Lookup>, visible: bool) {
        self.console = Some(console);
        self.shown.store(visible, Ordering::Relaxed);
        self.send(&Input::Hello { max_width: if visible { self.max_width } else { 0 } });
    }

    /// Moved to another window: console work from now on goes to `console`, whose outbox is that
    /// window's. Work still queued on the old worker is dropped, as a pause drops it.
    pub fn set_console(&mut self, console: Worker<Lookup>) {
        self.console = Some(console);
        *lock(&self.tail) = None;
    }

    /// Pauses the frame stream while the window is hidden (minimized, or covered where the
    /// system says so) and resumes it with the newest frame when it shows again.
    pub fn set_visible(&self, visible: bool) {
        if self.shown.swap(visible, Ordering::Relaxed) != visible {
            self.send(&Input::Hello { max_width: if visible { self.max_width } else { 0 } });
        }
    }

    /// The view is being built: the newest frame handed over is the one it will draw, so the
    /// frame trace stamps it `Shown` once (the nearest the window sees to the draw). One load
    /// when tracing is off.
    pub fn mark_shown(&self) {
        if frame_trace::enabled() {
            let frame = self.handed.load(Ordering::Acquire);
            if self.shown_frame.swap(frame, Ordering::Relaxed) != frame {
                frame_trace::mark_lane(self.trace_lane, frame, Stage::Shown);
            }
        }
    }

    /// The frame trace lane and the newest frame handed to the toolkit: what a window drawing
    /// this screen now draws (0 before the first frame).
    pub fn handed_frame(&self) -> (u16, u64) {
        (self.trace_lane, self.handed.load(Ordering::Acquire))
    }

    /// Frames read from the emulator so far (the framerate HUD's `view` rate).
    pub fn frames_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// Frames shown zero-copy from the emulator's surface so far (of [`Screen::frames_read`]): each
    /// one is a readback in the emulator and a copy into `pixels` here that didn't happen.
    pub fn frames_zero_copy(&self) -> u64 {
        self.zero_copy.load(Ordering::Relaxed)
    }

    /// Frames the ring reader passed over so far: `(superseded, torn)`. Superseded ones had a
    /// newer frame announced behind them when the reader came for them; torn ones were
    /// overwritten in the ring first. Neither reached the view (the HUD says them next to `view`).
    pub fn frames_lost(&self) -> (u64, u64) {
        (self.lost.0.load(Ordering::Relaxed), self.lost.1.load(Ordering::Relaxed))
    }

    /// Whether the newest frame is the emulator's surface in [`Screen::native`] (macOS, `emu -gpu
    /// metal`) rather than the pixels in [`Screen::pixels`].
    pub fn on_surface(&self) -> bool {
        self.on_surface.load(Ordering::Relaxed)
    }

    /// The newest frame as RGBA, as the panel lies: a one-shot copy of the held surface when the
    /// frame came as one, else the pixels. For what needs pixels (the color picker's snapshot);
    /// the view never copies.
    pub fn capture(&self) -> Option<sim_core::frame::Frame> {
        #[cfg(target_os = "macos")]
        if self.on_surface()
            && let Some(held) = lock(&self.held).as_ref()
        {
            return held.surface.capture().ok();
        }
        self.pixels.with_rgba(|width, height, rgba| sim_core::frame::Frame { width, height, rgba: rgba.to_vec() })
    }

    /// Runs a console job for the device (looked up when the job starts), after the ones already
    /// queued. `false` when the queue is full (a stalled emulator) and the job was dropped.
    pub fn console(&self, job: impl FnOnce(&sim_android::Device) -> Outcome + Send + 'static) -> bool {
        let mut tail = lock(&self.tail);
        // Strokes typed after this job go behind it, not into a stroke job ahead of it.
        *tail = None;
        self.console.as_ref().is_some_and(|c| c.run(move |find: &Lookup| job(&find()?)))
    }

    /// [`Screen::console`] for header control `what`: its failure is shown as `<what> failed: …`
    /// and its success takes that control's older failure off the status line (#4634).
    pub fn control(&self, what: &'static str, job: impl FnOnce(&sim_android::Device) -> Outcome + Send + 'static) -> bool {
        let mut tail = lock(&self.tail);
        *tail = None;
        self.console.as_ref().is_some_and(|c| c.run_control(what, &self.udid, move |find: &Lookup| job(&find()?)))
    }

    /// Runs a read-only console job (a poll of the hinge) after the ones queued, as
    /// [`Screen::console`] does, but typing doesn't wait behind it or join a stroke job across it.
    pub fn query(&self, job: impl FnOnce(&sim_android::Device) -> Outcome + Send + 'static) -> bool {
        self.console.as_ref().is_some_and(|c| c.query(move |find: &Lookup| job(&find()?)))
    }

    /// Types key strokes: as display socket taps when it can carry them and no console work but
    /// queries is queued ahead (which would otherwise land after them), else on the console worker, joined
    /// to the stroke job queued last if it hasn't started (key repeat on a stalled emulator is
    /// one queued session, not one per key).
    pub fn strokes(&self, strokes: Vec<KeyStroke>) {
        let mut tail = lock(&self.tail);
        let Some(console) = &self.console else { return };
        if let Some(keys) = display_keys(&strokes)
            && console.only_queries()
        {
            drop(tail);
            crate::record::note_strokes(&self.udid, &strokes);
            keys.into_iter().for_each(|k| self.send(&Input::Key(k)));
            return;
        }
        if let Some(queued) = tail.as_ref()
            && let Some(waiting) = lock(queued).as_mut()
        {
            let room = STROKE_LIMIT.saturating_sub(waiting.len());
            crate::record::note_strokes(&self.udid, &strokes[..room.min(strokes.len())]);
            waiting.extend(strokes.into_iter().take(room));
            return;
        }
        let mut strokes = strokes;
        strokes.truncate(STROKE_LIMIT);
        let noted = strokes.clone();
        let queued: QueuedStrokes = Arc::new(Mutex::new(Some(strokes)));
        let job = queued.clone();
        if console.run(move |find: &Lookup| {
            // Taken (and the lock let go) before the session: typing joins a later job meanwhile.
            let strokes = lock(&job).take();
            match strokes {
                Some(strokes) => find()?.strokes(&strokes).map(|()| None),
                None => Ok(None),
            }
        }) {
            // Only strokes the queue took reached (or will reach) the guest; a refused job's didn't.
            crate::record::note_strokes(&self.udid, &noted);
            *tail = Some(queued);
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// The device's display size as it's shown, turned as the guest rotated it (input
    /// coordinates); `None` until the first frame.
    pub fn device_size(&self) -> Option<(u32, u32)> {
        let (w, h) = (self.device.0.load(Ordering::Relaxed), self.device.1.load(Ordering::Relaxed));
        (w > 0 && h > 0).then(|| self.rotation().turned((w, h)))
    }

    /// How far to turn [`Screen::pixels`] (as the panel lies) clockwise to show it upright.
    pub fn rotation(&self) -> Rotation {
        Rotation::from_quarters(self.turn.load(Ordering::Relaxed))
    }

    fn send(&self, input: &Input) {
        self.try_send(input);
    }

    /// Whether the display socket took the line.
    fn try_send(&self, input: &Input) -> bool {
        let mut link = self.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let sent = link.send(input).is_ok();
        if !sent {
            self.alive.store(false, Ordering::Relaxed);
        }
        sent
    }

    /// A touch at device pixels.
    pub fn touch(&self, x: f32, y: f32, phase: Phase) {
        crate::record::note_touch(&self.udid, x, y, phase);
        self.send(&Input::Touch { x, y, phase });
    }

    /// Records the input version the running emulator advertises
    /// (`sim_android::Android::display_input_version`).
    pub fn set_input_version(&self, version: u32) {
        self.input_version.store(version, Ordering::Relaxed);
    }

    /// Whether the emulator reads `touches` lines: its advertised input version is
    /// [`sim_core::stream::TOUCHES_INPUT_VERSION`] or later.
    pub fn takes_touches(&self) -> bool {
        self.input_version.load(Ordering::Relaxed) >= sim_core::stream::TOUCHES_INPUT_VERSION
    }

    /// Two or more fingers at device pixels, sharing `phase` (the display socket's `touches`
    /// line, #1176): each keeps its slot across a gesture's samples. An emu older than
    /// `sim_core::stream::TOUCHES_INPUT_VERSION` drops the line: check [`Screen::takes_touches`].
    pub fn touches(&self, points: &[(f32, f32)], phase: Phase) {
        self.send(&Input::Touches { points: points.to_vec(), phase });
    }

    /// Presses and releases a key by console name or Linux keycode.
    pub fn key(&self, name: &str) -> Result<(), String> {
        crate::record::note_key(&self.udid, name);
        if self.try_send(&Input::Key(name.to_owned())) { Ok(()) } else { Err("the emulator's display socket is closed".into()) }
    }

    /// Turns the rotary input; positive is forward, down a list, as the API's `rotary`.
    pub fn wheel(&self, ticks: i32) {
        crate::record::note_rotary(&self.udid, ticks);
        self.send(&Input::crown(ticks));
    }
}

impl Drop for Screen {
    /// Ends the frame thread: it holds its own handle on the connection, so it would otherwise
    /// keep reading after the screen is gone.
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        let link = self.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Ok(s) = link.try_clone() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[cfg(test)]
mod tests {
    use emu_avd::display_link::Listener;
    use sim_core::hostfs::FileExt;
    use std::io::{BufRead, BufReader, Write};
    use std::time::{Duration, Instant};

    use sim_core::stream::{FrameHeader, Record, ring};

    /// Where a test's AVD directory goes: under /tmp on unix (a socket path must fit a unix socket
    /// address, 104 bytes on macOS), the temp directory on Windows (the pipe is named from the path).
    fn tmp_root() -> PathBuf {
        if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() }
    }

    #[test]
    fn streams_are_asked_for_at_least_the_pixels_the_view_shows() {
        // emu's factor for a frame `fw` wide under `max`, as `downscale_factor` computes it.
        let factor = |fw: u32, max: u32| sim_core::pixels::downscale_factor(fw, max);
        // Pixel Tablet, Pixel 4 XL, a medium phone, a 4K TV, a round watch: full size.
        for size in [(2560, 1600), (1440, 3040), (1080, 2400), (3840, 2160), (454, 454)] {
            let max = super::stream_max_width(size);
            assert_eq!((factor(size.0, max), factor(size.1, max)), (1, 1), "{size:?} asks for {max}");
        }
        // Only a screen at least twice the view on its shorter side is shrunk, and never below it.
        let max = super::stream_max_width((6400, 3600));
        assert_eq!(factor(6400, max), 2);
        assert!(3600 / factor(3600, max) >= super::SCREEN_PIXELS);
    }

    use super::*;
    use crate::work::Outbox;

    /// A console worker for an AVD that isn't running: its jobs fail at once.
    fn console(outbox: Outbox) -> Worker<Lookup> {
        counted_console(outbox, Arc::default())
    }

    /// The same, counting the lookups (one per job that reaches the device).
    fn counted_console(outbox: Outbox, lookups: Arc<std::sync::atomic::AtomicUsize>) -> Worker<Lookup> {
        crate::state_dir::tests::isolate();
        let find: Lookup = Box::new(move || {
            lookups.fetch_add(1, Ordering::Relaxed);
            let info = sim_core::device::DeviceInfo {
                udid: "pixel".into(),
                name: "pixel".into(),
                state: sim_core::device::DeviceState::Booted,
                runtime_id: String::new(),
                device_type_id: "custom".into(),
                available: true,
                platform: sim_core::platform::Platform::Android,
                form_factor: None,
                sub_platform: None,
                runner: None,
                physical: false,
            };
            Ok(sim_android::Device { info, avd: None, load_error: None, running: None })
        });
        Worker::start("test-console", find, outbox)
    }

    fn stroke(c: char) -> KeyStroke {
        sim_core::hid::keystroke(c).expect("US key")
    }

    /// A display socket that accepts one client and reads whatever it sends until the test ends.
    fn quiet_display(name: &str) -> PathBuf {
        crate::state_dir::tests::isolate();
        let dir = tmp_root().join(format!("rs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            BufReader::new(conn).lines().map_while(Result::ok).for_each(drop);
        });
        dir
    }

    fn wait_idle(screen: &Screen) {
        let start = Instant::now();
        while !screen.console.as_ref().is_none_or(Worker::idle) {
            assert!(start.elapsed() < Duration::from_secs(5), "console idle");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Key repeat on a stalled emulator: the strokes typed while a console session holds the
    /// queue join one queued session, in order, instead of one session each; a console action
    /// typed between them keeps its place.
    #[test]
    fn strokes_behind_a_stalled_console_join_one_session() {
        let dir = quiet_display("coalesce");
        let (outbox, lookups) = (Outbox::default(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let screen = Screen::connect("pixel", dir.clone(), 1080, counted_console(outbox.clone(), lookups.clone())).expect("connect");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        assert!(screen.console(move |_| {
            gate.recv().ok();
            Ok(None)
        }));
        for c in "ABCDEFGHIJ".repeat(10).chars() {
            screen.strokes(vec![stroke(c)]);
        }
        assert!(screen.console(|_| Ok(Some("rotated".into()))));
        screen.strokes(vec![stroke('Z')]);
        screen.strokes(vec![stroke('z')]);
        release.send(()).expect("release");
        wait_idle(&screen);
        // The gate, the 100 strokes, the action, then 'Z' and 'z': four sessions, not 103.
        assert_eq!(lookups.load(Ordering::Relaxed), 4);
        let lines = outbox.take();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("isn't running") && lines[1] == "rotated" && lines[2].contains("isn't running"), "{lines:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The console worker looks the device up for every job, so an AVD started elsewhere after
    /// the screen connected (while the window held a "not running" copy) gets the next action.
    #[test]
    fn console_jobs_look_the_device_up_when_they_run() {
        // Not `rs-lookup-<pid>`: that is `quiet_display("lookup")`'s directory where the temp dir is
        // /tmp (Linux), and it removes it.
        let root = std::env::temp_dir().join(format!("rs-lookup-avds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (avds, running) = (root.join("avd"), root.join("running"));
        std::fs::create_dir_all(&avds).expect("avd home");
        std::fs::create_dir_all(&running).expect("running dir");
        std::fs::write(avds.join("pixel.ini"), "").expect("ini");
        let mut backend = sim_android::Android::from_env();
        (backend.env.avd_home, backend.env.sdk_root, backend.running_dir) = (avds, None, Some(running.clone()));
        let dir = quiet_display("lookup");
        crate::state_dir::tests::isolate();
        let outbox = Outbox::default();
        let worker = Worker::start("test-lookup", lookup(backend, "pixel".into()), outbox.clone());
        let screen = Screen::connect("pixel", dir.clone(), 1080, worker).expect("connect");
        let probe = |d: &sim_android::Device| Ok(Some(format!("running: {}", d.running.is_some())));
        assert!(screen.console(probe));
        wait_idle(&screen);
        // simee's emulator advertises itself (as this process, which is alive). A stock advertisement
        // would need a live qemu for this AVD (#983), which this process isn't.
        std::fs::write(running.join(format!("pid_{}.ini", std::process::id())), "emulator=simee\navd.name=pixel\nport.serial=5554\n")
            .expect("advertise");
        assert!(screen.console(probe));
        wait_idle(&screen);
        assert_eq!(outbox.take(), ["running: false", "running: true"]);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A refused stroke job (the queue is full) never reached the guest, so the recording gets
    /// no `key` event for it (#1733); an accepted one does.
    #[test]
    fn strokes_the_queue_drops_are_not_recorded() {
        let dir = quiet_display("dropped");
        let screen = Screen::connect("pixel-dropped", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        assert!(screen.console(move |_| {
            gate.recv().ok();
            Ok(None)
        }));
        // Fill the queue behind the gate, with console jobs that end any stroke job in progress.
        while screen.console(|_| Ok(None)) {}
        let before = crate::record::noted_strokes("pixel-dropped");
        screen.strokes(vec![stroke('A')]);
        assert_eq!(crate::record::noted_strokes("pixel-dropped"), before, "dropped: nothing noted");
        release.send(()).expect("release");
        wait_idle(&screen);
        screen.strokes(vec![stroke('A')]);
        assert_eq!(crate::record::noted_strokes("pixel-dropped"), before + 1, "accepted: noted");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn plain_keys_go_over_the_display_socket_and_shifted_ones_need_the_console() {
        assert_eq!(display_keys(&[stroke('a'), stroke('b')]), Some(vec!["30".to_owned(), "48".to_owned()]));
        assert_eq!(display_keys(&[stroke('a'), stroke('B')]), None, "shift needs the console");
        assert_eq!(display_keys(&[]), Some(vec![]));
    }

    /// Typing never waits on the console: plain keys tap over the display connection at once,
    /// shifted ones queue on the console worker, and a plain key typed while console work is
    /// queued waits behind it, so keys arrive in the order they were typed.
    #[test]
    fn keystrokes_keep_their_order_across_the_socket_and_the_console() {
        let dir = tmp_root().join(format!("rs-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn).lines();
            (0..6).map(|_| lines.next().expect("line").expect("utf8")).collect::<Vec<_>>()
        });
        let outbox = Outbox::default();
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(outbox.clone())).expect("connect");
        screen.strokes(vec![stroke('a'), stroke('b')]);
        let (release, gate) = std::sync::mpsc::channel::<()>();
        screen.console(move |_| {
            gate.recv().ok();
            Ok(None)
        });
        // Behind the slow job: neither may reach the socket before it.
        screen.strokes(vec![stroke('c')]);
        screen.strokes(vec![stroke('D')]);
        release.send(()).expect("release");
        let start = Instant::now();
        while outbox.take().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5), "console jobs ran");
            std::thread::sleep(Duration::from_millis(2));
        }
        while !screen.console.as_ref().is_none_or(Worker::idle) {
            assert!(start.elapsed() < Duration::from_secs(5), "console idle");
            std::thread::sleep(Duration::from_millis(2));
        }
        screen.strokes(vec![stroke('e')]);
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080", "key 30", "key 48", "key 18"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1959: a number typed on the host keyboard (the dialer's case) reaches the display socket as
    /// the number row's evdev codes, in order, with no console work.
    #[test]
    fn host_digits_reach_the_display_socket_as_number_row_keys() {
        let dir = tmp_root().join(format!("rs-digits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn).lines();
            (0..13).map(|_| lines.next().expect("line").expect("utf8")).collect::<Vec<_>>()
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        screen.strokes("9235552418".chars().map(stroke).collect());
        let lines = server.join().expect("server");
        assert_eq!(lines[3..], ["key 10", "key 3", "key 4", "key 6", "key 6", "key 6", "key 3", "key 5", "key 2", "key 9"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A hinge poll on the console doesn't hold typing back (#154): a plain key typed while a
    /// query runs taps over the display socket at once, and the query doesn't end a stroke job.
    #[test]
    fn typing_never_waits_behind_a_query() {
        let dir = tmp_root().join(format!("rs-query-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn).lines();
            (0..4).map(|_| lines.next().expect("line").expect("utf8")).collect::<Vec<_>>()
        });
        let outbox = Outbox::default();
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(outbox.clone())).expect("connect");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        assert!(screen.query(move |_| {
            gate.recv().ok();
            Ok(None)
        }));
        let worker = screen.console.as_ref().expect("console");
        assert!(!worker.idle() && worker.only_queries(), "a query is out, and nothing else");
        screen.strokes(vec![stroke('a')]);
        // The key reached the socket while the query still holds the worker.
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080", "key 30"]);
        release.send(()).expect("release");
        wait_idle(&screen);
        assert!(screen.console.as_ref().is_some_and(|w| w.idle() && w.only_queries()), "the count lets go with the job");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A fake emulator announces a ring and a frame in it; the window's pixels get that frame,
    /// as the panel lies, and the screen says how to turn it (a quarter, here).
    #[test]
    fn frames_from_the_shared_ring_reach_the_window() {
        let dir = tmp_root().join(format!("rs-android-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let ring_path = dir.join("simee/frames-1-0.ring");
        let rp = ring_path.clone();
        let (done, finished) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn.try_clone().expect("clone")).lines();
            let asked: Vec<String> = (0..3).map(|_| lines.next().expect("line").expect("utf8")).collect();
            // A 2x1 frame of a 4x2 device in slot 1 of a 3-slot ring.
            let layout = ring::Layout::new(3, 8);
            let file = std::fs::File::create(&rp).expect("ring");
            file.set_len(layout.file_len()).expect("len");
            file.write_all_at(&layout.encode(), 0).expect("header");
            let slot = ring::Slot { seq: 2, frame: 7, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
            file.write_all_at(&slot.encode(), layout.slot_header_offset(1)).expect("slot");
            file.write_all_at(&[1, 2, 3, 4, 5, 6, 7, 8], layout.slot_data_offset(1)).expect("pixels");
            let path = rp.to_str().expect("utf8").as_bytes();
            let mut msg = Record::Ring { path_len: path.len() as u32 }.encode().to_vec();
            msg.extend(path);
            msg.extend(Record::Rotation(Rotation::Deg90).encode());
            msg.extend(Record::Shared { header: FrameHeader::new(2, 1, 4, 2, 7).expect("size"), slot: 1 }.encode());
            conn.write_all(&msg).expect("send");
            // Hold the connection open until the test has looked.
            let _ = finished.recv();
            asked
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        let start = Instant::now();
        while screen.pixels.size() != (2, 1) {
            assert!(start.elapsed() < Duration::from_secs(5), "no frame");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(screen.pixels.rgba(), [1, 2, 3, 4, 5, 6, 7, 8], "as the panel lies");
        assert_eq!((screen.device_size(), screen.rotation()), (Some((2, 4)), Rotation::Deg90), "the upright screen's size");
        assert!(screen.alive());
        done.send(()).expect("done");
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #17: each frame is read into the buffer the frame before last was in (Rune's
    /// `Pixels::replace` hands it back), so a steady stream alternates two buffers and allocates
    /// none after its second frame. Between frames the test holds a same-size allocation, so a
    /// path that frees each frame's buffer and allocates the next can't pass by being handed the
    /// freed address back.
    #[test]
    fn a_steady_stream_alternates_two_frame_buffers() {
        let dir = tmp_root().join(format!("rs-recycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let (w, h) = (64u32, 64u32);
        let len = (w * h * 4) as usize;
        let (next, go) = std::sync::mpsc::channel::<u32>();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            for n in go {
                let mut msg = Record::Frame(FrameHeader::new(w, h, w, h, u64::from(n)).expect("size")).encode().to_vec();
                msg.extend(n.to_le_bytes().repeat(len / 4));
                conn.write_all(&msg).expect("send");
            }
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        let (mut at, mut soak) = (Vec::new(), Vec::new());
        for n in 1..=8u32 {
            let before = screen.pixels.signature().1;
            next.send(n).expect("send");
            // Waits on the frame's generation, which reads no pixels: polling `shown` here would
            // hold the previous frame's buffer while this frame replaced it, so it wouldn't come
            // back and the next frame would need a new one. Once the generation moves, no frame
            // arrives until the next send, so reading the pixels below races with nothing.
            wait_until("the frame", || screen.pixels.signature().1 > before);
            assert_eq!((screen.pixels.size(), shown(&screen)), ((w, h), u64::from(n)), "frame {n} shown");
            at.push(screen.pixels.with_rgba(|_, _, px| px.as_ptr() as usize).expect("a frame"));
            soak.push(Vec::<u8>::with_capacity(len));
        }
        assert_ne!(at[0], at[1], "two buffers");
        for k in 2..at.len() {
            assert_eq!(at[k], at[k - 2], "frame {} refilled frame {}'s buffer: {at:x?}", k + 1, k - 1);
        }
        assert_eq!(screen.frames_read(), 8);
        drop((next, screen, soak));
        server.join().expect("server");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What the fake emulator saw: the client's lines, frames it announced while asked for none
    /// (only the one already on its way when the window hid) and the last of them, and the
    /// newest frame it made.
    #[derive(Default)]
    struct Seen {
        lines: Mutex<Vec<String>>,
        sent_paused: AtomicU64,
        paused_frame: AtomicU64,
        newest: AtomicU64,
    }

    /// A fake emulator that streams like `emu`'s display server: the guest makes a frame every
    /// 4 ms, written into a two-slot ring and announced while the client's last `hello` asks for
    /// frames (a `hello 0` stops it); one frame is announced right after a `hello 0`, as if it
    /// was already on its way. A frame's pixels are its number.
    fn fake_emulator(listener: Listener, ring_path: PathBuf, seen: Arc<Seen>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let (max_width, in_flight, gone) =
                (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let (mw, fl, g, s) = (max_width.clone(), in_flight.clone(), gone.clone(), seen.clone());
            let reader = BufReader::new(conn.try_clone().expect("clone"));
            std::thread::spawn(move || {
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(w) = line.strip_prefix("hello ").and_then(|w| w.parse().ok()) {
                        mw.store(w, Ordering::SeqCst);
                        fl.store(w == 0, Ordering::SeqCst);
                    }
                    s.lines.lock().expect("lines").push(line);
                }
                g.store(true, Ordering::Relaxed);
            });
            let layout = ring::Layout::new(2, 8);
            let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&ring_path).expect("ring");
            file.set_len(layout.file_len()).expect("len");
            file.write_all_at(&layout.encode(), 0).expect("header");
            let mut announced = false;
            let mut frame = 0u64;
            while !gone.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(4));
                frame += 1;
                seen.newest.store(frame, Ordering::Relaxed);
                // In-flight first: a `hello 0` read between the two then still leaves it for the
                // next frame, instead of being taken by a frame counted as asked for.
                let on_its_way = in_flight.swap(false, Ordering::SeqCst);
                let asked = max_width.load(Ordering::SeqCst) > 0;
                if !asked && !on_its_way {
                    continue;
                }
                let n = (frame % 2) as u32;
                let slot = ring::Slot { seq: 2 * frame, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
                file.write_all_at(&slot.encode(), layout.slot_header_offset(n)).expect("slot");
                file.write_all_at(&[(frame as u32).to_le_bytes(); 2].concat(), layout.slot_data_offset(n)).expect("pixels");
                let mut msg = Vec::new();
                if !announced {
                    let path = ring_path.to_str().expect("utf8").as_bytes();
                    msg.extend(Record::Ring { path_len: path.len() as u32 }.encode());
                    msg.extend(path);
                    announced = true;
                }
                msg.extend(Record::Shared { header: FrameHeader::new(2, 1, 4, 2, frame).expect("size"), slot: n }.encode());
                if conn.write_all(&msg).is_err() {
                    break;
                }
                if !asked {
                    seen.paused_frame.store(frame, Ordering::Relaxed);
                    seen.sent_paused.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    }

    fn wait_until(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// #1725: two devices in one desktop both reach their frame 5: each screen stamps `Handed`
    /// and `Shown` on its own connection's lane, so neither overwrites the other's times.
    #[test]
    fn two_screens_stamp_one_frame_number_on_their_own_lanes() {
        fn tick() -> u64 {
            static NOW: AtomicU64 = AtomicU64::new(1000);
            NOW.fetch_add(1, Ordering::Relaxed)
        }
        let trace = frame_trace::enable(tick);
        let device = |name: &str| {
            crate::state_dir::tests::isolate();
            let dir = tmp_root().join(format!("rs-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("simee")).expect("dir");
            let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
            std::thread::spawn(move || {
                let (conn, _) = listener.accept().expect("accept");
                let mut out = conn.try_clone().expect("clone");
                for line in BufReader::new(conn).lines().map_while(Result::ok) {
                    if line == "hello 1080" {
                        let mut msg = Record::Frame(FrameHeader::new(2, 1, 2, 1, 5).expect("size")).encode().to_vec();
                        msg.extend([5; 8]);
                        out.write_all(&msg).expect("frame 5");
                    }
                }
            });
            dir
        };
        let (da, db) = (device("lane-a"), device("lane-b"));
        let a = Screen::connect("pixel-a", da.clone(), 1080, console(Outbox::default())).expect("connect a");
        let b = Screen::connect("pixel-b", db.clone(), 1080, console(Outbox::default())).expect("connect b");
        assert!(a.trace_lane != 0 && b.trace_lane != 0 && a.trace_lane != b.trace_lane, "{} {}", a.trace_lane, b.trace_lane);
        for screen in [&a, &b] {
            wait_until("frame 5", || screen.handed.load(Ordering::Acquire) == 5);
            screen.mark_shown();
        }
        let s = trace.snapshot();
        for screen in [&a, &b] {
            let lane = screen.trace_lane;
            let r = s.iter().find(|r| r.lane == lane && r.frame == 5).unwrap_or_else(|| panic!("lane {lane}: {s:?}"));
            let at = |stage: Stage| r.at[stage as usize];
            assert!(
                at(Stage::Recv) != 0 && at(Stage::Handed) > at(Stage::Recv) && at(Stage::Shown) > at(Stage::Handed),
                "lane {lane}: {r:?}"
            );
        }
        drop((a, b));
        let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(db));
    }

    /// The frame number the window's pixels show.
    fn shown(screen: &Screen) -> u64 {
        let rgba = screen.pixels.rgba();
        u64::from(u32::from_le_bytes(rgba[..4].try_into().expect("a frame")))
    }

    /// #21: a hidden window reads no frames past those already on its way (the emulator stops
    /// sending them, and this fake has one on its way); shown again, the newest frame arrives at
    /// once.
    #[test]
    fn a_hidden_window_reads_no_frames_and_catches_up_when_shown() {
        let dir = tmp_root().join(format!("rs-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let seen = Arc::new(Seen::default());
        let server = fake_emulator(listener, dir.join("simee/frames-1-0.ring"), seen.clone());
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        wait_until("frames while shown", || screen.frames_read() >= 3);

        screen.set_visible(false);
        screen.set_visible(false); // no change: nothing sent
        wait_until("the emulator to hear the window hid", || seen.lines.lock().expect("lines").len() == 4);
        // The frame that was on its way goes out, and is read (#567): emu counts it as sent.
        wait_until("the frame on its way", || seen.sent_paused.load(Ordering::Relaxed) == 1);
        let on_its_way = seen.paused_frame.load(Ordering::Relaxed);
        wait_until("the frame on its way to show", || shown(&screen) == on_its_way);
        let (read, newest) = (screen.frames_read(), seen.newest.load(Ordering::Relaxed));
        // Counted in the guest's frames, not wall time: a busy CI runner oversleeps.
        wait_until("the guest to make frames while hidden", || seen.newest.load(Ordering::Relaxed) - newest >= 20);
        assert_eq!(screen.frames_read(), read, "no frame read while hidden");
        assert_eq!(seen.sent_paused.load(Ordering::Relaxed), 1, "only the frame already on its way was announced");
        let last_shown = shown(&screen);

        let before = seen.newest.load(Ordering::Relaxed);
        let start = Instant::now();
        screen.set_visible(true);
        wait_until("a frame after showing", || screen.frames_read() > read);
        println!("shown again: newest frame in {:.1} ms (the fake guest makes one every 4 ms)", start.elapsed().as_secs_f64() * 1000.0);
        wait_until("the newest frame", || shown(&screen) > before);
        assert!(shown(&screen) > last_shown);
        assert_eq!(*seen.lines.lock().expect("lines"), ["shm", "rotates", "hello 1080", "hello 0", "hello 1080"]);

        drop(screen);
        server.join().expect("server");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #567: emu counts a frame as sent once it is on the socket, and shown again it sends a
    /// frame only if the guest made a newer one (`apps/emu`'s display server, `frames`). So the
    /// frame on its way as the window hid is the window's to keep: when it was the guest's last
    /// change (a still screen after Home or a turn), dropping it left the older frame up for good.
    /// This fake does what emu does for a still guest: frame 1 on `hello`, frame 2 already on
    /// its way after `hello 0`, and nothing on the second `hello`.
    #[test]
    fn the_frame_on_its_way_as_the_window_hid_shows_when_it_shows_again() {
        let dir = tmp_root().join(format!("rs-last-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let (written, on_its_way) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut out = conn.try_clone().expect("clone");
            let frame = |n: u32| {
                let mut msg = Record::Frame(FrameHeader::new(2, 1, 2, 1, u64::from(n)).expect("size")).encode().to_vec();
                msg.extend(n.to_le_bytes().repeat(2));
                msg
            };
            let mut lines: Vec<String> = Vec::new();
            for line in BufReader::new(conn).lines().map_while(Result::ok) {
                let first = !lines.iter().any(|l| l.starts_with("hello"));
                match line.as_str() {
                    "hello 1080" if first => out.write_all(&frame(1)).expect("frame 1"),
                    "hello 0" => {
                        out.write_all(&frame(2)).expect("frame 2");
                        written.send(()).expect("written");
                    }
                    // Shown again: nothing newer than frame 2, so nothing is sent.
                    _ => {}
                }
                lines.push(line);
            }
            lines
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        wait_until("frame 1", || screen.pixels.size() == (2, 1) && shown(&screen) == 1);

        screen.set_visible(false);
        on_its_way.recv_timeout(Duration::from_secs(5)).expect("frame 2 on its way");
        // The frame thread, blocked on the socket, takes frame 2 while hidden.
        wait_until("frame 2 read while hidden", || screen.frames_read() == 2);
        screen.set_visible(true);
        wait_until("the guest's last frame after showing", || shown(&screen) == 2);

        drop(screen);
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080", "hello 0", "hello 1080"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #567: more than one frame can be on its way as the window hides: one emu sent before it
    /// read `hello 0`, and the one in flight when it did. The client reads them all, whenever
    /// they arrive, so the last (the guest's newest) is the one up when the window shows again,
    /// though emu sends nothing then. This fake sends frame 2 at `hello 0` and frame 3 only once
    /// the client has read frame 2, so a client that stops after one frame never sees frame 3.
    #[test]
    fn every_frame_on_its_way_as_the_window_hid_is_read() {
        let dir = tmp_root().join(format!("rs-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let (read_2, go_3) = std::sync::mpsc::channel::<()>();
        let (written, on_its_way) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut out = conn.try_clone().expect("clone");
            let frame = |n: u32| {
                let mut msg = Record::Frame(FrameHeader::new(2, 1, 2, 1, u64::from(n)).expect("size")).encode().to_vec();
                msg.extend(n.to_le_bytes().repeat(2));
                msg
            };
            let mut lines: Vec<String> = Vec::new();
            for line in BufReader::new(conn).lines().map_while(Result::ok) {
                let first = !lines.iter().any(|l| l.starts_with("hello"));
                match line.as_str() {
                    "hello 1080" if first => out.write_all(&frame(1)).expect("frame 1"),
                    "hello 0" => {
                        // Sent before emu read `hello 0`, then the one in flight when it did.
                        out.write_all(&frame(2)).expect("frame 2");
                        go_3.recv_timeout(Duration::from_secs(5)).expect("frame 2 read");
                        out.write_all(&frame(3)).expect("frame 3");
                        written.send(()).expect("written");
                    }
                    // Shown again: nothing newer than frame 3, so nothing is sent.
                    _ => {}
                }
                lines.push(line);
            }
            lines
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        wait_until("frame 1", || screen.pixels.size() == (2, 1) && shown(&screen) == 1);

        screen.set_visible(false);
        wait_until("frame 2 read while hidden", || screen.frames_read() == 2);
        read_2.send(()).expect("go");
        on_its_way.recv_timeout(Duration::from_secs(5)).expect("frame 3 on its way");
        wait_until("frame 3 read while hidden", || screen.frames_read() == 3);
        screen.set_visible(true);
        wait_until("the guest's last frame after showing", || shown(&screen) == 3);

        drop(screen);
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080", "hello 0", "hello 1080"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A display socket that accepts one client and keeps the lines it sends.
    #[cfg(unix)]
    fn listening_display(name: &str) -> (PathBuf, Arc<Mutex<Vec<String>>>) {
        crate::state_dir::tests::isolate();
        let dir = tmp_root().join(format!("rs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            BufReader::new(conn).lines().map_while(Result::ok).for_each(|l| lock(&seen).push(l));
        });
        (dir, lines)
    }

    /// The recorder owner of `device` as another process would be one (`simee serve` recording it):
    /// it holds `owner.lock` in the test's private performance store, says where it answers in
    /// `owner.json`, and answers `identity` and `record_feed` on its socket, keeping each line fed.
    #[cfg(unix)]
    struct Owner {
        fed: Arc<Mutex<Vec<serde_json::Value>>>,
        _lock: std::fs::File,
        socket: PathBuf,
    }

    #[cfg(unix)]
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    #[cfg(unix)]
    fn owner(device: &str) -> Owner {
        use std::os::unix::fs::PermissionsExt;
        crate::state_dir::tests::isolate();
        let dir = crate::state_dir::tests::api_dir().join("perf/recordings").join(device);
        std::fs::create_dir_all(&dir).expect("device dir");
        for d in [dir.parent().expect("recordings"), dir.as_path()] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).expect("0700");
        }
        let held = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("owner.lock")).expect("lock file");
        held.lock().expect("owner lock");
        let socket = PathBuf::from("/tmp").join(format!("rs-owner-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = Listener::bind(&socket).expect("bind owner");
        let build = sim_api::identity()["build"].clone();
        let info = serde_json::json!({"pid": std::process::id(), "started_unix_ms": 0, "socket": socket, "build": build});
        std::fs::write(dir.join("owner.json"), info.to_string()).expect("owner.json");
        let fed = Arc::new(Mutex::new(Vec::new()));
        let keep = fed.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().map_while(Result::ok) {
                let (keep, build) = (keep.clone(), build.clone());
                std::thread::spawn(move || {
                    let mut out = conn.try_clone().expect("clone");
                    for line in BufReader::new(conn).lines().map_while(Result::ok) {
                        let req: serde_json::Value = serde_json::from_str(&line).expect("a request");
                        let result = match req["method"].as_str() {
                            Some("identity") => serde_json::json!({"build": build}),
                            Some("record_feed") => {
                                lock(&keep).push(req["params"].clone());
                                serde_json::json!({"fed": 1})
                            }
                            _ => serde_json::Value::Null,
                        };
                        let reply = serde_json::json!({"id": req["id"], "ok": true, "result": result});
                        if writeln!(out, "{reply}").is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Owner { fed, _lock: held, socket }
    }

    /// A touch drawn on the stage reaches the device over its display socket and, the device being
    /// recorded by another process, its recorder: one `input` event per phase, from the desktop.
    #[cfg(unix)]
    #[test]
    fn a_touch_on_a_recorded_device_is_one_input_event_per_phase_at_its_owner() {
        let device = "pixel_recorded";
        let owner = owner(device);
        // What this process remembers of who records what lapses within a quarter second.
        std::thread::sleep(Duration::from_millis(300));
        let (dir, lines) = listening_display("recorded");
        let console = counted_console(Outbox::default(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let screen = Screen::connect(device, dir.clone(), 1080, console).expect("connect");
        screen.touch(10.0, 20.0, Phase::Down);
        screen.touch(15.0, 25.0, Phase::Move);
        screen.touch(15.0, 25.0, Phase::Up);
        let start = Instant::now();
        while lock(&owner.fed).len() < 3 || lock(&lines).iter().filter(|l| l.starts_with("touch")).count() < 3 {
            assert!(start.elapsed() < Duration::from_secs(10), "fed {:?}, sent {:?}", lock(&owner.fed), lock(&lines));
            std::thread::sleep(Duration::from_millis(5));
        }
        let fed = lock(&owner.fed).clone();
        let phases: Vec<&str> = fed.iter().map(|f| f["line"]["args"]["phase"].as_str().expect("a phase")).collect();
        assert_eq!(phases, ["down", "move", "up"]);
        for f in &fed {
            assert_eq!((f["device"].as_str(), f["track"].as_str()), (Some(device), Some("events")));
            let line = &f["line"];
            assert_eq!(
                (line["track"].as_str(), line["type"].as_str(), line["src"].as_str()),
                (Some("input"), Some("touch"), Some("desktop"))
            );
            assert!(f["mono_ns"].as_u64().is_some_and(|t| t > 0));
        }
        assert_eq!(fed[0]["line"]["args"], serde_json::json!({"x": 10.0, "y": 20.0, "phase": "down"}));
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn surfaces_are_asked_for_on_macos_unless_turned_off() {
        assert_eq!(surfaces_from(None), cfg!(target_os = "macos"));
        assert_eq!(surfaces_from(Some("1")), cfg!(target_os = "macos"));
        assert!(!surfaces_from(Some("0")));
        assert!(!surfaces_from(Some(" 0\n")));
    }

    /// #1642: the window's boots ask emu for its Metal renderer only when the setting is on, and
    /// only on macOS; off, or elsewhere, emu starts as it always did.
    #[test]
    fn boots_ask_for_the_metal_renderer_only_when_set_on_macos() {
        assert_eq!(boot_flags_for(true, true), ["-gpu", "metal"]);
        assert!(boot_flags_for(false, true).is_empty());
        assert!(boot_flags_for(true, false).is_empty(), "no Metal renderer off macOS");
        assert!(boot_flags_for(false, false).is_empty());
    }

    /// A screen says once when its frames switch path, naming the device, never per frame.
    #[test]
    fn a_path_change_names_the_device_and_the_path() {
        assert_eq!(path_line("pixel", true), "simee: pixel: frames now zero-copy from the emulator's IOSurfaces");
        assert!(path_line("pixel", false).contains("pixel: frames now as pixels"));
    }

    /// What the fake Metal emulator sends next.
    #[cfg(target_os = "macos")]
    enum Send {
        /// A new 4x2 IOSurface whose every pixel is this BGRA value, to the client's port, then its record.
        Surface([u8; 4]),
        /// A 4x2 frame on the socket whose every byte is this one.
        Pixels(u8),
    }

    /// An emulator under `-gpu metal`, faked: it takes the client's `surfaces <name>` port, waits
    /// for `hello`, then sends what the test asks for, frame numbers counting up from 1. The
    /// lines the client sends after `hello` come out of the receiver.
    #[cfg(target_os = "macos")]
    fn fake_metal_emu(name: &str) -> (PathBuf, std::sync::mpsc::Sender<Send>, std::sync::mpsc::Receiver<String>) {
        use sim_coresim::{Surface, SurfaceOutbox};
        crate::state_dir::tests::isolate();
        let dir = tmp_root().join(format!("rs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let (send, todo) = std::sync::mpsc::channel::<Send>();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut out = conn.try_clone().expect("clone");
            let mut input = BufReader::new(conn).lines();
            let mut port = None;
            for line in input.by_ref() {
                let Ok(line) = line else { return };
                if let Some(n) = line.strip_prefix("surfaces ") {
                    port = SurfaceOutbox::look_up(n).ok();
                }
                if line.starts_with("hello") {
                    break;
                }
            }
            std::thread::spawn(move || input.map_while(Result::ok).for_each(|l| drop(tx.send(l))));
            let port = port.expect("the client asked for surfaces");
            // Held like emu's leases, until the test ends.
            let mut held = Vec::new();
            for (frame, next) in (1u64..).zip(todo) {
                let header = FrameHeader::new(4, 2, 4, 2, frame).expect("header");
                let msg = match next {
                    Send::Surface(bgra) => {
                        let surface = Surface::new_bgra(4, 2).expect("surface");
                        surface.write_bgra(&bgra.repeat(8), 4, 2).expect("write");
                        let seq = frame as u32;
                        port.send(&surface, seq).expect("send");
                        held.push(surface);
                        Record::Surface { header, seq }.encode().to_vec()
                    }
                    Send::Pixels(byte) => {
                        let mut msg = Record::Frame(header).encode().to_vec();
                        msg.extend([byte; 32]);
                        msg
                    }
                };
                if out.write_all(&msg).is_err() {
                    return;
                }
            }
        });
        (dir, send, lines)
    }

    /// #1642: under `emu -gpu metal` a frame comes as the emulator's IOSurface. The window shows
    /// it zero-copy (presented into the screen's native surface, no pixels read), holds it while
    /// it's the newest frame, and gives it back (`release <seq>`) once a newer one replaces it; a
    /// frame that comes as pixels clears the surface. The color picker's snapshot copies the
    /// surface once.
    #[cfg(target_os = "macos")]
    #[test]
    fn surface_frames_show_zero_copy_and_go_back_when_replaced() {
        let (dir, send, lines) = fake_metal_emu("surfaces");
        let screen = Screen::open("pixel", dir.clone(), 1080, console(Outbox::default()), true).expect("connect");
        send.send(Send::Surface([10, 20, 30, 255])).expect("frame 1");
        wait_until("the first surface", || screen.on_surface());
        assert_eq!(screen.frames_read(), 1);
        assert_eq!(screen.frames_zero_copy(), 1, "counted as a copy avoided");
        assert!(screen.native.latest().is_some(), "presented into the native surface");
        assert_eq!(screen.pixels.size(), (0, 0), "no pixels read for it");
        assert_eq!(screen.device_size(), Some((4, 2)));
        let shot = screen.capture().expect("a one-shot copy");
        assert_eq!((shot.width, shot.height), (4, 2));
        assert_eq!(&shot.rgba[..4], [30, 20, 10, 255], "the surface's own pixels, as RGBA");
        assert!(lines.recv_timeout(Duration::from_millis(50)).is_err(), "held while it's the newest frame");

        send.send(Send::Surface([1, 2, 3, 255])).expect("frame 2");
        assert_eq!(lines.recv_timeout(Duration::from_secs(5)).as_deref(), Ok("release 1"), "replaced: the first goes back");
        wait_until("the second surface", || screen.frames_read() == 2);
        assert!(screen.on_surface());
        assert_eq!(&screen.capture().expect("copy").rgba[..4], [3, 2, 1, 255]);

        send.send(Send::Pixels(7)).expect("frame 3");
        wait_until("the pixels frame", || screen.pixels.size() == (4, 2));
        wait_until("the surface to clear", || !screen.on_surface());
        assert!(screen.native.latest().is_none(), "the surface no longer draws");
        assert_eq!(lines.recv_timeout(Duration::from_secs(5)).as_deref(), Ok("release 2"), "pixels again: the second goes back");
        assert_eq!(screen.capture().expect("pixels").rgba, [7; 32]);
        assert_eq!((screen.frames_read(), screen.frames_zero_copy()), (3, 2), "the pixels frame isn't zero-copy");
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #2756: a replaced surface goes back to the emulator only once Rune let go of it too. A
    /// frame Rune is still drawing (here, a reference to it held as a draw would) keeps its
    /// surface from the emulator after a newer frame replaced it; it goes back when the draw ends.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_replaced_surface_goes_back_only_after_rune_let_go_of_it() {
        let (dir, send, lines) = fake_metal_emu("surface-release");
        let screen = Screen::open("pixel", dir.clone(), 1080, console(Outbox::default()), true).expect("connect");
        send.send(Send::Surface([10, 20, 30, 255])).expect("frame 1");
        wait_until("the first surface", || screen.on_surface());
        let drawing = screen.native.latest().expect("presented");
        send.send(Send::Surface([1, 2, 3, 255])).expect("frame 2");
        wait_until("the second surface", || screen.frames_read() == 2);
        assert!(lines.recv_timeout(Duration::from_millis(200)).is_err(), "still drawn: held from the emulator");
        drop(drawing);
        assert_eq!(lines.recv_timeout(Duration::from_secs(5)).as_deref(), Ok("release 1"), "drawn: back to the emulator");
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #2758: a surface frame's orient turns each panel pixel to where the screen shows it
    /// (`Rotation::panel_to_screen`, checked against the stock emulator), corners included, so
    /// Rune draws the surface upright exactly as the turned pixels under it are drawn.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_surface_frame_turns_as_its_panel_lies() {
        let (w, h) = (4_i32, 2_i32);
        for turn in Rotation::ALL {
            let o = orient(turn);
            let (sw, sh) = turn.turned((w as u32, h as u32));
            assert_eq!(o.upright([w as u32, h as u32]), [sw, sh], "{turn:?}: the upright size");
            for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                let (sx, sy) = turn.panel_to_screen((x as u32, y as u32), (w as u32, h as u32));
                // Centered, doubled to stay whole: Rune's matrix takes upright to buffer.
                let (ux, uy) = (2 * sx as i32 - (sw as i32 - 1), 2 * sy as i32 - (sh as i32 - 1));
                let [m0, m1, m2, m3] = o.0.map(i32::from);
                assert_eq!((m0 * ux + m1 * uy, m2 * ux + m3 * uy), (2 * x - (w - 1), 2 * y - (h - 1)), "{turn:?} at ({x}, {y})");
            }
        }
    }

    /// A surface frame wakes whichever window draws the screen: the native surface's waker
    /// notifies the pixels' source, which the window subscribed to by drawing the pixels under it.
    /// By the time it wakes, the screen already says the frame is a surface and its size, so the
    /// view it builds then draws that frame right.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_surface_frame_wakes_the_pixels_source() {
        let (dir, send, _lines) = fake_metal_emu("surface-wake");
        let screen = Screen::open("pixel", dir.clone(), 1080, console(Outbox::default()), true).expect("connect");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (s, os, device) = (seen.clone(), screen.on_surface.clone(), screen.device.clone());
        let wake = rune::live::Wake::new(Arc::new(move || {
            lock(&s).push((os.load(Ordering::Relaxed), device.0.load(Ordering::Relaxed), device.1.load(Ordering::Relaxed)));
        }));
        let _sub = screen.pixels.source.subscribe(&wake);
        send.send(Send::Surface([0, 0, 0, 255])).expect("frame 1");
        wait_until("a wake", || !lock(&seen).is_empty());
        assert_eq!(lock(&seen)[0], (true, 4, 2), "on the surface, at its size, when the window wakes");
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #957: a pixels frame wakes the window only after its device size and turn are stored, so
    /// the view built on that wake draws the new frame at its own size and turn, not the last one's.
    #[test]
    fn a_pixels_frame_wakes_the_window_after_its_size_and_turn() {
        let dir = tmp_root().join(format!("rs-wake-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let _ = gate.recv();
            let mut msg = Record::Rotation(Rotation::Deg90).encode().to_vec();
            msg.extend(Record::Frame(FrameHeader::new(2, 1, 4, 2, 1).expect("size")).encode());
            msg.extend([9; 8]);
            conn.write_all(&msg).expect("send");
            let _ = gate.recv();
        });
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (s, device, turn) = (seen.clone(), screen.device.clone(), screen.turn.clone());
        let wake = rune::live::Wake::new(Arc::new(move || {
            lock(&s).push((device.0.load(Ordering::Relaxed), device.1.load(Ordering::Relaxed), turn.load(Ordering::Relaxed)));
        }));
        let _sub = screen.pixels.source.subscribe(&wake);
        go.send(()).expect("go");
        wait_until("a wake", || !lock(&seen).is_empty());
        assert_eq!(lock(&seen)[0], (4, 2, 1), "the frame's size and quarter turn, stored before the wake");
        drop((go, screen));
        server.join().expect("server");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Asked for pixels only (`Screen::connect`, or `SIMEE_ANDROID_SURFACES=0`), the window never
    /// names a surface port: the emulator sends every frame as pixels.
    #[test]
    fn a_pixels_only_screen_asks_for_no_surfaces() {
        let dir = tmp_root().join(format!("rs-nosurf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn).lines();
            (0..3).map(|_| lines.next().expect("line").expect("utf8")).collect::<Vec<_>>()
        });
        let screen = Screen::open("pixel", dir.clone(), 1080, console(Outbox::default()), false).expect("connect");
        assert_eq!(server.join().expect("server"), ["shm", "rotates", "hello 1080"]);
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }
}
