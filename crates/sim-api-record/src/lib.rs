//! Recordings (`record_start`, `record_stop`, `record_status`, `record_mark`, `recordings`,
//! `recording`, `recording_delete`; #1040, epic #1031, and the read side, `recording_events` and
//! `recording_frame`: #1050; copying one, `recording_files` and its holds: #6298 (`files`); design:
//! docs/design/record-playback.md sections 3 and 6).
//!
//! A take is a subscription to the device's shared encoder ([`sim_encode::hub`]: a stream to the
//! same device shares its encode, and a second recorder adds none), muxed into 2 s fMP4 segments
//! under `recordings/<device>/<id>/video/` while its manifest is kept current (`take`,
//! `segments`). Takes live in this process's registry (`Recorders`) and a device has one
//! owner process (`owner`: `owner.lock`, `owner.json`, `owner.sock`; #1064): the process that
//! starts the first take on a device owns it, and every other process sends `record_start`,
//! `record_stop`, `record_status`, `record_mark`, `record_track_append` and `recording_delete` to it. Events and flows
//! from other processes reach it through `record_feed` (`feed`). Files are read and deleted
//! through [`sim_recording::recording::RecordingStore`]; the host's quota and transcode queue are
//! [`sim_recording::recording::queue`]'s, drained by `worker`.
//!
//! The lease is the holder's: `record_start` answers with a random `lease_token`, and only
//! `record_status {id, lease_token}` renews it. A status by `device`, or by `id` without the
//! token, reads and never renews, so a poller can't keep an abandoned take alive.
//!
//! `record_start {audio: true}` also reads the device's audio into `audio/` ([`audio`], #1057):
//! the recorder's own tap, beside whatever `audio_capture_*` runs.
//!
//! This crate sits below `simee-api`'s method table (#4336): what it needs of the process it runs in
//! is [`Host`], which `simee-api` fills in and passes to every function that may make the recorders.

mod attach;
#[cfg(test)]
mod attach_tests;
pub mod audio;
mod client_tracks;
#[cfg(test)]
mod client_tracks_tests;
#[cfg(all(test, unix))]
mod color_tests;
#[cfg(test)]
mod corpus_tests;
mod decoder;
#[cfg(test)]
mod decoder_tests;
pub mod device_state;
pub mod events;
mod export;
mod export_bundle;
#[cfg(test)]
mod export_bundle_tests;
mod export_mp4;
#[cfg(all(test, unix))]
mod export_mp4_tests;
#[cfg(test)]
mod export_plan_tests;
#[cfg(test)]
mod export_tests;
mod export_touches;
#[cfg(test)]
mod export_touches_tests;
mod export_webm;
mod feed;
mod files;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod format_tests;
mod frame;
mod host;
mod live;
pub(crate) mod logs;
mod motion;
#[cfg(any(feature = "inspect", test))]
pub mod network;
mod owner;
mod perf_window;
mod read;
#[cfg(test)]
mod read_tests;
mod ring;
#[cfg(test)]
mod ring_tests;
mod rotation;
#[cfg(test)]
mod rotation_tests;
mod segments;
#[cfg(all(test, unix))]
mod stale_socket;
pub(crate) mod status;
mod stock;
mod take;
#[cfg(test)]
mod test_host;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(test)]
mod tests;
pub mod transcode;
mod worker;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::perf::valid_device;
use sim_core::platform::Platform;
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hubs, SubscriberConfig, Want};
use sim_recording::recording::Clock as RecordingClock;
use sim_recording::recording::feed::gap_warning;
use sim_recording::recording::queue::{self, Limits};
use sim_recording::recording::{Device, Origin, OriginKind, RecordingStore, Screen, valid_id};

use sim_api_core::{params, procgroup, progress, shutdown, transport};
use sim_api_stream as stream;

use crate::params::{need_str, opt_bool, str_param};
use crate::stream::{Clock, Lookup, Media, Target, hub_opener, opt_int};
use crate::transcode::Preset;
pub use host::{FrameSampler, Host, Peer};
use owner::{Guard, OwnerCache, Role, Server};
use take::{Setup, Take};

/// The record methods, in the table's order.
pub const METHODS: [&str; 19] = [
    "record_start",
    "record_stop",
    "record_status",
    "record_mark",
    client_tracks::APPEND,
    "record_ring",
    "record_save",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_motion",
    "recording_attach",
    client_tracks::IMPORT,
    "recording_export",
    "recording_files",
    "recording_hold",
    "recording_release",
    "recording_delete",
];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The methods that resolve the device's recorder owner instead of running where they are called
/// or on a matching server: they never use the server-forwarding handshake (`forward::forwards`).
/// The file-reading ones (`recordings`, `recording`) stay in the caller.
pub const OWNER_ROUTED: [&str; 8] = [
    "record_start",
    "record_stop",
    "record_status",
    "record_mark",
    client_tracks::APPEND,
    "record_ring",
    "record_save",
    "recording_delete",
];

/// The internal call one process sends an owner for what it saw: not in `METHODS`, not in `help`, not a tool.
pub const FEED: &str = "record_feed";

/// Runs one record method on this process's recordings.
pub fn call<C: stream::Ctx>(host: &'static dyn Host, s: &mut C, method: &str, p: &Value) -> Result<Value, String> {
    global(host)?.call(method, p, &mut |p, screen| crate::stream::lookup(s, p, screen))
}

/// A recording's directory and manifest, for a reader in this process that opens its files itself:
/// the desktop's player builds its frame index there (#1054). A recording whose writer died is
/// marked `partial` first, as `recording` does.
pub fn open_recording(host: &'static dyn Host, id: &str) -> Result<(std::path::PathBuf, sim_recording::recording::Manifest), String> {
    global(host)?.open(id)
}

/// One of the files that `recording_files` lists of recording `id`, open: `None` when there is no such
/// recording or it doesn't list `path` now ([`RecordingStore::open_listed`]). Without `reveal` it opens only an
/// [`is_plain_file`], and the manifest is the one a redacted bundle would have.
pub fn open_recording_file(host: &'static dyn Host, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
    global(host)?.open_file(id, path, reveal)
}

/// Stops every take of this process, finishing its files: for the server's exit.
pub fn stop_all() {
    if let Some(recorders) = GLOBAL.get() {
        recorders.stop_all();
    }
}

pub use attach::auto_attach;
/// A parameter `recording` takes from the MCP server (`true`), which reads the device a recording is
/// of before each call on it: the client tracks of a running one keep the counts the manifest has,
/// since a true count reads their files. No schema lists it.
pub const UNCOUNTED: &str = "_uncounted";

pub use client_tracks::{CLIENT_TRACK_METHODS, check_once};
pub use decoder::{Codec, FfmpegPipe, RecordingDecoder, SHOWN_BEFORE, VideoStream, host_codec};
pub use events::{as_source, note_input};
pub use export_bundle::is_plain_file;
pub use files::{Body, ReadableFile, hold_ttl_s, open_file_in};
pub use frame::cut_out;
pub use logs::{Format as LogFormat, LogSource, LogSources};
pub use motion::tolerance as motion_tolerance;
pub use ring::RingUsage;
pub use sim_recording::recording::client::rows_of as client_rows;
pub use stock::SHUTDOWN_WAIT;
pub use worker::{
    offer as offer_transcode_worker, run_foreground as run_transcode_worker, spawn_detached as spawn_transcode_worker, startup_scan,
};

/// Hands a line this process saw (an event, a flow) to whoever records `device`: this process's
/// recorders, or the owner's in another process through `record_feed`. Never waits for the owner;
/// whether anyone records the device. `body` is the line's object without `t`, `mono_ns` when it
/// happened on the host's monotonic clock.
pub fn feed_line(host: &'static dyn Host, device: &str, track: &str, mono_ns: u64, body: Value) -> bool {
    // No recorder here, and none in `GLOBAL` yet: asking would create the registry just to say no.
    let Ok(recorders) = global(host) else { return false };
    recorders.feed(device, track, mono_ns, body) != Fed::NoRecorder
}

/// The rings this process holds: how many, their budgets and what they hold now. Admission
/// reserves what they may still grow to (`dd10ade` counts emu's guest RAM the same way, once).
pub fn ring_usage() -> RingUsage {
    GLOBAL.get().map(|r| r.ring_usage()).unwrap_or_default()
}

/// How many recordings this process is making now. The always-on rings are none.
pub fn running() -> usize {
    GLOBAL.get().map_or(0, |r| r.running())
}

