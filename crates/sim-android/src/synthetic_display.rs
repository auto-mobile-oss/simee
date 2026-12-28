//! A synthetic device: an emulator's display socket (`<avd>/simee/display.sock`, the protocol in
//! `sim_core::stream`) serving a screen the test controls. The stream under test reads it with the
//! same `AndroidSource` a real Android device uses, so everything from the frame reader to the
//! browser's decoder is the production path; only the emulator is missing.
//!
//! The screen is a flat color with a bar. Setting the color is "the device changed what it
//! shows" (one frame); animating moves the bar at the frame rate; a screen that is neither is
//! silent, like a phone on its home screen, and the stream's heartbeat has to keep it alive.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use sim_core::stream::FrameHeader;

/// The colors the tests switch between: far apart in every channel, so the change survives
/// H.264's color conversion and a decoder's rounding.
pub const BLUE: [u8; 3] = [20, 40, 160];
pub const ORANGE: [u8; 3] = [230, 150, 20];

/// The bar's width in pixels.
const BAR: u32 = 24;

/// How far the bar moves each frame.
const STEP: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scene {
    color: [u8; 3],
    animating: bool,
    /// Frames drawn while animating; places the bar.
    tick: u32,
    /// Counts changes, so a connection knows it has something new to send.
    generation: u64,
}

struct Shared {
    scene: Mutex<Scene>,
    changed: Condvar,
    stopped: Mutex<bool>,
    frames: AtomicU64,
    connections: AtomicUsize,
    /// Clients that asked for frames as the panel lies (`rotates`): a recorder's rotation watch.
    rotating: Arc<AtomicUsize>,
}

impl Shared {
    fn scene(&self) -> MutexGuard<'_, Scene> {
        self.scene.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A display socket in a fresh directory, serving frames to whoever connects.
pub struct FakeDisplay {
    dir: PathBuf,
    size: (u32, u32),
    shared: Arc<Shared>,
}

static DIRS: AtomicUsize = AtomicUsize::new(0);

impl FakeDisplay {
    /// Starts serving `width` x `height` frames at `fps` while animating, on `color`.
    pub fn start(width: u32, height: u32, fps: u32, color: [u8; 3]) -> FakeDisplay {
        // Not under TMPDIR: a socket path has to fit in SUN_LEN.
        let dir = PathBuf::from("/tmp").join(format!("simee-whep-{}-{}", std::process::id(), DIRS.fetch_add(1, Ordering::Relaxed)));
        let state = emu_avd::state_dir(&dir);
        std::fs::create_dir_all(&state).expect("state dir");
        let listener = UnixListener::bind(state.join("display.sock")).expect("bind display.sock");
        let shared = Arc::new(Shared {
            scene: Mutex::new(Scene { color, animating: false, tick: 0, generation: 1 }),
            changed: Condvar::new(),
            stopped: Mutex::new(false),
            frames: AtomicU64::new(0),
            connections: AtomicUsize::new(0),
            rotating: Arc::default(),
        });
        let accepting = shared.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                if *accepting.stopped.lock().unwrap_or_else(|e| e.into_inner()) {
                    return;
                }
                accepting.connections.fetch_add(1, Ordering::SeqCst);
                let shared = accepting.clone();
                thread::spawn(move || serve(conn, &shared, (width, height), fps));
            }
        });
        FakeDisplay { dir, size: (width, height), shared }
    }

    /// The AVD directory the stream's source connects to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The device draws `color` everywhere: one frame, then silence (unless animating).
    pub fn set_color(&self, color: [u8; 3]) {
        let mut scene = self.shared.scene();
        scene.color = color;
        scene.generation += 1;
        self.shared.changed.notify_all();
    }

    /// The device animates (a frame every `1 / fps`) or is still.
    pub fn set_animating(&self, animating: bool) {
        let mut scene = self.shared.scene();
        scene.animating = animating;
        scene.generation += 1;
        self.shared.changed.notify_all();
    }

    /// Frames written to clients so far, but for those sent to a rotation watch (`rotates`).
    pub fn frames_sent(&self) -> u64 {
        self.shared.frames.load(Ordering::SeqCst)
    }

    /// Clients that have connected so far.
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }

    /// Clients that have sent `rotates` so far (a recorder's rotation watch, which reads no
    /// frames).
    pub fn rotating(&self) -> usize {
        self.shared.rotating.load(Ordering::SeqCst)
    }
}

