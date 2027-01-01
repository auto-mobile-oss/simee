//! The screen and the input of a device in a container (#210), for `display_server`. The guest has no GPU
//! or input devices of emu's, so a program of simee's (`crates/emu-container/native/SimeeScreen.java`) runs in it
//! through adb: while a client takes frames it copies each one into a file the container shares with
//! this process, and it injects the touches and keys that clients send. A frame is read out of the file only when a
//! client is about to get it, as a renderer's is.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result};
use emu_container::launch::{Display, SCREEN, SCREEN_PROGRAM};
use emu_proto::grpc::controller::{Failure, KeyEventType, KeyboardEvent, TouchEvent};
use emu_proto::grpc::status;
use emu_vmm::display::{DisplaySink, FrameStore};
use sim_core::gesture::Phase;

use crate::display_server::Controls;
use crate::{grpc, grpc_machine};

/// Where it is in the guest.
const GUEST_DEX: &str = "/data/local/tmp/simee-screen.dex";
/// The keycode of the left shift key.
const SHIFT: u16 = 42;
/// The file's frame slots (the program's `SLOTS`).
const SLOTS: u64 = 3;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A frame the guest announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    number: u64,
    slot: u64,
    width: u32,
    height: u32,
}

/// One line of the program's.
#[derive(Debug, PartialEq, Eq)]
enum Said<'a> {
    Ready,
    Frame(Frame),
    Note(&'a str),
    /// What became of a request ([`Screen::ask`]).
    Answer(&'a str),
}

/// Reads a line. The guest writes it, so a frame that doesn't fit its slot is none.
fn said(line: &str, slot_bytes: u64) -> Option<Said<'_>> {
    let line = line.trim();
    if line == "ready" {
        return Some(Said::Ready);
    }
    if let Some(note) = line.strip_prefix("note ") {
        return Some(Said::Note(note));
    }
    if let Some(answer) = line.strip_prefix("answer ") {
        return Some(Said::Answer(answer));
    }
    let mut n = line.strip_prefix("frame ")?.split(' ').map(str::parse::<u64>);
    let mut next = || n.next()?.ok();
    let (number, slot, width, height) = (next()?, next()?, next()?, next()?);
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let fits = number > 0 && slot < SLOTS && width > 0 && height > 0 && u64::from(width) * u64::from(height) <= slot_bytes / 4;
    fits.then_some(Said::Frame(Frame { number, slot, width, height }))
}

/// What the readback and the program's lines share.
struct Shared {
    file: File,
    slot_bytes: u64,
    /// The newest frame, and none before the first since someone started watching.
    latest: Mutex<Option<Frame>>,
}

impl Shared {
    /// Copies the newest frame into `into`, if it is `width` x `height` and the guest doesn't write over it meanwhile.
    fn read(&self, width: u32, height: u32, into: &mut [u8]) -> bool {
        // A frame written over is two behind the newest, so a second try is rare and a third rarer.
        (0..4).any(|_| {
            let Some(f) = *lock(&self.latest) else { return false };
            let held = || self.holds(f.slot) == Some(f.number);
            (f.width, f.height) == (width, height)
                && into.len() as u64 <= self.slot_bytes
                && held()
                && self.file.read_exact_at(into, f.slot * self.slot_bytes).is_ok()
                && held()
        })
    }

    /// The frame a slot holds: 0 while it is written.
    fn holds(&self, slot: u64) -> Option<u64> {
        let mut n = [0; 8];
        self.file.read_exact_at(&mut n, self.slot_bytes * SLOTS + slot * 8).ok()?;
        Some(u64::from_le_bytes(n))
    }
}

/// The program's stdin while it runs, and what clients want of it.
#[derive(Default)]
struct Guest {
    stdin: Option<ChildStdin>,
    /// Where the answer to a request goes.
    asking: Option<mpsc::Sender<String>>,
    watchers: usize,
    /// Where the fingers of a gesture are: a lift is at the last place, which its own line doesn't say.
    fingers: Vec<(i32, i32)>,
}