/// What the host's recordings take and what waits for the transcode, for `farm_status`; `null`
/// when the directory can't be read.
pub fn host_usage() -> Value {
    let read = || -> Result<Value, String> {
        let root = sim_api_core::perf_store::host_store()?.root().join("recordings");
        let limits = Limits::from_var(std::env::var(queue::QUOTA_VAR).ok().as_deref())?;
        let usage = RecordingStore::new(&root).usage(None).map_err(|e| e.to_string())?;
        let waiting = queue::backlog(&usage);
        Ok(json!({
            "dir": root,
            "recordings": usage.len(),
            "bytes": queue::used(&usage),
            "kept_bytes": usage.iter().filter(|u| u.keep).map(|u| u.bytes).sum::<u64>(),
            "quota": limits.quota,
            "backlog": {"recordings": waiting.recordings, "bytes": waiting.bytes, "ceiling": limits.backlog},
            "rings": rings_json(ring_usage()),
        }))
    };
    read().unwrap_or(Value::Null)
}

/// `farm_status`'s `rings`: the rings of the process that answers (each lives in its device's owner).
fn rings_json(u: ring::RingUsage) -> Value {
    json!({"devices": u.devices, "budget_bytes": u.budget, "resident_bytes": u.resident, "reserved_bytes": u.reserved()})
}

/// How long a take lives without `record_status {id, lease_token}`, when `lease_s` isn't given.
const DEFAULT_LEASE_S: u64 = 120;
/// How often the reaper looks at the takes when none ends sooner.
const REAP_EVERY: Duration = Duration::from_secs(1);
/// The longest lease: a day.
const MAX_LEASE_S: u64 = 86_400;
/// How long `record_start` waits for the encoder's first IDR (as `stream_start` waits for its first frame).
const START_TIMEOUT: Duration = Duration::from_secs(40);
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// How long a start waits for the device to say its screen's size, which it was asked before the encoder started.
const SCREEN_WAIT: Duration = Duration::from_secs(2);
/// Units a take's queue holds before the shared encoder starts dropping them for it: four seconds at 30 fps.
const TAKE_QUEUE: usize = 128;
/// While a recorder is subscribed the shared encoder is never retargeted below this (bit/s).
const BITRATE_FLOOR: u64 = 1_000_000;
/// How long a process remembers who owns a device (events ask on every call).
const OWNER_TTL: Duration = Duration::from_millis(250);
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
pub fn has_live_owner(store: &RecordingStore, device: &str, id: &str) -> bool {
    store.dir(device, id).map_or(true, |dir| take::has_live_owner(&dir))
}

/// Holds the live lock of a recording's directory, as the process writing it does.
#[cfg(feature = "tear")]
pub(crate) fn hold_live(store: &RecordingStore, device: &str, id: &str) -> std::io::Result<std::fs::File> {
    let dir = store.dir(device, id)?;
    take::hold_live(&dir)
}

fn global(host: &'static dyn Host) -> Result<&'static Arc<Recorders>, String> {
    if let Some(recorders) = GLOBAL.get() {
        return Ok(recorders);
    }
    let root = sim_api_core::perf_store::host_store()?.root().join("recordings");
    Ok(GLOBAL.get_or_init(|| {
        let recorders = Recorders::with_limits(
            host,
            root,
            Arc::new(crate::stream::SystemClock),
            Arc::new(crate::stream::HostMedia),
            sim_encode::hub::Hubs::process(),
            // What the owner serves other processes with: a session of its own finds the device.
            Arc::new(|p, screen| host.lookup(p, screen)),
            Limits::from_var(std::env::var(queue::QUOTA_VAR).ok().as_deref()),
        );
        perf_window::spawn(host, Arc::downgrade(&recorders));
        let reaper = recorders.clone();
        // Without it a lapsed lease is still seen by the next record call, but nothing else would end the take.
        let _ = std::thread::Builder::new().name("simee-record-leases".into()).spawn(move || {
            loop {
                std::thread::sleep(reaper.until_next());
                reaper.reap();
            }
        });
        recorders
    }))
}

/// Gives this process's recorders what starts a device's log sources for a recording that wants
/// its logs (`record_start {logs}`, the default), in place of simee's own (Android's `adb logcat`,
/// iOS's `log stream`; #1043): a host process that reads a device's logs itself hands them over
/// this way.
pub fn set_log_sources(host: &'static dyn Host, sources: Arc<LogSources>) -> Result<(), String> {
    global(host)?.set_log_sources(sources);
    Ok(())
}

/// A device's newest take, of either path.
enum Newest {
    Native(Arc<Take>),
    Stock(Arc<stock::StockTake>),
}

/// What a take ended by its own `max_duration_s` says.
fn max_duration_note(max: Duration) -> String {
    format!("max_duration: ended after {} s, as `max_duration_s` asked", max.as_secs())
}

/// What `record_start` asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// What it asks of an encoder it would share; what it leaves out takes the one in force.
    want: Want,
    fps: u32,
    max_size: Option<u32>,
    bitrate: u32,
    /// The bitrate it named, itself or by `quality`, which an encoder already running doesn't take.
    bitrate_asked: Option<u32>,
    lease: Option<Duration>,
    /// How long it records before it ends itself (#4771).
    max_duration: Option<Duration>,
    keep: Option<bool>,
    preset: Preset,
    /// Whether to read the device's logs into the recording (#1042).
    logs: bool,
    /// Whether to record the device's audio (#1057).
    audio: bool,
    /// How long after its end it is held for whoever started it (#6298).
    hold_s: Option<u64>,
}

impl Options {
    #[cfg(all(test, unix))]
    pub(crate) fn preset(&self) -> Preset {
        self.preset
    }
}

pub fn options(p: &Value) -> Result<Options, String> {
    crate::stream::check_display(p)?;
    let narrow = |key: &str, n: u64| u32::try_from(n).map_err(|_| format!("`{key}` {n} is too large"));
    let video = match p.get("video") {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(o)) => {
            if let Some(unknown) = o.keys().find(|k| !["fps", "max_size", "bitrate", "quality", "transcode"].contains(&k.as_str())) {
                return Err(format!("`video` takes quality, fps, max_size, bitrate and transcode, not `{unknown}`"));
            }
            v.clone()
        }
        Some(other) => return Err(format!("`video` is an object {{quality?, fps?, max_size?, bitrate?, transcode?}}, not {other}")),
    };
    let asked = |key: &str| opt_int(&video, key).and_then(|n| n.map(|n| narrow(key, n)).transpose());
    let quality = match video.get("quality") {
        None | Some(Value::Null) => None,
        Some(q) => Some(quality(q)?),
    };
    // What the caller names wins over the quality's.
    let fps = asked("fps")?.or(quality.map(|q| q.0));
    let max_size = asked("max_size")?.or(quality.map(|q| q.1));
    let bitrate = asked("bitrate")?.or(quality.map(|q| q.2));
    let max_duration_s = opt_int(p, "max_duration_s")?;
    if let Some(s) = max_duration_s.filter(|s| !(1..=MAX_LEASE_S).contains(s)) {
        return Err(format!("`max_duration_s` is 1 to {MAX_LEASE_S} (a day), not {s}"));
    }
    // A recording that ends itself needs no lease to end a forgotten one.
    let lease_s = opt_int(p, "lease_s")?.unwrap_or(if max_duration_s.is_some() { 0 } else { DEFAULT_LEASE_S });
    if lease_s > MAX_LEASE_S {
        return Err(format!("`lease_s` is at most {MAX_LEASE_S} (a day); 0 is no lease"));
    }
    let options = Options {
        want: Want { fps, max_size: max_size.map(|m| Some(m).filter(|&m| m > 0)) },
        fps: fps.unwrap_or(30),
        max_size: Some(max_size.unwrap_or(1280)).filter(|&m| m > 0),
        bitrate: bitrate.unwrap_or(2_500_000),
        bitrate_asked: bitrate,
        lease: (lease_s > 0).then(|| Duration::from_secs(lease_s)),
        max_duration: max_duration_s.map(Duration::from_secs),
        keep: opt_bool(p, "keep")?,
        preset: match video.get("transcode") {
            None | Some(Value::Null) => Preset::Size,
            Some(Value::String(s)) => Preset::parse(s)?,
            Some(other) => return Err(format!("`transcode` is size, fast or off, not {other}")),
        },
        logs: opt_bool(p, "logs")?.unwrap_or(true),
        audio: opt_bool(p, "audio")?.unwrap_or(false),
        hold_s: files::hold_s(p)?,
    };
    encoder_config(&options).validate().map_err(|e| e.to_string())?;
    Ok(options)
}

