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
//! On macOS the screen also asks for frames as IOSurfaces (`surfaces <name>`, #1642): an emulator
//! that has them (`emu -gpu metal`) sends each full-size frame's surface to the screen's Mach port,
//! and the window draws it through the zero-copy bridge (`crate::surface`) into the screen's
//! [`NativeSurface`], so no pixel is copied on the CPU, here or in the emulator. Each surface is
//! held until no draw can read it ([`SurfaceLeases`]), then given back (`release <seq>`). Any frame
//! that isn't a surface (another renderer, a downscaled stream, every surface held) still comes as
//! pixels into [`Screen::pixels`], and the view shows whichever came last ([`Screen::surface`]).
//! `SIMEE_ANDROID_SURFACES=0` asks for pixels only.
//! What the socket doesn't carry (typing with shift, rotation, the hinge, screenshots) goes over
//! the console through `sim-android`, on the screen's console worker: a console session can take
//! seconds on a busy emulator, and the window never waits for one.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::{NativeSurface, Pixels};
use sim_core::gesture::Phase;
use sim_core::hid::{KeyStroke, linux_keycode};
use sim_core::rotation::Rotation;
use sim_core::stream::Input;
use sim_core::surface_frames::SurfaceLeases;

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
    /// Frames that came as IOSurfaces, presented zero-copy; [`Screen::surface`] says when it,
    /// not `pixels`, holds the newest frame.
    native: NativeSurface,
    /// The newest frame is a surface (in `native`), not pixels.
    on_surface: Arc<AtomicBool>,
    /// The surfaces held for the window (the shown one, and the replaced ones a draw may read).
    leases: Arc<Mutex<SurfaceLeases<Held>>>,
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

impl Screen {
    /// Connects and asks for frames at most `max_width` pixels wide. Console work for the
    /// device goes to `console`, and the screen wakes the window `console` reports to.
    pub fn connect(udid: &str, avd_dir: PathBuf, max_width: u32, console: Worker<Lookup>) -> Result<Screen, String> {
        let mut display = sim_android::display::Display::connect(&avd_dir)?;
        display.request_shared()?;
        display.request_rotation()?;
        // Surfaces where the emulator has them, from the emulator at the other end alone; one
        // without ignores the line. Asked before `hello`, so the first frame can be one.
        let inbox = surface_inbox(&display);
        if let Some(name) = inbox_name(inbox.as_ref()) {
            display.send(&Input::Surfaces(name))?;
        }
        display.send(&Input::Hello { max_width })?;
        let mut frames = sim_android::display::Frames::new(display.try_clone()?).with_fallback(display.try_clone()?);
        let releases = display.try_clone()?;
        let (pixels, device, alive) = (Pixels::new(), Arc::new((AtomicU32::new(0), AtomicU32::new(0))), Arc::new(AtomicBool::new(true)));
        let read = Arc::new(AtomicU64::new(0));
        let turn = Arc::new(AtomicU32::new(0));
        let native = NativeSurface::new();
        if let Some(w) = console.waker() {
            native.set_waker(w.clone());
        }
        let on_surface = Arc::new(AtomicBool::new(false));
        let leases: Arc<Mutex<SurfaceLeases<Held>>> = Arc::default();
        let (p, d, a, r, t) = (pixels.clone(), device.clone(), alive.clone(), read.clone(), turn.clone());
        let (n, on, l) = (native.clone(), on_surface.clone(), leases.clone());
        std::thread::Builder::new()
            .name("simee-android-frames".into())
            .spawn(move || {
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
                let mut taker = Taker { inbox, releases, native: n, on_surface: on, leases: l, frame_id: 0 };
                // `SIMEE_VIEW_STATS=1`: a pacing summary on stderr; a path: each frame's gap and
                // hand-over time appended there, for a measurement to read.
                let stats_to = std::env::var_os("SIMEE_VIEW_STATS");
                let mut raw = stats_to
                    .as_ref()
                    .filter(|v| *v != "1")
                    .and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok());
                let mut stats = stats_to.is_some().then(sim_core::surface_frames::Intervals::default);
                let mut spare = Vec::new();
                while a.load(Ordering::Relaxed)
                    && let Ok(next) = frames.newest_into(&mut spare, || true)
                {
                    let started = std::time::Instant::now();
                    let (header, how) = match next {
                        sim_android::display::Next::Pixels(header) => {
                            taker.pixels();
                            spare = p.replace(header.width, header.height, std::mem::take(&mut spare));
                            (header, "pixels")
                        }
                        sim_android::display::Next::Surface { header, seq } => {
                            if !taker.surface(header, seq) {
                                continue;
                            }
                            (header, "surface")
                        }
                    };
                    r.fetch_add(1, Ordering::Relaxed);
                    d.0.store(header.device_width, Ordering::Relaxed);
                    d.1.store(header.device_height, Ordering::Relaxed);
                    t.store(frames.rotation.quarters(), Ordering::Relaxed);
                    if let Some(f) = raw.as_mut() {
                        use std::io::Write;
                        let gap = stats.as_mut().and_then(|s| s.gap(started)).map_or(-1.0, |g| g.as_secs_f64() * 1000.0);
                        let _ = writeln!(f, "{how} {gap:.3} {:.3}", started.elapsed().as_secs_f64() * 1000.0);
                    } else if let Some(line) = stats.as_mut().and_then(|s| s.add(started, started.elapsed(), how)) {
                        eprintln!("simee-desktop: view: {line}");
                    }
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
            leases,
            link,
            device,
            turn,
            alive,
            console: Some(console),
            tail,
            max_width,
            shown: AtomicBool::new(true),
            read,
        })
    }

