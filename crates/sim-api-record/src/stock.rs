//! The stock path of `record_start` and `record_stop` on Android (#3436, backends #2428): the
//! device records itself with `adb shell screenrecord`, and the files it leaves become the
//! recording the native path writes (2 s fMP4 segments under `video/`, a manifest), so
//! `record_status`, `recording_frame` and the exporters read both alike.
//!
//! `screenrecord` ends at its own time limit (180 s), so a [`Chain`] starts the next file when one
//! ends, pulling each finished file off the device as it goes. `record_stop` interrupts the running
//! one with SIGINT, which makes `screenrecord` finalize its file, then pulls it. The chain is
//! driven by a clock it is handed ([`Chain::tick`]): the process's reaper thread ticks every stock
//! take once a second, and a test moves a fake clock and ticks. The pulled files are remuxed with
//! the host's ffmpeg to fragmented MP4 (`-c copy`, no re-encode), whose samples are cut into
//! segments by the same [`Segmenter`] the native path uses. What differs from the native path:
//! frame times are the encoder's own (`screenrecord` stamps each frame as the device composed it),
//! and there is no shared encoder and no network, perf, audio or device-state track. The last because the video's
//! times aren't the recording clock's: its first frame is put at 0, however long `screenrecord` took to draw it, and the time
//! between two files is left out, so a fold would be shown at another moment than it happened (#6295). A stock take has the lease a native one has
//! (`lease_s`, renewed by `record_status {id, lease_token}`, the server's exit ending it) and the logs
//! track (`logs/<source>.jsonl`, read as a native take's). Like a
//! native take it is the device's (#4189): `record_mark` and `record_status` find it by id or by
//! device, and the events track keeps the calls on the device and the markers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::clock::{ClockMap, GuestClock, SNAPSHOT_EVERY_NS, Snapshot};
use sim_encode::stream::AccessUnit;
use sim_recording::fmp4_read;
use sim_recording::recording::events::Event;
use sim_recording::recording::track::{DiskSink, TrackSink, append_row};
use sim_recording::recording::{Clock as RecordingClock, Device, EventsTrack, Origin, OriginKind, State, Transcode, Video, VideoState};

use super::logs::{self, LogSource, Tap};
use super::segments::{Segmenter, name_pictures};
use super::{CLOCK_SOURCE, Options, Recorders, take};
use crate::stream::Target;
use crate::transcode::Preset;

/// `screenrecord`'s own limit on one file, in seconds (`--time-limit` takes up to this).
pub(crate) const LIMIT_S: u64 = 180;
/// How long past the limit a file may keep running before the chain interrupts it.
const GRACE: Duration = Duration::from_secs(10);
/// How long a stopped `screenrecord` gets to finalize its file before its adb is killed.
const FINALIZE: Duration = Duration::from_secs(15);
/// How long one pull may take.
const PULL: Duration = Duration::from_secs(120);
/// Where on the device each file is written.
const REMOTE_DIR: &str = "/data/local/tmp";
/// The manifest's mark of a recording the stock path made (in `video`'s extra fields).
const MARK: &str = "backend";

/// The device's `screenrecord` file `n` of recording `id`.
pub(crate) fn remote_path(id: &str, n: u32) -> String {
    format!("{REMOTE_DIR}/simee-rec-{id}-{n}.mp4")
}

/// `screenrecord`'s arguments (after `adb shell`) for one file.
pub(crate) fn argv(bitrate: u32, size: Option<(u32, u32)>, remote: &str) -> Vec<String> {
    let mut args = vec!["screenrecord".to_owned(), "--bit-rate".into(), bitrate.to_string()];
    if let Some((w, h)) = size {
        args.extend(["--size".to_owned(), format!("{w}x{h}")]);
    }
    args.extend(["--time-limit".to_owned(), LIMIT_S.to_string(), remote.to_owned()]);
    args
}

/// The size to record a `screen` at: scaled to fit `max` on its longest side (never up), each side
/// even (the encoder wants it).
pub(crate) fn fit(screen: (u32, u32), max: Option<u32>) -> (u32, u32) {
    let (w, h) = screen;
    let (w, h) = match max {
        Some(m) if m > 0 && w.max(h) > m => {
            let scale = f64::from(m) / f64::from(w.max(h));
            ((f64::from(w) * scale).round() as u32, (f64::from(h) * scale).round() as u32)
        }
        _ => (w, h),
    };
    ((w & !1).max(2), (h & !1).max(2))
}

/// What the chain needs of the device: adb's `shell screenrecord`, `pull` and `rm`.
pub(crate) trait Screen: Send + Sync {
    /// Starts `adb shell <argv>`.
    fn spawn(&self, argv: &[String]) -> Result<Box<dyn Running>, String>;
    /// Sends SIGINT to the `screenrecord` writing `remote`.
    fn interrupt(&self, remote: &str) -> Result<(), String>;
    fn pull(&self, remote: &str, local: &Path) -> Result<(), String>;
    /// Best effort: a file left on the device is cleaned by the next boot.
    fn remove(&self, remote: &str);
}

/// A started `screenrecord`.
pub(crate) trait Running: Send {
    /// Whether it has ended (its time limit, an interrupt, a failure).
    fn exited(&mut self) -> Result<bool, String>;
    /// Waits for it to end, killing it after a while.
    fn wait(&mut self);
}

/// Finds a device's [`Screen`] by the id it is named by.
pub(crate) type Opener = dyn Fn(&str) -> Result<Box<dyn Screen>, String> + Send + Sync;

