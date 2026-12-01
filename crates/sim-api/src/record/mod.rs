//! Recordings (`record_start`, `record_stop`, `record_status`, `record_mark`, `recordings`,
//! `recording`, `recording_delete`; #1040, epic #1031, and the read side, `recording_events` and
//! `recording_frame`: #1050; design: docs/design/record-playback.md sections 3 and 6).
//!
//! A take is a subscription to the device's shared encoder ([`sim_encode::hub`]: a stream to the
//! same device shares its encode, and a second recorder adds none), muxed into 2 s fMP4 segments
//! under `recordings/<device>/<id>/video/` while its manifest is kept current ([`take`],
//! [`segments`]). Takes live in this process's registry ([`Recorders`]); another process's takes
//! are #1064's. Files are read and deleted through [`sim_core::recording::RecordingStore`].
//!
//! The lease is the holder's: `record_start` answers with a random `lease_token`, and only
//! `record_status {id, lease_token}` renews it. A status by `device`, or by `id` without the
//! token, reads and never renews, so a poller can't keep an abandoned take alive.

mod frame;
mod read;
#[cfg(test)]
mod read_tests;
mod segments;
pub(crate) mod status;
mod take;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::perf::valid_device;
use sim_core::platform::Platform;
use sim_core::recording::Clock as RecordingClock;
use sim_core::recording::{Device, Origin, OriginKind, RecordingStore, valid_id};
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hubs, SubscriberConfig, Want};

use crate::methods::Session;
use crate::params::{need_str, opt_bool, str_param};
use crate::stream::{Clock, Lookup, Media, hub_opener, opt_int};
use crate::transcode::Preset;
use take::{Setup, Take};

/// The record methods, in the table's order.
pub(crate) const METHODS: [&str; 9] = [
    "record_start",
    "record_stop",
    "record_status",
    "record_mark",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_delete",
];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Runs one record method on this process's recordings.
pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    global()?.call(method, p, &mut |p, screen| crate::stream::lookup(s, p, screen))
}

/// Stops every take of this process, finishing its files: for the server's exit.
pub(crate) fn stop_all() {
    if let Some(recorders) = GLOBAL.get() {
        recorders.stop_all();
    }
}

/// How long a take lives without `record_status {id, lease_token}`, when `lease_s` isn't given.
const DEFAULT_LEASE_S: u64 = 120;
/// The longest lease: a day.
const MAX_LEASE_S: u64 = 86_400;
/// How long `record_start` waits for the encoder's first IDR (as `stream_start` waits for its first frame).
const START_TIMEOUT: Duration = Duration::from_secs(40);
const CANCEL_POLL: Duration = Duration::from_millis(25);
/// Units a take's queue holds before the shared encoder starts dropping them for it: four seconds at 30 fps.
const TAKE_QUEUE: usize = 128;
/// While a recorder is subscribed the shared encoder is never retargeted below this (bit/s).
const BITRATE_FLOOR: u64 = 1_000_000;
/// The longest marker label.
const MAX_LABEL: usize = 1000;

#[cfg(target_os = "macos")]
const CLOCK_SOURCE: &str = "CLOCK_UPTIME_RAW";
#[cfg(not(target_os = "macos"))]
const CLOCK_SOURCE: &str = "CLOCK_MONOTONIC";

static GLOBAL: OnceLock<Arc<Recorders>> = OnceLock::new();

/// This process's recorders, on the host's encoder, the perf store's directory (`recordings/` in
/// it) and the host's clocks, with the thread that ends takes whose lease lapsed.
/// Whether some process is writing the recording `id` of `device`: the transcode leaves it alone.
pub(crate) fn has_live_owner(store: &RecordingStore, device: &str, id: &str) -> bool {
    store.dir(device, id).map_or(true, |dir| take::has_live_owner(&dir))
}

fn global() -> Result<&'static Arc<Recorders>, String> {
    if let Some(recorders) = GLOBAL.get() {
        return Ok(recorders);
    }
    let root = crate::perf::host_store()?.root().join("recordings");
    Ok(GLOBAL.get_or_init(|| {
        let recorders = Arc::new(Recorders::new(
            root,
            Arc::new(crate::stream::SystemClock),
            Arc::new(crate::stream::HostMedia),
            sim_encode::hub::Hubs::process(),
        ));
        let reaper = recorders.clone();
        // Without it a lapsed lease is still seen by the next record call, but nothing else would end the take.
        let _ = std::thread::Builder::new().name("simee-record-leases".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                reaper.reap();
            }
        });
        recorders
    }))
}

