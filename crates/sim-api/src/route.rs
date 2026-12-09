//! `location_route` (#191): a GPX or KML route, or a list of points, played on a device as timed
//! location updates, on both platforms. iOS gets each update through the `location` method
//! (CoreSimulator's simulated location: latitude and longitude); Android through the console's
//! `geo fix` with altitude and speed (`sim_core::route::geo_fix_command`). The route's pace (a
//! constant speed, or its own timestamps) and the playback state are `sim_core::route`'s.
//!
//! A route outlives the call that starts it (as a stream does): one player thread per device, in
//! a process-wide registry, paced against deadlines on the monotonic clock so a slow update never
//! slows the route down. `pause`, `resume`, `stop` and `status` reach it by device. A route plays
//! in the process that started it (the MCP server, or `simee serve` a CLI call forwards to); an
//! in-process CLI call that should see the route through gives `wait: true`, which plays it in the
//! call (a task the caller can cancel, which stops the route).

use std::collections::HashMap;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::route::{Fix, Pace, Plan, Playback, State};

use crate::methods::Session;
use crate::params::{opt_bool, opt_u64, str_param};

/// The route methods.
pub(crate) const METHODS: [&str; 1] = ["location_route"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The update interval without `interval_ms`, and its bounds.
const INTERVAL: Duration = Duration::from_millis(1000);
const INTERVAL_MS: (u64, u64) = (100, 60_000);
/// Failed updates in a row after which the route stops as failed (a device shut down, say).
const MAX_FAILURES: u32 = 3;
/// How long `start` waits for the first update to reach the device.
const FIRST_UPDATE: Duration = Duration::from_secs(30);
/// The most bytes a route file may hold.
const MAX_FILE: u64 = 16 << 20;
/// The satellites a `geo fix` reports.
const SATELLITES: u32 = 8;

/// Where updates go: the device (or a test's recorder).
pub(crate) trait Sink {
    fn send(&mut self, fix: &Fix) -> Result<(), String>;
}

/// Makes a player's sink on its own thread (an iOS session stays on the thread that made it).
pub(crate) type MakeSink = Box<dyn FnOnce() -> Box<dyn Sink> + Send>;

/// iOS: the `location` method on the device, through a session of the player's own.
struct IosSink {
    session: Session,
    params: Value,
}

impl Sink for IosSink {
    fn send(&mut self, fix: &Fix) -> Result<(), String> {
        let mut p = self.params.clone();
        p["latitude"] = json!(fix.latitude);
        p["longitude"] = json!(fix.longitude);
        // The route call that started this thread passed the gate (lease, queue) already.
        crate::lease::trusted(|| crate::methods::call(&mut self.session, "location", &p)).map(drop)
    }
}

/// Android: `geo fix` over one console session, opened again when it drops.
struct AndroidSink {
    android: sim_android::Android,
    avd: String,
    console: Option<sim_android::console::Session>,
}

impl Sink for AndroidSink {
    fn send(&mut self, fix: &Fix) -> Result<(), String> {
        let command = sim_core::route::geo_fix_command(fix, SATELLITES);
        if let Some(c) = self.console.as_mut()
            && c.command(&command).is_ok()
        {
            return Ok(());
        }
        self.console = None;
        let d = self.android.device(&self.avd)?;
        let port = d.running.as_ref().map(|r| r.console_port).ok_or_else(|| format!("{} isn't running; boot it first", d.info.name))?;
        let mut c = sim_android::console::Session::open(port)?;
        c.command(&command)?;
        self.console = Some(c);
        Ok(())
    }
}

/// The seconds since this process first asked: the playbacks' clock.
fn now_s() -> f64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// One device's route.
struct Player {
    platform: Platform,
    device: String,
    interval: Duration,
    inner: Mutex<Inner>,
    wake: Condvar,
    /// The player thread, joined when a new route replaces this one.
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Inner {
    playback: Playback,
    stopped: bool,
    /// Why the route stopped on its own.
    error: Option<String>,
    updates: u64,
    /// The player thread ended.
    done: bool,
}

impl Player {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn stop(&self) {
        self.lock().stopped = true;
        self.wake.notify_all();
    }

    fn status(&self) -> Value {
        let g = self.lock();
        let pos = g.playback.position(now_s());
        let plan = g.playback.plan();
        let state = match (&g.error, g.stopped) {
            (Some(_), _) => "failed",
            (None, true) => "stopped",
            (None, false) => pos.state.as_str(),
        };
        let mut out = json!({
            "device": self.device,
            "platform": self.platform.as_str(),
            "state": state,
            "loop": g.playback.looped(),
            "elapsed_s": round(pos.elapsed_s, 3),
            "duration_s": round(plan.duration_s(), 3),
            "progress": round(pos.progress, 4),
            "lap": pos.lap,
            "points": plan.points().len(),
            "leg": pos.fix.leg,
            "distance_m": round(pos.fix.distance_m, 1),
            "total_distance_m": round(plan.distance_m(), 1),
            "updates": g.updates,
            "interval_ms": self.interval.as_millis() as u64,
            "fix": {
                "latitude": pos.fix.latitude,
                "longitude": pos.fix.longitude,
                "altitude": pos.fix.altitude,
                "speed_mps": round(if pos.state == State::Playing { pos.fix.speed_mps } else { 0.0 }, 3),
                "bearing_deg": round(pos.fix.bearing_deg, 2),
            },
        });
        if let Some(e) = &g.error {
            out["error"] = json!(e);
        }
        out
    }

    /// The player thread: the first update (its outcome to `first`), then one each interval, at
    /// the route's end, and once on a pause (standing still), until the route ends or stops.
    fn run(self: Arc<Self>, make: MakeSink, fix: Fix, first: std::sync::mpsc::SyncSender<Result<(), String>>) {
        let mut sink = make();
        let sent = sink.send(&fix);
        let ok = sent.is_ok();
        let _ = first.send(sent);
        let mut g = self.lock();
        if !ok {
            g.done = true;
            return;
        }
        g.updates = 1;
        let mut next = now_s() + self.interval.as_secs_f64();
        let (mut stood, mut failures) = (false, 0u32);
        // When a failed update may be sent again.
        let mut retry_at: Option<f64> = None;
        loop {
            if g.stopped {
                break;
            }
            let now = now_s();
            let pos = g.playback.position(now);
            let retry = retry_at.filter(|at| now < *at);
            let due = retry.is_none()
                && match pos.state {
                    State::Paused => !stood,
                    State::Finished => true,
                    // Just resumed, or the interval is up.
                    State::Playing => stood || now >= next,
                };
            if !due {
                let wait = match (retry, pos.state, g.playback.ends_at()) {
                    (Some(at), ..) => at - now,
                    (None, State::Paused, _) => 1.0,
                    (None, _, Some(end)) => (next.min(end) - now).max(0.0),
                    (None, _, None) => next - now,
                };
                g = self.wake.wait_timeout(g, Duration::from_secs_f64(wait.max(0.001))).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            let mut fix = pos.fix;
            if pos.state == State::Paused {
                fix.speed_mps = 0.0;
            }
            drop(g);
            let sent = sink.send(&fix);
            g = self.lock();
            retry_at = None;
            match sent {
                Ok(()) => {
                    g.updates += 1;
                    failures = 0;
                    if pos.state == State::Finished {
                        break;
                    }
                    // Standing only once the standing update reached the device: a failed one is
                    // sent again, so the device never keeps the moving speed while paused.
                    stood = pos.state == State::Paused;
                }
                Err(e) => {
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        g.error = Some(format!("{MAX_FAILURES} updates in a row failed, the last with: {e}"));
                        break;
                    }
                    // A retry waits one interval, at the route's end and on a pause too.
                    retry_at = Some(now_s() + self.interval.as_secs_f64());
                }
            }
            next = now_s() + self.interval.as_secs_f64();
        }
        g.done = true;
    }
}

fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

/// The players by `platform:device`.
fn players() -> MutexGuard<'static, HashMap<String, Arc<Player>>> {
    static PLAYERS: OnceLock<Mutex<HashMap<String, Arc<Player>>>> = OnceLock::new();
    PLAYERS.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn key(platform: Platform, device: &str) -> String {
    format!("{}:{device}", platform.as_str())
}

/// The UDID of the simulator `query` (a UDID, a name or `booted`) names among `infos`.
fn route_device(infos: &[sim_core::device::DeviceInfo], query: &str) -> Result<String, String> {
    crate::methods::pick_simulator(infos, query)
}

/// Answers `location_route`.
pub(crate) fn call(s: &mut Session, _method: &str, p: &Value) -> Result<Value, String> {
    // The device first, on the call's device set (#409): every action names one, and only it
    // (the host's device list) is read before the parameters; nothing reaches the device yet.
    let (platform, device) = crate::methods::resolve(s, p)?;
    let device = match platform {
        // `resolve` hands an iOS query back as written (`booted`, a name): a route is keyed and
        // sent by the simulator's UDID, so `stop` by UDID finds a route started by name, and a
        // second booted simulator can't make its updates ambiguous.
        Platform::Ios => route_device(&crate::ios::selection_infos(&mut s.ios)?, str_param(p, "device").unwrap_or("booted"))?,
        Platform::Android => device,
    };
    let given = ["gpx", "kml", "points"].into_iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()));
    let action = str_param(p, "action").unwrap_or(if given { "start" } else { "status" });
    if given && action != "start" {
        return Err(format!("`{action}` takes no route: give `gpx`, `kml` or `points` with `start`"));
    }
    // A route is read and paced before the device is reached.
    let start = if action == "start" { Some(options(p)?) } else { None };
    if !matches!(action, "start" | "pause" | "resume" | "stop" | "status") {
        return Err(format!("unknown action `{action}` (start, pause, resume, stop, status)"));
    }
    if let Some(o) = start {
        let make: MakeSink = match platform {
            Platform::Ios => {
                let mut params = json!({"device": device, "platform": "ios"});
                if let Some(set) = str_param(p, "set") {
                    params["set"] = json!(set);
                }
                Box::new(move || Box::new(IosSink { session: Session::default(), params }))
            }
            Platform::Android => {
                let android = s.android.backend().clone();
                let avd = device.clone();
                Box::new(move || Box::new(AndroidSink { android, avd, console: None }))
            }
        };
        return start_with(platform, &device, o, make);
    }
    let player = players().get(&key(platform, &device)).cloned();
    let Some(player) = player else {
        return match action {
            "status" => Ok(json!({"device": device, "platform": platform.as_str(), "state": "idle"})),
            _ => Err(format!("no route is playing on {device}: start one with `gpx`, `kml` or `points`")),
        };
    };
    control(&player, action)
}