impl Guest {
    fn say(&mut self, line: &str) {
        // A program that is gone is started again, and `run` clears its stdin.
        if let Some(stdin) = &mut self.stdin {
            let _ = stdin.write_all(line.as_bytes()).and_then(|()| stdin.write_all(b"\n"));
        }
    }

    fn fingers(&mut self, at: &[(i32, i32)], phase: Phase) {
        let word = match phase {
            Phase::Down => "down",
            Phase::Move => "move",
            Phase::Up => "up",
        };
        if phase != Phase::Up {
            self.fingers = at.to_vec();
        }
        let points: String = self.fingers.iter().map(|(x, y)| format!(" {x} {y}")).collect();
        if !points.is_empty() {
            self.say(&format!("touch {word}{points}"));
        }
        if phase == Phase::Up {
            self.fingers.clear();
        }
    }
}

pub struct Screen {
    path: PathBuf,
    frames: Arc<FrameStore>,
    shared: Arc<Shared>,
    guest: Mutex<Guest>,
}

impl Screen {
    /// The file for `display`'s frames, in the AVD's state directory, empty and as large as it gets.
    pub fn create(state: &Path, display: Display) -> Result<Screen> {
        let path = state.join("screen");
        let _ = std::fs::remove_file(&path);
        let what = || format!("making the screen's file {}", path.display());
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path).with_context(what)?;
        // The guest's users aren't this one, and the directory lets no other user of the host in.
        file.set_permissions(std::fs::Permissions::from_mode(0o666)).with_context(what)?;
        let slot_bytes = u64::from(display.width) * u64::from(display.height) * 4;
        file.set_len(slot_bytes * SLOTS + SLOTS * 8).with_context(what)?;
        let shared = Arc::new(Shared { file, slot_bytes, latest: Mutex::default() });
        let frames = Arc::new(FrameStore::default());
        frames.set_vsync_hz(f64::from(display.fps.unwrap_or(60)));
        let from = shared.clone();
        frames.set_readback(Box::new(move |width, height, into| from.read(width, height, into)));
        Ok(Screen { path, frames, shared, guest: Mutex::default() })
    }

    pub fn file(&self) -> &Path {
        &self.path
    }

    pub fn frames(&self) -> Arc<FrameStore> {
        self.frames.clone()
    }

    /// Runs the program in the booted guest until `stop`, and again when it ends (the framework restarted).
    pub fn run(&self, adb: &Path, serial: &str, stop: &AtomicBool) {
        let mut told = String::new();
        while !stop.load(Ordering::SeqCst) {
            if let Err(e) = self.run_once(adb, serial) {
                let e = format!("{e:#}");
                if e != told && !stop.load(Ordering::SeqCst) {
                    eprintln!("emu: display: {e}");
                    told = e;
                }
            }
            {
                let mut guest = lock(&self.guest);
                (guest.stdin, guest.asking) = (None, None);
            }
            *lock(&self.shared.latest) = None;
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn run_once(&self, adb: &Path, serial: &str) -> Result<()> {
        let dex = self.path.with_extension("dex");
        std::fs::write(&dex, SCREEN_PROGRAM).with_context(|| format!("writing {}", dex.display()))?;
        let from = dex.display().to_string();
        crate::authorize::run(adb, &["-s", serial, "push", &from, GUEST_DEX], Duration::from_secs(20)).map_err(anyhow::Error::msg)?;
        let program = format!("CLASSPATH={GUEST_DEX} exec app_process /system/bin SimeeScreen {SCREEN} {}", self.shared.slot_bytes);
        let mut child = Command::new(adb)
            .args(["-s", serial, "shell", "-T", &program])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting adb")?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take().context("adb has no stdout")?);
        {
            let mut guest = lock(&self.guest);
            guest.stdin = stdin;
            if guest.watchers > 0 {
                guest.say("watch");
            }
        }
        let mut last = String::new();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            match said(&line, self.shared.slot_bytes) {
                Some(Said::Frame(frame)) => self.arrived(frame),
                Some(Said::Ready) => {}
                Some(Said::Answer(answer)) => {
                    if let Some(asking) = lock(&self.guest).asking.take() {
                        let _ = asking.send(answer.to_owned());
                    }
                }
                Some(Said::Note(note)) => eprintln!("emu: display: {note}"),
                None => last = line,
            }
        }
        let status = child.wait().context("waiting for adb")?;
        anyhow::bail!("the guest's screen program ended ({status}){}{last}", if last.is_empty() { "" } else { ": " })
    }

    fn arrived(&self, frame: Frame) {
        // One that was on its way when the last client left isn't the screen the next one should start with.
        if lock(&self.guest).watchers > 0 {
            *lock(&self.shared.latest) = Some(frame);
            self.frames.posted(frame.width, frame.height);
        }
    }
}