impl Drop for FakeDisplay {
    fn drop(&mut self) {
        *self.shared.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.shared.changed.notify_all();
        // Wake an `accept` no client reached, so the thread ends with the test.
        let _ = UnixStream::connect(emu_avd::state_dir(&self.dir).join("display.sock"));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One client: frames go out once its `hello` is in, then on every change and, while animating,
/// at `fps`. Other request lines (`shm`, input; `rotates` is only counted) are read and ignored: an emulator that doesn't
/// know `shm` sends plain frames, which the reader accepts.
fn serve(mut conn: UnixStream, shared: &Shared, (width, height): (u32, u32), fps: u32) {
    let Ok(requests) = conn.try_clone() else { return };
    let hello = Arc::new(Mutex::new(false));
    let seen = hello.clone();
    let rotating = shared.rotating.clone();
    let rotates = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = rotates.clone();
    thread::spawn(move || {
        for line in BufReader::new(requests).lines().map_while(Result::ok) {
            if line.starts_with("hello ") {
                *seen.lock().unwrap_or_else(|e| e.into_inner()) = true;
            } else if line == "rotates" {
                watch.store(true, Ordering::SeqCst);
                rotating.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let interval = Duration::from_secs(1) / fps.max(1);
    let (mut sent_generation, mut frame, mut pixels) = (0u64, 0u64, Vec::new());
    let mut next_tick = Instant::now();
    let mut scene = shared.scene();
    loop {
        if *shared.stopped.lock().unwrap_or_else(|e| e.into_inner()) {
            return;
        }
        let ready = *hello.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let animate_due = scene.animating && now >= next_tick;
        if ready && (scene.generation != sent_generation || animate_due) {
            if animate_due {
                scene.tick += 1;
                next_tick = now + interval;
            }
            sent_generation = scene.generation;
            let drawn = *scene;
            drop(scene);
            let bar = (drawn.tick > 0).then(|| drawn.tick * STEP % width.saturating_sub(BAR).max(1));
            render(width, height, drawn.color, bar, &mut pixels);
            let Some(header) = FrameHeader::new(width, height, width, height, frame) else { return };
            frame += 1;
            if conn.write_all(&header.encode()).and_then(|()| conn.write_all(&pixels)).is_err() {
                return;
            }
            // A rotation watch's frames are drained unread: they don't count as the device's.
            if !rotates.load(Ordering::SeqCst) {
                shared.frames.fetch_add(1, Ordering::SeqCst);
            }
            scene = shared.scene();
            continue;
        }
        // Wake for a change, for the next animation frame, or soon to see `hello` and a stop.
        let wait = if scene.animating { next_tick.saturating_duration_since(now) } else { Duration::from_millis(20) };
        scene = shared.changed.wait_timeout(scene, wait.max(Duration::from_millis(1))).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// `color` over the whole frame with a white bar whose left edge is at column `bar`, as RGBA.
pub fn render(width: u32, height: u32, color: [u8; 3], bar: Option<u32>, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(width as usize * height as usize * 4);
    for _ in 0..height {
        for x in 0..width {
            let on_bar = bar.is_some_and(|b| (b..b + BAR).contains(&x));
            let [r, g, b] = if on_bar { [255, 255, 255] } else { color };
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(frame: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]]
    }

    #[test]
    fn a_frame_is_the_color_with_a_bar_where_asked() {
        let mut frame = Vec::new();
        render(64, 8, BLUE, None, &mut frame);
        assert_eq!(frame.len(), 64 * 8 * 4);
        assert!((0..64).all(|x| pixel(&frame, 64, x, 3) == [20, 40, 160, 255]));
        render(64, 8, ORANGE, Some(10), &mut frame);
        assert_eq!(pixel(&frame, 64, 9, 0), [230, 150, 20, 255]);
        assert_eq!(pixel(&frame, 64, 10, 7), [255, 255, 255, 255]);
        assert_eq!(pixel(&frame, 64, 10 + BAR - 1, 0), [255, 255, 255, 255]);
        assert_eq!(pixel(&frame, 64, 10 + BAR, 0), [230, 150, 20, 255]);
    }

    /// Reads `n` frames from a connection that sent `hello`, as `(frame number, first pixel)`.
    fn read_frames(conn: &mut UnixStream, n: usize) -> Vec<(u64, [u8; 3])> {
        use std::io::Read;
        conn.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        (0..n)
            .map(|_| {
                let mut head = [0u8; sim_core::stream::HEADER_LEN];
                conn.read_exact(&mut head).expect("header");
                let header = FrameHeader::decode(&head).expect("EMUF");
                let mut body = vec![0u8; header.len as usize];
                conn.read_exact(&mut body).expect("rows");
                (header.frame, [body[0], body[1], body[2]])
            })
            .collect()
    }

    #[test]
    fn frames_follow_the_scene_and_a_still_screen_is_silent() {
        let display = FakeDisplay::start(32, 16, 50, BLUE);
        let mut conn = UnixStream::connect(emu_avd::state_dir(display.dir()).join("display.sock")).expect("connect");
        assert_eq!(display.size(), (32, 16));
        // Nothing before `hello`.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(display.frames_sent(), 0);
        conn.write_all(b"hello 4294967295\n").expect("hello");
        assert_eq!(read_frames(&mut conn, 1), vec![(0, BLUE)], "the first frame is the screen as it is");
        thread::sleep(Duration::from_millis(150));
        assert_eq!(display.frames_sent(), 1, "a still screen sends nothing more");
        display.set_color(ORANGE);
        assert_eq!(read_frames(&mut conn, 1), vec![(1, ORANGE)], "a change is one frame");
        display.set_animating(true);
        let animated = read_frames(&mut conn, 6);
        assert!(animated.windows(2).all(|w| w[1].0 == w[0].0 + 1), "{animated:?}");
        display.set_animating(false);
        thread::sleep(Duration::from_millis(100));
        let settled = display.frames_sent();
        thread::sleep(Duration::from_millis(150));
        assert_eq!(display.frames_sent(), settled, "stopping the animation stops the frames");
        assert_eq!(display.connections(), 1);
    }
}