/// What `start` reads: the plan, whether it loops, the interval and whether the call waits.
pub(crate) struct Start {
    plan: Plan,
    looped: bool,
    interval: Duration,
    wait: bool,
}

/// `start`'s parameters, the route read and paced.
pub(crate) fn options(p: &Value) -> Result<Start, String> {
    let given: Vec<&str> = ["gpx", "kml", "points"].into_iter().filter(|k| p.get(*k).is_some_and(|v| !v.is_null())).collect();
    let points = match given.as_slice() {
        ["gpx"] => sim_core::route::parse_gpx(&document(p, "gpx")?)?,
        ["kml"] => sim_core::route::parse_kml(&document(p, "kml")?)?,
        ["points"] => sim_core::route::parse_points(&points_value(&p["points"])?)?,
        [] => return Err("give the route as `gpx`, `kml` or `points`".into()),
        _ => return Err(format!("give one route, not {}", given.join(" and "))),
    };
    let speed = match p.get("speed") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().ok_or("speed must be a number (m/s)")?),
    };
    let rate = match p.get("rate") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().ok_or("rate must be a number (1: the route's own times)")?),
    };
    let pace = match (speed, opt_bool(p, "timestamps")?) {
        (Some(_), Some(true)) => return Err("give `speed` or `timestamps`, not both".into()),
        (Some(_), _) if rate.is_some() => return Err("`rate` scales the route's timestamps; it doesn't go with `speed`".into()),
        (Some(v), _) => Pace::Speed(v),
        (None, Some(false)) => return Err("`timestamps: false` needs a `speed` (m/s) to pace the route".into()),
        (None, _) => Pace::Timestamps { rate: rate.unwrap_or(1.0) },
    };
    let plan = Plan::new(points, pace)?;
    let looped = opt_bool(p, "loop")?.unwrap_or(false);
    let wait = opt_bool(p, "wait")?.unwrap_or(false);
    if looped && wait {
        return Err("`wait` with `loop` would never return: start the loop without `wait` and `stop` it".into());
    }
    let interval = match p.get("interval_ms") {
        None | Some(Value::Null) => INTERVAL,
        Some(_) => {
            let ms = opt_u64(p, "interval_ms")
                .filter(|ms| (INTERVAL_MS.0..=INTERVAL_MS.1).contains(ms))
                .ok_or_else(|| format!("interval_ms must be a whole number from {} to {}", INTERVAL_MS.0, INTERVAL_MS.1))?;
            Duration::from_millis(ms)
        }
    };
    // Checked here so a bad loop is refused before the device is reached.
    Playback::start(plan.clone(), looped, 0.0)?;
    Ok(Start { plan, looped, interval, wait })
}

