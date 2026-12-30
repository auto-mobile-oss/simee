//! The display server over its named pipe and file ring, on Windows. The unix tests (`tests`) drive
//! the same server over a Unix socket and a shared memory ring with read deadlines a pipe lacks;
//! these are the ones that hold on both ends of the Windows transport: `sim-android`'s client
//! against this server.

use std::sync::atomic::AtomicUsize;

use emu_vmm::display::{DisplaySink, Readback};
use emu_vmm::virtio::input::{EV_REL, InputEvent, Kind, REL_WHEEL};
use sim_android::display::{Display, Frames, read_frame};
use sim_core::pixels::downscale;

use super::*;

/// A frame's pixels, distinct per frame number.
fn pixels(w: u32, h: u32, frame: u64) -> Vec<u8> {
    // One period of the pattern, then copies of it: building a 10 MB frame byte by byte costs
    // seconds unoptimized. The period (a prime) doesn't divide a row or a pixel, so rows and
    // turns still differ.
    const PERIOD: usize = 65_521;
    let n = (w * h * 4) as usize;
    let period: Vec<u8> = (0..PERIOD.min(n) as u64).map(|i| (i.wrapping_mul(2_654_435_761) >> 7) as u8 ^ frame as u8).collect();
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        out.extend_from_slice(&period[..period.len().min(n - out.len())]);
    }
    // Readers get opaque frames.
    for p in out.as_chunks_mut::<4>().0 {
        p[3] = 0xff;
    }
    out
}

struct Rig {
    dir: PathBuf,
    store: Arc<FrameStore>,
    stop: Arc<AtomicBool>,
    server: Option<DisplayServer>,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        Rig::with(tag, None)
    }

    fn with(tag: &str, inputs: Option<emu_vmm::Inputs>) -> Rig {
        let dir = std::env::temp_dir().join(format!("emu-ds-{tag}-{}.avd", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let store = Arc::new(FrameStore::default());
        let (counter, frames) = (Arc::new(AtomicUsize::new(0)), Arc::downgrade(&store));
        let readback: Readback = Box::new(move |w, h, buf| {
            counter.fetch_add(1, Ordering::Relaxed);
            let n = frames.upgrade().map_or(0, |s| s.frames());
            buf.copy_from_slice(&pixels(w, h, n));
            true
        });
        store.set_readback(readback);
        let stop = Arc::new(AtomicBool::new(false));
        let server = start(&dir, store.clone(), Arc::new(Mutex::new(inputs)), stop.clone());
        assert!(server.is_some(), "serving");
        Rig { dir, store, stop, server }
    }

    fn rings(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.dir.join("simee")) else { return Vec::new() };
        let mut names: Vec<String> =
            entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.ends_with(".ring")).collect();
        names.sort();
        names
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.server.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_server_listens_on_the_pipe_named_from_the_avd() {
    let rig = Rig::new("name");
    let endpoint = sim_android::display::socket(&rig.dir);
    assert_eq!(endpoint, display_link::endpoint(&rig.dir));
    assert!(endpoint.to_string_lossy().starts_with(r"\\.\pipe\simee-display-"), "{endpoint:?}");
    assert!(Display::connect(&rig.dir).is_ok());
    // A second emulator for the same AVD can't take the name.
    let second = start(&rig.dir, rig.store.clone(), Arc::new(Mutex::new(None)), rig.stop.clone());
    assert!(second.is_none(), "the name is in use");
    // Another AVD is another pipe, and nobody serves it.
    let other = std::env::temp_dir().join(format!("emu-ds-other-{}.avd", std::process::id()));
    let error = Display::connect(&other).err().expect("nobody serves it");
    assert!(error.contains("is the device running"), "{error}");
}

#[test]
fn shared_frames_arrive_through_the_ring_file_and_follow_size_changes() {
    let rig = Rig::new("ring");
    let mut d = Display::connect(&rig.dir).expect("connect");
    d.request_shared().expect("shared");
    d.send(&Input::Hello { max_width: 720 }).expect("hello");
    let mut frames = Frames::new(d.try_clone().expect("clone"));
    rig.store.posted(1440, 200);
    let (h, rgba) = frames.next_frame().expect("frame");
    assert_eq!((h.width, h.height, h.device_width, h.device_height, h.frame), (720, 100, 1440, 200, 1));
    assert_eq!(rgba, downscale(1440, 200, &pixels(1440, 200, 1), 2).2, "downscaled by 2 into the ring");
    let first = rig.rings();
    assert_eq!(first.len(), 1, "{first:?}");
    for n in 2..=4u64 {
        rig.store.posted(1440, 200);
        let (h, rgba) = frames.next_frame().expect("frame");
        assert_eq!(h.frame, n);
        assert_eq!(rgba, downscale(1440, 200, &pixels(1440, 200, n), 2).2);
    }
    assert_eq!(rig.rings(), first);
    // A larger frame needs a larger ring: the old one, still mapped here, is removed anyway.
    rig.store.posted(700, 1600);
    let (h, rgba) = frames.next_frame().expect("frame");
    assert_eq!((h.width, h.height, h.frame), (700, 1600, 5));
    assert_eq!(rgba, pixels(700, 1600, 5));
    let second = rig.rings();
    assert_eq!(second.len(), 1);
    assert_ne!(second, first);
    assert_eq!(frames.torn, 0);
    // The ring goes when the client does.
    drop((frames, d));
    wait_until("the ring's removal", || rig.rings().is_empty());
}

#[test]
fn a_client_can_have_its_frames_on_the_pipe() {
    let rig = Rig::new("socket");
    let mut d = Display::connect(&rig.dir).expect("connect");
    d.send(&Input::Hello { max_width: 4096 }).expect("hello");
    let mut reader = d.try_clone().expect("clone");
    rig.store.posted(3, 2);
    let (h, rgba) = read_frame(&mut reader).expect("pipe frame");
    assert_eq!((h.width, h.height, h.frame, rgba), (3, 2, 1, pixels(3, 2, 1)));
    assert!(rig.rings().is_empty());
}

#[test]
fn input_lines_reach_the_devices() {
    let (touch, th) = emu_vmm::virtio::input::Input::new(Kind::Touch { width: 720, height: 1280, screen: true }, "touch");
    let (_keyboard, kh) = emu_vmm::virtio::input::Input::new(Kind::Keyboard, "keyboard");
    let (rotary, rh) = emu_vmm::virtio::input::Input::new(Kind::Rotary, "rotary");
    let inputs =
        emu_vmm::Inputs { screen: (720, 1280), touch: Some(th), keyboard: kh, rotary: rh, mouse: None, touchpad: None, stylus: None };
    let rig = Rig::with("input", Some(inputs));
    let mut d = Display::connect(&rig.dir).expect("connect");
    for input in [
        Input::Touch { x: 10.0, y: 20.0, phase: Phase::Down },
        Input::Touch { x: 11.0, y: 21.0, phase: Phase::Move },
        Input::Touch { x: 12.0, y: 22.0, phase: Phase::Up },
        Input::Wheel(2),
    ] {
        d.send(&input).expect("send");
    }
    // Lines are handled in order: once the wheel is in, the touches before it are too.
    let mut wheel = Vec::new();
    wait_until("the wheel", || {
        wheel.extend(rotary.take_queued());
        !wheel.is_empty()
    });
    assert_eq!(wheel, [vec![InputEvent::new(EV_REL, REL_WHEEL, 30), InputEvent::syn()]], "2 clicks, 15 units each");
    assert_eq!(touch.take_queued().len(), 3, "down, move, up");
}
