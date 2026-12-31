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
    /// What the ones after the first run.
    show_again: &'static str,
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
        let (script, list) = if args[0] == "show" {
            (if lock(&self.0.shows.0).is_empty() { self.0.show } else { self.0.show_again }, &self.0.shows)
        } else {
            (STREAM, &self.0.streams)
        };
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

    fn panels(&self) -> Option<((u32, u32), (u32, u32))> {
        Some((duo::OUTER_PX, (duo::INNER_PX.1, duo::INNER_PX.0)))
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
            Ok(folds(&script))
        })
    }

    fn of(waits: Waits, reach: impl FnMut() -> Result<Found, String> + Send + 'static) -> Recording {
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

fn folds(script: &Arc<Script>) -> Found {
    Found::Folds(Ok(Box::new(Fake(script.clone(), false))))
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
fn the_two_screens_are_said_as_soon_as_the_device_is_read() {
    let recording = Recording::start(&Arc::new(Script::default()), QUICK);
    recording.wait("the first row", |rows| rows.len() == 1);
    let said: Vec<_> = recording.readings.said_displays().into_iter().map(|d| (d.name, d.width, d.height)).collect();
    assert_eq!(said, [("outer".to_owned(), 1398, 2034), ("inner".to_owned(), 2853, 2007)]);
    recording.finish();
}

#[test]
fn a_reader_that_hangs_holds_a_stop_up_for_a_second_and_is_warned_of() {
    let script = Arc::new(Script::default());
    let hangs = lock(&script.hangs);
    let recording = Recording::start(&script, QUICK);
    let by = Instant::now() + LONG;
    while !lock(&recording.readings.staged).unread.is_none() {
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
fn a_save_while_the_device_is_read_again_does_not_say_it_never_was() {
    let script = Arc::new(Script { show_again: "exec sleep 600", ..Script::default() });
    let recording = Recording::start(&script, QUICK);
    recording.wait("the first row", |rows| rows.len() == 1);
    lock(&script.streams.0)[0].kill().unwrap();
    let by = Instant::now() + LONG;
    while lock(&script.shows.0).len() < 2 {
        assert!(Instant::now() < by, "`log show` never ran again");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(unknown(&recording.rows()), [false, true]);
    assert_eq!(recording.readings.warnings(true, 0, i64::MAX), ["gap:device_state"]);
}

/// A recording of a device whose lookup fails, then says what `then` does, until it has `times` times.
fn failing_first(times: usize, then: impl Fn() -> Result<Found, String> + Send + 'static) -> Recording {
    let looked = Arc::new(AtomicUsize::new(0));
    let count = looked.clone();
    let recording = Recording::of(QUICK, move || if count.fetch_add(1, Ordering::SeqCst) == 0 { Err("busy".into()) } else { then() });
    let by = Instant::now() + LONG;
    while looked.load(Ordering::SeqCst) < times {
        assert!(Instant::now() < by, "never looked up again");
        std::thread::sleep(Duration::from_millis(5));
    }
    recording
}

#[test]
fn a_failed_lookup_of_a_device_that_does_not_fold_leaves_nothing() {
    assert_eq!(failing_first(2, || Ok(Found::Rigid)).finish(), (vec![], vec![]));
}

#[test]
fn a_device_never_looked_up_is_warned_of_and_has_no_rows() {
    let (rows, warnings) = failing_first(3, || Err("gone".into())).finish();
    assert_eq!(rows, []);
    assert_eq!(warnings, ["error: device state: the device couldn't be looked up: gone"]);
}

#[test]
fn a_failed_lookup_of_a_device_that_folds_is_a_gap_from_the_start() {
    let script = Arc::new(Script::default());
    let recording = failing_first(2, move || Ok(folds(&script)));
    recording.wait("the device", |rows| unknown(rows) == [true, false]);
    let (rows, warnings) = recording.finish();
    assert_eq!(unknown(&rows), [true, false]);
    assert!(rows[1].t >= 20_000_000, "it holds from when it was read: {}", rows[1].t);
    assert_eq!(warnings, ["gap:device_state"]);
}

#[test]
fn a_lookup_that_panics_is_warned_of_and_has_no_rows() {
    let recording = failing_first(2, || panic!("the test's panic"));
    let (rows, warnings) = recording.finish();
    assert_eq!(rows, []);
    assert_eq!(
        warnings,
        ["error: device state: the device couldn't be looked up: busy", "error: device state: its reader failed as it stopped"]
    );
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
        Ok(Found::Rigid)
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

/// A built-in screen: its size once it has a surface, and whether it shows anything.
#[derive(Clone, Copy)]
struct Panel(Option<(u32, u32)>, bool);

impl Glass for Panel {
    fn pixels(&self) -> Option<(u32, u32)> {
        self.0
    }

    fn seed(&self) -> u32 {
        1
    }

    fn lit(&self) -> bool {
        self.1
    }

    fn turn(&self) -> Option<Rotation> {
        Some(Rotation::Deg0)
    }
}

/// Just after a boot the service can take the inner screen for the main one: the outer one has no surface yet.
#[test]
fn screens_taken_the_wrong_way_round_after_a_boot_are_opened_again() {
    let (outer, inner) = (Panel(Some(duo::OUTER_PX), true), Panel(Some(duo::INNER_PX), false));
    let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
    assert!(duo::folds(duo));
    let mut screens = Screens::new(duo.into(), duo::OUTER_PX, (inner, Panel(None, false)));
    screens.settle(|| Ok((inner, Panel(None, false))));
    assert_eq!((screens.look(), screens.panels()), (None, None), "which is which isn't known yet");
    screens.settle(|| Err("busy".into()));
    assert_eq!((screens.look(), screens.panels()), (None, None));
    screens.settle(|| Ok((outer, inner)));
    assert_eq!(screens.panels(), Some((duo::OUTER_PX, (duo::INNER_PX.1, duo::INNER_PX.0))));
    assert!(matches!(screens.look(), Some(Change::Shown(Display::Outer, _))));
    screens.settle(|| panic!("opened again though it is known which is which"));

    // Both have their surfaces by the first look, the wrong way round.
    let mut screens = Screens::new(duo.into(), duo::OUTER_PX, (inner, outer));
    screens.settle(|| Ok((outer, inner)));
    assert_eq!(screens.panels().unwrap().0, duo::OUTER_PX);
    assert!(matches!(screens.look(), Some(Change::Shown(Display::Outer, _))));
}