    /// The newest frame when it came as an IOSurface: the native surface the view presents
    /// instead of [`Screen::pixels`]. `None` while frames come as pixels.
    pub fn surface(&self) -> Option<&NativeSurface> {
        self.on_surface.load(Ordering::Acquire).then_some(&self.native)
    }

    /// The newest frame as RGBA, as the panel lies (turn it by [`Screen::rotation`]): read once
    /// from the surface the window shows, or the pixels. For a press (the color picker, the
    /// loupe's snapshot), never per frame.
    pub fn frame(&self) -> Option<sim_core::frame::Frame> {
        if self.surface().is_some()
            && let Some(frame) = capture(&lock(&self.leases))
        {
            return Some(frame);
        }
        self.pixels.with_rgba(|width, height, rgba| sim_core::frame::Frame { width, height, rgba: rgba.to_vec() })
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
        self.follow(&console);
        self.console = Some(console);
        self.shown.store(visible, Ordering::Relaxed);
        self.send(&Input::Hello { max_width: if visible { self.max_width } else { 0 } });
    }

    /// Moved to another window: console work from now on goes to `console`, whose outbox is that
    /// window's. Work still queued on the old worker is dropped, as a pause drops it.
    pub fn set_console(&mut self, console: Worker<Lookup>) {
        self.follow(&console);
        self.console = Some(console);
        *lock(&self.tail) = None;
    }

    /// Surface frames wake the window `console` reports to: the one showing this screen now.
    fn follow(&self, console: &Worker<Lookup>) {
        if let Some(w) = console.waker() {
            self.native.set_waker(w.clone());
        }
    }

    /// Pauses the frame stream while the window is hidden (minimized, or covered where the
    /// system says so) and resumes it with the newest frame when it shows again.
    pub fn set_visible(&self, visible: bool) {
        if self.shown.swap(visible, Ordering::Relaxed) != visible {
            self.send(&Input::Hello { max_width: if visible { self.max_width } else { 0 } });
        }
    }

    /// Frames read from the emulator so far (the framerate HUD's `view` rate).
    pub fn frames_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// Runs a console job for the device (looked up when the job starts), after the ones already
    /// queued. `false` when the queue is full (a stalled emulator) and the job was dropped.
    pub fn console(&self, job: impl FnOnce(&sim_android::Device) -> Outcome + Send + 'static) -> bool {
        let mut tail = lock(&self.tail);
        // Strokes typed after this job go behind it, not into a stroke job ahead of it.
        *tail = None;
        self.console.as_ref().is_some_and(|c| c.run(move |find: &Lookup| job(&find()?)))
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
            keys.into_iter().for_each(|k| self.send(&Input::Key(k)));
            return;
        }
        if let Some(queued) = tail.as_ref()
            && let Some(waiting) = lock(queued).as_mut()
        {
            let room = STROKE_LIMIT.saturating_sub(waiting.len());
            waiting.extend(strokes.into_iter().take(room));
            return;
        }
        let mut strokes = strokes;
        strokes.truncate(STROKE_LIMIT);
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
        let mut link = self.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if link.send(input).is_err() {
            self.alive.store(false, Ordering::Relaxed);
        }
    }

    /// A touch at device pixels.
    pub fn touch(&self, x: f32, y: f32, phase: Phase) {
        crate::record::note_touch(&self.udid, x, y, phase);
        self.send(&Input::Touch { x, y, phase });
    }

    /// Presses and releases a key by console name or Linux keycode.
    pub fn key(&self, name: &str) {
        crate::record::note_key(&self.udid, name);
        self.send(&Input::Key(name.to_owned()));
    }

    /// Turns the rotary input.
    pub fn wheel(&self, ticks: i32) {
        self.send(&Input::Wheel(ticks));
    }
}