/// The host's: the `adb` binary on the running device (never simee's own client, which doesn't
/// hold a shell open: this is the stock path).
pub(crate) fn host_screen(device: &str) -> Result<Box<dyn Screen>, String> {
    let android = sim_android::Android::from_env();
    Ok(Box::new(AdbScreen(android.device(device)?.adb_stock(&android)?)))
}

struct AdbScreen(sim_android::apps::Adb);

impl Screen for AdbScreen {
    fn spawn(&self, argv: &[String]) -> Result<Box<dyn Running>, String> {
        let adb = self.0.binary()?;
        let child = Command::new(adb)
            .args(["-s", &self.0.serial, "shell"])
            .args(argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't run {}: {e}", adb.display()))?;
        Ok(Box::new(AdbRunning(child)))
    }

    fn interrupt(&self, remote: &str) -> Result<(), String> {
        let command = format!("pkill -SIGINT -f {}", sim_android::apps::shell_quote(remote));
        self.0.shell_output(&command, self.0.deadlines.query).map(drop)
    }

    fn pull(&self, remote: &str, local: &Path) -> Result<(), String> {
        self.0.pull_file(remote, local, PULL)
    }

    fn remove(&self, remote: &str) {
        let _ = self.0.shell_output(&format!("rm -f {}", sim_android::apps::shell_quote(remote)), self.0.deadlines.query);
    }
}

struct AdbRunning(Child);

impl Running for AdbRunning {
    fn exited(&mut self) -> Result<bool, String> {
        self.0.try_wait().map(|s| s.is_some()).map_err(|e| format!("adb shell screenrecord: {e}"))
    }