/// Why nothing takes a command yet.
const STARTING: &str = "the device isn't ready: Android is still starting";

/// The guest program's line for the console's `geo` command.
fn geo_line(words: &[&str]) -> Result<String, String> {
    if words == ["clear"] {
        return Ok("geo clear".into());
    }
    let fix = crate::console::geo_fix(words)?;
    let meters_per_second = fix.speed_knots * 1852.0 / 3600.0;
    Ok(format!("geo {} {} {} {meters_per_second}", fix.longitude, fix.latitude, fix.altitude))
}

/// The guest program's lines for the console's `event` command, as a machine's console reads it.
fn event_lines(words: &[&str]) -> Result<Vec<String>, String> {
    use sim_core::hid::{keystroke, linux_keycode};
    match words {
        ["send", events @ ..] => events
            .iter()
            .map(|spec| {
                let parts: Vec<&str> = spec.split(':').collect();
                let [kind, code, value] = parts.as_slice() else { return Err(format!("bad event '{spec}'")) };
                let value: i32 = value.parse().map_err(|_| format!("bad value '{value}'"))?;
                match (*kind, *code) {
                    ("EV_KEY" | "1", name) => {
                        let key = sim_core::goldfish::keycode(name).ok_or_else(|| format!("unknown key '{name}'"))?;
                        Ok(match value {
                            0 => Some(format!("keyup {key}")),
                            1 => Some(format!("keydown {key}")),
                            // The guest's own repeats.
                            _ => None,
                        })
                    }
                    ("EV_REL" | "2", "REL_WHEEL" | "8") => Ok(Some(format!("wheel {value}"))),
                    ("EV_SYN" | "0", _) => Ok(None),
                    _ => Err(format!("a device in a container has keys and a wheel, not '{spec}'")),
                }
            })
            .filter_map(Result::transpose)
            .collect(),
        ["text", text @ ..] => {
            let strokes = text.join(" ");
            let keys = strokes.chars().filter_map(|ch| keystroke(ch).and_then(|k| Some((k.shift, linux_keycode(k.usage)?))));
            Ok(keys
                .flat_map(|(shift, code)| {
                    let held = |word: &str| shift.then(|| format!("{word} {SHIFT}"));
                    [held("keydown"), Some(format!("key {code}")), held("keyup")]
                })
                .flatten()
                .collect())
        }
        _ => Err("usage: event send <type>:<code>:<value> ... | event text <string>".into()),
    }
}

impl Screen {
    /// The console's `event` command. No false OK: before Android has booted nothing takes its keys.
    pub fn event(&self, words: &[&str]) -> Result<(), String> {
        self.say(&event_lines(words)?)
    }

    fn say(&self, lines: &[String]) -> Result<(), String> {
        let mut guest = lock(&self.guest);
        if guest.stdin.is_none() {
            return Err(STARTING.into());
        }
        lines.iter().for_each(|line| guest.say(line));
        Ok(())
    }

    /// The console's `geo` command.
    pub fn geo(&self, words: &[&str]) -> Result<(), String> {
        self.ask(&geo_line(words)?)
    }