/// What `record_start` asks for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Options {
    /// What it asks of an encoder it would share; what it leaves out takes the one in force.
    want: Want,
    fps: u32,
    max_size: Option<u32>,
    bitrate: u32,
    lease: Option<Duration>,
    keep: Option<bool>,
    preset: Preset,
}

impl Options {
    #[cfg(all(test, unix))]
    pub(crate) fn preset(&self) -> Preset {
        self.preset
    }
}

pub(crate) fn options(p: &Value) -> Result<Options, String> {
    let narrow = |key: &str, n: u64| u32::try_from(n).map_err(|_| format!("`{key}` {n} is too large"));
    let video = match p.get("video") {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(o)) => {
            if let Some(unknown) = o.keys().find(|k| !["fps", "max_size", "bitrate", "transcode"].contains(&k.as_str())) {
                return Err(format!("`video` takes fps, max_size, bitrate and transcode, not `{unknown}`"));
            }
            v.clone()
        }
        Some(other) => return Err(format!("`video` is an object {{fps?, max_size?, bitrate?, transcode?}}, not {other}")),
    };
    let asked = |key: &str| opt_int(&video, key).and_then(|n| n.map(|n| narrow(key, n)).transpose());
    let (fps, max_size, bitrate) = (asked("fps")?, asked("max_size")?, asked("bitrate")?);
    let lease_s = opt_int(p, "lease_s")?.unwrap_or(DEFAULT_LEASE_S);
    if lease_s > MAX_LEASE_S {
        return Err(format!("`lease_s` is at most {MAX_LEASE_S} (a day); 0 is no lease"));
    }
    let options = Options {
        want: Want { fps, max_size: max_size.map(|m| Some(m).filter(|&m| m > 0)) },
        fps: fps.unwrap_or(30),
        max_size: Some(max_size.unwrap_or(1280)).filter(|&m| m > 0),
        bitrate: bitrate.unwrap_or(2_500_000),
        lease: (lease_s > 0).then(|| Duration::from_secs(lease_s)),
        keep: opt_bool(p, "keep")?,
        preset: match video.get("transcode") {
            None | Some(Value::Null) => Preset::Size,
            Some(Value::String(s)) => Preset::parse(s)?,
            Some(other) => return Err(format!("`transcode` is size, fast or off, not {other}")),
        },
    };
    encoder_config(&options).validate().map_err(|e| e.to_string())?;
    Ok(options)
}

/// The encoder a recorder opens when it finds none: a GOP of 1 s, so segments cut every two.
fn encoder_config(o: &Options) -> EncoderConfig {
    let default = EncoderConfig::default();
    EncoderConfig {
        fps: o.fps,
        max_size: o.max_size,
        bitrate_bps: o.bitrate,
        max_bitrate_bps: default.max_bitrate_bps.map(|m| m.max(o.bitrate)),
        keyframe_interval: Duration::from_secs(1),
        ..default
    }
}

/// Every take of this process.
pub(crate) struct Recorders {
    clock: Arc<dyn Clock>,
    media: Arc<dyn Media>,
    hubs: Arc<Hubs>,
    store: RecordingStore,
    mono: fn() -> u64,
    wall: fn() -> u64,
    /// What decodes an H.264 GOP and what finds ffmpeg for a WebM: the host's, and a test's own.
    decode: frame::DecodeGop,
    ffmpeg: fn() -> sim_core::ffmpeg::Status,
    start_timeout: Duration,
    takes: Mutex<HashMap<String, Arc<Take>>>,
    /// Whether a finished take starts the transcode worker (off under test).
    transcode_worker: bool,
}

fn wall_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

impl Recorders {
    pub(crate) fn new(root: std::path::PathBuf, clock: Arc<dyn Clock>, media: Arc<dyn Media>, hubs: Arc<Hubs>) -> Recorders {
        Recorders {
            clock,
            media,
            hubs,
            store: RecordingStore::new(root),
            mono: sim_hostclock::mono_ns,
            wall: wall_ns,
            decode: frame::decoder(),
            ffmpeg: sim_core::ffmpeg::status,
            start_timeout: START_TIMEOUT,
            takes: Mutex::default(),
            transcode_worker: !cfg!(test),
        }
    }

    fn takes(&self) -> MutexGuard<'_, HashMap<String, Arc<Take>>> {
        self.takes.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn take(&self, id: &str) -> Option<Arc<Take>> {
        self.takes().get(id).cloned()
    }