    fn wait(&mut self) {
        let deadline = Instant::now() + FINALIZE;
        while Instant::now() < deadline {
            if self.exited().unwrap_or(true) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The file being recorded on the device.
struct Segment {
    proc: Box<dyn Running>,
    remote: String,
    started: Duration,
    interrupted: bool,
}

/// Records file after file until stopped: what `record_start` runs and `record_stop` ends.
pub(crate) struct Chain {
    screen: Box<dyn Screen>,
    id: String,
    bitrate: u32,
    size: Option<(u32, u32)>,
    /// Where pulled files go.
    dir: PathBuf,
    next: u32,
    running: Option<Segment>,
    pulled: Vec<PathBuf>,
    /// Why the chain stopped before it was asked to.
    failed: Option<String>,
}

impl Chain {
    /// A chain recording `id` into `dir`, and its first file started at `now`.
    pub(crate) fn begin(
        screen: Box<dyn Screen>,
        id: &str,
        bitrate: u32,
        size: Option<(u32, u32)>,
        dir: &Path,
        now: Duration,
    ) -> Result<Chain, String> {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut chain = Chain {
            screen,
            id: id.to_owned(),
            bitrate,
            size,
            dir: dir.to_owned(),
            next: 0,
            running: None,
            pulled: Vec::new(),
            failed: None,
        };
        chain.spawn(now)?;
        Ok(chain)
    }

    fn spawn(&mut self, now: Duration) -> Result<(), String> {
        let remote = remote_path(&self.id, self.next);
        let proc = self.screen.spawn(&argv(self.bitrate, self.size, &remote))?;
        self.next += 1;
        self.running = Some(Segment { proc, remote, started: now, interrupted: false });
        Ok(())
    }

    /// Waits for the running file to end and pulls it.
    fn close(&mut self) -> Result<(), String> {
        let Some(mut seg) = self.running.take() else { return Ok(()) };
        seg.proc.wait();
        let local = self.dir.join(format!("part-{:04}.mp4", self.pulled.len()));
        let pulled = self.screen.pull(&seg.remote, &local);
        self.screen.remove(&seg.remote);
        pulled.map_err(|e| format!("pulling {}: {e}", seg.remote))?;
        self.pulled.push(local);
        Ok(())
    }

    /// Moves the chain to `now` (since its recording began): a file that has ended is pulled and the
    /// next one started; one that outlives its limit by [`GRACE`] is interrupted. A failure ends the
    /// chain (what was pulled stays); `record_stop` reports it.
    pub(crate) fn tick(&mut self, now: Duration) {
        if self.failed.is_some() {
            return;
        }
        let Some(seg) = self.running.as_mut() else { return };
        let ended = match seg.proc.exited() {
            Ok(ended) => ended,
            Err(e) => {
                self.failed = Some(e);
                return;
            }
        };
        if ended {
            let step = self.close().and_then(|()| self.spawn(now));
            if let Err(e) = step {
                self.failed = Some(e);
            }
        } else if !seg.interrupted && now.saturating_sub(seg.started) >= Duration::from_secs(LIMIT_S) + GRACE {
            seg.interrupted = true;
            let remote = seg.remote.clone();
            if let Err(e) = self.screen.interrupt(&remote) {
                self.failed = Some(e);
            }
        }
    }

    /// Ends the chain: SIGINT to the running file, which finalizes it, then the pull. The files
    /// pulled in all, in order, and why the chain failed if it did.
    pub(crate) fn finish(&mut self) -> (Vec<PathBuf>, Option<String>) {
        if let Some(seg) = self.running.as_mut()
            && let Err(e) = self.screen.interrupt(&seg.remote)
        {
            self.failed.get_or_insert(e);
        }
        if let Err(e) = self.close() {
            self.failed.get_or_insert(e);
        }
        (std::mem::take(&mut self.pulled), self.failed.take())
    }
}

/// How long a `record_stop` on a take another stop is finishing waits for it: a pull, then a remux.
const STOP_WAIT: Duration = Duration::from_secs(600);
/// How long the server's exit waits for stops that are running: as long as one stop may take (a
/// stock stop was measured at 135 s and more, and leaving earlier leaves the recording crashed).
pub const SHUTDOWN_WAIT: Duration = STOP_WAIT;

/// A stop in progress, which a second `record_stop` of the same take waits on.
#[derive(Default)]
pub(super) struct Stopping {
    done: Mutex<Option<Result<Value, String>>>,
    ended: std::sync::Condvar,
}

impl Stopping {
    fn is_done(&self) -> bool {
        self.done.lock().unwrap_or_else(|p| p.into_inner()).is_some()
    }

    fn finish(&self, result: Result<Value, String>) {
        *self.done.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
        self.ended.notify_all();
    }

    fn wait(&self, bound: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + bound;
        let mut done = self.done.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(result) = done.as_ref() {
                return result.clone();
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return Err("the recording is still being stopped: ask again with `record_status`".into());
            };
            done = self.ended.wait_timeout(done, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

/// Ends a stop's entry in the being-stopped list when the stop returns or unwinds. A stop that
/// panicked answers its waiters with an error.
struct LeaveStopping<'a> {
    rec: &'a Recorders,
    id: &'a str,
    ending: &'a Stopping,
}

impl Drop for LeaveStopping<'_> {
    fn drop(&mut self) {
        if !self.ending.is_done() {
            self.ending.finish(Err(format!("the stop of recording `{}` panicked: its files may be unfinished", self.id)));
        }
        self.rec.stopping().remove(self.id);
    }
}

/// A recording of this process made by the stock path.
pub(super) struct StockTake {
    pub id: String,
    pub device: String,
    name: String,
    pub dir: PathBuf,
    /// The recording clock's zero on the host's monotonic clock, and that clock.
    origin_mono_ns: u64,
    mono: fn() -> u64,
    wall: fn() -> u64,
    /// `events.jsonl`: the calls on the device and the markers (#4189).
    events: Mutex<DiskSink>,
    /// Set under the events lock when the take is finished: a line fed after it is dropped.
    finished: AtomicBool,
    /// When the chain's clock is zero.
    epoch: Instant,
    chain: Mutex<Chain>,
    /// The live lock of the recording's directory, held until it is finished.
    live: Mutex<Option<fs::File>>,
    keep: bool,
    /// How long it lives without a `record_status` carrying its token (`None`: no lease).
    lease: Option<Duration>,
    lease_until: Mutex<Option<Instant>>,
    max_duration: Option<Duration>,
    token: String,
    /// What the take says of itself beyond the manifest's: `lease_lapsed`, a log source that failed.
    warnings: Mutex<Vec<String>>,
    /// Set when the lease reaper hands the take to a thread that stops it: once only.
    lapsing: AtomicBool,
    /// The log tap's sources, each with its `logs/<source>.jsonl`.
    logs: Mutex<Vec<(Tap, DiskSink)>>,
    /// What maps the log lines' own stamps onto the recording clock.
    clock: Mutex<ClockMap>,
    guest: Mutex<GuestClock>,
    preset: Preset,
    max_size_requested: u32,
    fps: u32,
}

impl StockTake {
    /// Whether its files are still being made. One whose chain is busy (a pull) is.
    pub(super) fn running(&self) -> bool {
        self.chain.try_lock().map_or(true, |c| c.failed.is_none())
    }

    /// This take's chain, moved to what `now` says, and its logs written.
    fn tick(&self, now: Instant) {
        // A stop holds the chain while it finalizes and pulls: a tick doesn't wait behind it.
        match self.chain.try_lock() {
            Ok(mut chain) => chain.tick(now.saturating_duration_since(self.epoch)),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().tick(now.saturating_duration_since(self.epoch)),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        self.drain_logs();
        let t = i64::try_from(self.now_ns()).unwrap_or(i64::MAX);
        for (_, sink) in self.logs.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            sink.tick(t);
        }
    }

    fn warn(&self, w: String) {
        let mut warnings = self.warnings.lock().unwrap_or_else(|p| p.into_inner());
        if !warnings.contains(&w) {
            warnings.push(w);
        }
    }

    pub fn lease_until(&self) -> Option<Instant> {
        *self.lease_until.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// When `max_duration_s` is up.
    pub fn ends_at(&self) -> Option<Instant> {
        self.max_duration.map(|d| self.epoch + d)
    }

    /// Renews the lease from `now`; a take with none is unchanged.
    fn renew(&self, now: Instant) {
        if let Some(lease) = self.lease {
            *self.lease_until.lock().unwrap_or_else(|p| p.into_inner()) = Some(now + lease);
        }
    }

    /// When the take began, on the host's monotonic clock: what orders takes of one device.
    pub fn started_ns(&self) -> u64 {
        self.origin_mono_ns
    }

    /// Whether the lease reaper has handed it to its stop.
    pub fn is_lapsing(&self) -> bool {
        self.lapsing.load(Ordering::SeqCst)
    }

    pub fn token_matches(&self, token: &str) -> bool {
        self.token == token
    }

    /// Starts reading the device's log sources; what can't be read is a warning.
    fn start_logs(&self, sources: Vec<LogSource>) -> Vec<sim_recording::recording::LogTrack> {
        let mut taps = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        let mut tracks = Vec::new();
        for source in sources {
            let file = logs::file(&source.name);
            let opened = DiskSink::open(&self.dir.join(&file)).map_err(|e| format!("{file}: {e}"));
            match opened.and_then(|sink| Tap::start(source, self.mono).map(|tap| (tap, sink))) {
                Ok((tap, sink)) => {
                    tracks.push(tap.track(0));
                    taps.push((tap, sink));
                }
                Err(e) => self.warn(format!("error: logs: {e}")),
            }
        }
        tracks
    }

    /// Writes the log lines staged since the last drain, and the warnings they raised.
    fn drain_logs(&self) {
        let map = self.clock.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let guest = *self.guest.lock().unwrap_or_else(|p| p.into_inner());
        let mut taps = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        for (tap, sink) in taps.iter_mut() {
            for w in tap.drain(sink, self.origin_mono_ns, &map, &guest).warnings {
                self.warn(w);
            }
            if let Some(e) = sink.error() {
                self.warn(format!("error: {}: {e}", logs::file(&tap.name)));
            }
        }
    }

    /// Reads the clocks together, as a native take's tick does: whether the map has a new snapshot
    /// (the host slept, its clock was set, or a minute passed). `end` always takes one.
    fn read_clocks(&self, end: bool) -> bool {
        let (mono, unix) = ((self.mono)(), (self.wall)());
        let mut map = self.clock.lock().unwrap_or_else(|p| p.into_inner());
        if map.observe(unix, mono).is_some() {
            return true;
        }
        let due = end || map.due(mono, SNAPSHOT_EVERY_NS);
        if due {
            map.add_snapshot(Snapshot { mono_ns: mono, unix_ns: unix });
        }
        due
    }

    fn snapshots(&self) -> Vec<Snapshot> {
        self.clock.lock().unwrap_or_else(|p| p.into_inner()).snapshots.clone()
    }

    /// Ends the log sources and writes their last lines: the tracks with their counts.
    fn close_logs(&self) -> Vec<sim_recording::recording::LogTrack> {
        for (tap, _) in self.logs.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            tap.stop(logs::STOP_WAIT);
        }
        self.drain_logs();
        // The files are closed: a tick still under way writes no more.
        let mut taps = std::mem::take(&mut *self.logs.lock().unwrap_or_else(|p| p.into_inner()));
        taps.iter_mut()
            .map(|(tap, sink)| {
                sink.flush();
                tap.track(sink.lines())
            })
            .collect()
    }

    fn events(&self) -> std::sync::MutexGuard<'_, DiskSink> {
        self.events.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The recording clock now.
    pub fn now_ns(&self) -> u64 {
        (self.mono)().saturating_sub(self.origin_mono_ns)
    }

    /// Appends a marker at the recording clock's now: its time and the track's lines.
    fn append_marker(&self, label: &str, src: &str) -> Result<(u64, u64), String> {
        let t = self.now_ns();
        let event = Event {
            t: i64::try_from(t).unwrap_or(i64::MAX),
            d_ns: None,
            track: "marker".into(),
            kind: "marker".into(),
            src: src.into(),
            args: json!({"label": label}),
            ok: None,
        };
        let mut sink = self.events();
        if self.finished.load(Ordering::SeqCst) {
            return Err(format!("recording `{}` is stopping", self.id));
        }
        append_row(&mut *sink, &event).map_err(|e| e.to_string())?;
        sink.mark(event.t);
        sink.flush();
        if let Some(e) = sink.error() {
            return Err(format!("events.jsonl: {e}"));
        }
        Ok((t, sink.lines()))
    }

    /// Appends an events line (`record_feed`'s, a call's) at the recording's time for `mono_ns`;
    /// the stock path keeps no other fed track.
    pub fn feed(&self, track: &str, mono_ns: u64, body: &Value) -> Result<(), String> {
        if track != "events" {
            return Ok(());
        }
        let t = i64::try_from(mono_ns.saturating_sub(self.origin_mono_ns)).unwrap_or(i64::MAX);
        let line = take::splice(&format!("{{\"t\":{t}"), body)?;
        let mut sink = self.events();
        if self.finished.load(Ordering::SeqCst) {
            return Ok(());
        }
        sink.append(t, line.as_bytes());
        // Written now: no worker flushes a stock take, and a call costs far more than the write.
        sink.flush();
        sink.error().map_or(Ok(()), |e| Err(format!("events.jsonl: {e}")))
    }

    /// Closes the events track: its lines.
    fn close_events(&self) -> u64 {
        let mut sink = self.events();
        self.finished.store(true, Ordering::SeqCst);
        sink.flush();
        sink.lines()
    }

    /// What `record_status` says of it while it runs, in the shape of a native take's.
    pub fn status(&self, markers: u64) -> Value {
        let (size, failed) = {
            let chain = self.chain.lock().unwrap_or_else(|p| p.into_inner());
            (chain.size, chain.failed.clone())
        };
        let mut v = json!({
            "id": self.id,
            "device": self.device,
            "name": self.name,
            "dir": self.dir,
            "state": "recording",
            "backend": "stock",
            "t_ns": self.now_ns(),
            "keep": self.keep,
            "shared_encoder": false,
            "video": {"state": "stock", "width": size.map(|s| s.0), "height": size.map(|s| s.1), "fps_max": self.fps},
            "span": {"t0_ns": 0, "t1_ns": self.now_ns()},
            "markers": markers,
            "lease_s": self.lease.map(|l| l.as_secs()),
            "warnings": self.warnings.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        });
        if let Some(e) = failed {
            v["error"] = json!(e);
        }
        super::status::without_home(v)
    }
}

/// The host's ffmpeg, or why there is none.
pub(super) fn host_ffmpeg() -> Result<PathBuf, String> {
    ffmpeg_path(&sim_core::ffmpeg::status())
}

/// The ffmpeg that remuxes, or the error that names it.
fn ffmpeg_path(status: &sim_core::ffmpeg::Status) -> Result<PathBuf, String> {
    match status {
        sim_core::ffmpeg::Status::Found(r) => Ok(r.path.clone()),
        sim_core::ffmpeg::Status::Missing { why } | sim_core::ffmpeg::Status::Unanswered { why } => Err(format!(
            "the stock recorder needs ffmpeg to cut screenrecord's files into segments, and {why}; {}",
            sim_core::ffmpeg::install_hint_for(std::env::consts::OS)
        )),
    }
}

impl Recorders {
    /// Whether the stock path can run here: ffmpeg is found, and the device's adb is. Does no work on the device.
    pub(super) fn stock_check(&self, target: &Target) -> Result<(PathBuf, Box<dyn Screen>), String> {
        let ffmpeg = self.find_stock_ffmpeg()?;
        let opener = self.screens.read().unwrap_or_else(|p| p.into_inner()).clone();
        Ok((ffmpeg, opener(&target.udid)?))
    }

    /// `record_start`'s stock path: the recording is created and the first file started.
    pub(super) fn start_stock(
        &self,
        options: &Options,
        target: &Target,
        (_ffmpeg, screen): (PathBuf, Box<dyn Screen>),
        screen_note: Option<String>,
    ) -> Result<Value, String> {
        let screen_size = self.ask_screen(target);
        self.recover_dead(&target.udid);
        self.make_room()?;
        // Reads AVDs, all of them for a phone: before the clock starts, which the video's first frame is put at.
        let displays = self.displays_of(target);
        let (origin_mono, origin_unix) = ((self.mono)(), (self.wall)());
        let clock = RecordingClock::start(CLOCK_SOURCE, origin_mono, origin_unix);
        let device = Device {
            id: target.udid.clone(),
            name: target.name.clone(),
            platform: Some(target.platform),
            form_factor: None,
            sub_platform: None,
            runtime: None,
            screen: None,
            displays,
            ..Default::default()
        };
        let (recording, live) = self
            .store
            .create_with(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock, take::hold_live)
            .map_err(|e| format!("recording: {e}"))?;
        let (id, dir) = (recording.manifest.id.clone(), recording.dir.clone());
        let discard = |why: String| {
            let _ = self.store.delete_held(&target.udid, &id);
            why
        };
        let hold = self.hold_from_start(&target.udid, &id, options.hold_s).map_err(discard)?;
        let keep = options.keep.unwrap_or(recording.manifest.keep);
        if keep != recording.manifest.keep {
            self.store.update(&target.udid, &id, |m| m.keep = keep).map_err(|e| discard(format!("manifest: {e}")))?;
        }
        let size = target.screen.map(|s| fit(s, options.max_size));
        let events = DiskSink::open(&dir.join("events.jsonl")).map_err(|e| discard(format!("events.jsonl: {e}")))?;
        let epoch = self.clock.now();
        let chain = Chain::begin(screen, &id, options.bitrate, size, &dir.join("stock"), Duration::ZERO).map_err(discard)?;
        let take = Arc::new(StockTake {
            id: id.clone(),
            device: target.udid.clone(),
            name: target.name.clone(),
            dir: dir.clone(),
            origin_mono_ns: origin_mono,
            mono: self.mono,
            wall: self.wall,
            events: Mutex::new(events),
            finished: AtomicBool::new(false),
            epoch,
            chain: Mutex::new(chain),
            live: Mutex::new(Some(live)),
            keep,
            lease: options.lease,
            lease_until: Mutex::new(options.lease.map(|l| epoch + l)),
            max_duration: options.max_duration,
            token: sim_core::entropy::hex(16).map_err(|e| discard(e.to_string()))?,
            warnings: Mutex::default(),
            lapsing: AtomicBool::new(false),
            logs: Mutex::default(),
            clock: Mutex::new(ClockMap { snapshots: recording.manifest.clock.snapshots.clone() }),
            guest: Mutex::default(),
            preset: options.preset,
            max_size_requested: options.max_size.unwrap_or(0),
            fps: options.fps,
        });
        if options.logs {
            // The pair comes first, so the first lines drained map through it.
            match self.guest_pair_for(&target.udid, target.platform) {
                Ok(Some(pair)) => {
                    let guest = {
                        let mut g = take.guest.lock().unwrap_or_else(|p| p.into_inner());
                        g.monotonic_pair = Some(pair);
                        *g
                    };
                    let _ = self.store.update(&target.udid, &id, |m| m.clock.guest = Some(guest));
                }
                Ok(None) => {}
                Err(e) => take.warn(format!("error: guest clock: {e}")),
            }
            match self.log_sources_for(target) {
                Ok(sources) => {
                    let tracks = take.start_logs(sources);
                    let _ = self.store.update(&target.udid, &id, |m| m.tracks.logs.extend(tracks));
                }
                Err(e) => take.warn(format!("error: logs: {e}")),
            }
        }
        self.note_screen(&target.udid, &id, &screen_size);
        let token = take.token.clone();
        self.stock().insert(id.clone(), take);
        let mut started = json!({
            "id": id,
            "lease_token": token,
            "state": "recording",
            "shared_encoder": false,
            "device": target.udid,
            "lease_s": options.lease.map(|l| l.as_secs()),
            "max_duration_s": options.max_duration.map(|d| d.as_secs()),
            "max_size": size.map(|(w, h)| w.max(h)),
            "segment_s": LIMIT_S,
            "dir": dir,
        });
        if let Some((w, h)) = size {
            started["size"] = json!(format!("{w}x{h}"));
        }
        if let Some(hold) = hold {
            started["hold"] = hold;
        }
        if let Some(note) = screen_note {
            started["screen_note"] = json!(note);
        }
        Ok(started)
    }

    /// Moves every stock take's chain to the clock's now: the reaper's second tick. A take whose
    /// lease lapsed is ended, marked with why, on a thread of its own: its stop (the finalize, the
    /// pull, the remux) can take minutes, and the other takes' restarts and the caller don't wait.
    pub(super) fn tick_stock(&self) {
        let now = self.clock.now();
        let takes: Vec<Arc<StockTake>> = self.stock().values().cloned().collect();
        for take in takes {
            // A take handed to its stop is the stop's: ticking it could pull a file under it.
            if take.lapsing.load(Ordering::SeqCst) {
                continue;
            }
            if take.read_clocks(false) {
                let snapshots = take.snapshots();
                let _ = self.store.update(&take.device, &take.id, |m| {
                    // A stop that got in before has written them all.
                    if m.state == State::Recording {
                        m.clock.snapshots = snapshots;
                    }
                });
            }
            take.tick(now);
            let past = |at: Option<Instant>| at.is_some_and(|at| at <= now);
            if (past(take.ends_at()) || past(take.lease_until())) && !take.lapsing.swap(true, Ordering::SeqCst) {
                if let (Some(max), true) = (take.max_duration, past(take.ends_at())) {
                    take.warn(super::max_duration_note(max));
                } else if let Some(lease) = take.lease {
                    take.warn(format!("lease_lapsed: no record_status with the lease token for {} s", lease.as_secs()));
                }
                let me = self.me.clone();
                let id = take.id.clone();
                let spawned = std::thread::Builder::new().name("simee-record-stock-lapse".into()).spawn(move || {
                    if let Some(rec) = me.upgrade() {
                        let _ = rec.stop_stock(&id);
                    }
                });
                if spawned.is_err() {
                    take.lapsing.store(false, Ordering::SeqCst);
                }
            }
        }
    }

    /// `record_status {id, lease_token}` of a stock take: a matching token renews its lease.
    pub(super) fn renew_stock(&self, take: &StockTake, token: &str) -> Result<(), String> {
        if !take.token_matches(token) {
            return Err(format!("the lease_token doesn't match recording `{}`: only the one that started it renews its lease", take.id));
        }
        take.renew(self.clock.now());
        Ok(())
    }

    /// Whether `id` is a stock take of this process still running.
    pub(super) fn is_stock_take(&self, id: &str) -> bool {
        // In this order: a take moves from the map to `stopping` under `stopping`'s lock.
        self.stock().contains_key(id) || self.stopping().contains_key(id)
    }

    /// The stock take `id` of this process.
    pub(super) fn stock_take(&self, id: &str) -> Option<Arc<StockTake>> {
        self.stock().get(id).cloned()
    }

    /// The stock takes of this process on any of `devices`, oldest first.
    pub(super) fn stock_on(&self, devices: &[String]) -> Vec<Arc<StockTake>> {
        let mut takes: Vec<Arc<StockTake>> = self.stock().values().filter(|t| devices.contains(&t.device)).cloned().collect();
        takes.sort_by(|a, b| a.id.cmp(&b.id));
        takes
    }

    /// `record_mark` on a stock take: the marker, and the manifest's count.
    pub(super) fn mark_stock(&self, take: &StockTake, label: &str, src: &str) -> Result<u64, String> {
        let (t, lines) = take.append_marker(label, src)?;
        self.store
            .update(&take.device, &take.id, |m| {
                m.markers += 1;
                m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count: lines, ..Default::default() });
            })
            .map_err(|e| format!("manifest: {e}"))?;
        Ok(t)
    }

    /// `record_status` of a running stock take.
    pub(super) fn stock_status(&self, take: &StockTake) -> Value {
        let markers = self.read(&take.id).map_or(0, |(_, m)| m.markers);
        take.status(markers)
    }

    /// `record_stop`'s stock path: SIGINT, the pull, and the files made into the recording.
    pub(super) fn stop_stock(&self, id: &str) -> Result<Value, String> {
        let (take, ending) = {
            let mut stopping = self.stopping();
            // Another stop (the lease's, or a call's) is finishing it: its answer is this one's.
            if let Some(other) = stopping.get(id).cloned() {
                drop(stopping);
                return other.wait(STOP_WAIT);
            }
            let take = self.stock().remove(id).ok_or_else(|| format!("recording `{id}` isn't a stock take of this process"))?;
            let ending = Arc::new(Stopping::default());
            stopping.insert(id.to_owned(), ending.clone());
            (take, ending)
        };
        // Leaves the being-stopped list however the stop ends, a panic included: a take left there
        // would read as running for good, and make the server's exit wait out its whole bound.
        let _leave = LeaveStopping { rec: self, id, ending: &ending };
        let result = self.stop_taken(&take);
        // The manifest is written: a reader that finds the id gone finds the recording finished.
        ending.finish(result.clone());
        result
    }

    /// The stop of a take already out of the map.
    fn stop_taken(&self, take: &StockTake) -> Result<Value, String> {
        let id = take.id.as_str();
        // Before the pull, which can take minutes: this is where the recording ends.
        take.read_clocks(true);
        let (files, failed) = take.chain.lock().unwrap_or_else(|p| p.into_inner()).finish();
        let finished = self.finish_stock(take, &files, failed);
        // Dropped last: a reader that finds the manifest finished never finds it held.
        drop(take.live.lock().unwrap_or_else(|p| p.into_inner()).take());
        self.release_if_idle(&take.device);
        finished?;
        if let Ok(limits) = &self.limits {
            let _ = self.store.prune(limits.quota);
        }
        if self.transcode_worker && self.host.holds_across_calls() {
            crate::transcode::kick(self.store.root().to_owned());
        }
        crate::files::settle_soon(&self.store, &take.device, id);
        let (device, manifest) = self.read(id)?;
        self.answered(&device, manifest, false)
    }

    /// Cuts the pulled `files` into `video/` and completes the manifest; with nothing to cut, the
    /// recording is deleted and the failure is the answer.
    fn finish_stock(&self, take: &StockTake, files: &[PathBuf], failed: Option<String>) -> Result<(), String> {
        let (id, device) = (&take.id, &take.device);
        let count = take.close_events();
        let log_tracks = take.close_logs();
        let snapshots = take.snapshots();
        let notes = take.warnings.lock().unwrap_or_else(|p| p.into_inner()).clone();
        // What the take itself found, beside the events and logs: in the manifest however it ended.
        let common = |m: &mut sim_recording::recording::Manifest| {
            m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count, ..Default::default() });
            for track in &log_tracks {
                m.tracks.logs.retain(|l| l.source != track.source);
                m.tracks.logs.push(track.clone());
            }
            m.clock.snapshots = snapshots.clone();
            crate::client_tracks::recount(&take.dir, m);
            for w in notes.iter().map(|w| crate::transcode::masked(w, Some(&take.dir))) {
                if !m.warnings.contains(&w) {
                    m.warnings.push(w);
                }
            }
        };
        let warn = |why: &str| {
            let _ = self.store.update(device, id, |m| {
                m.state = State::Partial;
                m.warnings.push(format!("error: {}", crate::transcode::masked(why, Some(&take.dir))));
                common(m);
            });
        };
        let written = self.find_stock_ffmpeg().and_then(|ffmpeg| write_video(&ffmpeg, files, &take.dir));
        let written = match written {
            Ok(written) => written,
            Err(e) => {
                let why = failed.map_or(e.clone(), |f| format!("{f}; {e}"));
                if !files.is_empty() {
                    warn(&why);
                    return Err(format!("recording `{id}`: {why}"));
                }
                // One that somebody holds stays, without a video, until simee makes room.
                return match self.store.delete(device, id) {
                    Err(stays) if take.dir.exists() => {
                        warn(&why);
                        let _ = self.store.update(device, id, |m| m.keep = false);
                        Err(format!("recording `{id}`: {why}. It still exists, without a video: {stays}"))
                    }
                    _ => Err(format!("recording `{id}`: {why}")),
                };
            }
        };
        let (width, height) = (written.width, written.height);
        let _ = self.store.update(device, id, |m| {
            m.span.t0_ns = 0;
            m.span.t1_ns = written.end_ns;
            let mut video = Video {
                state: VideoState::Segments,
                codec: "h264".into(),
                width,
                height,
                max_size: width.max(height),
                max_size_requested: take.max_size_requested,
                fps_max: take.fps,
                keyframe_interval_ms: 1000,
                bytes: written.bytes,
                transcode: Some(Transcode { preset: take.preset.as_str().into(), ..Transcode::default() }),
                ..Video::default()
            };
            video.extra.insert(MARK.into(), json!("stock"));
            m.transcode_off = take.preset == Preset::Off;
            m.video = Some(video);
            name_pictures(&take.dir, m);
            common(m);
            m.keep = take.keep;
            if let Some(why) = &failed {
                m.warnings.push(format!("error: the chain ended early: {}", crate::transcode::masked(why, Some(&take.dir))));
            }
            m.state = if failed.is_some() { State::Partial } else { State::Complete };
        });
        Ok(())
    }