    /// A line the guest answers, and why it couldn't when it couldn't. One at a time.
    fn ask(&self, line: &str) -> Result<(), String> {
        const LIMIT: Duration = Duration::from_secs(5);
        static ONE: Mutex<()> = Mutex::new(());
        let _one = lock(&ONE);
        let (tx, rx) = mpsc::channel();
        {
            let mut guest = lock(&self.guest);
            if guest.stdin.is_none() {
                return Err(STARTING.into());
            }
            guest.asking = Some(tx);
            guest.say(line);
        }
        let answer = rx.recv_timeout(LIMIT);
        lock(&self.guest).asking = None;
        match answer.as_deref() {
            Ok("ok") => Ok(()),
            Ok(why) => Err(why.into()),
            Err(_) => Err("the device didn't answer".into()),
        }
    }
}

/// The screen and the input for gRPC's unary methods.
pub struct Remote {
    screen: Arc<Screen>,
    /// The fingers down, by the identifier the client gave them.
    down: Mutex<BTreeMap<i32, (i32, i32)>>,
}

impl Remote {
    pub fn new(screen: Arc<Screen>) -> Remote {
        Remote { screen, down: Mutex::default() }
    }
}

/// The guest program's lines for one key event.
fn key_lines(event: &KeyboardEvent) -> Result<Vec<String>, Failure> {
    let word = match event.event_type {
        KeyEventType::KeyDown => "keydown",
        KeyEventType::KeyUp => "keyup",
        KeyEventType::KeyPress => "key",
        KeyEventType::Other(v) => return Err(Failure::new(status::INVALID_ARGUMENT, format!("unknown key event type {v}"))),
    };
    let lines = grpc_machine::keystrokes(event)?.into_iter().flat_map(|(code, shift)| {
        let held = |word: &str| shift.then(|| format!("{word} {SHIFT}"));
        [held("keydown"), Some(format!("{word} {code}")), held("keyup")]
    });
    Ok(lines.flatten().collect())
}

impl grpc::Input for Remote {
    fn touch(&self, event: &TouchEvent) -> Result<(), Failure> {
        // Nothing to send, but an answer when nothing takes it.
        self.screen.say(&[]).map_err(|why| Failure::new(status::UNAVAILABLE, why))?;
        let screen = &self.screen;
        grpc_machine::fingers(&mut lock(&self.down), event, |x, y, on| screen.touch(x, y, on), |at, phase| screen.touches(at, phase));
        Ok(())
    }

    fn key(&self, event: &KeyboardEvent) -> Result<(), Failure> {
        self.screen.say(&key_lines(event)?).map_err(|why| Failure::new(status::UNAVAILABLE, why))
    }
}