/// What the frame thread holds a surface frame by: the emulator's IOSurface (none off macOS).
#[cfg(target_os = "macos")]
type Held = sim_coresim::Surface;
#[cfg(not(target_os = "macos"))]
enum Held {}

#[cfg(target_os = "macos")]
type Inbox = sim_coresim::SurfaceInbox;
#[cfg(not(target_os = "macos"))]
type Inbox = std::convert::Infallible;

/// A Mach port for the emulator at the other end of `display` to send surfaces to, unless
/// `SIMEE_ANDROID_SURFACES=0`. None off macOS.
fn surface_inbox(display: &sim_android::display::Display) -> Option<Inbox> {
    if !sim_core::surface_frames::surfaces_wanted(std::env::var(sim_core::surface_frames::ENV).ok().as_deref()) {
        return None;
    }
    // Tests' fake emulators are this process: only a test that asks gets a port.
    #[cfg(test)]
    if !tests::SURFACES.with(std::cell::Cell::get) {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let pid = display.try_clone().ok().and_then(|s| sim_coresim::surface_port::peer_pid(&s))?;
        sim_coresim::SurfaceInbox::check_in(pid).ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = display;
        None
    }
}

fn inbox_name(inbox: Option<&Inbox>) -> Option<String> {
    #[cfg(target_os = "macos")]
    return inbox.map(|i| i.name().to_owned());
    #[cfg(not(target_os = "macos"))]
    inbox.map(|i| match *i {})
}

/// The shown surface's pixels, read once.
fn capture(leases: &SurfaceLeases<Held>) -> Option<sim_core::frame::Frame> {
    #[cfg(target_os = "macos")]
    return leases.shown().and_then(|s| s.capture().ok());
    #[cfg(not(target_os = "macos"))]
    leases.shown().map(|h| match *h {})
}

/// The frame thread's side of surface frames: takes each from the Mach port, shows it, and gives
/// back the ones no draw reads any more.
struct Taker {
    inbox: Option<Inbox>,
    /// The connection's write side, for `release <seq>` and `surfaces -`.
    releases: std::os::unix::net::UnixStream,
    native: NativeSurface,
    on_surface: Arc<AtomicBool>,
    leases: Arc<Mutex<SurfaceLeases<Held>>>,
    frame_id: u64,
}

impl Taker {
    /// A frame came as pixels: the surface shown before is replaced.
    fn pixels(&mut self) {
        self.on_surface.store(false, Ordering::Release);
        let back = lock(&self.leases).show_pixels(std::time::Instant::now(), self.native.counts());
        self.give_back(back);
    }

    /// Frame `seq` came as a surface: shown when it arrives and fits; false when it can't be
    /// shown (given back, and from a misfit on, frames are asked for as pixels).
    fn surface(&mut self, header: sim_core::stream::FrameHeader, seq: u32) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Some(surface) = self.inbox.as_ref().and_then(|i| receive(i, seq, &self.releases)) else {
                // Never came: let the emulator have it back.
                release(&self.releases, seq);
                return false;
            };
            let fits = sim_core::surface_frames::fits(surface.size(), surface.pixel_format(), (header.width, header.height));
            let wrapped = if fits { crate::surface::wrap(&surface) } else { Err("not the frame its record describes".into()) };
            let buffer = match wrapped {
                Ok(b) => b,
                Err(e) => {
                    eprintln!(
                        "simee-desktop: a {:?} {:?} surface for a {}x{} frame ({e}); taking frames as pixels",
                        surface.size(),
                        String::from_utf8_lossy(&surface.pixel_format()),
                        header.width,
                        header.height
                    );
                    release(&self.releases, seq);
                    surfaces_off(&self.releases);
                    self.inbox = None;
                    return false;
                }
            };
            // Shown from this frame on: the flag first, so the draw the push wakes picks it.
            self.on_surface.store(true, Ordering::Release);
            self.frame_id += 1;
            if let Err(e) = self.native.push(buffer, self.frame_id) {
                eprintln!("simee-desktop: present: {e}");
            }
            let back = lock(&self.leases).show(seq, surface, std::time::Instant::now(), self.native.counts());
            self.give_back(back);
            true
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (header, &self.inbox);
            release(&self.releases, seq);
            false
        }
    }

    fn give_back(&self, back: Vec<(u32, Held)>) {
        for (seq, held) in back {
            drop(held);
            release(&self.releases, seq);
        }
    }
}

