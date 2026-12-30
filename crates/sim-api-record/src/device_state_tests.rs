//! The device-state tap (#6295) with a scripted source, through a take and a ring on fake media.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_encode::hub::Hubs;
use sim_recording::playback::read_device_states;
use sim_recording::recording::{Manifest, State as RecordingState};

use super::super::tests::CountingMedia;
use super::*;

const MS: u64 = 1_000_000;

/// `device_state.jsonl` of the fold fixtures (`fold-duo`), as it is there.
const DUO: &str = r#"{"t":0,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":1000000000,"angle":0.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":1063333333,"angle":5.7,"display":"outer","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"closed+toOpen"}
{"t":1947777777,"angle":85.3,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"partiallyOpen+toOpen"}
{"t":3000000000,"angle":180.0,"display":"inner","posture":"open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"openFlat"}
{"t":4000000000,"angle":180.0,"display":"inner","moving":true,"posture":"open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"openFlat"}
{"t":4148888888,"angle":166.6,"display":"inner","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"partiallyOpen+toClosed"}
{"t":5063333333,"angle":84.3,"display":"outer","moving":true,"posture":"half_open","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"closed+toClosed"}
{"t":5975555555,"angle":2.2,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
{"t":6000000000,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"pose_log","display":"lit"},"state":"fullyClosed"}
"#;

fn pixel(_: &Value, _: bool) -> Result<Target, String> {
    let (udid, name) = ("pixel".to_owned(), "pixel".to_owned());
    Ok(Target { platform: Platform::Android, udid, name, state: DeviceState::Booted, avd_dir: None, screen: Some((96, 160)), set: None })
}

struct Rig {
    rec: Arc<Recorders>,
    root: sim_core::scratch::Scratch,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.rec.stop_all();
    }
}

impl Rig {
    fn new() -> Rig {
        let root = sim_core::scratch::Scratch::new("simee-record-device-state");
        let rec = Recorders::new(
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(pixel),
        );
        Rig { rec, root }
    }

    /// Gives every recording the scripted source; what it was started with last.
    fn script(&self) -> Arc<Mutex<Option<Script>>> {
        let last = Arc::new(Mutex::new(None));
        let slot = last.clone();
        self.sources(move |_, into| {
            let (script, source) = Script::start(into);
            *lock(&slot) = Some(script);
            Ok(Some(source))
        });
        last
    }

    fn sources(&self, sources: impl Fn(&Target, Readings) -> Result<Option<Source>, String> + Send + Sync + 'static) {
        *self.rec.device_state_sources.write().unwrap() = Arc::new(sources);
    }

    fn call(&self, method: &str, p: Value) -> Value {
        self.rec.call(method, &p, &mut pixel).unwrap()
    }

    fn start(&self) -> String {
        self.call("record_start", json!({"device": "pixel"}))["id"].as_str().unwrap().to_owned()
    }

    fn stop(&self, id: &str) -> Manifest {
        self.call("record_stop", json!({"id": id}));
        self.manifest(id)
    }

    fn manifest(&self, id: &str) -> Manifest {
        serde_json::from_value(self.call("recording", json!({"id": id}))).unwrap()
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.join("recordings").join("pixel").join(id)
    }
}

enum Step {
    /// A state at a time on the recording clock.
    At(i64, State),
    Dies(i64),
}

/// A source whose thread pushes what the test tells it.
struct Script {
    say: Sender<Step>,
    readings: Readings,
    ended: Arc<AtomicBool>,
}

impl Script {
    fn start(into: Readings) -> (Script, Source) {
        let (say, said) = channel();
        let (readings, ended) = (into.clone(), Arc::new(AtomicBool::new(false)));
        let (stop, stopped) = channel::<()>();
        let flag = ended.clone();
        let thread = std::thread::spawn(move || {
            let mono = |t: i64| u64::try_from(i128::from(into.origin_mono_ns) + i128::from(t)).unwrap();
            // What was said before the stop is pushed before the end.
            loop {
                let stopping = stopped.try_recv().is_ok();
                for step in said.try_iter() {
                    match step {
                        Step::At(t, state) => into.push(mono(t), state),
                        Step::Dies(t) => into.gap(mono(t)),
                    }
                }
                if stopping {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            flag.store(true, Ordering::SeqCst);
        });
        let stop = Box::new(move || {
            stop.send(()).unwrap();
            thread.join().unwrap();
        });
        (Script { say, readings, ended }, Source { name: "pose_log".into(), stop })
    }

    fn at(&self, t: i64, state: State) {
        self.say.send(Step::At(t, state)).unwrap();
    }
}

fn hinge(angle: f64, moving: bool) -> State {
    State { angle: Some(angle), moving, ..State::default() }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_take_writes_what_its_source_reads_as_the_fixtures_have_it_and_leaves_no_thread() {
    let rig = Rig::new();
    let script = rig.script();
    let id = rig.start();
    let script = lock(&script).take().unwrap();
    for row in DeviceStates::parse(DUO.as_bytes()).rows() {
        script.at(row.t, row.state.clone());
    }
    let m = rig.stop(&id);
    assert!(script.ended.load(Ordering::SeqCst), "the stop waited for the source's thread");
    assert_eq!(std::fs::read_to_string(rig.dir(&id).join(FILE)).unwrap(), DUO);
    let track = m.tracks.device_state.clone().unwrap();
    assert_eq!((track.file.as_str(), track.count, track.source.as_str()), ("device_state.jsonl", 10, "pose_log"));
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    let states = read_device_states(&rig.dir(&id), &m.tracks).unwrap().unwrap();
    assert!((states.at(1_500_000_000).unwrap().state.angle.unwrap() - 45.0).abs() < 0.1);
    // A reading after the end isn't the recording's.
    script.readings.push(u64::MAX, hinge(1.0, false));
    assert_eq!(rig.manifest(&id).tracks.device_state.unwrap().count, 10);
}

#[test]
fn a_running_take_names_the_track_and_one_cut_off_in_a_row_still_opens() {
    let rig = Rig::new();
    let script = rig.script();
    let id = rig.start();
    lock(&script).as_ref().unwrap().at(0, hinge(0.0, true));
    lock(&script).as_ref().unwrap().at(1, hinge(1.0, false));
    wait_until("the track in the manifest", || rig.manifest(&id).tracks.device_state.is_some());
    rig.stop(&id);
    // As a killed recorder leaves it: still `recording`, its last row half written.
    let file = rig.dir(&id).join(FILE);
    let whole = std::fs::read(&file).unwrap();
    std::fs::write(&file, &whole[..whole.len() - 8]).unwrap();
    rig.rec.store.update("pixel", &id, |m| m.state = RecordingState::Recording).unwrap();
    let (dir, m) = rig.rec.open(&id).unwrap();
    assert_eq!(m.state, RecordingState::Partial);
    let states = read_device_states(&dir, &m.tracks).unwrap().unwrap();
    assert_eq!(states.rows().iter().map(|r| r.t).collect::<Vec<_>>(), [0]);
}

#[test]
fn a_source_that_dies_holds_the_hinge_and_is_a_warning() {
    let rig = Rig::new();
    let script = rig.script();
    let id = rig.start();
    {
        let script = lock(&script);
        let script = script.as_ref().unwrap();
        script.at(0, hinge(0.0, true));
        script.at(100 * MS as i64, hinge(30.0, true));
        script.say.send(Step::Dies(150 * MS as i64)).unwrap();
    }
    let m = rig.stop(&id);
    assert_eq!(m.warnings, ["gap:device_state"]);
    let states = read_device_states(&rig.dir(&id), &m.tracks).unwrap().unwrap();
    assert!(!states.at(200 * MS as i64).unwrap().state.moving);
}

#[test]
fn a_device_that_says_nothing_has_no_track_and_a_source_that_cannot_start_is_a_warning() {
    let rig = Rig::new();
    let id = rig.start();
    let m = rig.stop(&id);
    assert!(m.tracks.device_state.is_none() && m.warnings.is_empty(), "{:?}", m.warnings);
    assert!(!rig.dir(&id).join(FILE).exists());
    // A source with nothing read yet.
    let script = rig.script();
    let id = rig.start();
    assert!(rig.stop(&id).tracks.device_state.is_none() && lock(&script).as_ref().unwrap().ended.load(Ordering::SeqCst));
    rig.sources(|_, _| Err("no console".into()));
    let id = rig.start();
    let m = rig.stop(&id);
    assert_eq!((m.state, m.warnings), (RecordingState::Complete, vec!["error: device state: no console".to_owned()]));
}

#[test]
fn a_rings_save_starts_with_the_state_in_force_and_disarming_ends_the_source() {
    let rig = Rig::new();
    let script = rig.script();
    rig.call("record_ring", json!({"device": "pixel", "seconds": 5}));
    let script = lock(&script).take().unwrap();
    // Before the ring's first frame, so before the clip's start.
    script.at(-1, hinge(180.0, false));
    wait_until("a segment", || rig.call("record_ring", json!({"device": "pixel"}))["segments"].as_u64() >= Some(1));
    let now = (rig.rec.mono)() - script.readings.origin_mono_ns;
    script.readings.push(script.readings.origin_mono_ns + now, hinge(90.0, false));
    let saved = rig.call("record_save", json!({"device": "pixel"}));
    let m = rig.manifest(saved["id"].as_str().unwrap());
    let track = m.tracks.device_state.clone().unwrap();
    assert_eq!((track.count, track.source.as_str()), (2, "pose_log"));
    let states = read_device_states(Path::new(saved["dir"].as_str().unwrap()), &m.tracks).unwrap().unwrap();
    let base = saved["tfdt_base_ns"].as_u64().unwrap();
    let rows: Vec<_> = states.rows().iter().map(|r| (r.t as u64, r.state.angle.unwrap())).collect();
    assert_eq!(rows, [(0, 180.0), (now - base, 90.0)]);
    assert!(!script.ended.load(Ordering::SeqCst), "the ring goes on");
    rig.call("record_ring", json!({"device": "pixel", "seconds": 0}));
    assert!(script.ended.load(Ordering::SeqCst));
}

#[test]
fn a_ring_keeps_its_window_and_the_row_before_it() {
    let rig = Rig::new();
    let script = rig.script();
    let mut ring = rig.rec.device_state_ring(&pixel(&Value::Null, false).unwrap(), 0).unwrap().unwrap();
    let push = |s: u64, angle| lock(&script).as_ref().unwrap().readings.push(s * 1000 * MS, hinge(angle, false));
    for s in 0..100 {
        push(s, s as f64);
    }
    let second = 1000 * MS as i64;
    ring.tick(100 * second, 10 * second);
    assert_eq!(ring.rows.first().map(|r| r.t / second), Some(90));
    assert_eq!(ring.rows.len(), 10);
    // Long quiet: the last row is still how the device is.
    ring.tick(1000 * second, 10 * second);
    let saved = ring.saved(995 * second, 1000 * second);
    assert_eq!(saved.rows, [Row { t: 0, state: hinge(99.0, false) }]);
    ring.end();
    assert!(lock(&script).as_ref().unwrap().ended.load(Ordering::SeqCst));
}