/// A GPX or KML parameter: the document itself (it starts with `<`) or a path to one.
fn document(p: &Value, key: &str) -> Result<String, String> {
    let v = p[key].as_str().ok_or_else(|| format!("`{key}` must be the document's text or a path to it"))?;
    if v.trim_start().starts_with('<') { Ok(v.to_owned()) } else { read_file(v, key) }
}

/// `points`: the array itself, its JSON text, or a path to a JSON file holding it.
fn points_value(v: &Value) -> Result<Value, String> {
    match v.as_str() {
        None => Ok(v.clone()),
        Some(s) if s.trim_start().starts_with('[') => serde_json::from_str(s).map_err(|e| format!("`points` isn't JSON: {e}")),
        Some(path) => serde_json::from_str(&read_file(path, "points")?).map_err(|e| format!("{path} isn't JSON: {e}")),
    }
}

/// A route file, at most [`MAX_FILE`] bytes.
pub(crate) fn read_file(path: &str, key: &str) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("`{key}` {path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("`{key}` {path} isn't a regular file"));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("`{key}` {path} is {} bytes, over the {MAX_FILE} a file here may hold", meta.len()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("`{key}` {path}: {e}"))
}

/// Starts `o` on the device through `make`'s sink, replacing a route already playing there. The
/// first update reaches the device before this returns (or its error is the call's).
pub(crate) fn start_with(platform: Platform, device: &str, o: Start, make: MakeSink) -> Result<Value, String> {
    let k = key(platform, device);
    let old = players().remove(&k);
    if let Some(old) = old {
        // Joined, so an update the old route has in flight lands before the new route's first.
        old.stop();
        let thread = old.thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(t) = thread {
            drop(t.join());
        }
    }
    let started = now_s();
    let playback = Playback::start(o.plan, o.looped, started)?;
    // The first update is the route's start, wherever the clock is when the thread sends it.
    let first = playback.position(started).fix;
    let player = Arc::new(Player {
        platform,
        device: device.to_owned(),
        interval: o.interval,
        inner: Mutex::new(Inner { playback, stopped: false, error: None, updates: 0, done: false }),
        wake: Condvar::new(),
        thread: Mutex::new(None),
    });
    let (tx, rx) = sync_channel(1);
    let worker = player.clone();
    let thread = std::thread::Builder::new()
        .name("simee-route".into())
        .spawn(move || worker.run(make, first, tx))
        .map_err(|e| format!("couldn't start the route's thread: {e}"))?;
    *player.thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(thread);
    match rx.recv_timeout(FIRST_UPDATE) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("the route's first location didn't reach {device}: {e}")),
        Err(_) => {
            player.stop();
            return Err(format!("the route's first location didn't reach {device} in {} s", FIRST_UPDATE.as_secs()));
        }
    }
    players().insert(k.clone(), player.clone());
    if !o.wait {
        return Ok(player.status());
    }
    // Played in the call: progress as it goes, and a cancel stops the route.
    loop {
        let (done, state, progress) = {
            let g = player.lock();
            let pos = g.playback.position(now_s());
            (g.done, pos.state, pos.progress)
        };
        if done {
            break;
        }
        if crate::progress::call_canceled() {
            player.stop();
            remove(&k, &player);
            return Err("canceled: location_route was canceled, and the route stopped".into());
        }
        crate::progress::call_step(state.as_str(), (progress * 1000.0) as u64, 1000, format!("{device}: {:.0}%", progress * 100.0));
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = player.status();
    match out["error"].as_str() {
        Some(e) => Err(format!("the route stopped on {device}: {e}")),
        None => Ok(out),
    }
}