    /// Whether the recording `id` was made by the stock path, read from its manifest.
    pub(super) fn made_by_stock(&self, id: &str) -> bool {
        self.read(id).ok().and_then(|(_, m)| m.video).is_some_and(|v| v.extra.get(MARK).and_then(Value::as_str) == Some("stock"))
    }

    /// Ends every stock take of this process, finishing its files: for the server's exit.
    pub(super) fn stop_all_stock(&self) {
        // One deadline for the takes this stops itself and the lease stops already running.
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let ids: Vec<String> = self.stock().keys().cloned().collect();
        let mut named = ids.clone();
        named.extend(self.stopping().keys().cloned());
        if named.is_empty() {
            return;
        }
        // The exit can take minutes: say what it is finishing (the log, never stdout: that is the
        // protocol in `simee mcp`).
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: finishing recording(s) {} before exiting (up to {} s)", named.join(", "), SHUTDOWN_WAIT.as_secs()),
        );
        // Each stop on a thread of its own, so one slow pull doesn't spend the others' time.
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(ids.len()));
        for id in ids {
            let done = pending.clone();
            let stop = move |rec: &Recorders, id: &str| {
                // Lowered however the stop ends, a panic included: a count left up would make the
                // exit wait out its whole bound.
                let _lower = LowerPending(&done);
                let _ = rec.stop_stock(id);
            };
            match self.me.upgrade() {
                Some(rec) => {
                    let (rec2, id2) = (rec.clone(), id.clone());
                    let stop2 = stop.clone();
                    if std::thread::Builder::new().name("simee-record-stock-exit".into()).spawn(move || stop2(&rec2, &id2)).is_err() {
                        stop(&rec, &id);
                    }
                }
                None => stop(self, &id),
            }
        }
        if !self.wait_until(deadline, &pending) {
            let mut left: Vec<String> = self.stock().keys().cloned().collect();
            left.extend(self.stopping().keys().cloned());
            sim_core::serve_log::warn(
                "sim_api",
                &format!(
                    "simee: exiting after {} s with recording(s) {} still being stopped: they may be left unfinished",
                    SHUTDOWN_WAIT.as_secs(),
                    left.join(", ")
                ),
            );
        }
    }

    /// Waits up to `bound` for the stops running (a lease's, on its own thread) to finish their
    /// recordings; leaving sooner would leave them crashed. False if some were still running.
    /// (Tests wait with a bound of their own.)
    #[cfg(test)]
    pub(super) fn wait_for_stops(&self, bound: Duration) -> bool {
        self.wait_until(Instant::now() + bound, &std::sync::atomic::AtomicUsize::new(0))
    }

    /// Waits until `deadline` for no stop to be running and `pending` stops not yet begun to be 0.
    fn wait_until(&self, deadline: Instant, pending: &std::sync::atomic::AtomicUsize) -> bool {
        while pending.load(Ordering::SeqCst) > 0 || !self.stopping().is_empty() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

/// Lowers a count of stops pending by one when dropped: once, whether the stop returns, errs or panics.
struct LowerPending<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for LowerPending<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What [`write_video`] wrote.
struct Written {
    bytes: u64,
    end_ns: u64,
    width: u32,
    height: u32,
}

/// Remuxes each of `files` to fragmented MP4 with `ffmpeg` and cuts their samples into
/// `<take_dir>/video/`, the files one after another on one timeline.
fn write_video(ffmpeg: &Path, files: &[PathBuf], take_dir: &Path) -> Result<Written, String> {
    if files.is_empty() {
        return Err("screenrecord left no file to pull".into());
    }
    let mut segmenter: Option<Segmenter> = None;
    let (mut size, mut offset_ns, mut last_end) = ((0, 0), 0u64, 0u64);
    for file in files {
        let out = file.with_extension("frag.mp4");
        remux(ffmpeg, file, &out)?;
        let bytes = fs::read(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        let (init, fragments) = split(&bytes)?;
        let init = fmp4_read::read_init(init).map_err(|e| format!("{}: {}", file.display(), e.0))?;
        let mut base: Option<u64> = None;
        for fragment in fragments {
            let seg = fmp4_read::read_segment(fragment).map_err(|e| format!("{}: {}", file.display(), e.0))?;
            for sample in &seg.samples {
                let first = *base.get_or_insert(sample.ticks);
                let ns = ticks_ns(sample.ticks.saturating_sub(first), init.timescale);
                let data = fmp4_read::access_unit(&init, fragment, sample).map_err(|e| format!("{}: {}", file.display(), e.0))?;
                let unit = Arc::new(AccessUnit {
                    data,
                    pts: Duration::from_nanos(offset_ns + ns),
                    keyframe: sample.keyframe,
                    heartbeat: false,
                    encode_time: Duration::ZERO,
                });
                if segmenter.is_none() {
                    if !unit.keyframe {
                        continue;
                    }
                    let (made, picture) = Segmenter::create(take_dir, &unit)?;
                    size = picture;
                    segmenter = Some(made);
                }
                if let Some(s) = segmenter.as_mut() {
                    s.push(unit, offset_ns + ns)?;
                }
                last_end = offset_ns + ns + ticks_ns(u64::from(sample.duration), init.timescale);
            }
        }
        offset_ns = last_end;
        let _ = fs::remove_file(&out);
        let _ = fs::remove_file(file);
    }
    let mut segmenter = segmenter.ok_or("screenrecord's files hold no keyframe")?;
    segmenter.seal(last_end)?;
    let _ = fs::remove_dir(take_dir.join("stock"));
    Ok(Written { bytes: segmenter.bytes, end_ns: segmenter.end_ns, width: size.0, height: size.1 })
}

fn ticks_ns(ticks: u64, timescale: u32) -> u64 {
    u64::try_from(u128::from(ticks) * 1_000_000_000 / u128::from(timescale.max(1))).unwrap_or(u64::MAX)
}

/// `ffmpeg -c copy` of `input` into one fragmented MP4 (an `ftyp` and `moov`, then `moof` and
/// `mdat` per keyframe), the layout [`split`] reads.
fn remux(ffmpeg: &Path, input: &Path, output: &Path) -> Result<(), String> {
    let run = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(input)
        .args(["-an", "-sn", "-c:v", "copy", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4"])
        .arg(output)
        .output()
        .map_err(|e| format!("couldn't run {}: {e}", ffmpeg.display()))?;
    if run.status.success() {
        return Ok(());
    }
    Err(format!("ffmpeg couldn't read {}: {}", input.display(), String::from_utf8_lossy(&run.stderr).trim()))
}

/// A fragmented MP4's init (`ftyp` and `moov`) and each fragment (`moof` through its `mdat`).
fn split(data: &[u8]) -> Result<(&[u8], Vec<&[u8]>), String> {
    let (mut at, mut init_end, mut fragment_start) = (0usize, None, None);
    let mut fragments = Vec::new();
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        if size < 8 || at + size > data.len() {
            return Err("ffmpeg's fragmented MP4 has a box that runs past its end".into());
        }
        match &data[at + 4..at + 8] {
            b"moov" => init_end = Some(at + size),
            b"moof" => fragment_start = Some(at),
            b"mdat" => {
                if let Some(start) = fragment_start.take() {
                    fragments.push(&data[start..at + size]);
                }
            }
            _ => {}
        }
        at += size;
    }
    let init = init_end.map(|end| &data[..end]).ok_or("ffmpeg's fragmented MP4 has no moov")?;
    Ok((init, fragments))
}

#[cfg(test)]
#[path = "stock_tests.rs"]
mod tests;
