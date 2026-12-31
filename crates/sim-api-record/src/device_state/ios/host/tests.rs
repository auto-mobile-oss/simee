//! The iPhone Duo's reader on a device of the tests' own, whose `log` programs are shells.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sim_recording::recording::device_state::Row;

use super::super::super::Stop;
use super::*;

const LONG: Duration = Duration::from_secs(20);
const QUICK: Waits = Waits { rest_read: LONG, retry: Duration::from_millis(20) };
/// A stream that says it runs, and then nothing.
const STREAM: &str = "echo Filtering; exec sleep 600";

/// What the test tells the device to do, and the programs it started.
#[derive(Default)]
struct Script {
    /// What `log show` runs; nothing where empty.
    show: &'static str,
    /// How long reaching it takes.
    slow: Duration,
    panics: AtomicBool,
    /// Reading the lock doesn't come back while the test holds this.
    hangs: Mutex<()>,
    reached: AtomicUsize,
    streams: Children,
    shows: Children,
}

/// The programs one of the device's `log`s ran as.
#[derive(Default)]
struct Children(Mutex<Vec<Child>>);

impl Drop for Children {
    fn drop(&mut self) {
        for child in lock(&self.0).iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Fake(Arc<Script>, bool);

impl Duo for Fake {
    fn log(&self, args: &[String]) -> Result<LogPipe, String> {
        let (script, list) = if args[0] == "show" { (self.0.show, &self.0.shows) } else { (STREAM, &self.0.streams) };
        let mut child = Command::new("/bin/sh").args(["-c", script]).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        let (pid, out) = (i32::try_from(child.id()).unwrap(), child.stdout.take().unwrap());
        lock(&list.0).push(child);
        Ok((pid, Box::new(out)))
    }

    fn look(&mut self) -> Option<Change> {
        assert!(!self.0.panics.load(Ordering::SeqCst), "the test's panic");
        (!std::mem::replace(&mut self.1, true)).then_some(Change::Shown(Display::Inner, Some(0)))
    }

    fn screen(&self) -> Option<Screen> {
        drop(lock(&self.0.hangs));
        Some(Screen::On)
    }

    fn folding(&mut self, _: bool) {}

    fn holding(&self) -> bool {
        false
    }

    fn springboard(&self) -> (Option<(i32, u64)>, AtRest) {
        (Some((1, 60)), AtRest { kept: None, lit: Some(180.0) })
    }
}

/// A recording of the device, by the parts a take and a ring call.
struct Recording {
    readings: Readings,
    stop: Stop,
}

impl Recording {
    fn start(script: &Arc<Script>, waits: Waits) -> Recording {
        let script = script.clone();
        Self::of(waits, move || {
            std::thread::sleep(script.slow);
            script.reached.fetch_add(1, Ordering::SeqCst);
            Ok(Some(Box::new(Fake(script.clone(), false))))
        })
    }

    fn of(waits: Waits, reach: impl FnMut() -> Result<Option<Box<dyn Duo>>, String> + Send + 'static) -> Recording {
        let readings = Readings::new(mono_ns());
        let source = start(readings.clone(), Box::new(reach), waits).unwrap();
        Recording { readings, stop: Stop(Some(source.stop)) }
    }

    /// The rows so far, as a save has them.
    fn rows(&self) -> Vec<Row> {
        lock(&self.readings.staged).rows.clone().finish(i64::MAX)
    }

    fn wait(&self, what: &str, done: impl Fn(&[Row]) -> bool) {
        let by = Instant::now() + LONG;
        while !done(&self.rows()) {
            assert!(Instant::now() < by, "never: {what}: {:?}", self.rows());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ends it as a take does, its end fixed before the source is stopped: the rows and the warnings.
    fn finish(mut self) -> (Vec<Row>, Vec<String>) {
        let end = self.readings.t(mono_ns());
        let stopped = self.stop.run();
        let rows = self.readings.close(end);
        let gap = rows.iter().any(|r| r.state.unknown);
        let mut warnings = self.readings.warnings(gap, 0, end);
        warnings.extend(stopped);
        (rows, warnings)
    }
}

fn unknown(rows: &[Row]) -> Vec<bool> {
    rows.iter().map(|r| r.state.unknown).collect()
}

#[test]
fn a_reader_that_panics_leaves_a_gap_from_then_on_and_a_warning() {
    let script = Arc::new(Script::default());
    let recording = Recording::start(&script, QUICK);
    recording.wait("the first row", |rows| rows.len() == 1);
    script.panics.store(true, Ordering::SeqCst);
    recording.wait("the gap", |rows| unknown(rows) == [false, true]);
    let (rows, warnings) = recording.finish();
    assert_eq!(unknown(&rows), [false, true]);
    assert_eq!(warnings, ["gap:device_state", "error: device state: its reader failed as it stopped"]);
}

#[test]
fn a_reader_that_hangs_holds_a_stop_up_for_a_second_and_is_warned_of() {
    let script = Arc::new(Script::default());
    let hangs = lock(&script.hangs);
    let recording = Recording::start(&script, QUICK);
    let by = Instant::now() + LONG;
    while !lock(&recording.readings.staged).expected {
        assert!(Instant::now() < by, "never reached");
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = Instant::now();
    let (rows, warnings) = recording.finish();
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    assert_eq!(rows, []);
    assert_eq!(
        warnings,
        ["error: device state: the recording ended before it was read", "error: device state: its reader didn't stop within 1000 ms"]
    );
    drop(hangs);
}

#[test]
fn a_log_that_ends_is_a_gap_until_the_device_is_reached_again() {
    let script = Arc::new(Script::default());
    let recording = Recording::start(&script, QUICK);
    recording.wait("the first row", |rows| rows.len() == 1);
    lock(&script.streams.0)[0].kill().unwrap();
    recording.wait("the device again", |rows| unknown(rows) == [false, true, false]);
    assert_eq!(script.reached.load(Ordering::SeqCst), 2);
    let (rows, warnings) = recording.finish();
    assert_eq!(unknown(&rows), [false, true, false]);
    assert_eq!(warnings, ["gap:device_state"]);
    // Both streams are over.
    for child in lock(&script.streams.0).iter_mut() {
        child.wait().unwrap();
    }
}

#[test]
fn a_log_show_that_hangs_gives_way_to_the_lit_screen_and_a_save_before_that_warns() {
    let script = Arc::new(Script { show: "exec sleep 600", ..Script::default() });
    let recording = Recording::start(&script, Waits { rest_read: Duration::from_millis(1500), ..QUICK });
    let by = Instant::now() + LONG;
    while lock(&script.shows.0).is_empty() {
        assert!(Instant::now() < by, "`log show` never ran");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(recording.rows(), []);
    assert_eq!(recording.readings.warnings(false, 0, i64::MAX), ["error: device state: the recording ended before it was read"]);
    recording.wait("the lit screen's angle", |rows| rows.len() == 1);
    let (rows, warnings) = recording.finish();
    let state = &rows[0].state;
    assert_eq!((state.angle, state.src.angle.as_deref(), state.screen), (Some(180.0), Some("lit"), Some(Screen::On)));
    assert_eq!(warnings, [] as [&str; 0]);
}

#[test]
fn a_take_that_ends_before_the_device_is_reached_has_its_state() {
    let script = Arc::new(Script { slow: Duration::from_millis(200), ..Script::default() });
    let recording = Recording::start(&script, QUICK);
    let (rows, warnings) = recording.finish();
    assert_eq!(rows.iter().map(|r| r.state.display).collect::<Vec<_>>(), [Some(Display::Inner)]);
    assert_eq!(warnings, [] as [&str; 0]);
}

#[test]
fn starting_returns_at_once_and_a_device_that_does_not_fold_says_nothing() {
    let (go, wait) = channel::<()>();
    let asked = Instant::now();
    let recording = Recording::of(QUICK, move || {
        let _ = wait.recv_timeout(LONG);
        Ok(None)
    });
    assert!(asked.elapsed() < LONG / 2, "it waited for the device");
    go.send(()).unwrap();
    assert_eq!(recording.finish(), (vec![], vec![]));
}

#[test]
fn a_log_ends_when_simee_is_gone_and_only_then() {
    let sleeper = || Command::new("/bin/sleep").arg("20").spawn().unwrap();
    let pid = |child: &Child| i32::try_from(child.id()).unwrap();
    let mut log = sleeper();
    let mut guard = Guard::start(pid(&log)).unwrap();
    // What the kernel does with a killed process's pipes.
    drop(guard.0.stdin.take());
    guard.0.wait().unwrap();
    let ended = log.wait().unwrap();
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&ended), Some(15));

    let mut log = sleeper();
    drop(Guard::start(pid(&log)).unwrap());
    assert_eq!(log.try_wait().unwrap(), None, "a log simee let go of isn't signaled");
    log.kill().unwrap();
    log.wait().unwrap();
}