    pub(crate) fn call(&self, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        self.reap();
        match method {
            "record_start" => self.start(p, lookup),
            "record_stop" => self.stop(need_id(p)?),
            "record_status" => self.status(p, lookup),
            "record_mark" => self.mark(p, lookup),
            "recordings" => self.list(p),
            "recording" => self.recording(p),
            "recording_events" => self.events(p),
            "recording_frame" => self.frame(p),
            "recording_delete" => self.delete(need_id(p)?),
            other => Err(format!("unknown record method `{other}`")),
        }
    }

    fn start(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let options = options(p)?;
        self.media.available()?;
        // Linux sizes emu's frames from the screen when the encoder is capped (as `stream_start` does).
        let hint = cfg!(target_os = "linux") && options.max_size.is_some();
        let (target, screen_note) = match lookup(p, hint) {
            Err(e) if hint => (lookup(p, false)?, Some(format!("no screen size for sizing frames ({e}): frames are scaled on the CPU"))),
            found => (found?, None),
        };
        if target.state != DeviceState::Booted {
            return Err(format!("{} isn't booted ({:?}): boot it before recording it", target.name, target.state));
        }
        if target.platform == Platform::Ios && !cfg!(target_os = "macos") {
            return Err(format!("unsupported: {} is an iOS device, and iOS simulators run only on macOS", target.name));
        }
        self.recover_dead(&target.udid);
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
            extra: Default::default(),
        };
        let io = |what: &str| {
            let what = what.to_owned();
            move |e: std::io::Error| format!("{what}: {e}")
        };
        let recording =
            self.store.create(device, Origin { kind: OriginKind::Manual, reason: None }, clock.clone()).map_err(io("recording"))?;
        let (id, dir) = (recording.manifest.id.clone(), recording.dir.clone());
        let discard = |why: String| {
            let _ = self.store.delete(&target.udid, &id);
            why
        };
        let keep = options.keep.unwrap_or(recording.manifest.keep);
        if keep != recording.manifest.keep {
            self.store.update(&target.udid, &id, |m| m.keep = keep).map_err(|e| discard(format!("manifest: {e}")))?;
        }
        let live = take::hold_live(&dir).map_err(|e| discard(format!("{}: {e}", take::LIVE_LOCK)))?;
        let events =
            sim_core::recording::track::DiskSink::open(&dir.join("events.jsonl")).map_err(|e| discard(format!("events.jsonl: {e}")))?;
        let subscriber = SubscriberConfig { keyframe_interval: Duration::from_secs(1), bitrate_floor: BITRATE_FLOOR, queue: TAKE_QUEUE };
        let open = hub_opener(self.media.clone(), target.clone(), encoder_config(&options));
        let sub = match self.hubs.subscribe(&target.udid, &options.want, subscriber, open) {
            Ok(Ok(sub)) => sub,
            Ok(Err(unshared)) => {
                return Err(discard(format!(
                    "{}: the device's encoder is in use at {} fps, {}; record at that or stop what uses it",
                    unshared.reason,
                    unshared.fps,
                    unshared.max_size.map_or("full size".to_owned(), |m| format!("max_size {m}")),
                )));
            }
            Err(e) => return Err(discard(e.to_string())),
        };
        let config = sub.config().clone();
        let shared = sub.shared();
        let now = self.clock.now();
        let take = Arc::new(Take::new(Setup {
            id: id.clone(),
            device: target.udid.clone(),
            name: target.name.clone(),
            dir,
            token: sim_core::entropy::hex(16).map_err(|e| discard(e.to_string()))?,
            lease: options.lease,
            // Not lapsing while it starts: the start renews it.
            lease_until: options.lease.map(|l| now + self.start_timeout + l),
            keep,
            origin_mono_ns: origin_mono,
            clock: sim_core::clock::ClockMap { snapshots: clock.snapshots.clone() },
            mono: self.mono,
            wall: self.wall,
            store: self.store.clone(),
            shared_encoder: shared,
            fps: config.fps,
            max_size_in_force: config.max_size,
            max_size_requested: options.max_size.unwrap_or(0),
            events,
            live: Some(live),
            preset: options.preset,
            transcode_worker: self.transcode_worker,
        }));
        self.takes().insert(id.clone(), take.clone());
        let (ready_tx, ready_rx) = sync_channel(1);
        let worker = take.clone();
        match std::thread::Builder::new().name("simee-record".into()).spawn(move || worker.run(sub, ready_tx)) {
            Ok(handle) => take.adopt(handle),
            Err(e) => {
                self.takes().remove(&id);
                return Err(discard(format!("recording thread: {e}")));
            }
        }
        let deadline = Instant::now() + self.start_timeout;
        let outcome = loop {
            if crate::progress::call_cancelled() {
                break Err("cancelled: record_start was cancelled".to_owned());
            }
            match ready_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()).min(CANCEL_POLL)) {
                Ok(outcome) => break outcome,
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(_) => break Err(format!("no first IDR from the encoder within {} s", self.start_timeout.as_secs())),
            }
        };
        if let Err(e) = outcome {
            take.request_stop();
            take.join();
            self.takes().remove(&id);
            return Err(discard(e));
        }
        take.set_lease_until(options.lease.map(|l| self.clock.now() + l));
        let mut started = json!({
            "id": id,
            "lease_token": take.lease_token(),
            "state": "recording",
            "shared_encoder": shared,
            "device": target.udid,
            "lease_s": options.lease.map(|l| l.as_secs()),
            "fps": config.fps,
            "max_size": config.max_size,
            "dir": take.dir,
        });
        if !shared {
            started["reason"] = json!("no other consumer is using this device's encoder yet");
        }
        if let Some(note) = screen_note {
            started["screen_note"] = json!(note);
        }
        Ok(started)
    }

    /// Ends a take of this process (or, finished already, answers what it left): its manifest.
    fn stop(&self, id: &str) -> Result<Value, String> {
        let taken = self.takes().remove(id);
        let ours = taken.is_some();
        if let Some(take) = taken {
            take.request_stop();
            take.join();
        }
        let (_, manifest) = self.read(id)?;
        if !ours && manifest.state.is_live() {
            return Err(format!(
                "recording `{id}` is {:?} in another process (or one that died): stop it where it started, or through the server that holds it",
                manifest.state
            ));
        }
        serde_json::to_value(manifest).map_err(|e| e.to_string())
    }

    /// The take's own status, or a finished recording's from its manifest. A status by `id` with its
    /// `lease_token` renews the lease; any other never does.
    fn status(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let now = self.clock.now();
        if let Some(id) = opt_id(p)? {
            if let Some(take) = self.take(id) {
                if let Some(token) = str_param(p, "lease_token") {
                    if !take.token_matches(token) {
                        return Err(format!(
                            "the lease_token doesn't match recording `{id}`: only the one that started it renews its lease"
                        ));
                    }
                    if let Some(lease) = take.lease {
                        take.set_lease_until(Some(now + lease));
                    }
                }
                return Ok(status::live(&take, now));
            }
            let manifest = self.read(id)?.1;
            return Ok(status::of_manifest(&manifest, manifest.state.is_live()));
        }
        let takes: Vec<Value> = self.takes_on(p, lookup)?.iter().map(|t| status::live(t, now)).collect();
        Ok(json!({"ring": "off", "takes": takes}))
    }

    /// The takes of this process on the device `p` names, oldest first.
    fn takes_on(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Vec<Arc<Take>>, String> {
        let raw = str_param(p, "device").ok_or("give `id` (a recording) or `device`")?;
        let mut names = vec![raw.to_owned()];
        if let Ok(target) = lookup(p, false) {
            names.push(target.udid);
        }
        let mut takes: Vec<Arc<Take>> = self.takes().values().filter(|t| names.contains(&t.device)).cloned().collect();
        takes.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(takes)
    }

    fn mark(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let label = need_str(p, "label")?;
        if label.trim().is_empty() || label.len() > MAX_LABEL {
            return Err(format!("`label` is 1 to {MAX_LABEL} bytes of text"));
        }
        if let Some(id) = opt_id(p)? {
            let take =
                self.take(id).ok_or_else(|| format!("recording `{id}` isn't running in this process: `recordings` lists what there is"))?;
            return Ok(json!({"t_ns": take.mark(label, "api")?}));
        }
        let takes = self.takes_on(p, lookup)?;
        if takes.is_empty() {
            return Err("no recording is running on that device: `record_start` one first".into());
        }
        let mut marked = Vec::new();
        for take in &takes {
            marked.push(json!({"id": take.id, "t_ns": take.mark(label, "api")?}));
        }
        Ok(json!({"t_ns": marked.last().map_or(Value::Null, |m| m["t_ns"].clone()), "marked": marked}))
    }

    fn list(&self, p: &Value) -> Result<Value, String> {
        let device = str_param(p, "device");
        if let Some(d) = device.filter(|d| !valid_device(d)) {
            return Err(format!("`{d}` isn't a device id"));
        }
        let all = self.store.list(device).map_err(|e| e.to_string())?;
        let limit = match opt_int(p, "limit")? {
            None => all.len().max(1),
            Some(0) => return Err("`limit` is at least 1".into()),
            Some(n) => usize::try_from(n).unwrap_or(usize::MAX),
        };
        let (page, next) = RecordingStore::page(&all, str_param(p, "cursor"), limit);
        Ok(json!({"recordings": page.iter().map(status::summary).collect::<Vec<_>>(), "next_cursor": next}))
    }

    fn recording(&self, p: &Value) -> Result<Value, String> {
        let id = need_id(p)?;
        let (device, mut manifest) = self.read(id)?;
        if let Some(keep) = opt_bool(p, "keep")? {
            manifest = self
                .store
                .update(&device, id, |m| {
                    m.keep = keep;
                    m.clone()
                })
                .map_err(|e| e.to_string())?;
        }
        serde_json::to_value(manifest).map_err(|e| e.to_string())
    }

    fn delete(&self, id: &str) -> Result<Value, String> {
        let (device, manifest) = self.read(id)?;
        if self.take(id).is_some() || manifest.state.is_live() {
            return Err(format!(
                "recording `{id}` is {:?}: stop it (record_stop) before deleting it (one whose process died is marked partial when read, and can be deleted)",
                manifest.state
            ));
        }
        self.store.delete(&device, id).map_err(|e| e.to_string())?;
        Ok(json!({"deleted": id}))
    }

    /// The device and manifest of recording `id`. One that says it is live but that no process holds
    /// (its owner died) is first marked `partial`: the files read as far as they go.
    fn read(&self, id: &str) -> Result<(String, sim_core::recording::Manifest), String> {
        let device = self.store.locate(id).map_err(|e| e.to_string())?.ok_or_else(|| no_recording(id))?;
        let recording = self.store.open(&device, id).map_err(|e| e.to_string())?;
        let mut manifest = recording.manifest;
        if manifest.state.is_live() && self.take(id).is_none() && !take::has_live_owner(&recording.dir) {
            manifest = self.recover_one(&device, id)?;
        }
        Ok((device, manifest))
    }

    /// Marks a recording whose owner died `partial`, under its manifest lock. Not
    /// `RecordingStore::recover`, which takes the whole device's recordings: a live one of this or
    /// another process would be marked too.
    fn recover_one(&self, device: &str, id: &str) -> Result<sim_core::recording::Manifest, String> {
        self.store
            .update(device, id, |m| {
                if m.state.is_live() {
                    m.state = sim_core::recording::State::Partial;
                    let why = "crashed: the process writing it died".to_owned();
                    if !m.warnings.contains(&why) {
                        m.warnings.push(why);
                    }
                }
                m.clone()
            })
            .map_err(|e| e.to_string())
    }

    /// Recovers the recordings of `device` whose owner died (before a new one starts beside them).
    fn recover_dead(&self, device: &str) {
        let Ok(list) = self.store.list(Some(device)) else { return };
        for m in list.iter().filter(|m| m.state.is_live()) {
            let _ = self.read(&m.id);
        }
    }

    /// Ends the takes whose lease lapsed, each marked with why.
    pub(crate) fn reap(&self) {
        let now = self.clock.now();
        let lapsed: Vec<Arc<Take>> = self.takes().values().filter(|t| t.lease_until().is_some_and(|at| at <= now)).cloned().collect();
        for take in lapsed {
            if let Some(lease) = take.lease {
                take.warn(format!("lease_lapsed: no record_status with the lease token for {} s", lease.as_secs()));
            }
            let _ = self.stop(&take.id);
        }
    }

    /// Ends every take, finishing its files.
    pub(crate) fn stop_all(&self) {
        let all: Vec<Arc<Take>> = self.takes().drain().map(|(_, t)| t).collect();
        for take in &all {
            take.request_stop();
        }
        for take in &all {
            take.join();
        }
    }
}

fn no_recording(id: &str) -> String {
    format!("no recording `{id}`: `recordings` lists them")
}

fn opt_id(p: &Value) -> Result<Option<&str>, String> {
    match str_param(p, "id") {
        None => Ok(None),
        Some(id) if valid_id(id) => Ok(Some(id)),
        Some(id) => Err(format!("`{id}` isn't a recording id (rec-<time>-<hex>)")),
    }
}

fn need_id(p: &Value) -> Result<&str, String> {
    opt_id(p)?.ok_or_else(|| "missing `id`".to_owned())
}