/// Drops `player` from the registry, unless another took its place.
fn remove(k: &str, player: &Arc<Player>) {
    let mut all = players();
    if all.get(k).is_some_and(|p| Arc::ptr_eq(p, player)) {
        all.remove(k);
    }
}

/// `pause`, `resume`, `stop` or `status` of a device's route.
fn control(player: &Arc<Player>, action: &str) -> Result<Value, String> {
    let k = key(player.platform, &player.device);
    match action {
        "pause" | "resume" => {
            {
                let mut g = player.lock();
                if g.done {
                    let why = g.error.clone().unwrap_or_else(|| "it finished".into());
                    return Err(format!("the route on {} isn't playing ({why}): start it again", player.device));
                }
                let now = now_s();
                if action == "pause" {
                    g.playback.pause(now);
                } else {
                    g.playback.resume(now);
                }
            }
            player.wake.notify_all();
            Ok(player.status())
        }
        "stop" => {
            player.stop();
            remove(&k, player);
            Ok(player.status())
        }
        _ => Ok(player.status()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::route::Point;

    fn line(n: usize, step_deg: f64) -> Vec<Point> {
        (0..n).map(|i| Point::new(37.0 + i as f64 * step_deg, -122.0)).collect()
    }

    /// A sink that keeps what it was sent, failing while `fail` is set.
    #[derive(Clone, Default)]
    struct Recorder {
        sent: Arc<Mutex<Vec<Fix>>>,
        fail: Arc<std::sync::atomic::AtomicBool>,
        /// The next standing (speed 0) updates to fail.
        fail_standing: Arc<std::sync::atomic::AtomicU32>,
        /// When each update was tried, sent or not.
        tried: Arc<Mutex<Vec<Instant>>>,
    }

    impl Sink for Recorder {
        fn send(&mut self, fix: &Fix) -> Result<(), String> {
            use std::sync::atomic::Ordering::SeqCst;
            self.tried.lock().expect("tried").push(Instant::now());
            if self.fail.load(SeqCst) {
                return Err("device gone".into());
            }
            if fix.speed_mps == 0.0 && self.fail_standing.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                return Err("dropped".into());
            }
            self.sent.lock().expect("sent").push(*fix);
            Ok(())
        }
    }

    impl Recorder {
        fn make(&self) -> MakeSink {
            let me = self.clone();
            Box::new(move || Box::new(me))
        }

        fn sent(&self) -> Vec<Fix> {
            self.sent.lock().expect("sent").clone()
        }
    }

    fn start(points: Vec<Point>, p: Value) -> Start {
        let mut p = p;
        p["points"] = json!(points.iter().map(|x| [x.latitude, x.longitude]).collect::<Vec<_>>());
        options(&p).expect("options")
    }

    /// Waits up to 5 s for `f`.
    fn until(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn state(device: &str) -> Value {
        players().get(&key(Platform::Android, device)).map(|p| p.status()).unwrap_or(Value::Null)
    }

    #[test]
    fn options_read_the_route_and_its_pace() {
        let o = start(line(2, 0.001), json!({"speed": 10}));
        assert_eq!(o.plan.points().len(), 2);
        assert!((o.plan.duration_s() - o.plan.distance_m() / 10.0).abs() < 1e-9);
        assert_eq!((o.looped, o.wait, o.interval), (false, false, INTERVAL));
        let gpx = r#"<gpx><trk><trkseg><trkpt lat="1" lon="2"><time>2026-01-01T00:00:00Z</time></trkpt>
            <trkpt lat="1.001" lon="2"><time>2026-01-01T00:00:20Z</time></trkpt></trkseg></trk></gpx>"#;
        let o = options(&json!({"gpx": gpx, "rate": 4, "interval_ms": 250})).expect("gpx");
        assert_eq!((o.plan.duration_s(), o.interval), (5.0, Duration::from_millis(250)));
        let kml = "<kml><coordinates>2,1 2,1.001</coordinates></kml>";
        assert_eq!(options(&json!({"kml": kml, "speed": 1})).expect("kml").plan.points()[1].latitude, 1.001);
        let o = options(&json!({"points": "[[1, 2], [1.001, 2]]", "speed": 1, "loop": true})).expect("text");
        assert!(o.looped);
        for (p, says) in [
            (json!({}), "give the route as `gpx`, `kml` or `points`"),
            (json!({"gpx": gpx, "kml": kml}), "give one route, not gpx and kml"),
            (json!({"points": [[1, 2], [3, 4]]}), "point 0 has no time: give `speed`"),
            (json!({"points": [[1, 2]], "speed": 1, "timestamps": true}), "not both"),
            (json!({"points": [[1, 2]], "speed": 1, "rate": 2}), "doesn't go with `speed`"),
            (json!({"points": [[1, 2]], "timestamps": false}), "needs a `speed`"),
            (json!({"points": [[1, 2]], "speed": "fast"}), "speed must be a number"),
            (json!({"points": [[1, 2]], "speed": 0}), "must be above 0"),
            (json!({"points": [[1, 2], [1.1, 2]], "speed": 1, "interval_ms": 10}), "interval_ms must be a whole number from 100"),
            (json!({"points": [[1, 2], [1.1, 2]], "speed": 1, "loop": true, "wait": true}), "would never return"),
            (json!({"points": [[1, 2]], "speed": 1, "loop": true}), "a looped route needs at least two"),
            (json!({"gpx": "/nonexistent/route.gpx"}), "/nonexistent/route.gpx"),
            (json!({"gpx": 3}), "must be the document's text or a path"),
        ] {
            let err = options(&p).err().unwrap_or_else(|| panic!("{p} was accepted"));
            assert!(err.contains(says), "{p}: {err}");
        }
    }

    #[test]
    fn a_route_file_is_read_by_path() {
        let dir = std::env::temp_dir().join(format!("simee-route-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("r.gpx");
        std::fs::write(&path, r#"<gpx><wpt lat="1" lon="2"/><wpt lat="1.001" lon="2"/></gpx>"#).expect("write");
        let o = options(&json!({"gpx": path.to_str(), "speed": 5})).expect("by path");
        assert_eq!(o.plan.points().len(), 2);
        let json_path = dir.join("p.json");
        std::fs::write(&json_path, "[[1, 2], [1.001, 2]]").expect("write");
        assert!(options(&json!({"points": json_path.to_str(), "speed": 5})).is_ok());
        let err = options(&json!({"gpx": dir.to_str(), "speed": 5})).err().expect("a directory");
        assert!(err.contains("isn't a regular file"), "{err}");
        drop(std::fs::remove_dir_all(dir));
    }

    #[test]
    fn a_route_plays_to_its_end_in_order() {
        let r = Recorder::default();
        // About 0.22 s at 1000 m/s, updates every 100 ms.
        let o = start(line(3, 0.001), json!({"speed": 1000, "interval_ms": 100}));
        let out = start_with(Platform::Android, "route-end", o, r.make()).expect("start");
        assert_eq!((out["state"].clone(), out["platform"].clone(), out["points"].clone()), (json!("playing"), json!("android"), json!(3)));
        until("the end", || state("route-end")["state"] == "finished" && players()[&key(Platform::Android, "route-end")].lock().done);
        let sent = r.sent();
        // The first and the end, and as many between as the interval fits: a thread that wakes
        // late on a loaded host goes straight to where the deadline says, which may be the end.
        assert!(sent.len() >= 2, "the first and the end: {sent:?}");
        assert_eq!(sent[0].latitude, 37.0);
        assert_eq!((sent.last().expect("end").latitude, sent.last().expect("end").speed_mps), (37.002, 0.0));
        assert!(sent.windows(2).all(|w| w[0].distance_m <= w[1].distance_m), "{sent:?}");
        let done = state("route-end");
        assert_eq!((done["progress"].clone(), done["updates"].clone()), (json!(1.0), json!(sent.len())));
        let player = players()[&key(Platform::Android, "route-end")].clone();
        let err = control(&player, "pause").expect_err("finished");
        assert!(err.contains("it finished"), "{err}");
    }

    #[test]
    fn a_route_pauses_standing_still_and_resumes_where_it_was() {
        let r = Recorder::default();
        let o = start(line(2, 0.01), json!({"speed": 10, "interval_ms": 100}));
        start_with(Platform::Android, "route-pause", o, r.make()).expect("start");
        let player = players()[&key(Platform::Android, "route-pause")].clone();
        let paused = control(&player, "pause").expect("pause");
        assert_eq!((paused["state"].clone(), paused["fix"]["speed_mps"].clone()), (json!("paused"), json!(0.0)));
        until("a standing update", || r.sent().last().is_some_and(|f| f.speed_mps == 0.0));
        let held = r.sent().len();
        let at = paused["elapsed_s"].as_f64().expect("elapsed");
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(r.sent().len(), held, "nothing more while paused");
        assert_eq!(control(&player, "status").expect("status")["elapsed_s"], json!(at));
        let resumed = control(&player, "resume").expect("resume");
        assert_eq!(resumed["state"], "playing");
        until("moving again", || r.sent().len() > held && r.sent().last().is_some_and(|f| f.speed_mps > 0.0));
        let stopped = control(&player, "stop").expect("stop");
        assert_eq!(stopped["state"], "stopped");
        assert!(players().get(&key(Platform::Android, "route-pause")).is_none());
        until("the thread to end", || player.lock().done);
    }

    #[test]
    fn a_device_that_stops_answering_fails_the_route() {
        let r = Recorder::default();
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 100}));
        start_with(Platform::Android, "route-fail", o, r.make()).expect("start");
        r.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        until("the failure", || state("route-fail")["state"] == "failed");
        let s = state("route-fail");
        assert!(s["error"].as_str().is_some_and(|e| e.contains("3 updates in a row failed, the last with: device gone")), "{s}");
        // A first update that fails is the call's error, and no route is kept.
        let o = start(line(2, 0.1), json!({"speed": 10}));
        let err = start_with(Platform::Android, "route-fail-first", o, r.make()).expect_err("first");
        assert!(err.contains("first location didn't reach route-fail-first: device gone"), "{err}");
        assert!(players().get(&key(Platform::Android, "route-fail-first")).is_none());
    }

    #[test]
    fn a_new_route_replaces_the_one_playing() {
        let (a, b) = (Recorder::default(), Recorder::default());
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 100, "loop": true}));
        start_with(Platform::Android, "route-replace", o, a.make()).expect("first");
        let first = players()[&key(Platform::Android, "route-replace")].clone();
        let o = start(line(2, 0.1), json!({"speed": 20, "interval_ms": 60000}));
        start_with(Platform::Android, "route-replace", o, b.make()).expect("second");
        until("the first to stop", || first.lock().done);
        assert_eq!(b.sent().len(), 1);
        let second = players()[&key(Platform::Android, "route-replace")].clone();
        control(&second, "stop").expect("stop");
    }

    fn simulator(udid: &str, name: &str, state: sim_core::device::DeviceState) -> sim_core::device::DeviceInfo {
        sim_core::device::DeviceInfo {
            udid: udid.into(),
            name: name.into(),
            state,
            runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-18-0".into(),
            device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-16".into(),
            available: true,
            platform: Platform::Ios,
            form_factor: None,
            sub_platform: None,
            runner: None,
        }
    }

    #[test]
    fn an_ios_route_is_keyed_by_udid_so_start_by_name_and_stop_by_udid_meet() {
        use sim_core::device::DeviceState::{Booted, Shutdown};
        let (a, b) = ("11111111-2222-3333-4444-555555555555", "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE");
        let infos = vec![simulator(a, "Route Phone", Booted), simulator(b, "Other Phone", Shutdown)];
        let by_name = route_device(&infos, "Route Phone").expect("by name");
        assert_eq!(by_name, a);
        assert_eq!(route_device(&infos, "booted").expect("booted"), a);
        assert_eq!(route_device(&infos, &a.to_lowercase()).expect("by udid"), a);
        assert!(route_device(&infos, "Nope").expect_err("unknown").contains("no device matches"));
        // Two booted simulators: `booted` is ambiguous, each UDID its own route.
        let both = vec![simulator(a, "Route Phone", Booted), simulator(b, "Other Phone", Booted)];
        assert!(route_device(&both, "booted").is_err());
        assert_eq!(route_device(&both, b).expect("b"), b);

        let r = Recorder::default();
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 60000}));
        start_with(Platform::Ios, &by_name, o, r.make()).expect("start by name");
        let by_udid = route_device(&infos, a).expect("by udid");
        let player = players().get(&key(Platform::Ios, &by_udid)).cloned().expect("the route started by name");
        assert_eq!(control(&player, "stop").expect("stop by udid")["state"], "stopped");
        assert!(players().get(&key(Platform::Ios, a)).is_none());
        until("the thread to end", || player.lock().done);
    }

    /// The player's thread sends iOS fixes for a route call that passed the lease gate: it neither
    /// is refused by the lease nor waits on its own call's turn (#2461).
    #[test]
    fn an_ios_route_thread_is_not_gated_by_a_lease_its_call_passed() {
        let d = "00000000-0000-4000-8000-0000000000a1";
        let mut holder = Session::default();
        call_lease(&mut holder, d, "acquire");
        let params = json!({"device": d});
        let sent = std::thread::spawn(move || {
            IosSink { session: Session::default(), params }.send(&Fix {
                latitude: 1.0,
                longitude: 2.0,
                altitude: None,
                speed_mps: 0.0,
                bearing_deg: 0.0,
                leg: 0,
                distance_m: 0.0,
            })
        })
        .join()
        .expect("thread");
        let e = sent.expect_err("no simulator on this host");
        assert!(!e.contains("device_owned_by_other"), "{e}");
        call_lease(&mut holder, d, "release");
    }

    fn call_lease(s: &mut Session, d: &str, action: &str) {
        crate::methods::call(s, "device_lease", &json!({"device": d, "action": action, "owner": "alice"})).expect(action);
    }

    #[test]
    fn a_failed_standing_update_is_sent_again() {
        let r = Recorder::default();
        r.fail_standing.store(1, std::sync::atomic::Ordering::SeqCst);
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 100}));
        start_with(Platform::Android, "route-stand-retry", o, r.make()).expect("start");
        let player = players()[&key(Platform::Android, "route-stand-retry")].clone();
        control(&player, "pause").expect("pause");
        until("the standing update, sent again", || r.sent().last().is_some_and(|f| f.speed_mps == 0.0));
        assert_eq!(r.fail_standing.load(std::sync::atomic::Ordering::SeqCst), 0, "the first standing update failed");
        control(&player, "stop").expect("stop");
        until("the thread to end", || player.lock().done);
    }

    #[test]
    fn a_failed_final_update_waits_an_interval_before_each_retry() {
        let r = Recorder::default();
        // The end's update (speed 0) fails twice, then reaches the device.
        r.fail_standing.store(2, std::sync::atomic::Ordering::SeqCst);
        let o = start(line(2, 0.001), json!({"speed": 1000, "interval_ms": 100}));
        start_with(Platform::Android, "route-end-retry", o, r.make()).expect("start");
        let player = players()[&key(Platform::Android, "route-end-retry")].clone();
        until("the end", || player.lock().done);
        assert!(player.lock().error.is_none(), "{}", player.status());
        let tried = r.tried.lock().expect("tried").clone();
        let last = &tried[tried.len() - 3..];
        for w in last.windows(2) {
            assert!(w[1] - w[0] >= Duration::from_millis(90), "retried without waiting: {:?}", w[1] - w[0]);
        }
        assert_eq!(r.sent().last().map(|f| f.speed_mps), Some(0.0));
    }

    /// A sink that logs its sends under a name, each taking `delay`.
    struct Slow {
        name: &'static str,
        delay: Duration,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Sink for Slow {
        fn send(&mut self, _: &Fix) -> Result<(), String> {
            std::thread::sleep(self.delay);
            self.log.lock().expect("log").push(self.name);
            Ok(())
        }
    }

    #[test]
    fn a_replaced_route_lands_its_last_update_before_the_new_routes_first() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let make = |name, delay| -> MakeSink {
            let log = log.clone();
            Box::new(move || Box::new(Slow { name, delay, log }))
        };
        // The old route spends most of its time in a send.
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 100, "loop": true}));
        start_with(Platform::Android, "route-join", o, make("old", Duration::from_millis(150))).expect("old");
        until("the old route mid-send", || log.lock().expect("log").len() >= 2);
        let o = start(line(2, 0.1), json!({"speed": 10, "interval_ms": 60000}));
        start_with(Platform::Android, "route-join", o, make("new", Duration::ZERO)).expect("new");
        let seen = log.lock().expect("log").clone();
        let first_new = seen.iter().position(|n| *n == "new").expect("the new route's first");
        assert!(seen[first_new..].iter().all(|n| *n == "new"), "an old update after the new route's first: {seen:?}");
        let player = players()[&key(Platform::Android, "route-join")].clone();
        control(&player, "stop").expect("stop");
    }

    #[test]
    fn wait_plays_the_route_in_the_call_and_a_cancel_stops_it() {
        let r = Recorder::default();
        let o = start(line(2, 0.001), json!({"speed": 1000, "interval_ms": 100, "wait": true}));
        let out = start_with(Platform::Android, "route-wait", o, r.make()).expect("waited");
        assert_eq!(out["state"], "finished");
        let o = start(line(2, 1.0), json!({"speed": 1, "wait": true}));
        let hooks = crate::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
        let err = crate::with_call_hooks(hooks, || start_with(Platform::Android, "route-cancel", o, r.make())).expect_err("canceled");
        assert!(err.starts_with("canceled"), "{err}");
        assert!(players().get(&key(Platform::Android, "route-cancel")).is_none());
    }

    /// Against the fake emulator's console: a Unix socket and `/bin/sh`, so unix only.
    #[cfg(unix)]
    mod console {
        use super::super::*;
        use serde_json::json;
        use sim_android::Android;
        use sim_android::testing::{FakeEmulator, fake_emulator};

        struct Fixture {
            s: Session,
            root: std::path::PathBuf,
            emulator: FakeEmulator,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        fn fixture(tag: &str) -> Fixture {
            let dir = std::path::PathBuf::from("/tmp").join(format!("sa-route-{tag}-{}", std::process::id()));
            let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
            std::fs::create_dir_all(&image).expect("image dir");
            std::fs::write(image.join("system.img"), b"s").expect("system.img");
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
            let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
            android.running_dir = Some(dir.join("running"));
            android.create(tag, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
            let emulator = fake_emulator(&android, tag);
            Fixture { s: Session::with_android(android), root: dir, emulator }
        }

        #[test]
        fn android_gets_geo_fixes_over_the_console() {
            let mut f = fixture("routegeo");
            let p = json!({"device": "routegeo", "platform": "android", "points": [[37.0, -122.0, 10], [37.001, -122.0, 20]],
                "speed": 1000, "interval_ms": 100, "wait": true});
            let out = crate::call_method(&mut f.s, "location_route", &p).expect("route");
            assert_eq!(out["state"], "finished");
            let lines = std::mem::take(&mut *f.emulator.console.lock().expect("console"));
            let fixes: Vec<&String> = lines.iter().filter(|l| l.starts_with("geo fix")).collect();
            assert_eq!(fixes.first().map(|s| s.as_str()), Some("geo fix -122 37 10 8 1943.84"), "{lines:?}");
            assert_eq!(fixes.last().map(|s| s.as_str()), Some("geo fix -122 37.001 20 8 0"), "{lines:?}");
            let status =
                crate::call_method(&mut f.s, "location_route", &json!({"device": "routegeo", "platform": "android"})).expect("status");
            assert_eq!(status["state"], "finished");
            let stopped =
                crate::call_method(&mut f.s, "location_route", &json!({"device": "routegeo", "platform": "android", "action": "stop"}));
            assert_eq!(stopped.expect("stop")["state"], "stopped");
            let idle = crate::call_method(&mut f.s, "location_route", &json!({"device": "routegeo", "platform": "android"})).expect("idle");
            assert_eq!(idle["state"], "idle");
            let err =
                crate::call_method(&mut f.s, "location_route", &json!({"device": "routegeo", "platform": "android", "action": "pause"}));
            assert!(err.expect_err("nothing to pause").contains("no route is playing"));
            for (p, says) in [
                (json!({"action": "rewind"}), "unknown action `rewind`"),
                (json!({"action": "pause", "points": [[1, 2]]}), "`pause` takes no route"),
                (json!({"points": [[1, 2]]}), "give `speed`"),
            ] {
                let mut p = p;
                p["device"] = json!("routegeo");
                p["platform"] = json!("android");
                let err = crate::call_method(&mut f.s, "location_route", &p).expect_err(&p.to_string());
                assert!(err.contains(says), "{p}: {err}");
            }
        }

        #[test]
        fn a_device_that_isnt_running_refuses_the_route() {
            let mut f = fixture("routeoff");
            drop(std::fs::remove_dir_all(f.root.join("running")));
            let p = json!({"device": "routeoff", "platform": "android", "points": [[1, 2], [1.001, 2]], "speed": 5});
            let err = crate::call_method(&mut f.s, "location_route", &p).expect_err("off");
            assert!(err.contains("isn't running") || err.contains("boot it first"), "{err}");
        }
    }
}