/// `video.quality` as (fps, max_size, bitrate): AutoMobile's preset names, `low` being its default
/// recording (15 fps, 1 Mbit/s) and `medium` simee's.
fn quality(q: &Value) -> Result<(u32, u32, u32), String> {
    match q.as_str() {
        Some("low") => Ok((15, 720, 1_000_000)),
        Some("medium") => Ok((30, 1280, 2_500_000)),
        Some("high") => Ok((60, 0, 8_000_000)),
        _ => Err(format!("`quality` is low, medium or high, not {q}")),
    }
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

/// Finds the device a request that reached an owner names (it has no caller's session).
pub(crate) type ServeLookup = dyn Fn(&Value, bool) -> Result<Target, String> + Send + Sync;

/// Every take of this process, and the devices it owns.
pub(crate) struct Recorders {
    /// The process these recorders run in.
    host: &'static dyn Host,
    me: Weak<Recorders>,
    clock: Arc<dyn Clock>,
    media: Arc<dyn Media>,
    hubs: Arc<Hubs>,
    store: RecordingStore,
    mono: fn() -> u64,
    wall: fn() -> u64,
    /// What decodes an H.264 GOP and what finds ffmpeg for a WebM: the host's, and a test's own.
    decode: Mutex<frame::DecodeGop>,
    /// The frames `recording_frame` decoded lately, so stepping through a GOP decodes it once.
    frames: Mutex<frame::Cache>,
    ffmpeg: fn() -> sim_core::ffmpeg::Status,
    /// The ffmpeg the stock path remuxes with: the host's; a test's.
    stock_ffmpeg: std::sync::RwLock<fn() -> Result<std::path::PathBuf, String>>,
    start_timeout: Duration,
    /// How long a stop waits for queued flows, and for the guest clock pair, in ms (`DRAIN`,
    /// `STOP_PAIR_WAIT`; a test shortens them).
    drain_ms: std::sync::atomic::AtomicU64,
    stop_pair_wait_ms: std::sync::atomic::AtomicU64,
    takes: Mutex<HashMap<String, Arc<Take>>>,
    /// The takes of the stock path (`adb shell screenrecord`, #3436), by id.
    stock: Mutex<HashMap<String, Arc<stock::StockTake>>>,
    /// The stock takes being stopped (out of `stock`, manifest not yet written), by id.
    stopping: Mutex<HashMap<String, Arc<stock::Stopping>>>,
    /// What finds a device's adb for the stock path: the host's; a test's fake.
    screens: std::sync::RwLock<Arc<stock::Opener>>,
    /// Whether a finished take starts the transcode worker (off under test).
    transcode_worker: bool,
    /// What starts one for a recording that `recording_files` finds waiting: [`worker::start`]; a test's own.
    start_worker: std::sync::RwLock<files::StartWorker>,
    /// When it last did, by recording.
    worker_started: Mutex<HashMap<String, Instant>>,
    lookup: Arc<ServeLookup>,
    /// The quota, or why `SIMEE_RECORDINGS_QUOTA` can't be read.
    limits: Result<Limits, String>,
    /// The devices this process owns: the lock, the socket, and what is using them right now.
    owned: Mutex<HashMap<String, Owned>>,
    /// Who owns a device that this process doesn't, for the events it feeds.
    owners: OwnerCache,
    feeders: Mutex<HashMap<(String, String), Arc<feed::Feeder>>>,
    /// The always-on rings, by device (#1049).
    rings: Mutex<HashMap<String, Arc<ring::DeviceRing>>>,
    /// The tracks clients add to this process's takes, by recording (#6296).
    client_tracks: client_tracks::Live,
    /// What starts a device's log sources for a take that wants its logs (#1042): the host's
    /// (#1043); none under test unless a test gives fakes.
    log_sources: std::sync::RwLock<Arc<logs::LogSources>>,
    /// What reads an Android guest's clock pair for a take or ring that reads its logs (#1043):
    /// the host's adb; none under test unless a test gives a fake.
    guest_pairs: std::sync::RwLock<Arc<live::GuestPairs>>,
    /// What starts a device's audio source for a take that asks for audio (#1057): the host's; a
    /// test's fakes.
    audio_sources: std::sync::RwLock<Arc<audio::AudioSources>>,
    /// What starts the reader of a device's state (its hinge, lit screen, rotation; #6295).
    device_state_sources: std::sync::RwLock<Arc<device_state::Sources>>,
    /// What says which two screens a foldable has for a stock take, which reads no device state (#6295).
    device_displays: std::sync::RwLock<Arc<device_state::Displays>>,
    /// The Android devices recorded here whose guest rotations become events (#1344).
    rotations: Mutex<HashMap<String, sim_android::display::RotationWatch>>,
    /// Tests: this process is a one-shot caller.
    #[cfg(test)]
    short_lived: std::sync::atomic::AtomicBool,
    /// Tests: the time the owner caches expire by, held still (0: the host's monotonic clock).
    #[cfg(test)]
    cache_clock: std::sync::atomic::AtomicU64,
    /// Whether a recorder exists, remembered for a moment, with its epoch: see `any_recorder`.
    seen: std::sync::atomic::AtomicU64,
}

/// A device this process owns.
struct Owned {
    _guard: Guard,
    _server: Server,
    /// Calls running on the device: it isn't released under them.
    busy: usize,
}

/// How long a stop waits for the flows still queued for the recording.
const DRAIN: Duration = Duration::from_secs(2);

/// How long `record_stop` waits for the guest clock pair at stop (#1043): best-effort, so short.
const STOP_PAIR_WAIT: Duration = Duration::from_secs(2);

/// The tracks other processes (and this one's taps) feed to a recording: input and device events,
/// the capture proxy's flows and the perf window's samples (#1045).
const FED_TRACKS: [&str; 3] = ["events", "network", "perf"];

/// What became of a line [`Recorders::feed`] was given.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fed {
    /// Appended to this process's own recordings of the device (how many).
    Local(usize),
    /// Queued: for the device's owner in another process, or (a flow) for this process's own
    /// recordings, whose thread appends it off the caller's. [`Recorders::stop`] drains the
    /// latter, so a flow logged before a stop is in the recording.
    Queued,
    /// Nobody records the device.
    NoRecorder,
}

/// The host's monotonic clock, which a test can move forward on its own thread (`skip_ahead`).
fn host_mono_ns() -> u64 {
    #[cfg(test)]
    return sim_hostclock::mono_ns() + SKIPPED_NS.get();
    #[cfg(not(test))]
    sim_hostclock::mono_ns()
}