/// Tells the emulator it may have surface `seq` back. One short write: lines from other threads
/// (input) don't interleave with it.
fn release(link: &std::os::unix::net::UnixStream, seq: u32) {
    use std::io::Write;
    let line = format!("{}\n", Input::Release(seq).to_line());
    let _ = (&*link).write_all(line.as_bytes());
}

/// Asks the emulator for pixels instead of surfaces from the next frame on (`surfaces -`).
#[cfg(target_os = "macos")]
fn surfaces_off(link: &std::os::unix::net::UnixStream) {
    use std::io::Write;
    let line = format!("{}\n", Input::Surfaces(sim_core::stream::NO_SURFACES.into()).to_line());
    let _ = (&*link).write_all(line.as_bytes());
}

/// Waits for surface `seq` in `inbox`: its message goes out just before its record, so it's
/// there (or one before it whose record was passed over, given back here).
#[cfg(target_os = "macos")]
fn receive(inbox: &Inbox, seq: u32, link: &std::os::unix::net::UnixStream) -> Option<Held> {
    const WAIT: std::time::Duration = std::time::Duration::from_millis(500);
    loop {
        let (got, surface) = inbox.recv(WAIT).ok()??;
        if got == seq {
            return Some(surface);
        }
        drop(surface);
        release(link, got);
        // A newer one can't come before its record.
        if got > seq {
            return None;
        }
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
    use std::io::{BufRead, BufReader, Write};

    thread_local! {
        /// Screens this test thread connects ask for surfaces (off by default: the fake emulators
        /// these tests run are this process, which would otherwise always get a port).
        pub(super) static SURFACES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// On macOS a screen asks the emulator at the other end for surfaces, before `hello`, through
    /// a Mach port only that emulator may send to; elsewhere it never does.
    #[test]
    fn a_screen_asks_for_surfaces_before_hello_where_it_can_draw_them() {
        let dir = PathBuf::from("/tmp").join(format!("rs-surfaces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            BufReader::new(conn).lines().map_while(Result::ok).take_while(|l| !l.starts_with("hello")).collect::<Vec<_>>()
        });
        SURFACES.with(|s| s.set(true));
        let screen = Screen::connect("pixel", dir.clone(), 1080, console(Outbox::default())).expect("connect");
        SURFACES.with(|s| s.set(false));
        let lines = server.join().expect("server");
        assert_eq!(&lines[..2], ["shm", "rotates"]);
        let asked: Vec<_> = lines[2..].iter().filter_map(|l| l.strip_prefix("surfaces ")).collect();
        if cfg!(target_os = "macos") {
            assert_eq!(asked.len(), 1, "{lines:?}");
            assert!(asked[0].starts_with("dev.simee.surfaces."), "{lines:?}");
        } else {
            assert!(asked.is_empty(), "{lines:?}");
        }
        assert!(screen.surface().is_none(), "no surface frame yet: the view draws pixels");
        drop(screen);
        let _ = std::fs::remove_dir_all(dir);
    }
    use std::os::unix::fs::FileExt;
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    use sim_core::stream::{FrameHeader, Record, ring};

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
            };
            Ok(sim_android::Device { info, avd: None, running: None })
        });
        Worker::start("test-console", find, outbox)
    }

    fn stroke(c: char) -> KeyStroke {
        sim_core::hid::keystroke(c).expect("US key")
    }

    /// A display socket that accepts one client and reads whatever it sends until the test ends.
    fn quiet_display(name: &str) -> PathBuf {
        let dir = PathBuf::from("/tmp").join(format!("rs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
        let dir = PathBuf::from("/tmp").join(format!("rs-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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

    /// A hinge poll on the console doesn't hold typing back (#154): a plain key typed while a
    /// query runs taps over the display socket at once, and the query doesn't end a stroke job.
    #[test]
    fn typing_never_waits_behind_a_query() {
        let dir = PathBuf::from("/tmp").join(format!("rs-query-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
        let dir = PathBuf::from("/tmp").join(format!("rs-android-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
        let dir = PathBuf::from("/tmp").join(format!("rs-recycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
    fn fake_emulator(listener: UnixListener, ring_path: PathBuf, seen: Arc<Seen>) -> std::thread::JoinHandle<()> {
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
        let dir = PathBuf::from("/tmp").join(format!("rs-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
        let dir = PathBuf::from("/tmp").join(format!("rs-last-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
        let dir = PathBuf::from("/tmp").join(format!("rs-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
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
}
