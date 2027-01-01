//! The device-state tap (#6295) with a scripted source, through a take and a ring on fake media.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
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
    Ok(Target {
        platform: Platform::Android,
        udid,
        name,
        state: DeviceState::Booted,
        avd_dir: None,
        screen: Some((96, 160)),
        set: None,
        external: false,
    })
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
fn a_track_is_written_as_the_fixtures_have_it() {
    let rig = Rig::new();
    let id = rig.start();
    rig.stop(&id);
    let script = rig.script();
    let mut track = rig.rec.device_state_track(&pixel(&Value::Null, false).unwrap(), &id, &rig.dir(&id), 0).unwrap().unwrap();
    let readings = lock(&script).as_ref().unwrap().readings.clone();
    for row in DeviceStates::parse(DUO.as_bytes()).rows() {
        track.tick(row.t);
        readings.push(row.t as u64, row.state.clone());
    }
    // As the take ends the source goes on for a moment.
    readings.push(6501 * MS, hinge(90.0, false));
    let Ended { track: entry, displays, warnings } = track.finish(6500 * MS as i64);
    assert_eq!(displays, []);
    assert_eq!(std::fs::read_to_string(rig.dir(&id).join(FILE)).unwrap(), DUO);
    let entry = entry.unwrap();
    assert_eq!((entry.file.as_str(), entry.count, entry.source.as_str()), ("device_state.jsonl", 10, "pose_log"));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_takes_track_is_in_its_manifest_and_it_leaves_no_thread() {
    let rig = Rig::new();
    let script = rig.script();
    let id = rig.start();
    let script = lock(&script).take().unwrap();
    script.at(0, hinge(0.0, false));
    script.at(1, hinge(90.0, false));
    // An hour ahead: after the take's end.
    script.at(3_600_000 * MS as i64, hinge(180.0, false));
    let m = rig.stop(&id);
    assert!(script.ended.load(Ordering::SeqCst), "the stop waited for the source's thread");
    assert_eq!(m.tracks.device_state.clone().unwrap().count, 2);
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert_eq!(read_device_states(&rig.dir(&id), &m.tracks).unwrap().unwrap().rows().len(), 2);
    // A source that goes on after the end fills no memory.
    script.readings.push(script.readings.origin_mono_ns + 3_600_000 * MS, hinge(1.0, false));
    assert_eq!(lock(&script.readings.staged).rows.finish(i64::MAX), []);
}

/// The manifest of a recording that ended says which screen its video shows, transcoded or not.
#[test]
fn a_takes_and_a_saves_video_name_the_screen_they_show() {
    let rig = Rig::new();
    let script = rig.script();
    let outer = State { display: Some(sim_recording::recording::device_state::Display::Outer), ..hinge(0.0, false) };
    let shown = |m: &Manifest| -> Vec<_> {
        m.video.as_ref().unwrap().pictures.iter().map(|p| (p.t_ns, p.display.clone().unwrap(), p.width, p.height)).collect()
    };
    let id = rig.start();
    lock(&script).as_ref().unwrap().at(0, outer.clone());
    let m = rig.stop(&id);
    let first = playback_index(&rig.dir(&id), &m)[0];
    assert_eq!(shown(&m), [(first, "outer".to_owned(), 96, 160)]);

    rig.call("record_ring", json!({"device": "pixel", "seconds": 5}));
    lock(&script).as_ref().unwrap().at(0, outer);
    wait_until("a segment", || rig.call("record_ring", json!({"device": "pixel"}))["segments"].as_u64() >= Some(1));
    let saved = rig.call("record_save", json!({"device": "pixel"}));
    let m = rig.manifest(saved["id"].as_str().unwrap());
    assert_eq!(shown(&m), [(0, "outer".to_owned(), 96, 160)]);
}

/// A foldable's source says its two screens, and their shape alone names the pictures: no row says which one shows.
#[test]
fn a_foldables_recordings_have_its_two_screens_and_they_name_its_pictures() {
    let rig = Rig::new();
    // The media's pictures are 96x160: the outer screen's shape, at another scale.
    let (outer, inner) = ((1080, 1800), (2208, 1840));
    rig.sources(move |_, into| {
        into.displays(outer, inner);
        Ok(Some(Source { name: "console".into(), stop: Box::new(|| ()) }))
    });
    let check = |m: &Manifest| {
        let screens: Vec<_> = m.device.displays.iter().map(|d| (d.name.as_str(), (d.width, d.height))).collect();
        assert_eq!(screens, [("outer", outer), ("inner", inner)]);
        let pictures = &m.video.as_ref().unwrap().pictures;
        assert_eq!(pictures.iter().map(|p| (p.display.as_deref(), p.width)).collect::<Vec<_>>(), [(Some("outer"), 96)]);
        assert!(m.tracks.device_state.is_none() && m.warnings.is_empty(), "{:?}", m.warnings);
    };
    let id = rig.start();
    assert_eq!(rig.manifest(&id).device.displays.len(), 2, "from the start");
    check(&rig.stop(&id));
    rig.call("record_ring", json!({"device": "pixel", "seconds": 5}));
    wait_until("a segment", || rig.call("record_ring", json!({"device": "pixel"}))["segments"].as_u64() >= Some(1));
    let saved = rig.call("record_save", json!({"device": "pixel"}));
    check(&rig.manifest(saved["id"].as_str().unwrap()));
}

/// A source that connects first says the screens later: a running take's manifest gets them then, and one that
/// ends before its next tick has them all the same.
#[test]
fn screens_said_late_are_in_the_manifest() {
    let rig = Rig::new();
    let script = rig.script();
    let readings = || lock(&script).as_ref().unwrap().readings.clone();
    let id = rig.start();
    assert_eq!(rig.manifest(&id).device.displays, []);
    readings().displays((3, 5), (7, 6));
    wait_until("the screens", || rig.manifest(&id).device.displays.len() == 2);
    rig.stop(&id);
    let target = pixel(&Value::Null, false).unwrap();
    let track = rig.rec.device_state_track(&target, &id, &rig.dir(&id), 0).unwrap().unwrap();
    readings().displays((3, 5), (7, 6));
    assert_eq!(track.finish(1).displays.len(), 2);
}

/// The frames' times, as a reader gets them from the recording's files.
fn playback_index(dir: &Path, m: &Manifest) -> Vec<u64> {
    sim_recording::playback::read_index(dir, m.video.as_ref().unwrap()).unwrap().times().to_vec()
}

#[test]
fn a_source_that_hangs_or_panics_as_it_stops_is_a_warning_and_the_take_completes() {
    let rig = Rig::new();
    let (hold, holding) = channel::<()>();
    let held = Arc::new(Mutex::new(None::<Receiver<()>>));
    let slot = held.clone();
    rig.sources(move |_, into| {
        into.push(0, hinge(5.0, false));
        let held = lock(&slot).take();
        let stop = Box::new(move || match held {
            // Until the test ends.
            Some(held) => drop(held.recv()),
            None => panic!("the scripted source fails"),
        });
        Ok(Some(Source { name: "console".into(), stop }))
    });
    let mut holding = Some(holding);
    for why in ["failed as it stopped", "didn't stop within 1000 ms"] {
        let id = rig.start();
        let began = Instant::now();
        let m = rig.stop(&id);
        assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
        assert_eq!((m.state, m.tracks.device_state.unwrap().count), (RecordingState::Complete, 1));
        assert!(m.warnings.len() == 1 && m.warnings[0].contains(why), "{:?}", m.warnings);
        *lock(&held) = holding.take();
    }
    drop(hold);
}

#[test]
fn a_rings_states_are_free_while_its_source_stops() {
    let rig = Rig::new();
    let ring = Arc::new(Mutex::new(None::<Arc<super::super::ring::DeviceRing>>));
    let free = Arc::new(AtomicBool::new(false));
    let (slot, saw) = (ring.clone(), free.clone());
    rig.sources(move |_, _| {
        let (slot, saw) = (slot.clone(), saw.clone());
        let stop = Box::new(move || {
            let ring = lock(&slot).take().unwrap();
            saw.store(ring.device_state.try_lock().is_ok(), Ordering::SeqCst);
        });
        Ok(Some(Source { name: "console".into(), stop }))
    });
    rig.call("record_ring", json!({"device": "pixel", "seconds": 5}));
    *lock(&ring) = rig.rec.ring_of("pixel");
    rig.call("record_ring", json!({"device": "pixel", "seconds": 0}));
    assert!(free.load(Ordering::SeqCst));
}

#[test]
fn a_rings_save_warns_only_of_its_own_clip() {
    let rig = Rig::new();
    let script = rig.script();
    let mut ring = rig.rec.device_state_ring(&pixel(&Value::Null, false).unwrap(), 0).unwrap().unwrap();
    let readings = lock(&script).as_ref().unwrap().readings.clone();
    let s = |s: i64| s * 1000 * MS as i64;
    readings.push(0, hinge(0.0, false));
    readings.gap(s(2) as u64);
    readings.push(s(4) as u64, hinge(0.0, false));
    ring.tick(s(6), s(60));
    readings.push(s(3) as u64, hinge(50.0, false));
    ring.tick(s(7), s(60));
    let gap = "gap:device_state".to_owned();
    let late = "late:device_state (1 readings left out)".to_owned();
    assert_eq!(ring.saved(s(1), s(7)).warnings, [gap.clone(), late]);
    assert_eq!(ring.saved(0, s(2)).warnings, [gap]);
    assert_eq!(ring.saved(s(5), s(7)).warnings, [""; 0]);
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
fn a_source_that_dies_leaves_the_state_unknown_and_is_a_warning() {
    let rig = Rig::new();
    let script = rig.script();
    let id = rig.start();
    {
        let script = lock(&script);
        let script = script.as_ref().unwrap();
        script.at(0, hinge(0.0, true));
        script.at(1, hinge(30.0, true));
        script.say.send(Step::Dies(2)).unwrap();
    }
    let m = rig.stop(&id);
    assert_eq!(m.warnings, ["gap:device_state"]);
    let states = read_device_states(&rig.dir(&id), &m.tracks).unwrap().unwrap();
    let after = states.at(200 * MS as i64).unwrap();
    assert!(after.state.unknown && after.t == 2, "{after:?}");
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
    drop(ring);
    assert!(lock(&script).as_ref().unwrap().ended.load(Ordering::SeqCst));
}

#[test]
fn a_save_has_what_the_source_read_and_could_not_place_yet() {
    let readings = Readings::new(0);
    let at = |angle| State { angle: Some(angle), ..State::default() };
    readings.push(0, at(180.0));
    readings.pending(&[(900 * MS, at(0.0))]);
    let tap = Tap { readings: readings.clone(), name: "console".into(), stop: Stop::default() };
    let mut ring = RingStates { tap, rows: Vec::new() };
    ring.tick(1000 * MS as i64, 5000 * MS as i64);
    let angles = |s: &Saved| s.rows.iter().map(|r| (r.t / MS as i64, r.state.angle)).collect::<Vec<_>>();
    assert_eq!(angles(&ring.saved(0, 1000 * MS as i64)), [(0, Some(180.0)), (900, Some(0.0))]);
    // It turned out to be the start of a ramp: the ring itself holds nothing of the guess.
    readings.push(900 * MS, State { moving: true, ..at(0.0) });
    readings.pending(&[]);
    ring.close(2000 * MS as i64);
    assert!(ring.rows.last().unwrap().state.moving, "{:?}", ring.rows);
}

#[test]
fn a_time_the_state_was_partly_unread_is_warned_of_in_a_recording_of_it_alone() {
    let readings = Readings::new(0);
    let warned = |from, until| readings.warnings(false, from, until).iter().any(|w| w.starts_with("stale:device_state"));
    readings.stale(100);
    assert!(warned(0, 200) && !warned(0, 50));
    readings.fresh(None);
    assert!(!warned(0, 200), "read again at once");
    readings.stale(300);
    readings.stale(350);
    readings.fresh(Some(400));
    assert!(warned(0, 1000) && warned(350, 360) && !warned(0, 299) && !warned(401, 1000));
}