#[cfg(test)]
thread_local! {
    static SKIPPED_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SLEPT_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Tests: the recorders' clocks (monotonic and wall) read `ns` later on this thread from now on, so
/// a test can have a ring "run" for seconds it fed by hand without waiting them out.
#[cfg(test)]
fn skip_ahead(ns: u64) {
    SKIPPED_NS.set(SKIPPED_NS.get() + ns);
}

/// Tests: the wall clock alone reads `ns` later on this thread from now on, as after a sleep of the host.
#[cfg(test)]
fn sleep_wall(ns: u64) {
    SLEPT_NS.set(SLEPT_NS.get() + ns);
}

#[cfg(test)]
fn mono_ns_now() -> u64 {
    host_mono_ns()
}

/// The host's wall clock, which moves with `skip_ahead` in a test like the monotonic one.
fn wall_ns() -> u64 {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    #[cfg(test)]
    return now.saturating_add(SKIPPED_NS.get() + SLEPT_NS.get());
    #[cfg(not(test))]
    now
}

impl Recorders {
    /// Recorders with the default limits; `lookup` is how a request that reaches this process as
    /// an owner finds its device.
    #[cfg(test)]
    pub(crate) fn new(
        root: std::path::PathBuf,
        clock: Arc<dyn Clock>,
        media: Arc<dyn Media>,
        hubs: Arc<Hubs>,
        lookup: Arc<ServeLookup>,
    ) -> Arc<Recorders> {
        Recorders::with_limits(&test_host::HOST, root, clock, media, hubs, lookup, Ok(Limits::default()))
    }

    pub(crate) fn with_limits(
        host: &'static dyn Host,
        root: std::path::PathBuf,
        clock: Arc<dyn Clock>,
        media: Arc<dyn Media>,
        hubs: Arc<Hubs>,
        lookup: Arc<ServeLookup>,
        limits: Result<Limits, String>,
    ) -> Arc<Recorders> {
        let hermetic = host.hermetic();
        Arc::new_cyclic(|me| Recorders {
            host,
            me: me.clone(),
            clock,
            media,
            hubs,
            store: RecordingStore::new(root),
            mono: host_mono_ns,
            wall: wall_ns,
            decode: Mutex::new(frame::decoder()),
            frames: Mutex::default(),
            ffmpeg: sim_core::ffmpeg::status,
            stock_ffmpeg: std::sync::RwLock::new(stock::host_ffmpeg),
            start_timeout: START_TIMEOUT,
            drain_ms: std::sync::atomic::AtomicU64::new(DRAIN.as_millis() as u64),
            stop_pair_wait_ms: std::sync::atomic::AtomicU64::new(STOP_PAIR_WAIT.as_millis() as u64),
            takes: Mutex::default(),
            stock: Mutex::default(),
            stopping: Mutex::default(),
            screens: std::sync::RwLock::new(Arc::new(stock::host_screen)),
            transcode_worker: !hermetic,
            start_worker: std::sync::RwLock::new(Arc::new(if hermetic { |_: &RecordingStore, _: &str, _| {} } else { worker::start })),
            worker_started: Mutex::default(),
            lookup,
            limits,
            owned: Mutex::default(),
            owners: OwnerCache::new(OWNER_TTL),
            feeders: Mutex::default(),
            rings: Mutex::default(),
            client_tracks: Default::default(),
            log_sources: std::sync::RwLock::new(Arc::new(if hermetic { logs::no_sources } else { live::host_sources })),
            guest_pairs: std::sync::RwLock::new(Arc::new(if hermetic { live::no_guest_pair } else { live::host_guest_pair })),
            audio_sources: std::sync::RwLock::new(Arc::new(audio::host_sources)),
            device_state_sources: std::sync::RwLock::new(Arc::new(if hermetic {
                device_state::no_sources
            } else {
                device_state::host_sources
            })),
            device_displays: std::sync::RwLock::new(Arc::new(if hermetic {
                device_state::no_displays
            } else {
                device_state::host_displays
            })),
            rotations: Mutex::default(),
            #[cfg(test)]
            short_lived: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            cache_clock: std::sync::atomic::AtomicU64::new(0),
            seen: Default::default(),
        })
    }

    /// Starts `target`'s log sources.
    fn log_sources_for(&self, target: &Target) -> Result<Vec<logs::LogSource>, String> {
        let sources = self.log_sources.read().unwrap_or_else(|p| p.into_inner()).clone();
        sources(target)
    }

    /// Reads `device`'s guest clock pair (Android), or none.
    fn guest_pair_for(&self, device: &str, platform: Platform) -> Result<Option<sim_core::clock::MonotonicPair>, String> {
        let pairs = self.guest_pairs.read().unwrap_or_else(|p| p.into_inner()).clone();
        pairs(device, platform)
    }

    /// Reads `device`'s guest clock pair on a thread of its own, waiting at most `wait`: a read
    /// still running then is left to end at its own deadline, and the answer is an error.
    fn guest_pair_within(
        &self,
        device: &str,
        platform: Platform,
        wait: Duration,
    ) -> Result<Option<sim_core::clock::MonotonicPair>, String> {
        let pairs = self.guest_pairs.read().unwrap_or_else(|p| p.into_inner()).clone();
        let (tx, rx) = sync_channel(1);
        let device = device.to_owned();
        std::thread::Builder::new()
            .name("simee-record-guest-pair".into())
            .spawn(move || {
                let _ = tx.send(pairs(&device, platform));
            })
            .map_err(|e| format!("guest pair thread: {e}"))?;
        match rx.recv_timeout(wait) {
            Ok(pair) => pair,
            Err(RecvTimeoutError::Timeout) => {
                Err(format!("no answer within {} ms (adb may be wedged); lines keep the start pair's mapping", wait.as_millis()))
            }
            Err(RecvTimeoutError::Disconnected) => Err("the guest pair's reader ended without an answer".into()),
        }
    }

    fn drain(&self) -> Duration {
        Duration::from_millis(self.drain_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn stop_pair_wait(&self) -> Duration {
        Duration::from_millis(self.stop_pair_wait_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Tests: how long a stop waits for queued flows and for the guest clock pair, from now on.
    #[cfg(test)]
    pub(crate) fn set_stop_waits(&self, drain: Duration, stop_pair_wait: Duration) {
        self.drain_ms.store(drain.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
        self.stop_pair_wait_ms.store(stop_pair_wait.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// Reads a device's guest clock pair from now on (tests: fakes).
    #[cfg(test)]
    pub(crate) fn set_guest_pairs(&self, pairs: Arc<live::GuestPairs>) {
        *self.guest_pairs.write().unwrap_or_else(|p| p.into_inner()) = pairs;
    }

    /// Starts a device's audio from now on (tests: fakes).
    #[cfg(test)]
    pub(crate) fn set_audio_sources(&self, sources: Arc<audio::AudioSources>) {
        *self.audio_sources.write().unwrap_or_else(|p| p.into_inner()) = sources;
    }

    /// Starts a device's log sources from now on (tests: fakes).
    pub(crate) fn set_log_sources(&self, sources: Arc<logs::LogSources>) {
        *self.log_sources.write().unwrap_or_else(|p| p.into_inner()) = sources;
    }

    /// Now, as the owner caches (`any_recorder`'s and `owners`) count it: the host's monotonic
    /// clock, or the time a test holds them at.
    fn cache_now(&self) -> u64 {
        #[cfg(test)]
        if let held @ 1.. = self.cache_clock.load(std::sync::atomic::Ordering::SeqCst) {
            return held;
        }
        (self.mono)()
    }

    /// Asks for `device`'s owner again next time, after one that didn't answer. A test that holds
    /// the caches' clock keeps its route: a slow send's failure must not drop later lines.
    fn forget_owner(&self, device: &str) {
        #[cfg(test)]
        if self.cache_clock.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            return;
        }
        self.owners.forget(device);
    }

    /// Whether this process outlives the call (a server, the desktop, `simee mcp`): only such a
    /// process arms a ring.
    fn is_long_lived(&self) -> bool {
        #[cfg(test)]
        if self.short_lived.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        self.host.hermetic() || self.host.holds_across_calls()
    }

    fn owned(&self) -> MutexGuard<'_, HashMap<String, Owned>> {
        self.owned.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn takes(&self) -> MutexGuard<'_, HashMap<String, Arc<Take>>> {
        self.takes.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn stopping(&self) -> MutexGuard<'_, HashMap<String, Arc<stock::Stopping>>> {
        self.stopping.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn stock(&self) -> MutexGuard<'_, HashMap<String, Arc<stock::StockTake>>> {
        self.stock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The ffmpeg the stock path remuxes with, or why there is none.
    fn find_stock_ffmpeg(&self) -> Result<std::path::PathBuf, String> {
        (self.stock_ffmpeg.read().unwrap_or_else(|p| p.into_inner()))()
    }

    /// Finds the stock path's ffmpeg with `find` from now on (tests: one that needs no ffmpeg).
    #[cfg(test)]
    pub(crate) fn set_ffmpeg(&self, find: fn() -> Result<std::path::PathBuf, String>) {
        *self.stock_ffmpeg.write().unwrap_or_else(|p| p.into_inner()) = find;
    }

    /// Finds a device's adb for the stock path from now on (tests: fakes).
    #[cfg(test)]
    pub(crate) fn set_screens(&self, screens: Arc<stock::Opener>) {
        *self.screens.write().unwrap_or_else(|p| p.into_inner()) = screens;
    }

    fn take(&self, id: &str) -> Option<Arc<Take>> {
        self.takes().get(id).cloned()
    }

    /// Runs `method`: here when this process owns the device or no one does (and `record_start`
    /// makes it the owner), else on the owner's socket.
    pub(crate) fn call(&self, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        if !OWNER_ROUTED.contains(&method) {
            return self.call_local(method, p, lookup);
        }
        let Some(device) = self.device_of(method, p, lookup) else {
            // A start that can't name its device doesn't run where no lock is held: it says why.
            return match method {
                "record_start" => Err(lookup(p, false).err().unwrap_or_else(|| "record_start names no device".to_owned())),
                _ => self.call_local(method, p, lookup),
            };
        };
        if let Some(result) = self.in_owner(&device, method, p, lookup) {
            return result;
        }
        if let Some(info) = owner::find(&self.store, &device) {
            return owner::call(self.host, &info, method, &for_owner(p, lookup));
        }
        if !starts_owner(method, p) {
            return self.call_local(method, p, lookup);
        }
        if method == "record_ring" && !self.is_long_lived() {
            return Err(ring::NEEDS_LONG_LIVED.into());
        }
        match owner::acquire(self.host, &self.store, &device).map_err(|e| format!("recorder owner: {e}"))? {
            Role::Client(info) => owner::call(self.host, &info, method, &for_owner(p, lookup)),
            Role::Owner(guard) => {
                self.own(&device, guard)?;
                // Ours now, unless the call that ends the last take got in before it: then ask again.
                match self.in_owner(&device, method, p, lookup) {
                    Some(result) => result,
                    None => self.call(method, p, lookup),
                }
            }
        }
    }

    /// The device a call names: a recording's by its directory, else the one `device` finds (for
    /// the methods that take a device: `record_stop`, `record_track_append` and `recording_delete` name a recording
    /// only, and never look a device up).
    fn device_of(&self, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Option<String> {
        match opt_id(p) {
            // Called for every row a client has: it isn't looked for among all recordings each time.
            Ok(Some(id)) if method == client_tracks::APPEND => self.client_tracks.device(&self.store, id),
            Ok(Some(id)) if method != "record_start" => self.store.locate(id).ok().flatten(),
            // `record_stop {device}` is answered (the newest take stopped, or `already`) where they run.
            Ok(None) if method == "record_stop" => lookup(p, false).ok().map(|t| t.udid),
            Ok(_) if !matches!(method, "record_stop" | client_tracks::APPEND | "recording_delete") => lookup(p, false).ok().map(|t| t.udid),
            _ => None,
        }
    }

    /// Serves `device` on its socket from now on: this process is its owner.
    fn own(&self, device: &str, guard: Guard) -> Result<(), String> {
        let me = self.me.clone();
        let lookup = self.lookup.clone();
        let handler: Arc<owner::Handler> = Arc::new(move |method, p| {
            let rec = me.upgrade().ok_or("the recorder owner is shutting down")?;
            match method {
                FEED => rec.feed_in(p),
                owner::IDENTITY => Ok(json!({"build": rec.host.build()})),
                m if OWNER_ROUTED.contains(&m) => {
                    let mut find = |p: &Value, screen: bool| lookup(p, screen);
                    let owned = rec.device_of(m, p, &mut find).and_then(|device| rec.in_owner(&device, m, p, &mut find));
                    match owned {
                        Some(result) => result,
                        // Not ours any more: a start asks again who owns the device, the rest read files.
                        None if starts_owner(m, p) => rec.call(m, p, &mut find),
                        None => rec.call_local(m, p, &mut find),
                    }
                }
                other => Err(format!("`{other}` isn't served on owner.sock")),
            }
        });
        let server = owner::serve(self.host, &guard.info().socket, handler)
            .map_err(|e| format!("recorder owner: {}: {e}", guard.info().socket.display()))?;
        self.owned().insert(device.to_owned(), Owned { _guard: guard, _server: server, busy: 0 });
        self.recorder_started();
        Ok(())
    }

    /// `method` on a device this process owns, or `None` when it doesn't (any more). The claim is
    /// made under the registry's lock, so the owner lock stays while the call runs, and goes with
    /// the last take: a start never runs in a process that has let go of it.
    fn in_owner(&self, device: &str, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Option<Result<Value, String>> {
        self.owned().get_mut(device)?.busy += 1;
        let result = self.call_local(method, p, lookup);
        if let Some(o) = self.owned().get_mut(device) {
            o.busy -= 1;
        }
        self.release_if_idle(device);
        Some(result)
    }

    /// Lets go of `device`'s owner lock and socket when no take of this process records it and no
    /// call is using them.
    fn release_if_idle(&self, device: &str) {
        // The registry stays locked across both checks (always before `takes`): a start that
        // claims the device in between sees it still owned, and its take is counted here.
        let mut owned = self.owned();
        let recording = self.takes().values().any(|t| t.device == device)
            || self.stock().values().any(|t| t.device == device)
            || self.rings().contains_key(device);
        if !recording && owned.get(device).is_some_and(|o| o.busy == 0) {
            owned.remove(device);
        }
        // Dropped after the registry's lock: the watch's thread may be feeding a line.
        let unwatched = (!recording).then(|| self.unwatch_rotations(device));
        drop(owned);
        drop(unwatched);
    }

    /// Runs `method` on this process's own recordings.
    fn call_local(&self, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        self.reap();
        match method {
            "record_start" => self.start(p, lookup),
            "record_stop" => match opt_id(p)? {
                Some(id) => self.stop_by_id(p, id),
                None if str_param(p, "device").is_some() => self.stop_by_device(p, lookup),
                None => Err("missing `id`".into()),
            },
            "record_ring" => self.ring(p, lookup),
            "record_save" => self.save(p, lookup),
            "record_status" => self.status(p, lookup),
            "record_mark" => self.mark(p, lookup),
            "recordings" => self.list(p),
            "recording" => self.recording(p),
            "recording_events" => self.events(p),
            "recording_frame" => self.frame(p),
            "recording_motion" => self.motion(p),
            "recording_attach" => self.attach(p),
            client_tracks::APPEND => self.track_append(p),
            client_tracks::IMPORT => self.track_import(p),
            "recording_export" => self.export(p),
            "recording_files" => self.files(p),
            "recording_hold" => self.hold(p),
            "recording_release" => self.release(p),
            "recording_delete" => self.delete(need_id(p)?, opt_bool(p, "force")?.unwrap_or(false)),
            other => Err(format!("unknown record method `{other}`")),
        }
    }

    fn start(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let options = options(p)?;
        // Linux sizes emu's frames from the screen when the encoder is capped (as `stream_start` does).
        let hint = cfg!(target_os = "linux") && options.max_size.is_some();
        let (mut target, screen_note) = match lookup(p, hint) {
            Err(e) if hint => (lookup(p, false)?, Some(format!("no screen size for sizing frames ({e}): frames are scaled on the CPU"))),
            found => (found?, None),
        };
        if target.state != DeviceState::Booted {
            return Err(format!("{} isn't booted ({:?}): boot it before recording it", target.name, target.state));
        }
        if target.platform == Platform::Ios && !cfg!(target_os = "macos") {
            return Err(format!("unsupported: {} is an iOS device, and iOS simulators run only on macOS", target.name));
        }
        if target.platform == Platform::Ios {
            self.media.available()?;
            return self.start_native(&options, &target, screen_note);
        }
        // The stock path sizes `screenrecord` from the screen, wherever the host's encoder wouldn't need it.
        if target.screen.is_none() && str_param(p, "backend") != Some("native") {
            target.screen = lookup(p, true).ok().and_then(|t| t.screen);
        }
        // Android (#3436, #2428): emu's frames through the shared encoder, or `adb shell screenrecord`.
        sim_api_core::backend::run(
            "record_start",
            Platform::Android,
            &self.host.declared("record_start", Platform::Android),
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| {
                    self.media.available()?;
                    // A stock emulator's AVD has no display socket to read frames from: `auto` records by adb.
                    match &target.avd_dir {
                        Some(dir) if dir.is_dir() && !emu_avd::display_link::endpoint(dir).exists() => {
                            Err("this emulator has no simee display socket (it isn't simee's emu)".to_owned())
                        }
                        _ => Ok(()),
                    }
                },
                |_: &mut (), ()| self.start_native(&options, &target, screen_note.clone()),
            ),
            (|_: &mut ()| self.stock_check(&target), |_: &mut (), found| self.start_stock(&options, &target, found, screen_note.clone())),
        )
    }

    /// Reads the size of `target`'s screen on a thread of its own, beside the start that needs no answer of it:
    /// a touch's coordinates are in it, and the video is usually smaller (#6420).
    fn ask_screen(&self, target: &Target) -> Receiver<Option<Screen>> {
        let (tx, rx) = sync_channel(1);
        let (host, target) = (self.host, target.clone());
        let _ = std::thread::Builder::new().name("simee-record-screen".into()).spawn(move || tx.send(host.screen(&target)));
        rx
    }

    /// Writes what [`Recorders::ask_screen`] read to the manifest. A device that doesn't answer costs the start
    /// [`SCREEN_WAIT`] and the recording its note.
    fn note_screen(&self, device: &str, id: &str, asked: &Receiver<Option<Screen>>) {
        if let Ok(Some(screen)) = asked.recv_timeout(SCREEN_WAIT) {
            let _ = self.store.update(device, id, |m| m.device.screen = Some(screen));
        }
    }

    /// `record_start` on the shared encoder: the native path (and iOS's only one).
    fn start_native(&self, options: &Options, target: &Target, screen_note: Option<String>) -> Result<Value, String> {
        let screen = self.ask_screen(target);
        // Started before anything is written, so a host without the tap refuses the take whole (the
        // same `Unavailable` the audio tools give); dropped on a later refusal, which ends it.
        let audio = if options.audio {
            let sources = self.audio_sources.read().unwrap_or_else(|p| p.into_inner()).clone();
            Some(sources(&target.udid, target.platform).map_err(|e| format!("audio: {e}"))?)
        } else {
            None
        };
        self.recover_dead(&target.udid);
        self.make_room()?;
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
            external: target.external,
            ..Default::default()
        };
        let io = |what: &str| {
            let what = what.to_owned();
            move |e: std::io::Error| format!("{what}: {e}")
        };
        // The live lock first: a reader that finds the manifest finds the take held, never dead.
        let (recording, live) = self
            .store
            .create_with(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock.clone(), take::hold_live)
            .map_err(io("recording"))?;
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
        let events = sim_recording::recording::track::DiskSink::open(&dir.join("events.jsonl"))
            .map_err(|e| discard(format!("events.jsonl: {e}")))?;
        let subscriber = SubscriberConfig { keyframe_interval: Duration::from_secs(1), bitrate_floor: BITRATE_FLOOR, queue: TAKE_QUEUE };
        let open = hub_opener(self.media.clone(), target.clone(), encoder_config(options));
        let sub = match self.hubs.subscribe(&target.encoder_key(), &options.want, subscriber, open) {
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
            set: target.set.clone(),
            name: target.name.clone(),
            dir,
            token: sim_core::entropy::hex(16).map_err(|e| discard(e.to_string()))?,
            lease: options.lease,
            max_duration: options.max_duration,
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
            host: self.host,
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
        // Beside the encoder's start, so the first row is near the take's first frame.
        take.start_device_state(self.device_state_track(target, &id, &take.dir, origin_mono));
        let deadline = Instant::now() + self.start_timeout;
        let outcome = loop {
            if crate::progress::call_canceled() {
                break Err("canceled: record_start was canceled".to_owned());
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
        self.note_screen(&target.udid, &id, &screen);
        take.set_lease_until(options.lease.map(|l| self.clock.now() + l));
        take.set_ends_at(options.max_duration.map(|d| self.clock.now() + d));
        self.watch_rotations(target);
        if let Some(source) = audio {
            take.start_audio(source);
        }
        if options.logs {
            // The pair comes first, so the first lines drained map through it.
            take.start_guest(self.guest_pair_for(&target.udid, target.platform));
            match self.log_sources_for(target) {
                Ok(sources) => take.start_logs(sources),
                Err(e) => take.warn(format!("error: logs: {e}")),
            }
        }
        let mut started = json!({
            "id": id,
            "lease_token": take.lease_token(),
            "state": "recording",
            "shared_encoder": shared,
            "device": target.udid,
            "lease_s": options.lease.map(|l| l.as_secs()),
            "max_duration_s": options.max_duration.map(|d| d.as_secs()),
            "fps": config.fps,
            "max_size": config.max_size,
            "bitrate": config.bitrate_bps,
            "dir": take.dir,
        });
        if target.external {
            started["display"] = json!("external");
        }
        if let Some(asked) = options.bitrate_asked.filter(|&b| shared && b != config.bitrate_bps) {
            started["bitrate_note"] = json!(format!(
                "the bitrate asked for, {asked}, wasn't used: the running encoder this recording joined was opened at {} bit/s",
                config.bitrate_bps
            ));
        }
        if options.audio {
            started["audio"] = json!(true);
        }
        if let Some(hold) = hold {
            started["hold"] = hold;
        }
        if !shared {
            started["reason"] = json!("no other consumer is using this device's encoder yet");
        }
        if let Some(note) = screen_note {
            started["screen_note"] = json!(note);
        }
        Ok(started)
    }

    /// `record_stop {id}` on Android (#3436, #2428): a recording stops on the path that made it, so
    /// `backend` only checks it (`auto` and none take it as it is). The answer says which path ran.
    fn stop_by_id(&self, p: &Value, id: &str) -> Result<Value, String> {
        let android = self.read(id).ok().is_some_and(|(_, m)| m.device.platform == Some(Platform::Android));
        if !android {
            return self.stop(id);
        }
        let stock = self.is_stock_take(id) || self.made_by_stock(id);
        let mut p = p.clone();
        if str_param(&p, "backend").is_none_or(|b| b == "auto") {
            p["backend"] = json!(if stock { "stock" } else { "native" });
        }
        let made = |by: &str| format!("recording `{id}` was made by the {by} path: stop it with `backend: {by}` (or `auto`)");
        sim_api_core::backend::run(
            "record_stop",
            Platform::Android,
            &self.host.declared("record_stop", Platform::Android),
            &p,
            &mut (),
            |_| None,
            (|_: &mut ()| if stock { Err(made("stock")) } else { Ok(()) }, |_: &mut (), ()| self.stop(id)),
            (|_: &mut ()| if stock { Ok(()) } else { Err(made("native")) }, |_: &mut (), ()| self.stop(id)),
        )
    }

    /// Ends a take of this process (or, finished already, answers what it left): its manifest.
    fn stop(&self, id: &str) -> Result<Value, String> {
        if self.is_stock_take(id) {
            return self.stop_stock(id);
        }
        // Flows queued for this take are appended first: they need the take registered.
        if let Some(take) = self.take(id) {
            let mark = self.backlog(&take);
            self.drain_local(&take, mark, Instant::now() + self.drain());
        }
        let taken = self.takes().remove(id);
        let ours = taken.is_some();
        if let Some(take) = taken {
            // The stop first: the guest pair again (#1043) is best-effort, read while the take
            // winds down and for at most STOP_PAIR_WAIT, so a wedged adbd holds up neither.
            take.request_stop();
            let pair = take.has_guest_pair().then(|| self.guest_pair_within(&take.device, Platform::Android, self.stop_pair_wait()));
            take.join();
            if let Some(pair) = pair {
                take.stop_guest(pair);
            }
            // A finished take may put the host over its quota: what isn't pinned goes, oldest first.
            if let Ok(limits) = &self.limits {
                let _ = self.store.prune(limits.quota);
            }
            self.release_if_idle(&take.device);
            take.settle_files();
        }
        let (device, manifest) = self.read(id)?;
        if !ours && manifest.state.is_live() {
            return Err(format!(
                "recording `{id}` is {:?} in another process (or one that died): stop it where it started, or through the server that holds it",
                manifest.state
            ));
        }
        self.answered(&device, manifest, false)
    }

    /// `manifest` as an answer has it: redacted unless `reveal`.
    fn answered(&self, device: &str, manifest: sim_recording::recording::Manifest, reveal: bool) -> Result<Value, String> {
        let dir = self.store.dir(device, &manifest.id).map_err(|e| e.to_string())?;
        export_bundle::answered_manifest(&dir, manifest, reveal)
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
                return Ok(self.with_files(status::live(&take, now)));
            }
            if let Some(take) = self.stock_take(id) {
                if let Some(token) = str_param(p, "lease_token") {
                    self.renew_stock(&take, token)?;
                }
                return Ok(self.with_files(self.stock_status(&take)));
            }
            let manifest = self.read(id)?.1;
            return Ok(self.with_files(status::of_manifest(&manifest, manifest.state.is_live())));
        }
        let mut takes: Vec<Value> = self.takes_on(p, lookup)?.iter().map(|t| self.with_files(status::live(t, now))).collect();
        // A stock take is the device's too (#4189).
        takes.extend(self.stock_on(&self.device_names(p, lookup)).iter().map(|t| self.with_files(self.stock_status(t))));
        let ring = lookup(p, false).ok().and_then(|t| self.ring_of(&t.udid)).map_or_else(|| json!("off"), |r| r.status());
        Ok(json!({"ring": ring, "takes": takes}))
    }

    /// What `p`'s `device` is called: as given, and the id it finds.
    fn device_names(&self, p: &Value, lookup: &mut Lookup<'_>) -> Vec<String> {
        let mut names: Vec<String> = str_param(p, "device").map(str::to_owned).into_iter().collect();
        if let Ok(target) = lookup(p, false) {
            names.push(target.udid);
        }
        names
    }

    /// The takes of this process on the device `p` names, oldest first.
    fn takes_on(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Vec<Arc<Take>>, String> {
        str_param(p, "device").ok_or("give `id` (a recording) or `device`")?;
        let names = self.device_names(p, lookup);
        let mut takes: Vec<Arc<Take>> = self.takes().values().filter(|t| names.contains(&t.device)).cloned().collect();
        takes.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(takes)
    }

    /// The take a `device` names: the newest one running on it, native or stock. With several, a
    /// call by device acts on the one just started (what a caller who started it means), and the
    /// older ones are named by `id`; `record_stop` and `record_mark` resolve it the same way.
    fn newest_on(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Option<Newest>, String> {
        let names = self.device_names(p, lookup);
        str_param(p, "device").ok_or("give `id` (a recording) or `device`")?;
        let native = self.takes_on(p, lookup)?.into_iter().map(|t| (t.started_ns(), Newest::Native(t)));
        let stock = self.stock_on(&names).into_iter().filter(|t| !t.is_lapsing()).map(|t| (t.started_ns(), Newest::Stock(t)));
        Ok(native.chain(stock).max_by_key(|(at, _)| *at).map(|(_, n)| n))
    }

    fn mark(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let label = need_str(p, "label")?;
        if label.trim().is_empty() || label.len() > MAX_LABEL {
            return Err(format!("`label` is 1 to {MAX_LABEL} bytes of text"));
        }
        if let Some(id) = opt_id(p)? {
            if let Some(take) = self.stock_take(id) {
                return Ok(json!({"t_ns": self.mark_stock(&take, label, "api")?}));
            }
            let take =
                self.take(id).ok_or_else(|| format!("recording `{id}` isn't running in this process: `recordings` lists what there is"))?;
            return Ok(json!({"t_ns": take.mark(label, "api")?}));
        }
        let newest = self.newest_on(p, lookup)?;
        let ring = lookup(p, false).ok().and_then(|t| self.ring_of(&t.udid));
        if newest.is_none() && ring.is_none() {
            return Err("no recording is running and no ring is armed on that device: `record_start` or `record_ring` first".into());
        }
        let mut marked = Vec::new();
        match &newest {
            Some(Newest::Native(take)) => marked.push(json!({"id": take.id, "t_ns": take.mark(label, "api")?})),
            Some(Newest::Stock(take)) => marked.push(json!({"id": take.id, "t_ns": self.mark_stock(take, label, "api")?})),
            None => {}
        }
        let mut answer = json!({"t_ns": marked.last().map_or(Value::Null, |m| m["t_ns"].clone()), "marked": marked});
        // The ring keeps the marker too, so a clip saved later carries it (on the ring's clock here).
        if let Some(ring) = ring {
            answer["ring_t_ns"] = json!(ring.mark(label, "api")?);
        }
        Ok(answer)
    }

    fn list(&self, p: &Value) -> Result<Value, String> {
        let device = str_param(p, "device");
        if let Some(d) = device.filter(|d| !valid_device(d)) {
            return Err(format!("`{d}` isn't a device id"));
        }
        let mut all = self.store.list(device).map_err(|e| e.to_string())?;
        // One that says it is live but that no process holds is a crash's: it reads as `partial`, as `recording` does.
        for m in &mut all {
            if m.state.is_live() && self.take(&m.id).is_none() && !has_live_owner(&self.store, &m.device.id, &m.id) {
                *m = self.recover_one(&m.device.id, &m.id)?;
            }
        }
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
        let keep = opt_bool(p, "keep")?;
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        // An empty label clears it.
        let label = match str_param(p, "label").map(str::trim) {
            Some(l) if l.len() > MAX_LABEL => return Err(format!("`label` is at most {MAX_LABEL} bytes of text")),
            Some(l) => Some(Some(l.to_owned()).filter(|l| !l.is_empty())),
            None => None,
        };
        if keep.is_some() || label.is_some() {
            manifest = self
                .store
                .update(&device, id, |m| {
                    if let Some(keep) = keep {
                        m.keep = keep;
                    }
                    if let Some(label) = &label {
                        m.label.clone_from(label);
                    }
                    m.clone()
                })
                .map_err(|e| e.to_string())?;
        }
        if p.get(UNCOUNTED) != Some(&Value::Bool(true)) {
            self.count_rows(&device, &mut manifest);
        }
        let mut out = self.answered(&device, manifest, reveal)?;
        // Not the manifest's: its file can't say what is sealed after it.
        out["files_cursor"] = self.files_cursor(&device, id);
        Ok(out)
    }

    /// Puts the true counts of the client tracks in the manifest of a running recording, whose file is
    /// behind on them.
    fn count_rows(&self, device: &str, m: &mut sim_recording::recording::Manifest) {
        if !m.state.is_live() || m.tracks.client.is_empty() {
            return;
        }
        let id = m.id.clone();
        if !self.client_tracks.counts(&id, m)
            && let Ok(dir) = self.store.dir(device, &id)
        {
            client_tracks::recount(&dir, m);
        }
    }

    fn delete(&self, id: &str, force: bool) -> Result<Value, String> {
        let (device, manifest) = self.read(id)?;
        if self.take(id).is_some() || manifest.state.is_live() {
            return Err(format!(
                "recording `{id}` is {:?}: stop it (record_stop) before deleting it (one whose process died is marked partial when read, and can be deleted)",
                manifest.state
            ));
        }
        let deleted = if force { self.store.delete_held(&device, id) } else { self.store.delete(&device, id) };
        deleted.map_err(|e| match e.kind() {
            std::io::ErrorKind::ResourceBusy => format!("{e}, or delete it all the same with `force: true`"),
            _ => e.to_string(),
        })?;
        Ok(json!({"deleted": id}))
    }

    /// The device and manifest of recording `id`. One that says it is live but that no process holds
    /// (its owner died) is first marked `partial`: the files read as far as they go.
    /// [`open_recording`] on these recorders.
    fn open(&self, id: &str) -> Result<(std::path::PathBuf, sim_recording::recording::Manifest), String> {
        let (device, mut manifest) = self.read(id)?;
        self.count_rows(&device, &mut manifest);
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        Ok((dir, manifest))
    }

    fn read(&self, id: &str) -> Result<(String, sim_recording::recording::Manifest), String> {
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
    fn recover_one(&self, device: &str, id: &str) -> Result<sim_recording::recording::Manifest, String> {
        self.store
            .update(device, id, |m| {
                if m.state.is_live() {
                    m.state = sim_recording::recording::State::Partial;
                    if let Ok(dir) = self.store.dir(device, id) {
                        m.span.t1_ns = m.span.t1_ns.max(client_tracks::recount(&dir, m));
                        // A take without a transcode names its pictures as it goes: the last may be missing.
                        if m.transcode_off {
                            segments::name_pictures(&dir, m);
                        }
                    }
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
        for m in &list {
            if m.state.is_live() {
                let _ = self.read(&m.id);
            }
            if let Ok(dir) = self.store.dir(device, &m.id) {
                client_tracks::sweep(&dir);
            }
        }
    }

    /// How long the reaper sleeps: a second, or less when a take's `max_duration_s` is up sooner.
    fn until_next(&self) -> Duration {
        let now = self.clock.now();
        let native = self.takes().values().filter_map(|t| t.ends_at()).min();
        let stock = self.stock().values().filter_map(|t| t.ends_at()).min();
        let next = native.into_iter().chain(stock).min().map(|at| at.saturating_duration_since(now));
        next.unwrap_or(REAP_EVERY).clamp(Duration::from_millis(20), REAP_EVERY)
    }

    /// Ends the takes whose lease lapsed or whose `max_duration_s` is up, each marked with why.
    pub(crate) fn reap(&self) {
        self.tick_stock();
        self.client_tracks.keep(|id| self.take(id).is_some() || self.is_stock_take(id));
        let now = self.clock.now();
        let past = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        let ended: Vec<Arc<Take>> = self.takes().values().filter(|t| past(t.ends_at()) || past(t.lease_until())).cloned().collect();
        // Each on a thread of its own: one take's slow stop (its guest pair) holds up no other.
        std::thread::scope(|scope| {
            for take in &ended {
                if let (Some(max), true) = (take.max_duration, past(take.ends_at())) {
                    take.warn(max_duration_note(max));
                } else if let Some(lease) = take.lease {
                    take.warn(format!("lease_lapsed: no record_status with the lease token for {} s", lease.as_secs()));
                }
                scope.spawn(move || {
                    let _ = self.stop(&take.id);
                });
            }
        });
    }

    /// The flow queue of `take`'s device and where it stands now: what a stop must see written.
    fn backlog(&self, take: &Take) -> Option<(Arc<feed::Feeder>, u64)> {
        let key = (take.device.clone(), "network:local".to_owned());
        let feeder = self.feeders.lock().unwrap_or_else(|p| p.into_inner()).get(&key).cloned()?;
        let mark = feeder.mark();
        Some((feeder, mark))
    }

    /// Waits until `deadline` for the flows queued before `backlog` was read to be appended, and
    /// counts in the recording (`gap:network`, the network track's `dropped`) the ones that
    /// weren't. Lines queued later, for the device's other takes, stay queued.
    fn drain_local(&self, take: &Take, backlog: Option<(Arc<feed::Feeder>, u64)>, deadline: Instant) {
        if let Some((feeder, mark)) = backlog {
            let lost = feeder.drain(mark, deadline);
            if lost > 0 {
                take.lose_flows(lost);
            }
        }
    }

    /// Ends every take, finishing its files, and lets go of the devices it owned.
    pub(crate) fn stop_all(&self) {
        self.stop_all_stock();
        let all: Vec<Arc<Take>> = self.takes().values().cloned().collect();
        // One deadline for all of them, each take waiting on its own thread.
        let deadline = Instant::now() + self.drain();
        let marks: Vec<_> = all.iter().map(|take| self.backlog(take)).collect();
        std::thread::scope(|scope| {
            for (take, mark) in all.iter().zip(marks) {
                scope.spawn(move || self.drain_local(take, mark, deadline));
            }
        });
        self.takes().clear();
        for take in &all {
            take.request_stop();
        }
        for take in &all {
            take.join();
        }
        self.stop_rings();
        self.owned().clear();
    }

    /// Makes room for a new recording: what isn't pinned goes, oldest first, while the host is
    /// over its quota; refused (with the numbers) when that isn't enough, or when too much
    /// video waits for the transcode.
    fn make_room(&self) -> Result<(), String> {
        let limits = self.limits.as_ref().map_err(Clone::clone)?;
        let usage = || self.store.usage(None).map_err(|e| format!("recordings: {e}"));
        if queue::admit(&usage()?, limits).is_ok() {
            return Ok(());
        }
        // Pruning to one byte under the quota, so the take that follows has room to start.
        let _ = self.store.prune(limits.quota.saturating_sub(1));
        queue::admit(&usage()?, limits)
    }

    /// Hands a line seen in this process (an event, a flow) to the recorders of `device`: the ones
    /// here when this process owns it, else the owner's, through a queue that never makes the
    /// caller wait. `body` is the line's object without `t`; `mono_ns` is when it happened on the
    /// host's monotonic clock, which each recording maps to its own time.
    pub(crate) fn feed(&self, device: &str, track: &str, mono_ns: u64, body: Value) -> Fed {
        if self.owned().contains_key(device) {
            // A flow comes from a proxy's connection thread, which a disk write must not hold up.
            if track == "network" {
                self.queue(device, track, true, mono_ns, body);
                return Fed::Queued;
            }
            return Fed::Local(self.feed_local(device, track, mono_ns, &body, 0).unwrap_or(0));
        }
        let Some(_) = self.owners.route(&self.store, device, self.cache_now()) else { return Fed::NoRecorder };
        self.queue(device, track, false, mono_ns, body);
        Fed::Queued
    }

    /// Puts a line in the bounded queue of `device`'s `track` (a thread of its own empties it): sent
    /// to the owner in another process, or with `local` appended to this process's recordings.
    fn queue(&self, device: &str, track: &str, local: bool, mono_ns: u64, body: Value) {
        let key = (device.to_owned(), format!("{track}{}", if local { ":local" } else { "" }));
        let feeder = self
            .feeders
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(key)
            .or_insert_with(|| {
                let (me, device, track) = (self.me.clone(), device.to_owned(), track.to_owned());
                feed::Feeder::new(
                    feed::QUEUE,
                    Arc::new(move |fed| {
                        let rec = me.upgrade().ok_or("gone")?;
                        if local {
                            return rec.feed_local(&device, &track, fed.line.mono_ns, &fed.line.body, fed.dropped).map(drop);
                        }
                        let info = rec.owners.route(&rec.store, &device, rec.cache_now()).ok_or("the device has no recorder owner")?;
                        let params = json!({"device": device, "track": track, "mono_ns": fed.line.mono_ns, "line": fed.line.body, "dropped": fed.dropped});
                        owner::call(rec.host, &info, FEED, &params).map(drop).inspect_err(|_| rec.forget_owner(&device))
                    }),
                )
            })
            .clone();
        feeder.push(feed::Line { mono_ns, body });
    }

    /// How many takes are being made: not one that failed and waits for its `record_stop`.
    pub(crate) fn running(&self) -> usize {
        let native = self.takes().values().filter(|t| !t.progress().ended).count();
        native + self.stock().values().filter(|t| t.running()).count()
    }

    #[cfg(any(feature = "inspect", test))]
    /// Whether anything records `device`: this process's recorders, or an owner in another
    /// process. Cheap (an owner lookup is cached), so a tap asks before it builds a line.
    pub(crate) fn records(&self, device: &str) -> bool {
        self.owned().contains_key(device) || self.owners.route(&self.store, device, self.cache_now()).is_some()
    }

    /// Appends a line to this process's recordings of `device`; how many it reached. `dropped`
    /// lines were lost on the way: each recording says `gap:<track>`.
    fn feed_local(&self, device: &str, track: &str, mono_ns: u64, body: &Value, dropped: u64) -> Result<usize, String> {
        if !FED_TRACKS.contains(&track) {
            return Err(format!("track `{track}` isn't fed to recordings: `events`, `network` and `perf` are"));
        }
        let takes: Vec<Arc<Take>> = self.takes().values().filter(|t| t.device == device).cloned().collect();
        for take in &takes {
            if dropped > 0 {
                if track == "network" {
                    take.lose_flows(dropped);
                } else {
                    take.warn(gap_warning(track));
                }
            }
            take.feed(track, mono_ns, body)?;
        }
        // A stock take keeps the events track only.
        let stock = self.stock_on(&[device.to_owned()]);
        for take in &stock {
            take.feed(track, mono_ns, body)?;
        }
        let ring = self.ring_of(device);
        if let Some(ring) = &ring {
            ring.feed(track, mono_ns, body)?;
        }
        Ok(takes.len() + stock.len() + usize::from(ring.is_some()))
    }

    /// `record_feed`, as an owner answers it.
    fn feed_in(&self, p: &Value) -> Result<Value, String> {
        let device = need_str(p, "device")?;
        if !valid_device(device) {
            return Err(format!("`{device}` isn't a device id"));
        }
        let track = need_str(p, "track")?;
        let mono_ns = opt_int(p, "mono_ns")?.ok_or("missing `mono_ns`")?;
        let body = p.get("line").filter(|l| l.is_object()).ok_or("`line` is the line's object, without `t`")?;
        let fed = self.feed_local(device, track, mono_ns, body, opt_int(p, "dropped")?.unwrap_or(0))?;
        Ok(json!({"fed": fed}))
    }
}

/// Whether `method` with `p` makes its process the device's owner when none is: a take's start,
/// or a ring being armed.
fn starts_owner(method: &str, p: &Value) -> bool {
    method == "record_start" || (method == "record_ring" && ring::arms(p))
}

/// What a call that names a recording there isn't is told.
pub fn no_recording(id: &str) -> String {
    format!("no recording `{id}`: `recordings` lists them")
}

/// `p` as another process's owner has to read it: a simulator is found only in its device set, and a call
/// that names none means this process's, which the owner's may not be (#6350).
fn for_owner<'a>(p: &'a Value, lookup: &mut Lookup<'_>) -> Cow<'a, Value> {
    // A recording's id needs no device set.
    if ["id", "set"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null())) {
        return Cow::Borrowed(p);
    }
    let Ok(Target { platform: Platform::Ios, set, .. }) = lookup(p, false) else { return Cow::Borrowed(p) };
    let mut p = if p.is_object() { p.clone() } else { json!({}) };
    p["set"] = json!(set.unwrap_or_default());
    Cow::Owned(p)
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

/// Marks `dir` as written by this process, for tests of other modules.
#[cfg(all(unix, any(test, feature = "testing")))]
pub fn hold_live_for_test(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    take::hold_live(dir)
}