impl grpc::Frames for Remote {
    /// Watches for as long as a frame takes to come: with nobody watching, the guest sends none.
    fn latest(&self) -> Option<grpc::RawFrame> {
        const LIMIT: Duration = Duration::from_secs(3);
        self.screen.watching(true);
        let until = std::time::Instant::now() + LIMIT;
        let frame = loop {
            let frame = self.screen.frames.latest_upright(|c| grpc::RawFrame { width: c.width, height: c.height, rgba: c.rgba.clone() });
            if frame.is_some() || std::time::Instant::now() >= until {
                break frame;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        self.screen.watching(false);
        frame
    }
}

impl Controls for Screen {
    fn touch(&self, x: i32, y: i32, down: bool) {
        let mut guest = lock(&self.guest);
        let phase = match (down, guest.fingers.is_empty()) {
            (true, true) => Phase::Down,
            (true, false) => Phase::Move,
            (false, _) => Phase::Up,
        };
        guest.fingers(&[(x, y)], phase);
    }

    fn touches(&self, at: &[(i32, i32)], phase: Phase) {
        lock(&self.guest).fingers(at, phase);
    }

    fn key(&self, code: u16) {
        lock(&self.guest).say(&format!("key {code}"));
    }

    fn wheel(&self, clicks: i32) {
        lock(&self.guest).say(&format!("wheel {clicks}"));
    }

    fn watching(&self, on: bool) {
        let mut guest = lock(&self.guest);
        let before = guest.watchers;
        guest.watchers = if on { before + 1 } else { before.saturating_sub(1) };
        match (before, guest.watchers) {
            (0, 1) => guest.say("watch"),
            (1, 0) => {
                guest.say("unwatch");
                *lock(&self.shared.latest) = None;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_goes_to_the_guest_in_its_units() {
        assert_eq!(geo_line(&["fix", "-122.084", "37.422"]), Ok("geo -122.084 37.422 0 0".into()));
        assert_eq!(geo_line(&["fix", "1", "2", "30", "8", "3600"]), Ok("geo 1 2 30 1852".into()));
        assert_eq!(geo_line(&["clear"]), Ok("geo clear".into()));
        assert!(geo_line(&["fix", "200", "2"]).expect_err("no such place").contains("longitude"));
        assert_eq!(said("answer it said no", 64), Some(Said::Answer("it said no")));
    }

    #[test]
    fn the_consoles_events_are_the_guests_keys() {
        let lines = |text: &str| event_lines(&text.split(' ').collect::<Vec<_>>());
        assert_eq!(
            lines("send EV_KEY:KEY_HOME:1 EV_SYN:0:0 EV_KEY:102:0 EV_REL:REL_WHEEL:-1"),
            Ok(["keydown 102", "keyup 102", "wheel -1"].map(String::from).to_vec())
        );
        assert_eq!(lines("text aB"), Ok(["key 30", "keydown 42", "key 48", "keyup 42"].map(String::from).to_vec()));
        for (bad, why) in [
            ("send EV_KEY:KEY_NOPE:1", "unknown key"),
            ("send EV_KEY:1", "bad event"),
            ("send EV_KEY:1:x", "bad value"),
            ("send EV_ABS:0:5", "not 'EV_ABS"),
            ("codes", "usage"),
        ] {
            assert!(lines(bad).expect_err(bad).contains(why), "{bad}");
        }
    }

    #[test]
    fn grpc_reaches_the_program_and_says_when_there_is_none() {
        use crate::grpc::{Frames as _, Input as _};
        let key = |text: &str, event_type| KeyboardEvent { text: text.into(), event_type, ..Default::default() };
        assert_eq!(
            key_lines(&key("aB", KeyEventType::KeyPress)).ok(),
            Some(["key 30", "keydown 42", "key 48", "keyup 42"].map(String::from).to_vec())
        );
        assert_eq!(key_lines(&key("a", KeyEventType::KeyDown)).ok(), Some(vec!["keydown 30".into()]));
        let screen = Arc::new(screen("remote"));
        let remote = Remote::new(screen.clone());
        assert_eq!(remote.key(&key("a", KeyEventType::KeyPress)).expect_err("no program").code, status::UNAVAILABLE);
        assert_eq!(remote.touch(&TouchEvent::default()).expect_err("no program").code, status::UNAVAILABLE);
        let guest = std::thread::spawn({
            let screen = screen.clone();
            move || {
                while lock(&screen.guest).watchers == 0 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                draw(&screen, 1, 4, 2, 10);
            }
        });
        let frame = remote.latest().expect("a frame");
        assert_eq!((frame.width, frame.height, frame.rgba[0]), (4, 2, 10));
        guest.join().expect("drawn");
        assert_eq!(lock(&screen.guest).watchers, 0);
    }

    const DISPLAY: Display = Display { width: 4, height: 2, dpi: 160, fps: Some(60) };

    fn screen(name: &str) -> Screen {
        let dir = std::env::temp_dir().join(format!("emu-container-screen-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Screen::create(&dir, DISPLAY).expect("create")
    }

    /// What the guest's program does for one frame.
    fn draw(s: &Screen, number: u64, width: u32, height: u32, color: u8) {
        let (slot, bytes) = (number % SLOTS, s.shared.slot_bytes);
        s.shared.file.write_all_at(&vec![color; (width * height * 4) as usize], slot * bytes).expect("pixels");
        s.shared.file.write_all_at(&number.to_le_bytes(), bytes * SLOTS + slot * 8).expect("number");
        s.arrived(Frame { number, slot, width, height });
    }

    #[test]
    fn a_line_of_the_guests_is_read_only_when_its_frame_fits() {
        let slot = 4 * 2 * 4;
        assert_eq!(said("ready\r", slot), Some(Said::Ready));
        assert_eq!(said("note mirror: no", slot), Some(Said::Note("mirror: no")));
        assert_eq!(said("frame 7 1 2 4", slot), Some(Said::Frame(Frame { number: 7, slot: 1, width: 2, height: 4 })));
        for bad in [
            "frame 7 3 2 4",
            "frame 7 1 5 2",
            "frame 7 1 4294967295 4294967295",
            "frame 0 0 4 2",
            "frame 1 1 0 2",
            "frame 7 1 2",
            "frame -1 0 1 1",
            "x",
            "",
        ] {
            assert_eq!(said(bad, slot), None, "{bad}");
        }
    }

    #[test]
    fn frames_are_read_whole_turned_and_only_while_someone_watches() {
        let s = screen("frames");
        let color = || s.frames.latest(|c| (c.width, c.height, c.rgba[0]));
        draw(&s, 1, 4, 2, 10);
        assert_eq!(color(), None, "nobody watches");
        s.watching(true);
        draw(&s, 2, 4, 2, 20);
        assert_eq!(color(), Some((4, 2, 20)));
        draw(&s, 3, 2, 4, 30);
        assert_eq!(color(), Some((2, 4, 30)), "the device was turned");
        // The guest is writing over the frame it announced last.
        s.arrived(Frame { number: 4, slot: 1, width: 4, height: 2 });
        assert_eq!(color(), None, "never half a frame");
        draw(&s, 5, 4, 2, 50);
        assert_eq!(color(), Some((4, 2, 50)));
        s.watching(false);
        s.watching(true);
        s.frames.posted(4, 2);
        assert_eq!(color(), None, "the screen of before isn't the screen of now");
        // A guest may cut the file short: no frame, and no fault.
        draw(&s, 6, 4, 2, 60);
        s.shared.file.set_len(3).expect("cut");
        assert_eq!(color(), None);
    }

    #[test]
    fn clients_gestures_become_the_programs_lines() {
        let s = screen("lines");
        let out = s.path.with_extension("lines");
        // `cat` stands in for the program.
        let mut cat =
            Command::new("sh").args(["-c", "cat >\"$0\"", &out.display().to_string()]).stdin(Stdio::piped()).spawn().expect("cat");
        lock(&s.guest).stdin = cat.stdin.take();
        s.watching(true);
        s.watching(true);
        s.touch(1, 2, true);
        s.touch(3, 1, true);
        s.touch(9, 9, false);
        s.touches(&[(0, 0), (3, 1)], Phase::Down);
        s.touches(&[(1, 0), (2, 1)], Phase::Move);
        s.touches(&[(0, 0), (0, 0)], Phase::Up);
        s.touches(&[(0, 0)], Phase::Up);
        s.key(102);
        s.wheel(-2);
        s.watching(false);
        s.watching(false);
        lock(&s.guest).stdin = None;
        cat.wait().expect("cat ends");
        let want = "watch\ntouch down 1 2\ntouch move 3 1\ntouch up 3 1\ntouch down 0 0 3 1\ntouch move 1 0 2 1\ntouch up 1 0 2 1\nkey 102\nwheel -2\nunwatch\n";
        assert_eq!(std::fs::read_to_string(&out).expect("lines"), want);
    }

    #[test]
    fn the_program_is_its_sources() {
        let native = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/emu-container/native");
        let read = |name: &str| std::fs::read(native.join(name)).expect(name);
        let sums = String::from_utf8(read("SimeeScreen.sha256")).expect("text");
        assert_eq!(read("SimeeScreen.dex"), SCREEN_PROGRAM);
        for (line, name) in sums.lines().zip(["SimeeScreen.java", "SimeeScreen.dex"]) {
            let (sum, file) = line.split_once("  ").expect("a sum and a name");
            assert_eq!(
                (sum, file),
                (sim_core::desktop_fetch::sha256_hex(read(name).as_slice()).expect("sum").as_str(), name),
                "run crates/sim-android/native/build.sh"
            );
        }
    }
}
