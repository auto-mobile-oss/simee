//! Streams: a device's screen as H.264 over WHIP, started, watched and stopped through the method
//! table (`stream_start`, `stream_status`, `stream_stop`, `streams`; docs/streaming.md, "Streams
//! from the API").
//!
//! A stream is a worker thread that runs `simee-encode`'s loop on the device's frames and, on the
//! first access unit (an IDR), connects a `simee-rtc` publisher offering that IDR's own
//! `profile-level-id`, then sends every unit. Keyframe requests (PLI/FIR) force IDRs; bandwidth
//! estimates retarget the encoder; a peer that disconnects ends the stream.
//!
//! Streams outlive the call (and the connection) that started them, so they live in one
//! process-wide registry, each with a lease: `stream_status` renews it, and a stream nobody renews
//! for [`LEASE_TTL`] is stopped, so a client that crashed doesn't leave its stream running.
//! Stopping (by `stream_stop` or a lapsed lease) ends the encode loop and sends the WHIP DELETE.
//! There is one stream per device and destination.
//!
//! With `input: true` the publisher offers the `simee-input` data channel, and its events reach
//! the device's own input methods (`touch`, `key`, `type`, `button`, `rotate`, `fold`, `swipe`)
//! through the stream's [`DisplayMap`], on a thread of their own so the publisher's never waits
//! on a device.
//!
//! The encoder, the publisher, the device input and the clock are traits, so the tests run every
//! method on fakes with no network and no device.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::platform::Platform;
use sim_encode::EncoderConfig;
use sim_encode::hub::{Hubs, RecvError, Runner, SubscriberConfig, SubscriberControls, Subscription, Want};
use sim_encode::pacing::Pacing;
use sim_encode::stream::{AccessUnit, Controls, Flow};
use sim_rtc::datachannel::{Button, ButtonPhase, FrameSize, InputEvent, KeyPhase, Orientation, Posture, TouchPhase};
use sim_rtc::{DisplayMap, InputConfig, InputSession, InputSink, KeyframeKind, ProfileLevelId, PublisherConfig, PublisherEvent, Sent};

use sim_api_core::Methods;
use sim_api_core::params::{need_str, opt_bool, str_param};

#[cfg(all(feature = "testing", unix))]
pub mod testing;

/// What the streams read of the session that calls them, besides the table ([`Methods`]): the
/// iOS device set of the call, and a session of the input thread's own.
pub trait Ctx: Methods {
    /// The iOS device set the call named (`Ok(None)` is the default set), or why it can't be used.
    fn device_set(&self) -> Result<Option<String>, String>;

    /// A session for a stream's input thread, which calls the device's input methods on it.
    fn input_session() -> Box<dyn Methods>
    where
        Self: Sized;
}

/// The stream methods, in the table's order.
pub const METHODS: [&str; 4] = ["stream_start", "stream_status", "stream_stop", "streams"];

/// How long a stream runs without a `stream_status` renewing its lease.
pub const LEASE_TTL: Duration = Duration::from_secs(30);
/// How long `stream_start` waits for the first frame and the WHIP connection: the WHIP request
/// (15 s at most), ICE and DTLS (10 s), and the device's first frame.
const START_TIMEOUT: Duration = Duration::from_secs(40);
/// The idle heartbeat: a still screen is re-encoded this often, so a late viewer gets a picture.
pub const HEARTBEAT: Duration = Duration::from_millis(500);
/// A button held down and up through the channel is pressed for at least, and at most, this long.
const BUTTON_HOLD_MS: (u64, u64) = (10, 10_000);

/// Device calls one stream may have waiting; more are refused with `device busy`.
const INPUT_QUEUE: usize = 32;
/// Rotations and folds one stream may have running or waiting on its turns thread (each takes
/// seconds on an iPhone Duo); more are refused with `device busy`.
const TURN_QUEUE: usize = 4;

/// What a rotation or fold is told when the turns thread ended (a panic) before it was sent.
fn turns_stopped() -> String {
    "the turns thread stopped, so this rotation or fold did not run".to_owned()
}

/// The refusal past [`TURN_QUEUE`]: the count includes the one running.
fn turns_busy() -> String {
    format!("device busy: {TURN_QUEUE} rotations or folds are already running or waiting")
}
/// The most characters of `text` one device `type` call takes, so a message never holds the device
/// for long (iOS paces a key report every 3 ms).
const INPUT_CHUNK_CHARS: usize = 256;
/// How long stopping waits, by default, for the device call in flight before it leaves the input
/// thread to finish alone.
const INPUT_JOIN: Duration = Duration::from_secs(2);
/// How often `stream_start` looks at whether its caller canceled it.
const CANCEL_POLL: Duration = Duration::from_millis(25);

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Runs one stream method on the process's streams.
pub fn call<C: Ctx>(s: &mut C, method: &str, p: &Value) -> Result<Value, String> {
    global::<C>().call(method, p, &mut |p, screen| lookup(s, p, screen))
}

// ---------------------------------------------------------------------------------------------
// What the streams run on: the encoder, the publisher, the device's input, the clock.

/// The device a stream shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub platform: Platform,
    pub udid: String,
    pub name: String,
    pub state: DeviceState,
    /// An Android device's AVD directory (its display socket).
    pub avd_dir: Option<PathBuf>,
    /// The size `touch` and `swipe` take, in pixels (asked for only with `input`).
    pub screen: Option<(u32, u32)>,
    /// An iOS device's device set (#409): `None` is the default set.
    pub set: Option<String>,
    /// The device's external display instead of its own screen (`display: external`, #6423).
    pub external: bool,
}

impl Target {
    /// What its shared encoder is kept under: a device's external display has one of its own.
    pub fn encoder_key(&self) -> String {
        if self.external { format!("{}#external", self.udid) } else { self.udid.clone() }
    }
}

/// The `display` of `stream_start` and `record_start`, whose encoder follows the screen in use or the external one.
pub fn check_display(p: &Value) -> Result<(), String> {
    match sim_core::duo::Display::parse(str_param(p, "display")) {
        Ok(sim_core::duo::Display::Active | sim_core::duo::Display::External) => Ok(()),
        _ => Err("`display` is main or external here".into()),
    }
}

/// Whether `p` asks for the external display.
fn wants_external(p: &Value, device: &DeviceInfo) -> Result<bool, String> {
    match sim_core::duo::Display::parse(str_param(p, "display")) {
        Ok(sim_core::duo::Display::External) if device.platform == Platform::Ios => Ok(true),
        Ok(sim_core::duo::Display::External) => {
            Err(format!("display=external is an iPhone's or iPad's; {} is an Android device", device.name))
        }
        _ => Ok(false),
    }
}

/// The encode loop on a device's frames.
pub trait Media: Send + Sync {
    /// Why this host can't stream at all, if it can't.
    fn available(&self) -> Result<(), String>;
    /// Runs the loop for `target` on this thread until `controls` stops it, `sink` says stop, or
    /// the source or the encoder fails.
    fn run(
        &self,
        target: &Target,
        config: &EncoderConfig,
        pacing: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String>;
}

/// A live WHIP session.
pub trait Publication: Send {
    fn send(&mut self, access_unit: &[u8], pts: Duration) -> sim_rtc::Result<Sent>;
    /// The WHIP resource (the DELETE target).
    fn resource(&self) -> String;
    /// Why some viewers may show nothing: the stream's H.264 level is above the one the server
    /// answered.
    fn level_note(&self) -> Option<String> {
        None
    }
    /// Stops the media and sends the WHIP DELETE.
    fn close(self: Box<Self>) -> sim_rtc::Result<()>;
}

/// A connected WHIP session, and why it has no input channel when one was asked for.
pub struct Connected {
    pub publication: Box<dyn Publication>,
    /// Set when the server refused the input data channel and the session runs without it.
    pub input_note: Option<String>,
}

#[cfg(all(any(test, feature = "testing"), unix))]
impl Connected {
    pub fn new(publication: Box<dyn Publication>) -> Connected {
        Connected { publication, input_note: None }
    }
}

/// Opens WHIP sessions. With `input`, a server that refuses the data channel is offered the
/// session without it (`Connected::input_note` says so).
pub trait Whip: Send + Sync {
    fn connect(
        &self,
        config: PublisherConfig,
        input: Option<InputSession>,
        on_event: Box<dyn FnMut(PublisherEvent) + Send>,
    ) -> sim_rtc::Result<Connected>;
}

/// A device's input methods, called on the stream's input thread (where it is made).
pub trait DeviceInput {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String>;
}

/// Makes a [`DeviceInput`] on the thread that will use it.
pub type MakeInput = Arc<dyn Fn() -> Box<dyn DeviceInput> + Send + Sync>;

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The method table, on a session of the input thread's own.
struct ApiInput(Box<dyn Methods>);

impl DeviceInput for ApiInput {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.0.call(method, params)
    }
}

/// `simee-rtc`'s publisher.
struct RtcWhip;

impl Whip for RtcWhip {
    fn connect(
        &self,
        config: PublisherConfig,
        input: Option<InputSession>,
        on_event: Box<dyn FnMut(PublisherEvent) + Send>,
    ) -> sim_rtc::Result<Connected> {
        let (publisher, input_note) = match input {
            Some(input) => sim_rtc::Publisher::connect_with_input_or_without(config, input, on_event)?,
            None => (sim_rtc::Publisher::connect(config, on_event)?, None),
        };
        Ok(Connected { publication: Box::new(publisher), input_note })
    }
}

impl Publication for sim_rtc::Publisher {
    fn send(&mut self, access_unit: &[u8], pts: Duration) -> sim_rtc::Result<Sent> {
        sim_rtc::Publisher::send(self, access_unit, pts)
    }

    fn resource(&self) -> String {
        sim_rtc::Publisher::resource(self).to_string()
    }

    fn level_note(&self) -> Option<String> {
        self.above_negotiated_level().map(|stream| level_note(self.negotiated_profile(), stream))
    }

    fn close(self: Box<Self>) -> sim_rtc::Result<()> {
        sim_rtc::Publisher::close(*self)
    }
}

/// What `stream_status` says of a stream above the level the server answered (#5491).
fn level_note(negotiated: ProfileLevelId, stream: ProfileLevelId) -> String {
    let level = |p: ProfileLevelId| format!("{}.{}", p.level_idc / 10, p.level_idc % 10);
    format!(
        "the video is H.264 level {} and the server answered level {}: it is sent anyway; if a viewer shows nothing, start the stream with a smaller `max_size`",
        level(stream),
        level(negotiated)
    )
}

/// The host's encoder on the device's own frames: VideoToolbox on macOS (the iOS framebuffer's
/// IOSurface, or emu's frame ring), OpenH264 on Linux built with the `openh264` feature (emu's
/// frame ring).
pub struct HostMedia;

impl Media for HostMedia {
    fn available(&self) -> Result<(), String> {
        if sim_encode::available() { Ok(()) } else { Err(UNAVAILABLE.into()) }
    }

    #[cfg(target_os = "macos")]
    fn run(
        &self,
        target: &Target,
        config: &EncoderConfig,
        pacing: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        let text = |e: sim_encode::Error| e.to_string();
        let mut encoder = sim_encode::VtEncoder::new(config.clone()).map_err(text)?;
        match target.platform {
            Platform::Ios => {
                // The context, the display and the source stay on this thread.
                let context = sim_coresim::Context::open(target.set.as_deref()).map_err(|e| e.to_string())?;
                let device = context.device(&target.udid).map_err(|e| e.to_string())?;
                let open = if target.external { sim_encode::IosSource::external } else { sim_encode::IosSource::new };
                let mut source = open(device).map_err(text)?;
                sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(text)
            }
            Platform::Android => {
                let dir = target.avd_dir.as_ref().ok_or_else(|| format!("{}: no AVD directory", target.name))?;
                let mut source = sim_encode::AndroidSource::connect(dir, 0).map_err(text)?;
                sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(text)
            }
        }
    }

    #[cfg(all(target_os = "linux", feature = "openh264"))]
    fn run(
        &self,
        target: &Target,
        config: &EncoderConfig,
        pacing: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        let text = |e: sim_encode::Error| e.to_string();
        match target.platform {
            Platform::Ios => Err(format!("unsupported: {} is an iOS device, and iOS simulators run only on macOS", target.name)),
            Platform::Android => {
                let dir = target.avd_dir.as_ref().ok_or_else(|| format!("{}: no AVD directory", target.name))?;
                let mut encoder = sim_encode::OpenH264Encoder::new(config.clone()).map_err(text)?;
                // Frames at the stream's size from emu, so the encoder's color conversion has
                // little to scale; full size when the stream is.
                let mut source = match config.max_size {
                    Some(max) => sim_encode::AndroidSource::connect_fitted(dir, max, target.screen),
                    None => sim_encode::AndroidSource::connect(dir, 0),
                }
                .map_err(text)?;
                // The device's `highlight` shapes, drawn on a copy of each frame while they show (#2525).
                match sim_core::highlight_store::Watcher::for_device(&target.udid) {
                    Some(watcher) => {
                        let mut source =
                            sim_encode::highlight::HighlightSource::new(source, watcher, sim_encode::AndroidSource::device_size);
                        sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(text)
                    }
                    None => sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(text),
                }
            }
        }
    }

    #[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
    fn run(
        &self,
        _: &Target,
        _: &EncoderConfig,
        _: Pacing,
        _: &Controls,
        _: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        self.available()
    }
}

/// Why `stream_start` fails on a host with no encoder (or, on Windows, no frames): macOS has VideoToolbox, and a Linux build
/// has OpenH264 when it is built with `--features openh264`; Windows has the encoder but no frames yet.
const UNAVAILABLE: &str = if cfg!(target_os = "windows") {
    "unsupported: streaming on Windows needs a frame source from emu, which isn't there yet (#250); the H.264 encoder and decoder are (`--features openh264`)"
} else if cfg!(target_os = "linux") {
    "unsupported: this build of simee has no H.264 encoder; rebuild with `cargo install simee --features openh264` (OpenH264, built from source; needs a C++ compiler)"
} else {
    "unsupported: streaming needs an H.264 encoder, which macOS (VideoToolbox) and Linux builds with the `openh264` feature have"
};

/// The device behind the `device` parameter, through `info` (and `screen`, with `screen`).
pub fn lookup<C: Ctx + ?Sized>(s: &mut C, p: &Value, screen: bool) -> Result<Target, String> {
    // The device set this call named, said again to the calls below (`""` is the default set). One
    // it can't use fails an iOS device only (the calls below say why); an Android device needs none.
    let set = s.device_set();
    // `abis: false`: a stream lookup never needs the guest's properties (an adb shell).
    let mut query = json!({"device": str_param(p, "device").unwrap_or("booted"), "abis": false});
    if let Ok(set) = &set {
        query["set"] = json!(set.clone().unwrap_or_default());
    }
    if let Some(platform) = p.get("platform") {
        query["platform"] = platform.clone();
    }
    let info = s.call("info", &query)?;
    let device: DeviceInfo = serde_json::from_value(info["device"].clone()).map_err(|e| format!("info: {e}"))?;
    let avd_dir = info.get("avd_dir").and_then(Value::as_str).map(PathBuf::from);
    let set = match device.platform {
        Platform::Ios => set?,
        Platform::Android => None,
    };
    let screen = match screen && device.state == DeviceState::Booted {
        true => {
            let in_set = json!(set.clone().unwrap_or_default());
            let query = json!({"device": device.udid, "platform": device.platform.as_str(), "set": in_set});
            let size = s.call("screen", &query)?;
            let side = |k: &str| size[k].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| format!("screen has no {k}: {size}"));
            Some((side("width")?, side("height")?))
        }
        false => None,
    };
    let external = wants_external(p, &device)?;
    Ok(Target { platform: device.platform, udid: device.udid, name: device.name, state: device.state, avd_dir, screen, set, external })
}

static GLOBAL: OnceLock<Arc<Streams>> = OnceLock::new();

/// Stops every stream of this process, each sending its WHIP DELETE: for the server's exit.
pub fn stop_all() {
    if let Some(streams) = GLOBAL.get() {
        streams.stop_all();
    }
}

/// How many streams of this process run now.
pub fn running() -> usize {
    GLOBAL.get().map_or(0, |s| s.running())
}

/// The process's streams, on the host's encoder, `simee-rtc` and the method table, with the thread that
/// stops streams whose lease lapsed.
fn global<C: Ctx>() -> &'static Arc<Streams> {
    GLOBAL.get_or_init(|| {
        let make: MakeInput = Arc::new(|| Box::new(ApiInput(C::input_session())));
        let mut streams = Streams::new(Arc::new(SystemClock), Arc::new(HostMedia), Arc::new(RtcWhip), make);
        streams.hubs = Hubs::process();
        let streams = Arc::new(streams);
        let reaper = streams.clone();
        // Without it a lapsed lease is still seen (and its stream stopped) by the next stream call.
        let _ = std::thread::Builder::new().name("simee-stream-leases".into()).spawn(move || reaper.reap_forever());
        streams
    })
}

// ---------------------------------------------------------------------------------------------
// Parameters.

/// What `stream_start` asks for. Its `Debug` never prints the token.
#[derive(Clone, PartialEq)]
pub struct Options {
    pub whip_url: String,
    pub token: Option<String>,
    /// Plaintext `http` to a host that isn't loopback, which carries no token.
    pub allow_plaintext: bool,
    pub settings: Settings,
    pub want: Want,
    /// The `bitrate` the call named, which an encoder already running doesn't take.
    pub bitrate_asked: Option<u32>,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("whip_url", &self.whip_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("allow_plaintext", &self.allow_plaintext)
            .field("settings", &self.settings)
            .field("want", &self.want)
            .finish()
    }
}

/// The encoding and input settings, with their defaults (what the schema advertises).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub fps: u32,
    /// The longest side of the stream; `None` (`max_size: 0`) is full size.
    pub max_size: Option<u32>,
    pub bitrate: u32,
    pub input: bool,
    /// `own_encoder`: a private encode, whatever else runs on the device.
    pub own_encoder: bool,
}

/// An optional whole-number parameter, refused when it is something else.
pub fn opt_int(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number, not {v}")),
    }
}

/// `stream_start`'s settings: fps (30), max_size (1280; 0 is full size), bitrate (2.5 Mbit/s),
/// input (false); audio must be false for now.
pub fn settings(p: &Value) -> Result<Settings, String> {
    if opt_bool(p, "audio")? == Some(true) {
        return Err("`audio` isn't streamed yet (an Opus track is #265): leave it out or pass false".into());
    }
    let fps = opt_int(p, "fps")?.unwrap_or(30);
    let max_size = opt_int(p, "max_size")?.unwrap_or(1280);
    let bitrate = opt_int(p, "bitrate")?.unwrap_or(2_500_000);
    let narrow = |key: &str, n: u64| u32::try_from(n).map_err(|_| format!("`{key}` {n} is too large"));
    let settings = Settings {
        fps: narrow("fps", fps)?,
        max_size: Some(narrow("max_size", max_size)?).filter(|&m| m > 0),
        bitrate: narrow("bitrate", bitrate)?,
        input: opt_bool(p, "input")?.unwrap_or(false),
        own_encoder: opt_bool(p, "own_encoder")?.unwrap_or(false),
    };
    encoder_config(&settings).validate().map_err(|e| e.to_string())?;
    Ok(settings)
}

/// What the call asked of an encoder it would share: an `fps` or `max_size` it left out takes the
/// one in force (the defaults apply only to an encoder it opens).
fn want(p: &Value) -> Result<Want, String> {
    let narrow = |key: &str, n: u64| u32::try_from(n).map_err(|_| format!("`{key}` {n} is too large"));
    Ok(Want {
        fps: opt_int(p, "fps")?.map(|n| narrow("fps", n)).transpose()?,
        max_size: opt_int(p, "max_size")?.map(|n| narrow("max_size", n)).transpose()?.map(|m| Some(m).filter(|&m| m > 0)),
    })
}

/// `stream_start`'s parameters; the URL is checked as the publisher would check it (a scheme it
/// speaks, plaintext elsewhere than loopback only when allowed and with no token), before anything starts.
pub fn options(p: &Value) -> Result<Options, String> {
    let settings = settings(p)?;
    check_display(p)?;
    if settings.input && str_param(p, "display") == Some("external") {
        return Err("an external display takes no touches: leave `input` out".into());
    }
    let whip_url = need_str(p, "whip_url")?.to_owned();
    let token = str_param(p, "token").filter(|t| !t.is_empty()).map(str::to_owned);
    let allow_plaintext = opt_bool(p, "allow_plaintext")?.unwrap_or(false);
    let whip = sim_rtc::WhipOptions { bearer_token: token.clone(), allow_plaintext, ..sim_rtc::WhipOptions::default() };
    let client = sim_rtc::WhipClient::new(&whip_url, whip).map_err(|e| format!("bad whip_url `{whip_url}`: {e}"))?;
    // One stream per destination: the URL as the client reads it.
    let bitrate_asked = opt_int(p, "bitrate")?.map(|_| settings.bitrate);
    Ok(Options { whip_url: client.endpoint().to_string(), token, allow_plaintext, settings, want: want(p)?, bitrate_asked })
}

fn encoder_config(s: &Settings) -> EncoderConfig {
    let default = EncoderConfig::default();
    EncoderConfig {
        fps: s.fps,
        max_size: s.max_size,
        bitrate_bps: s.bitrate,
        max_bitrate_bps: default.max_bitrate_bps.map(|m| m.max(s.bitrate)),
        ..default
    }
}

/// What a failed WHIP connection says, with the token's refusal called out.
fn whip_error(url: &str, e: &sim_rtc::Error) -> String {
    match e {
        sim_rtc::Error::Status { status: status @ (401 | 403), method, .. } => {
            format!("WHIP {url} refused the credentials ({method} answered {status}): pass a valid `token`")
        }
        other => format!("WHIP {url}: {other}"),
    }
}

// ---------------------------------------------------------------------------------------------
// One stream's progress, shared by its worker, its publisher's events and the methods.

#[derive(Default)]
struct Progress {
    /// Each stage once, in the order reached.
    stages: Vec<(&'static str, Instant)>,
    encoded: u64,
    heartbeats: u64,
    keyframes: u64,
    bytes: u64,
    sent: u64,
    pli: u64,
    fir: u64,
    /// The publisher's latest bandwidth estimate.
    estimate: Option<u64>,
    input_events: u64,
    input_errors: u64,
    last_input_error: Option<String>,
    /// Why the stream runs without the input it asked for (the server refused the channel).
    input_note: Option<String>,
    /// Why some viewers may show nothing ([`level_note`]).
    level_note: Option<String>,
    resource: Option<String>,
    /// Why it is ending or ended: the first reason given wins.
    reason: Option<String>,
    ended: bool,
    /// The WHIP DELETE's outcome, once sent.
    deleted: Option<Result<(), String>>,
}

struct Shared {
    progress: Mutex<Progress>,
    controls: Controls,
    clock: Arc<dyn Clock>,
    /// Set once the stream is ending: the input thread drops queued calls but the releases.
    stopping: AtomicBool,
    /// The shared encoder's end of this stream's requests, when it has no encoder of its own.
    link: Mutex<Option<SubscriberControls>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn link(&self) -> Option<SubscriberControls> {
        self.link.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn stage(&self, name: &'static str) {
        let now = self.clock.now();
        let mut p = self.lock();
        if !p.stages.iter().any(|(s, _)| *s == name) {
            p.stages.push((name, now));
        }
    }

    /// Ends the stream for `reason` (unless another reason came first).
    fn stop(&self, reason: impl Into<String>) {
        self.lock().reason.get_or_insert_with(|| reason.into());
        self.stopping.store(true, Ordering::SeqCst);
        self.controls.stop();
    }

    fn encoded(&self, unit: &AccessUnit) {
        self.stage("first_encoded_frame");
        let mut p = self.lock();
        p.encoded += 1;
        p.heartbeats += u64::from(unit.heartbeat);
        p.keyframes += u64::from(unit.keyframe);
        p.bytes += unit.data.len() as u64;
    }

    fn on_event(&self, event: PublisherEvent) {
        match event {
            PublisherEvent::KeyframeRequested(kind) => {
                let mut p = self.lock();
                match kind {
                    KeyframeKind::Pli => p.pli += 1,
                    KeyframeKind::Fir => p.fir += 1,
                }
                drop(p);
                self.controls.request_keyframe();
                if let Some(link) = self.link() {
                    link.request_keyframe();
                }
            }
            PublisherEvent::BitrateEstimate { bps, .. } => {
                self.lock().estimate = Some(bps);
                self.controls.set_bitrate(bps);
                if let Some(link) = self.link() {
                    link.set_bitrate(bps);
                }
            }
            PublisherEvent::Disconnected => self.stop("the WHIP peer disconnected"),
            PublisherEvent::Connected => {}
        }
    }

    fn input_done(&self, result: &Result<Value, String>) {
        let mut p = self.lock();
        p.input_events += 1;
        if let Err(e) = result {
            p.input_errors += 1;
            p.last_input_error = Some(e.clone());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The registry.

struct Entry {
    id: String,
    target: Target,
    whip_url: String,
    input: bool,
    requested: Instant,
    lease_until: Instant,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

/// Every stream of this process.
pub struct Streams {
    clock: Arc<dyn Clock>,
    media: Arc<dyn Media>,
    whip: Arc<dyn Whip>,
    make_input: MakeInput,
    ttl: Duration,
    start_timeout: Duration,
    /// How long a stop waits for the device call in flight (see [`INPUT_JOIN`]).
    input_join: Duration,
    /// The encoders streams share (and, in time, recorders).
    hubs: Arc<Hubs>,
    entries: Mutex<HashMap<String, Entry>>,
    /// Wakes the lease thread when a stream is added.
    added: Condvar,
    next: AtomicU64,
}

/// Looks up the device a call names; `true` asks for its screen size too.
pub type Lookup<'a> = dyn FnMut(&Value, bool) -> Result<Target, String> + 'a;

impl Streams {
    pub fn new(clock: Arc<dyn Clock>, media: Arc<dyn Media>, whip: Arc<dyn Whip>, make_input: MakeInput) -> Streams {
        Streams {
            clock,
            media,
            whip,
            make_input,
            ttl: LEASE_TTL,
            start_timeout: START_TIMEOUT,
            input_join: INPUT_JOIN,
            hubs: Arc::new(Hubs::new()),
            entries: Mutex::default(),
            added: Condvar::new(),
            next: AtomicU64::new(1),
        }
    }

    /// These streams on `hubs` instead of their own: the registry recorders share.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_hubs(mut self, hubs: Arc<Hubs>) -> Streams {
        self.hubs = hubs;
        self
    }

    /// These streams waiting `join` (not [`INPUT_JOIN`]) for a device call at stop.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_input_join(mut self, join: Duration) -> Streams {
        self.input_join = join;
        self
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn call(&self, method: &str, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        self.reap();
        match method {
            "stream_start" => self.start(p, lookup),
            "stream_status" => self.status(need_str(p, "stream_id")?),
            "stream_stop" => self.stop(need_str(p, "stream_id")?, "stopped by stream_stop"),
            "streams" => {
                let udid = match p.get("device") {
                    None | Some(Value::Null) => None,
                    Some(_) => Some(lookup(p, false)?.udid),
                };
                let now = self.clock.now();
                let entries = self.entries();
                let mut list: Vec<&Entry> = entries.values().filter(|e| udid.as_ref().is_none_or(|u| *u == e.target.udid)).collect();
                list.sort_by_key(|e| e.requested);
                Ok(list.into_iter().map(|e| self.describe(e, now)).collect())
            }
            other => Err(format!("unknown stream method `{other}`")),
        }
    }

    fn start(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let options = options(p)?;
        self.media.available()?;
        // Linux sizes emu's frames from the screen, so a capped stream asks for it without input
        // too; when it can't be had, the stream goes without the hint (full frames, scaled on the
        // CPU) and says so.
        let hint = cfg!(target_os = "linux") && options.settings.max_size.is_some() && !options.settings.input;
        let (target, screen_note) = match lookup(p, options.settings.input || hint) {
            Err(e) if hint => (lookup(p, false)?, Some(format!("no screen size for sizing frames ({e}): frames are scaled on the CPU"))),
            found => (found?, None),
        };
        if target.state != DeviceState::Booted {
            return Err(format!("{} isn't booted ({:?}): boot it before streaming it", target.name, target.state));
        }
        let screen = match (options.settings.input, target.screen) {
            (true, None) => return Err(format!("{}: no screen size to map input onto", target.name)),
            (_, screen) => screen,
        };
        let now = self.clock.now();
        let shared = Arc::new(Shared {
            progress: Mutex::default(),
            controls: Controls::default(),
            clock: self.clock.clone(),
            stopping: AtomicBool::new(false),
            link: Mutex::default(),
        });
        shared.stage("requested");
        let id = {
            let mut entries = self.entries();
            let same = |e: &Entry| e.target.encoder_key() == target.encoder_key() && e.whip_url == options.whip_url;
            if let Some(e) = entries.values().find(|e| same(e) && !e.shared.lock().ended) {
                return Err(format!(
                    "{} is already streaming to {} as {}: stop it (stream_stop) or stream to another URL",
                    target.name, options.whip_url, e.id
                ));
            }
            // An ended stream to the same place is replaced (its worker is done).
            entries.retain(|_, e| !same(e));
            let id = format!("stream-{}", self.next.fetch_add(1, Ordering::Relaxed));
            entries.insert(
                id.clone(),
                Entry {
                    id: id.clone(),
                    target: target.clone(),
                    whip_url: options.whip_url.clone(),
                    input: options.settings.input,
                    requested: now,
                    // Not lapsing while it starts: the start renews it.
                    lease_until: now + self.start_timeout + self.ttl,
                    shared: shared.clone(),
                    worker: None,
                },
            );
            self.added.notify_all();
            id
        };
        let (encoding, config, joined) = match self.encoding(&target, &options, &shared) {
            Ok(found) => found,
            Err(e) => {
                self.entries().remove(&id);
                return Err(e);
            }
        };
        let (ready_tx, ready_rx) = sync_channel(1);
        let worker = Worker {
            encoding,
            config: config.clone(),
            target: target.clone(),
            options: options.clone(),
            screen,
            shared: shared.clone(),
            media: self.media.clone(),
            whip: self.whip.clone(),
            make_input: self.make_input.clone(),
            input_join: self.input_join,
        };
        let spawned = std::thread::Builder::new().name("simee-stream".into()).spawn(move || worker.run(ready_tx));
        match spawned {
            Ok(handle) => self.adopt(&id, handle),
            Err(e) => {
                self.entries().remove(&id);
                return Err(format!("stream thread: {e}"));
            }
        }
        let timed_out = || Err(format!("no first frame and WHIP connection within {} s", self.start_timeout.as_secs()));
        let deadline = Instant::now() + self.start_timeout;
        let outcome = loop {
            if sim_api_core::progress::call_canceled() {
                break Err("canceled: stream_start was canceled".to_owned());
            }
            let slice = deadline.saturating_duration_since(Instant::now()).min(CANCEL_POLL);
            match ready_rx.recv_timeout(slice) {
                Ok(outcome) => break outcome,
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(_) => break timed_out(),
            }
        };
        // Connected, but nobody is waiting for the stream any more: tear it down.
        let outcome = match outcome {
            Ok(_) if sim_api_core::progress::call_canceled() => Err("canceled: stream_start was canceled".to_owned()),
            other => other,
        };
        match outcome {
            Ok(resource) => {
                if let Some(e) = self.entries().get_mut(&id) {
                    e.lease_until = self.clock.now() + self.ttl;
                }
                let mut started = json!({
                    "stream_id": id,
                    "whip_resource": resource,
                    "lease_ttl_s": self.ttl.as_secs(),
                    "device": target.udid,
                });
                if target.external {
                    started["display"] = json!("external");
                }
                if let Some(whep) = sim_core::whep::whep_url(&options.whip_url) {
                    started["whep_url"] = json!(whep);
                }
                started["shared"] = json!(joined.shared);
                started["fps"] = json!(config.fps);
                started["max_size"] = json!(config.max_size);
                started["bitrate"] = json!(config.bitrate_bps);
                if let Some(asked) = options.bitrate_asked.filter(|&b| joined.shared && b != config.bitrate_bps) {
                    started["bitrate_note"] = json!(format!(
                        "`bitrate` {asked} wasn't used: the running encoder this stream joined was opened at {} bit/s \
                         (`own_encoder: true` gets the stream one of its own)",
                        config.bitrate_bps
                    ));
                }
                if let Some(reason) = joined.reason {
                    started["reason"] = json!(reason);
                }
                if let Some(note) = screen_note {
                    started["screen_note"] = json!(note);
                }
                if options.settings.input {
                    let note = shared.lock().input_note.clone();
                    started["input"] = json!(note.is_none());
                    if let Some(note) = note {
                        started["input_note"] = json!(note);
                    }
                }
                Ok(started)
            }
            Err(e) => {
                shared.stop(e.clone());
                let entry = self.entries().remove(&id);
                if let Some(handle) = entry.and_then(|mut e| e.worker.take()) {
                    let _ = handle.join();
                }
                Err(e)
            }
        }
    }

    /// What encodes for this stream: the device's shared encoder (the one running, or a new one
    /// this stream opens), or a private one when it asked for one or wants another fps or size
    /// than the shared one runs at. The configuration in force, and what `stream_start` says of
    /// the sharing.
    fn encoding(&self, target: &Target, options: &Options, shared: &Arc<Shared>) -> Result<(Encoding, EncoderConfig, Joined), String> {
        let settings = &options.settings;
        let own = encoder_config(settings);
        let private = |reason: String| Ok((Encoding::Own, own.clone(), Joined { shared: false, reason: Some(reason) }));
        if settings.own_encoder {
            return private("`own_encoder` asked for an encoder of its own".into());
        }
        let open = hub_opener(self.media.clone(), target.clone(), own.clone());
        let subscriber = SubscriberConfig { keyframe_interval: own.keyframe_interval, bitrate_floor: 0, queue: STREAM_QUEUE };
        match self.hubs.subscribe(&target.encoder_key(), &options.want, subscriber, open).map_err(|e| e.to_string())? {
            Ok(sub) => {
                *shared.link.lock().unwrap_or_else(|p| p.into_inner()) = Some(sub.controls());
                let reason = (!sub.shared()).then(|| "no other consumer is using this device's encoder yet".to_owned());
                let (config, joined) = (sub.config().clone(), Joined { shared: sub.shared(), reason });
                Ok((Encoding::Hub(sub), config, joined))
            }
            Err(unshared) => private(format!("{}: it gets an encoder of its own", unshared.reason)),
        }
    }

    /// Keeps the worker's handle with its entry. A stop that raced the start already removed the
    /// entry: then the worker is joined, with the registry unlocked.
    fn adopt(&self, id: &str, handle: JoinHandle<()>) {
        let orphan = match self.entries().get_mut(id) {
            Some(e) => {
                e.worker = Some(handle);
                None
            }
            None => Some(handle),
        };
        if let Some(handle) = orphan {
            let _ = handle.join();
        }
    }

    /// Stops every stream (each sends its WHIP DELETE) and forgets them all.
    pub fn stop_all(&self) {
        let all: Vec<Entry> = self.entries().drain().map(|(_, e)| e).collect();
        for e in &all {
            e.shared.stop("the server is exiting");
        }
        for mut e in all {
            if let Some(handle) = e.worker.take() {
                let _ = handle.join();
            }
        }
    }

    /// How many haven't ended.
    pub fn running(&self) -> usize {
        self.entries().values().filter(|e| !e.shared.lock().ended).count()
    }

    /// The stream's status; renews its lease unless it has ended.
    fn status(&self, id: &str) -> Result<Value, String> {
        let now = self.clock.now();
        let mut entries = self.entries();
        let e = entries.get_mut(id).ok_or_else(|| no_stream(id))?;
        if !e.shared.lock().ended {
            e.lease_until = now + self.ttl;
        }
        Ok(self.describe(e, now))
    }

    /// Stops a stream (its encode loop, then the WHIP DELETE) and forgets it: its last status, and
    /// whether the DELETE went through.
    fn stop(&self, id: &str, reason: &str) -> Result<Value, String> {
        let mut entry = self.entries().remove(id).ok_or_else(|| no_stream(id))?;
        entry.shared.stop(reason);
        if let Some(handle) = entry.worker.take() {
            let _ = handle.join();
        }
        let mut status = self.describe(&entry, self.clock.now());
        let deleted = entry.shared.lock().deleted.clone();
        status["deleted"] = json!(matches!(deleted, Some(Ok(()))));
        if let Some(Err(e)) = deleted {
            status["delete_error"] = json!(e);
        }
        Ok(status)
    }

    /// Stops every stream whose lease lapsed; ended streams are forgotten then too.
    pub fn reap(&self) {
        let now = self.clock.now();
        let expired: Vec<String> = self.entries().values().filter(|e| e.lease_until <= now).map(|e| e.id.clone()).collect();
        for id in expired {
            let _ = self.stop(&id, &format!("the lease lapsed: no stream_status for {} s", self.ttl.as_secs()));
        }
    }

    /// The lease thread: sleeps until the next lease could lapse, then reaps.
    fn reap_forever(&self) {
        let mut entries = self.entries();
        loop {
            let next = entries.values().map(|e| e.lease_until).min();
            entries = match next {
                None => self.added.wait(entries).unwrap_or_else(|p| p.into_inner()),
                Some(at) => {
                    let wait = at.saturating_duration_since(self.clock.now());
                    if wait.is_zero() {
                        drop(entries);
                        self.reap();
                        self.entries()
                    } else {
                        self.added.wait_timeout(entries, wait).map_or_else(|p| p.into_inner().0, |(g, _)| g)
                    }
                }
            };
        }
    }

    fn describe(&self, e: &Entry, now: Instant) -> Value {
        let p = e.shared.lock();
        let at = |name: &str| p.stages.iter().find(|(s, _)| *s == name).map(|(_, t)| *t);
        let ms = |t: Instant| (t.saturating_duration_since(e.requested).as_secs_f64() * 10_000.0).round() / 10.0;
        let stages: Vec<Value> = p.stages.iter().map(|(name, t)| json!({"stage": name, "ms": ms(*t)})).collect();
        // Rates over the time frames have been encoded, up to the end once it ended.
        let until = at("ended").unwrap_or(now);
        let span = at("first_encoded_frame").map(|f| until.saturating_duration_since(f).as_secs_f64()).filter(|s| *s > 0.0);
        let rate = |n: f64| span.map(|s| (n / s * 10.0).round() / 10.0);
        let state = match (p.ended, &p.resource) {
            (true, _) => "ended",
            (false, Some(_)) => "running",
            (false, None) => "starting",
        };
        let mut v = json!({
            "stream_id": e.id,
            "device": e.target.udid,
            "name": e.target.name,
            "platform": e.target.platform.as_str(),
            "whip_url": e.whip_url,
            "whip_resource": p.resource,
            "state": state,
            "input": e.input && p.input_note.is_none(),
            "lease_ttl_s": self.ttl.as_secs(),
            "lease_expires_in_s": (e.lease_until.saturating_duration_since(now).as_secs_f64() * 10.0).round() / 10.0,
            "stages": stages,
            "stats": {
                "encoded": p.encoded,
                "sent": p.sent,
                "heartbeats": p.heartbeats,
                "keyframes": p.keyframes,
                "bytes": p.bytes,
                "fps": rate(p.encoded as f64),
                "bitrate_bps": rate(p.bytes as f64 * 8.0),
                "bitrate_estimate_bps": p.estimate,
                "pli": p.pli,
                "fir": p.fir,
                "input_events": p.input_events,
                "input_errors": p.input_errors,
            },
        });
        if let Some(whep) = sim_core::whep::whep_url(&e.whip_url) {
            v["whep_url"] = json!(whep);
        }
        if let Some(reason) = &p.reason {
            v["reason"] = json!(reason);
        }
        if let Some(note) = &p.input_note {
            v["input_note"] = json!(note);
        }
        if let Some(note) = &p.level_note {
            v["level_note"] = json!(note);
        }
        if let Some(e) = &p.last_input_error {
            v["stats"]["last_input_error"] = json!(e);
        }
        v
    }
}

fn no_stream(id: &str) -> String {
    format!("no stream `{id}` (it was stopped, or its lease lapsed); `streams` lists the running ones")
}

// ---------------------------------------------------------------------------------------------
// The worker: the encode loop, the publisher, and the input thread.

/// What opens a device's shared encoder: `config`, and the loop that runs `media` on `target`.
/// Streams and recorders open the hub the same way, so whichever comes first sets it up.
pub fn hub_opener(media: Arc<dyn Media>, target: Target, config: EncoderConfig) -> impl FnOnce() -> (EncoderConfig, Runner) {
    move || {
        let runner: Runner = Box::new(move |c, controls, sink| media.run(&target, c, Pacing::new(c.fps, Some(HEARTBEAT)), controls, sink));
        (config, runner)
    }
}

/// What `stream_start` says of the encoder it got.
struct Joined {
    shared: bool,
    /// Why it isn't shared, when it isn't.
    reason: Option<String>,
}

enum Encoding {
    /// The stream's thread runs the encode loop.
    Own,
    /// The device's shared encoder feeds it.
    Hub(Subscription),
}

/// Units a stream's queue holds before the shared encoder starts dropping them for it (about
/// two seconds at 30 fps).
const STREAM_QUEUE: usize = 64;

struct Worker {
    encoding: Encoding,
    /// The encoder configuration in force.
    config: EncoderConfig,
    target: Target,
    options: Options,
    screen: Option<(u32, u32)>,
    shared: Arc<Shared>,
    media: Arc<dyn Media>,
    whip: Arc<dyn Whip>,
    make_input: MakeInput,
    input_join: Duration,
}

impl Worker {
    /// Runs the stream to its end, telling `ready` the WHIP resource once connected (or why not).
    fn run(self, ready: SyncSender<Result<String, String>>) {
        let shared = self.shared.clone();
        let config = self.config.clone();
        let mut shape = None;
        let (mut input, input_thread, queue) = match (self.options.settings.input, self.screen) {
            (true, Some((w, h))) => {
                let map = Arc::new(Mutex::new(DisplayMap::new(w, h)));
                let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
                let thread = spawn_input(queue.clone(), self.make_input.clone(), map.clone(), shared.clone(), &self.target);
                shape = Some(ShapeWatch { map: map.clone(), queue: queue.clone(), asked: None });
                let sink = DeviceSink::new(self.target.platform, map, queue.clone(), shared.clock.clone());
                (Some(InputSession::new(sink, InputConfig::default())), thread, Some(queue))
            }
            _ => (None, None, None),
        };
        let mut ready = Some(ready);
        let mut publication: Option<Box<dyn Publication>> = None;
        let url = self.options.whip_url.clone();
        let mut on_unit = |unit: &AccessUnit| -> sim_encode::Result<Flow> {
            shared.encoded(unit);
            if let Some(shape) = &mut shape {
                shape.see(unit);
            }
            if publication.is_none() {
                let (p, input_note) = match connect(&self.whip, &self.options, &config, unit, input.take(), &shared) {
                    Ok(c) => (c.publication, c.input_note),
                    Err(e) => {
                        shared.lock().reason.get_or_insert(e.clone());
                        send_ready(&mut ready, Err(e.clone()));
                        return Err(sim_encode::Error::Encoder(e));
                    }
                };
                {
                    let mut progress = shared.lock();
                    progress.resource = Some(p.resource());
                    progress.input_note = input_note;
                }
                shared.stage("whip_connected");
                send_ready(&mut ready, Ok(p.resource()));
                publication = Some(p);
            }
            let Some(p) = publication.as_mut() else { return Ok(Flow::Stop) };
            let sent = p.send(&unit.data, unit.pts).map_err(|e| sim_encode::Error::Encoder(format!("WHIP {url}: {e}")))?;
            // Only a keyframe carries the level, which a turned or resized screen changes.
            if unit.keyframe {
                shared.lock().level_note = p.level_note();
            }
            match sent {
                Sent::Queued { .. } => shared.lock().sent += 1,
                Sent::WaitingForKeyframe => {}
            }
            Ok(Flow::Continue)
        };
        let result = match self.encoding {
            Encoding::Own => {
                let pacing = Pacing::new(config.fps, Some(HEARTBEAT));
                self.media.run(&self.target, &config, pacing, &shared.controls, &mut |unit| on_unit(&unit))
            }
            Encoding::Hub(sub) => pump(sub, &shared.controls, &mut on_unit),
        };
        let ended = match result {
            Ok(()) => "the encode loop ended".to_owned(),
            Err(e) => e.strip_prefix("encoder: ").unwrap_or(&e).to_owned(),
        };
        shared.lock().reason.get_or_insert(ended.clone());
        // Ending for any reason: queued device calls but the releases are dropped from here on.
        shared.stopping.store(true, Ordering::SeqCst);
        send_ready(&mut ready, Err(ended));
        if let Some(p) = publication {
            let deleted = p.close().map_err(|e| whip_error(&self.options.whip_url, &e));
            shared.lock().deleted = Some(deleted);
        }
        // Its release (anything still down) reaches the device before the input thread ends.
        drop(input);
        if let Some(queue) = queue {
            queue.close();
        }
        // The DELETE is sent; a device call still running is waited for only briefly.
        if let Some((handle, done)) = input_thread {
            match done.recv_timeout(self.input_join) {
                Err(RecvTimeoutError::Timeout) => drop(handle),
                _ => drop(handle.join()),
            }
        }
        shared.stage("ended");
        shared.lock().ended = true;
    }
}

/// Feeds the stream from its subscription until it is stopped, the sink says stop, or the shared
/// encoder ends (its error). Dropping the subscription on the way out lets the encoder go when
/// this was its last one.
fn pump(sub: Subscription, controls: &Controls, sink: &mut dyn FnMut(&AccessUnit) -> sim_encode::Result<Flow>) -> Result<(), String> {
    while !controls.stopped() {
        match sub.recv_timeout(CANCEL_POLL) {
            Ok(unit) => {
                if sink(&unit).map_err(|e| e.to_string())? == Flow::Stop {
                    break;
                }
            }
            Err(RecvError::Timeout) => {}
            Err(RecvError::Ended(why)) => return Err(why),
        }
    }
    Ok(())
}

fn send_ready(ready: &mut Option<SyncSender<Result<String, String>>>, outcome: Result<String, String>) {
    if let Some(r) = ready.take() {
        let _ = r.try_send(outcome);
    }
}

/// Connects the publisher, offering the first IDR's own `profile-level-id` (its level follows the
/// frame size: a phone-sized picture is level 5.x, which the default `42e01f` offer would refuse).
fn connect(
    whip: &Arc<dyn Whip>,
    options: &Options,
    config: &EncoderConfig,
    first: &AccessUnit,
    input: Option<InputSession>,
    shared: &Arc<Shared>,
) -> Result<Connected, String> {
    let profile = sim_rtc::h264::nal_units(&first.data)
        .into_iter()
        .find_map(ProfileLevelId::from_sps)
        .ok_or("the encoder's first access unit has no SPS")?;
    let mut rtc = PublisherConfig::new(options.whip_url.clone());
    rtc.whip.bearer_token = options.token.clone();
    rtc.whip.allow_plaintext = options.allow_plaintext;
    rtc.profile = profile;
    rtc.start_bitrate_bps = Some(u64::from(config.bitrate_bps));
    rtc.max_bitrate_bps = u64::from(config.max_bitrate_bps.unwrap_or(config.bitrate_bps));
    let events = shared.clone();
    whip.connect(rtc, input, Box::new(move |e| events.on_event(e))).map_err(|e| whip_error(&options.whip_url, &e))
}

// ---------------------------------------------------------------------------------------------
// Input: the data channel's events, mapped onto the device and called on a thread of their own.

/// One call into the device's input methods.
type Call = (&'static str, Value);

/// A call waiting for the device; a release (a touch lifted, a button let go) is never dropped.
struct Queued {
    call: Call,
    release: bool,
    /// A scroll's most `(dx, dy)` on the screen it was mapped onto ([`sim_core::scroll::max_delta`]):
    /// wheel events added up into it stop there.
    scroll_max: Option<(f64, f64)>,
}

#[derive(Default)]
struct QueueState {
    calls: VecDeque<Queued>,
    closed: bool,
}

/// The device calls one stream has waiting, bounded so that a viewer can't queue more work than
/// the device does in a moment (a stop would wait for all of it).
struct InputQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
    cap: usize,
    /// Rotations and folds queued or running, up to [`TURN_QUEUE`]: counted here so the viewer's
    /// own call is refused, not a later one on the input thread.
    turns: AtomicUsize,
}

impl InputQueue {
    fn new(cap: usize) -> InputQueue {
        InputQueue { state: Mutex::default(), ready: Condvar::new(), cap, turns: AtomicUsize::new(0) }
    }

    /// Takes a place for one rotation or fold, or `device busy` when [`TURN_QUEUE`] are waiting.
    /// Only the sink's thread takes places, so the check and the increment don't race.
    fn reserve_turn(&self) -> Result<(), String> {
        if self.turns.load(Ordering::SeqCst) >= TURN_QUEUE {
            return Err(turns_busy());
        }
        self.turns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// A rotation or fold finished, or was dropped: its place is free.
    fn turn_done(&self) {
        let _ = self.turns.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues `calls` together, or none: `device busy` when they don't fit. Releases always fit.
    fn push(&self, calls: Vec<Queued>) -> Result<(), String> {
        let mut state = self.lock();
        if state.closed {
            return Err("the device input has stopped".to_owned());
        }
        // A wheel sends tens of events a second and a scroll plays for a quarter second or more:
        // one behind a scroll still waiting adds its delta to that one (#1243), so a trackpad
        // never fills the queue ahead of a touch. The sum stops at what one scroll can plan (a
        // fast flick outruns the device; the excess is dropped, not refused), and keeps the first
        // event's point.
        if let ([Queued { call: ("scroll", next), scroll_max, .. }], Some(Queued { call: ("scroll", waiting), .. })) =
            (calls.as_slice(), state.calls.back_mut())
        {
            let (max_x, max_y) = scroll_max.unwrap_or((f64::INFINITY, f64::INFINITY));
            for (axis, max) in [("dx", max_x), ("dy", max_y)] {
                let sum = waiting[axis].as_f64().unwrap_or(0.0) + next[axis].as_f64().unwrap_or(0.0);
                waiting[axis] = json!(sum.clamp(-max, max));
            }
            return Ok(());
        }
        if !calls.iter().any(|c| c.release) && state.calls.len() + calls.len() > self.cap {
            return Err(format!("device busy: {} calls are already waiting on the device", state.calls.len()));
        }
        state.calls.extend(calls);
        self.ready.notify_one();
        Ok(())
    }

    /// No more calls come: the thread ends once it has made those queued.
    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }

    /// The next call to make, waiting for one; `None` once closed and empty. While `stopping`,
    /// only releases are returned.
    fn pop(&self, stopping: &AtomicBool) -> Option<Call> {
        let mut state = self.lock();
        loop {
            while let Some(q) = state.calls.pop_front() {
                if q.release || !stopping.load(Ordering::SeqCst) {
                    return Some(q.call);
                }
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// The most one scroll moves on the device `map` maps onto, per axis.
fn scroll_max(map: &DisplayMap) -> (f64, f64) {
    sim_core::scroll::max_delta(sim_core::geometry::Size::new(f64::from(map.device.width), f64::from(map.device.height)))
}

/// Whether `call` lets go of something the device holds.
fn is_release(call: &Call) -> bool {
    match call.0 {
        "touch" => call.1["phase"] == "up",
        "button" => call.1.get("hold_ms").is_some(),
        _ => false,
    }
}

/// `text` in pieces a device types in a moment each.
fn text_chunks(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= INPUT_CHUNK_CHARS {
        return vec![text.to_owned()];
    }
    chars.chunks(INPUT_CHUNK_CHARS).map(|c| c.iter().collect()).collect()
}

/// The thread of [`spawn_input`] and what tells that it ended.
type InputThread = (JoinHandle<()>, Receiver<()>);

/// Calls the device for each event the sink queued. Rotations and folds go to a thread of their
/// own ([`spawn_turns`]): an iPhone Duo's take seconds, and a viewer's touches don't wait behind
/// them.
fn spawn_input(
    queue: Arc<InputQueue>,
    make: MakeInput,
    map: Arc<Mutex<DisplayMap>>,
    shared: Arc<Shared>,
    target: &Target,
) -> Option<InputThread> {
    let device = json!({"device": target.udid, "platform": target.platform.as_str(), "set": target.set.clone().unwrap_or_default()});
    let (done_tx, done_rx) = sync_channel(1);
    let handle = std::thread::Builder::new()
        .name("simee-stream-input".into())
        .spawn(move || {
            let mut input = make();
            let mut turns: Option<(TurnsTx, JoinHandle<()>)> = None;
            while let Some((mut method, mut params)) = queue.pop(&shared.stopping) {
                params["device"] = device["device"].clone();
                params["platform"] = device["platform"].clone();
                params["set"] = device["set"].clone();
                // A wheel that moved nowhere (a flick up then down merged while a scroll waited,
                // or a lone 0/0 event) is no scroll; `scroll` refuses one, and the viewer did
                // nothing wrong (#1804).
                if method == "scroll" && is_zero_scroll(&params) {
                    continue;
                }
                // The frames changed shape: nothing to do on the device but read its size.
                if method == "screen" {
                    reread_size(input.as_mut(), &device, &map);
                    continue;
                }
                if matches!(method, "rotate" | "fold") {
                    let spawn = || spawn_turns(make.clone(), map.clone(), shared.clone(), queue.clone(), device.clone());
                    match send_turn(&mut turns, (method, params), spawn) {
                        // Sent, or refused.
                        TurnSent::Sent => continue,
                        TurnSent::Busy => {
                            queue.turn_done();
                            shared.input_done(&Err(turns_busy()));
                            continue;
                        }
                        // Twice found gone: lost, and told so.
                        TurnSent::Lost => {
                            queue.turn_done();
                            shared.input_done(&Err(turns_stopped()));
                            continue;
                        }
                        // No thread could be started: this thread makes the call.
                        TurnSent::Unsent((m, p)) => {
                            method = m;
                            params = p;
                        }
                    }
                }
                let result = input.call(method, &params);
                shared.input_done(&result);
                if matches!(method, "rotate" | "fold") {
                    queue.turn_done();
                    if result.is_ok() {
                        reread_size(input.as_mut(), &device, &map);
                    }
                }
            }
            if let Some((tx, handle)) = turns {
                lock_turns(&tx).take();
                let _ = handle.join();
            }
            let _ = done_tx.send(());
        })
        .ok()?;
    Some((handle, done_rx))
}

/// Whether a queued `scroll` moves by nothing on both axes.
fn is_zero_scroll(params: &Value) -> bool {
    ["dx", "dy"].iter().all(|axis| params[axis].as_f64().unwrap_or(0.0) == 0.0)
}

/// What became of a turn handed to [`send_turn`].
enum TurnSent {
    Sent,
    /// The turns thread's channel was full.
    Busy,
    /// Two turns threads in a row had ended before the turn was sent.
    Lost,
    /// No turns thread could be started.
    Unsent(Call),
}

/// Sends `call` to the turns thread, starting one first when there is none. A thread that ended
/// (a panic) is reaped and replaced once for this turn; if its replacement is also gone before
/// the send, the turn is lost, not run on the caller's thread.
fn send_turn(
    turns: &mut Option<(TurnsTx, JoinHandle<()>)>,
    call: Call,
    mut spawn: impl FnMut() -> Option<(TurnsTx, JoinHandle<()>)>,
) -> TurnSent {
    let mut call = call;
    for attempt in 0..2 {
        if turns.is_none() {
            *turns = spawn();
        }
        let Some((tx, _)) = &*turns else { return TurnSent::Unsent(call) };
        // In order, one at a time, on the turns thread; a few wait, like the input queue's bound.
        // Under the lock, so a turn either reaches the channel before a dying
        // turns thread empties it, or finds the thread gone (`TurnsEnd`).
        let sent = match &*lock_turns(tx) {
            Some(tx) => tx.try_send(call),
            None => Err(TrySendError::Disconnected(call)),
        };
        match sent {
            Ok(()) => return TurnSent::Sent,
            // The sink refuses before this; the channel's bound is the backstop.
            Err(TrySendError::Full(_)) => return TurnSent::Busy,
            Err(TrySendError::Disconnected(c)) => {
                call = c;
                if let Some((_, handle)) = turns.take() {
                    let _ = handle.join();
                }
                if attempt == 1 {
                    return TurnSent::Lost;
                }
            }
        }
    }
    unreachable!("the second attempt returns")
}

/// The sending end of the turns thread's channel, shared with that thread so that, as it ends,
/// it can drop the sender and empty the channel in one step ([`TurnsEnd`]).
type TurnsTx = Arc<Mutex<Option<SyncSender<Call>>>>;

fn lock_turns(tx: &TurnsTx) -> MutexGuard<'_, Option<SyncSender<Call>>> {
    tx.lock().unwrap_or_else(|p| p.into_inner())
}

/// Frees, as the turns thread ends, a panic included, the queue places of the turns it will never
/// finish: the one `running` and those still in its channel. Without it, a panic in a turn leaks
/// those places and every later turn on the stream is refused as `device busy`.
struct TurnsEnd {
    queue: Arc<InputQueue>,
    shared: Arc<Shared>,
    tx: TurnsTx,
    rx: Receiver<Call>,
    running: bool,
}

impl Drop for TurnsEnd {
    fn drop(&mut self) {
        // Held while emptying: a turn sent after this finds no sender and goes to a new thread.
        let mut tx = lock_turns(&self.tx);
        tx.take();
        // Each lost turn is told so: the caller saw its call accepted.
        if self.running {
            self.queue.turn_done();
            self.shared.input_done(&Err(turns_stopped()));
        }
        for _ in self.rx.try_iter() {
            self.queue.turn_done();
            self.shared.input_done(&Err(turns_stopped()));
        }
    }
}

/// The thread that runs a stream's rotations and folds, in order, on a [`DeviceInput`] of its own;
/// after each, it reads the screen size again so later points map onto the new shape. Turns
/// queued when the stream stops are dropped.
fn spawn_turns(
    make: MakeInput,
    map: Arc<Mutex<DisplayMap>>,
    shared: Arc<Shared>,
    queue: Arc<InputQueue>,
    device: Value,
) -> Option<(TurnsTx, JoinHandle<()>)> {
    let (tx, rx) = sync_channel::<Call>(TURN_QUEUE);
    let tx: TurnsTx = Arc::new(Mutex::new(Some(tx)));
    let mut end = TurnsEnd { queue, shared: shared.clone(), tx: tx.clone(), rx, running: false };
    let handle = std::thread::Builder::new()
        .name("simee-stream-turns".into())
        .spawn(move || {
            let mut input = make();
            while let Ok((method, params)) = end.rx.recv() {
                if shared.stopping.load(Ordering::SeqCst) {
                    end.queue.turn_done();
                    continue;
                }
                end.running = true;
                let result = input.call(method, &params);
                end.running = false;
                shared.input_done(&result);
                end.queue.turn_done();
                if result.is_ok() {
                    reread_size(input.as_mut(), &device, &map);
                }
            }
        })
        .ok()?;
    Some((tx, handle))
}

/// Follows the shape of the frames a stream sends, so that touches on them keep landing after the
/// device was turned or folded by anyone (its own app, the desktop, another client): a viewer's
/// point is only taken from a frame of the shape the map has ([`DisplayMap::to_device`]).
struct ShapeWatch {
    map: Arc<Mutex<DisplayMap>>,
    queue: Arc<InputQueue>,
    /// The shape a read was last asked for: a frame that never matches the size `screen` gives is
    /// asked about once.
    asked: Option<FrameSize>,
}

impl ShapeWatch {
    /// Looks at a unit on its way out; a keyframe says its size (a new size starts with one). A
    /// shape the map doesn't have has the input thread read the screen's size again.
    fn see(&mut self, unit: &AccessUnit) {
        let Some((width, height)) = unit.keyframe.then(|| frame_size(&unit.data)).flatten() else { return };
        let seen = FrameSize::new(width, height);
        if self.map.lock().unwrap_or_else(|p| p.into_inner()).matches(seen) {
            self.asked = None;
        } else if self.asked != Some(seen)
            && self.queue.push(vec![Queued { call: ("screen", json!({})), release: false, scroll_max: None }]).is_ok()
        {
            self.asked = Some(seen);
        }
    }
}

/// The picture size an Annex B access unit's SPS gives.
fn frame_size(unit: &[u8]) -> Option<(u32, u32)> {
    let units = sim_encode::annexb::annex_b_units(unit);
    let sps = units.iter().find(|n| sim_encode::annexb::nal_type(n) == sim_encode::annexb::NAL_SPS)?;
    sim_recording::fmp4::sps_size(sps)
}

/// Reads the device's screen size into the map, after a rotation or a fold changed its shape.
fn reread_size(input: &mut dyn DeviceInput, device: &Value, map: &Mutex<DisplayMap>) {
    let size = input.call("screen", device).ok();
    let side = |k: &str| size.as_ref().and_then(|s| s[k].as_u64()).and_then(|n| u32::try_from(n).ok());
    if let (Some(w), Some(h)) = (side("width"), side("height")) {
        *map.lock().unwrap_or_else(|p| p.into_inner()) = DisplayMap::new(w, h);
    }
}

/// The stream's [`InputSink`]: maps each event onto the device (pixels through the [`DisplayMap`])
/// and queues the call, so the publisher's thread never waits on the device. One touch at a time:
/// the device methods are single-pointer.
struct DeviceSink {
    platform: Platform,
    map: Arc<Mutex<DisplayMap>>,
    queue: Arc<InputQueue>,
    clock: Arc<dyn Clock>,
    /// The pointer that is down on the device, and where it last was.
    pointer: Option<(u32, (f64, f64))>,
    /// Buttons held through the channel, since when.
    held: HashMap<Button, Instant>,
}

impl DeviceSink {
    fn new(platform: Platform, map: Arc<Mutex<DisplayMap>>, queue: Arc<InputQueue>, clock: Arc<dyn Clock>) -> DeviceSink {
        DeviceSink { platform, map, queue, clock, pointer: None, held: HashMap::new() }
    }

    fn map(&self) -> DisplayMap {
        *self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The device call for `event`, if it makes one; an `Err` is the viewer's `sink` error.
    fn translate(&mut self, event: &InputEvent) -> Result<Option<Call>, String> {
        Ok(Some(match event {
            InputEvent::Touch { pointer, phase, point } => {
                match self.pointer {
                    Some((down, _)) if down != *pointer => {
                        return Err(format!(
                            "pointer {pointer}: one touch at a time (pointer {down} is down; multi-touch isn't wired yet)"
                        ));
                    }
                    None if *phase != TouchPhase::Down => return Err(format!("pointer {pointer} isn't down on the device")),
                    _ => {}
                }
                let lift = matches!(phase, TouchPhase::Up | TouchPhase::Cancel);
                let (x, y) = match (self.map().to_device(point), self.pointer) {
                    (Ok(at), _) => at,
                    // A lift from a frame of another shape lifts where the finger was: never stuck.
                    (Err(_), Some((_, last))) if lift => last,
                    (Err(e), _) => return Err(e.to_string()),
                };
                self.pointer = if lift { None } else { Some((*pointer, (x, y))) };
                let phase = match phase {
                    TouchPhase::Down => "down",
                    TouchPhase::Move => "move",
                    TouchPhase::Up | TouchPhase::Cancel => "up",
                };
                ("touch", json!({"x": x, "y": y, "phase": phase}))
            }
            // `key` presses and releases; the release is the down's.
            InputEvent::Key { phase: KeyPhase::Down, usage } => ("key", json!({"usage": usage})),
            InputEvent::Key { phase: KeyPhase::Up, .. } => return Ok(None),
            InputEvent::Text(text) => ("type", json!({"text": text})),
            InputEvent::Button { button, phase } => {
                let name = button_name(self.platform, *button)?;
                match phase {
                    ButtonPhase::Press => ("button", json!({"button": name})),
                    ButtonPhase::Down => {
                        self.held.insert(*button, self.clock.now());
                        return Ok(None);
                    }
                    // Pressed on release, held as long as the viewer held it.
                    ButtonPhase::Up => {
                        let Some(since) = self.held.remove(button) else { return Ok(None) };
                        let ms = self.clock.now().saturating_duration_since(since).as_millis() as u64;
                        ("button", json!({"button": name, "hold_ms": ms.clamp(BUTTON_HOLD_MS.0, BUTTON_HOLD_MS.1)}))
                    }
                }
            }
            InputEvent::Rotate(orientation) => match self.platform {
                Platform::Ios => ("rotate", json!({"orientation": orientation_name(*orientation)})),
                Platform::Android => return Err("Android rotates 90° clockwise per `rotate`: a target orientation isn't wired yet".into()),
            },
            InputEvent::Fold(posture) => ("fold", json!({"posture": posture_name(*posture)})),
            // `scroll` (#1243): drags planned to stay on the screen, held before each lift (no fling).
            InputEvent::Wheel { point, dx, dy } => {
                let map = self.map();
                let (x, y) = map.to_device(point).map_err(|e| e.to_string())?;
                let (dx, dy) = map.delta_to_device(*dx, *dy, point.frame);
                let (max_x, max_y) = scroll_max(&map);
                ("scroll", json!({"x": x, "y": y, "dx": dx.clamp(-max_x, max_x), "dy": dy.clamp(-max_y, max_y)}))
            }
        }))
    }
}

impl InputSink for DeviceSink {
    fn input(&mut self, event: &InputEvent) -> Result<(), String> {
        let (pointer, held) = (self.pointer, self.held.clone());
        let Some(call) = self.translate(event)? else { return Ok(()) };
        let calls: Vec<Call> = match call {
            ("type", p) => text_chunks(p["text"].as_str().unwrap_or_default()).into_iter().map(|t| ("type", json!({"text": t}))).collect(),
            other => vec![other],
        };
        let turn = calls.iter().any(|c| matches!(c.0, "rotate" | "fold"));
        let max = scroll_max(&self.map());
        let queued = calls
            .into_iter()
            .map(|call| Queued { release: is_release(&call), scroll_max: (call.0 == "scroll").then_some(max), call })
            .collect();
        let pushed = if turn { self.queue.reserve_turn() } else { Ok(()) }.and_then(|()| {
            self.queue.push(queued).inspect_err(|_| {
                if turn {
                    self.queue.turn_done();
                }
            })
        });
        pushed.inspect_err(|_| {
            // Refused: the device never saw it, so the touch and buttons are where they were.
            (self.pointer, self.held) = (pointer, held);
        })
    }
}

impl Drop for DeviceSink {
    fn drop(&mut self) {
        self.queue.close();
    }
}

fn button_name(platform: Platform, button: Button) -> Result<&'static str, String> {
    Ok(match (button, platform) {
        (Button::Home, _) => "home",
        (Button::Power, _) => "lock",
        (Button::VolumeUp, _) => "volume-up",
        (Button::VolumeDown, _) => "volume-down",
        (Button::Back, _) => "back",
        (Button::AppSwitch, _) => "recents",
        (Button::Menu, _) => "menu",
        (Button::Assistant, Platform::Ios) => "siri",
        (Button::Assistant, Platform::Android) => return Err("the assistant button isn't wired on Android devices".into()),
    })
}

fn orientation_name(o: Orientation) -> &'static str {
    match o {
        Orientation::Portrait => "portrait",
        Orientation::LandscapeLeft => "landscape-left",
        Orientation::LandscapeRight => "landscape-right",
        Orientation::PortraitUpsideDown => "portrait-upside-down",
    }
}

fn posture_name(p: Posture) -> &'static str {
    match p {
        Posture::Closed => "closed",
        Posture::HalfOpen => "half-opened",
        Posture::Open => "opened",
        Posture::Flipped => "flipped",
        Posture::Tent => "tent",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_rtc::datachannel::{ErrorCode, Point, Reply};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    struct FakeClock(Mutex<Instant>);

    impl FakeClock {
        fn advance(&self, by: Duration) {
            *self.0.lock().expect("clock") += by;
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().expect("clock")
        }
    }

    /// A frame every 5 ms, in real time.
    struct FakeSource {
        next: Instant,
        newest: Option<u64>,
    }

    impl sim_encode::Source for FakeSource {
        type Picture = u64;

        fn wait(&mut self, deadline: Instant) -> sim_encode::Result<Option<Instant>> {
            let at = self.next.min(deadline);
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
            if self.next > deadline {
                return Ok(None);
            }
            self.newest = Some(self.newest.map_or(0, |n| n + 1));
            self.next += ms(5);
            Ok(Some(at))
        }

        fn picture(&mut self) -> sim_encode::Result<Option<&u64>> {
            Ok(self.newest.as_ref())
        }
    }

    /// An IDR (SPS `42e034`, PPS, slice) when asked for one, else a P slice.
    const IDR: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x34, 0x8c, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84];
    const P_SLICE: &[u8] = &[0, 0, 0, 1, 0x41, 0x9a, 0x02];

    struct FakeEncoder;

    impl sim_encode::Encoder<u64> for FakeEncoder {
        fn encode(&mut self, _: &u64, pts: Duration, keyframe: bool) -> sim_encode::Result<Vec<AccessUnit>> {
            let data = if keyframe { IDR } else { P_SLICE }.to_vec();
            Ok(vec![AccessUnit { data, pts, keyframe, heartbeat: false, encode_time: Duration::ZERO }])
        }

        fn set_bitrate(&mut self, _: u64) -> sim_encode::Result<()> {
            Ok(())
        }
    }

    /// `simee-encode`'s own loop on the fake source and encoder.
    #[derive(Default)]
    struct FakeMedia {
        unavailable: bool,
        /// Never produces a frame: a start that never connects.
        stall: bool,
        configs: Mutex<Vec<(String, EncoderConfig)>>,
        /// Encode loops that have returned.
        finished: AtomicUsize,
    }

    /// Counts a loop's end however it ends.
    struct Finished<'a>(&'a AtomicUsize);

    impl Drop for Finished<'_> {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Media for FakeMedia {
        fn available(&self) -> Result<(), String> {
            if self.unavailable { Err("unsupported: no encoder on this host".into()) } else { Ok(()) }
        }

        fn run(
            &self,
            target: &Target,
            config: &EncoderConfig,
            pacing: Pacing,
            controls: &Controls,
            sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
        ) -> Result<(), String> {
            self.configs.lock().expect("configs").push((target.udid.clone(), config.clone()));
            let _finished = Finished(&self.finished);
            while self.stall && !controls.stopped() {
                std::thread::sleep(ms(5));
            }
            if self.stall {
                return Ok(());
            }
            let mut source = FakeSource { next: Instant::now(), newest: None };
            sim_encode::stream::run(&mut source, &mut FakeEncoder, pacing, controls, sink).map(drop).map_err(|e| e.to_string())
        }
    }

    type Events = Arc<Mutex<Option<Box<dyn FnMut(PublisherEvent) + Send>>>>;

    /// What a test can reach of one fake WHIP session.
    #[derive(Clone)]
    struct FakeSession {
        profile: ProfileLevelId,
        /// A level below the stream's, when the server answers one.
        answered: Option<ProfileLevelId>,
        token: Option<String>,
        input: Arc<Mutex<Option<InputSession>>>,
        events: Events,
    }

    impl FakeSession {
        fn fire(&self, event: PublisherEvent) {
            (self.events.lock().expect("events").as_mut().expect("connected"))(event);
        }

        /// Feeds one viewer message to the channel's session, as the publisher's thread would.
        fn viewer(&self, at: Instant, message: &str) -> Vec<Reply> {
            let mut replies = Vec::new();
            let mut input = self.input.lock().expect("input");
            input.as_mut().expect("an input channel").receive(at, false, message.as_bytes(), &mut replies);
            replies
        }
    }

    /// Answers every POST with a resource (or refuses it with `refuse`), with no network; logs
    /// each POST and DELETE.
    #[derive(Default)]
    struct FakeWhip {
        refuse: Option<u16>,
        /// Models a server that refuses the input data channel: the session runs without it.
        refuse_input: bool,
        /// Answers this level, whatever is offered.
        answers: Option<ProfileLevelId>,
        clock: Option<Arc<FakeClock>>,
        log: Arc<Mutex<Vec<String>>>,
        sessions: Mutex<Vec<FakeSession>>,
    }

    impl FakeWhip {
        fn session(&self, n: usize) -> FakeSession {
            self.sessions.lock().expect("sessions")[n].clone()
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().expect("log").clone()
        }
    }

    impl Whip for FakeWhip {
        fn connect(
            &self,
            config: PublisherConfig,
            input: Option<InputSession>,
            on_event: Box<dyn FnMut(PublisherEvent) + Send>,
        ) -> sim_rtc::Result<Connected> {
            self.log.lock().expect("log").push(format!("POST {}", config.endpoint));
            let input_offered = input.is_some();
            let input = if self.refuse_input { None } else { input };
            if let Some(status) = self.refuse {
                return Err(sim_rtc::Error::Status { status, method: "POST", body: "unauthorized".into() });
            }
            // ICE and DTLS take a while.
            if let Some(clock) = &self.clock {
                clock.advance(ms(50));
            }
            let mut sessions = self.sessions.lock().expect("sessions");
            let resource = format!("{}/session-{}", config.endpoint, sessions.len());
            let session = FakeSession {
                profile: config.profile,
                answered: self.answers,
                token: config.whip.bearer_token.clone(),
                input: Arc::new(Mutex::new(input)),
                events: Arc::new(Mutex::new(Some(on_event))),
            };
            sessions.push(session.clone());
            let input_note =
                (self.refuse_input && input_offered).then(|| "the WHIP server refused the input data channel (406 fake)".to_owned());
            Ok(Connected { publication: Box::new(FakePublication { resource, log: self.log.clone(), session }), input_note })
        }
    }

    struct FakePublication {
        resource: String,
        log: Arc<Mutex<Vec<String>>>,
        session: FakeSession,
    }

    impl Publication for FakePublication {
        fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
            Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
        }

        fn resource(&self) -> String {
            self.resource.clone()
        }

        fn level_note(&self) -> Option<String> {
            let stream = ProfileLevelId::new(0x42, 0xe0, 0x34);
            self.session.answered.map(|a| level_note(a, stream))
        }

        fn close(self: Box<Self>) -> sim_rtc::Result<()> {
            // As the publisher's thread ends: the channel's session goes, lifting what is down.
            self.session.events.lock().expect("events").take();
            let input = self.session.input.lock().expect("input").take();
            drop(input);
            self.log.lock().expect("log").push(format!("DELETE {}", self.resource));
            Ok(())
        }
    }

    /// Records every call; `screen` answers the size the test sets.
    struct FakeInput {
        calls: std::sync::mpsc::Sender<(String, Value)>,
        screen: Arc<Mutex<(u32, u32)>>,
        /// Milliseconds each device call (but `screen`) takes.
        slow: Arc<AtomicU64>,
        /// Milliseconds more each `rotate` and `fold` takes (an iPhone Duo's take seconds).
        slow_turns: Arc<AtomicU64>,
    }

    impl DeviceInput for FakeInput {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
            let _ = self.calls.send((method.to_owned(), params.clone()));
            if method == "screen" {
                let (w, h) = *self.screen.lock().expect("screen");
                return Ok(json!({"width": w, "height": h}));
            }
            std::thread::sleep(ms(self.slow.load(Ordering::Relaxed)));
            // As `scroll` does: nothing to scroll is refused.
            if method == "scroll" && params["dx"].as_f64().unwrap_or(0.0) == 0.0 && params["dy"].as_f64().unwrap_or(0.0) == 0.0 {
                return Err("nothing to scroll: dx and dy are both 0".to_owned());
            }
            if matches!(method, "rotate" | "fold") {
                std::thread::sleep(ms(self.slow_turns.load(Ordering::Relaxed)));
            }
            Ok(Value::Null)
        }
    }

    struct Fixture {
        streams: Streams,
        clock: Arc<FakeClock>,
        whip: Arc<FakeWhip>,
        media: Arc<FakeMedia>,
        calls: Receiver<(String, Value)>,
        screen: Arc<Mutex<(u32, u32)>>,
        slow: Arc<AtomicU64>,
        slow_turns: Arc<AtomicU64>,
    }

    /// The stop wait the fixture's streams use, so a test that leaves a slow device call running
    /// doesn't wait out the real [`INPUT_JOIN`].
    const FIXTURE_INPUT_JOIN: Duration = Duration::from_millis(100);

    /// The gap the fixture's hubs wait between requested IDRs, not the real [`sim_encode::hub::KEYFRAME_GAP`].
    const FIXTURE_KEYFRAME_GAP: Duration = Duration::from_millis(100);

    fn fixture_with(whip: FakeWhip, media: FakeMedia) -> Fixture {
        let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
        let whip = Arc::new(FakeWhip { clock: Some(clock.clone()), ..whip });
        let media = Arc::new(media);
        let (tx, calls) = std::sync::mpsc::channel();
        let screen = Arc::new(Mutex::new((1179, 2556)));
        let size = screen.clone();
        let slow = Arc::new(AtomicU64::new(0));
        let pace = slow.clone();
        let slow_turns = Arc::new(AtomicU64::new(0));
        let turns = slow_turns.clone();
        let make: MakeInput = Arc::new(move || {
            Box::new(FakeInput { calls: tx.clone(), screen: size.clone(), slow: pace.clone(), slow_turns: turns.clone() })
        });
        let streams = Streams::new(clock.clone(), media.clone(), whip.clone(), make)
            .with_input_join(FIXTURE_INPUT_JOIN)
            .with_hubs(Arc::new(Hubs::with_keyframe_gap(FIXTURE_KEYFRAME_GAP)));
        Fixture { streams, clock, whip, media, calls, screen, slow, slow_turns }
    }

    fn fixture() -> Fixture {
        fixture_with(FakeWhip::default(), FakeMedia::default())
    }

    fn device(udid: &str, platform: Platform, state: DeviceState) -> Target {
        Target {
            platform,
            udid: udid.into(),
            name: udid.into(),
            state,
            avd_dir: None,
            screen: Some((1179, 2556)),
            set: None,
            external: false,
        }
    }

    /// A device's external display has an encoder of its own, so a stream of it and one of the device's screen can run at once (#6423).
    #[test]
    fn an_external_display_is_encoded_apart_from_the_devices_own_screen() {
        let main = device("iphone", Platform::Ios, DeviceState::Booted);
        let external = Target { external: true, ..main.clone() };
        assert_ne!(main.encoder_key(), external.encoder_key());
        let info = |platform: &str| -> DeviceInfo {
            let device = json!({"udid": "u", "name": "n", "platform": platform, "state": DeviceState::Booted, "runtime_id": "", "device_type_id": "", "available": true});
            serde_json::from_value(device).expect("a device")
        };
        assert_eq!(wants_external(&json!({"display": "external"}), &info("ios")), Ok(true));
        assert_eq!(wants_external(&json!({}), &info("ios")), Ok(false));
        assert!(wants_external(&json!({"display": "external"}), &info("android")).expect_err("iOS only").contains("is an Android device"));
        let url = "http://127.0.0.1:8889/a/whip";
        let of = |p: Value| options(&p).map(drop);
        assert_eq!(of(json!({"whip_url": url, "display": "external"})), Ok(()));
        assert!(of(json!({"whip_url": url, "display": "external", "input": true})).expect_err("no input").contains("takes no touches"));
        assert!(of(json!({"whip_url": url, "display": "inner"})).expect_err("unknown").contains("main or external"));
    }

    /// `iphone` (the default) and `pixel` are booted, `off` isn't.
    fn devices(p: &Value, _screen: bool) -> Result<Target, String> {
        match p["device"].as_str().unwrap_or("booted") {
            "pixel" => Ok(device("pixel", Platform::Android, DeviceState::Booted)),
            "off" => Ok(device("off", Platform::Ios, DeviceState::Shutdown)),
            "iphone" | "booted" => Ok(device("iphone", Platform::Ios, DeviceState::Booted)),
            other => Err(format!("no device matches `{other}`")),
        }
    }

    const URL: &str = "http://127.0.0.1:8889/sim/whip";

    /// A capped stream on Linux asks for the screen to size emu's frames; when that fails the
    /// stream still starts, with a note, and a stream that needs no hint never asks.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failing_screen_lookup_costs_the_size_hint_not_the_stream() {
        let f = fixture();
        let asked = std::cell::RefCell::new(Vec::new());
        let mut lookup = |p: &Value, screen: bool| {
            asked.borrow_mut().push(screen);
            if screen { Err("screen: not answering".to_owned()) } else { devices(p, screen) }
        };
        let started = f.streams.call("stream_start", &json!({"device": "pixel", "whip_url": URL}), &mut lookup).expect("starts");
        assert_eq!(*asked.borrow(), [true, false]);
        assert!(started["screen_note"].as_str().is_some_and(|n| n.contains("not answering") && n.contains("CPU")), "{started}");
        asked.borrow_mut().clear();
        let uncapped = json!({"device": "pixel", "whip_url": "http://127.0.0.1:8889/other/whip", "max_size": 0});
        let started = f.streams.call("stream_start", &uncapped, &mut lookup).expect("starts");
        assert_eq!(*asked.borrow(), [false], "full size needs no screen");
        assert!(started.get("screen_note").is_none());
    }

    impl Fixture {
        fn call(&self, method: &str, p: Value) -> Result<Value, String> {
            self.streams.call(method, &p, &mut devices)
        }

        fn start(&self, p: Value) -> Result<Value, String> {
            self.call("stream_start", p)
        }

        fn status(&self, id: &str) -> Value {
            self.call("stream_status", json!({"stream_id": id})).expect("status")
        }

        /// Waits (in real time) until the stream's status satisfies `ok`.
        fn wait_for(&self, id: &str, ok: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let s = self.status(id);
                if ok(&s) {
                    return s;
                }
                assert!(Instant::now() < deadline, "timed out; last status {s}");
                std::thread::sleep(ms(5));
            }
        }

        /// The next `n` device calls the input thread made (`screen` aside), without the device
        /// fields (each names the iPhone, in the stream's device set: the default one here).
        fn device_calls(&self, n: usize) -> Vec<(String, Value)> {
            let mut got = Vec::new();
            while got.len() < n {
                let Ok((method, mut params)) = self.calls.recv_timeout(Duration::from_secs(5)) else {
                    panic!("only {got:?}");
                };
                let o = params.as_object_mut().expect("object");
                assert_eq!((o.remove("device"), o.remove("platform")), (Some(json!("iphone")), Some(json!("ios"))), "{method}");
                assert_eq!(o.remove("set"), Some(json!("")), "{method}: the default set, said so");
                // The stream's frames are upright, as the points `screen` and `touch` take (#3055).
                assert_eq!(o.remove("panel"), None, "{method}: the upright screen's pixels");
                if method != "screen" {
                    got.push((method, params));
                }
            }
            got
        }
    }

    fn stage_names(status: &Value) -> Vec<String> {
        status["stages"].as_array().expect("stages").iter().map(|s| s["stage"].as_str().expect("stage").to_owned()).collect()
    }

    #[test]
    fn start_connects_on_the_first_idr_and_status_shows_the_stages_in_order() {
        let f = fixture();
        let started = f.start(json!({"device": "iphone", "whip_url": URL, "token": "s3cret"})).expect("start");
        assert_eq!(
            started,
            json!({
                "stream_id": "stream-1", "whip_resource": format!("{URL}/session-0"), "lease_ttl_s": 30, "device": "iphone",
                "whep_url": "http://127.0.0.1:8889/sim/whep",
                "shared": false, "fps": 30, "max_size": 1280, "bitrate": 2_500_000, "reason": "no other consumer is using this device's encoder yet"
            })
        );
        let session = f.whip.session(0);
        assert_eq!(session.profile, ProfileLevelId::new(0x42, 0xe0, 0x34), "the first IDR's own profile-level-id is offered");
        assert_eq!(session.token.as_deref(), Some("s3cret"));
        assert!(session.input.lock().expect("input").is_none(), "no data channel without `input`");
        let (udid, config) = f.media.configs.lock().expect("configs")[0].clone();
        assert_eq!((udid.as_str(), config.fps, config.max_size, config.bitrate_bps), ("iphone", 30, Some(1280), 2_500_000));

        let status = f.wait_for("stream-1", |s| s["stats"]["sent"].as_u64() >= Some(3));
        assert_eq!(stage_names(&status), ["requested", "first_encoded_frame", "whip_connected"]);
        let at: Vec<f64> = status["stages"].as_array().expect("stages").iter().map(|s| s["ms"].as_f64().expect("ms")).collect();
        assert_eq!(at, [0.0, 0.0, 50.0], "the connection took the fake 50 ms after the first frame");
        assert_eq!((&status["state"], &status["platform"], &status["whip_url"]), (&json!("running"), &json!("ios"), &json!(URL)));
        let whep = URL.replace("/whip", "/whep");
        assert_eq!((&started["whep_url"], &status["whep_url"]), (&json!(whep), &json!(whep)), "where a viewer plays it");
        assert_eq!((status["stats"]["keyframes"].as_u64(), status["stats"]["pli"].as_u64()), (Some(1), Some(0)), "{status}");
        assert!(status["stats"]["fps"].as_f64().is_some_and(|f| f > 0.0) && status["stats"]["bytes"].as_u64() > Some(0));
        assert!(!status.to_string().contains("s3cret") && !started.to_string().contains("s3cret"), "the token is never echoed");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn a_url_without_a_whip_segment_has_no_whep_url_in_start_or_status() {
        let f = fixture();
        let started = f.start(json!({"whip_url": "http://127.0.0.1:8889/sim/ingest"})).expect("start");
        let status = f.status("stream-1");
        assert!(started.get("whep_url").is_none() && status.get("whep_url").is_none(), "{started} {status}");
    }

    #[test]
    fn the_viewer_url_drops_the_whip_query() {
        let f = fixture();
        let started = f.start(json!({"whip_url": "http://127.0.0.1:8889/sim/whip?token=s3cret"})).expect("start");
        let status = f.status("stream-1");
        for v in [&started, &status] {
            assert_eq!(v["whep_url"], "http://127.0.0.1:8889/sim/whep", "{v}");
        }
    }

    #[test]
    fn a_lapsed_lease_ends_the_stream_and_deletes_its_resource() {
        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("start");
        f.clock.advance(Duration::from_secs(25));
        assert_eq!(f.status("stream-1")["lease_expires_in_s"], 30.0, "status renews the lease");
        f.clock.advance(Duration::from_secs(25));
        f.streams.reap();
        assert_eq!(f.call("streams", json!({})).expect("streams").as_array().map(Vec::len), Some(1), "renewed: still running");
        assert_eq!((f.whip.log(), f.streams.running()), (vec![format!("POST {URL}")], 1));
        f.clock.advance(Duration::from_secs(6));
        // Any stream call reaps first; the lease thread does the same on its own.
        assert_eq!(f.call("streams", json!({})).expect("streams"), json!([]));
        assert_eq!(f.whip.log(), [format!("POST {URL}"), format!("DELETE {URL}/session-0")]);
        assert_eq!(f.streams.running(), 0);
        let err = f.call("stream_status", json!({"stream_id": "stream-1"})).expect_err("gone");
        assert!(err.contains("no stream `stream-1`"), "{err}");
    }

    #[test]
    fn one_stream_per_device_and_destination() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        let err = f.start(json!({"device": "iphone", "whip_url": URL, "fps": 60})).expect_err("a second to the same place");
        assert!(err.contains("already streaming") && err.contains("stream-1"), "{err}");
        assert_eq!(f.whip.log().len(), 1, "refused before any WHIP request");
        let other_url = "http://127.0.0.1:8889/other/whip";
        assert_eq!(f.start(json!({"device": "iphone", "whip_url": other_url})).expect("another URL")["stream_id"], "stream-2");
        assert_eq!(f.start(json!({"device": "pixel", "whip_url": URL})).expect("another device")["stream_id"], "stream-3");
        let list = f.call("streams", json!({})).expect("streams");
        let ids: Vec<&str> = list.as_array().expect("list").iter().map(|s| s["stream_id"].as_str().expect("id")).collect();
        assert_eq!(ids, ["stream-1", "stream-2", "stream-3"]);
        let mine = f.call("streams", json!({"device": "pixel"})).expect("one device's");
        assert_eq!((mine.as_array().map(Vec::len), &mine[0]["platform"]), (Some(1), &json!("android")));
        assert!(f.call("streams", json!({"device": "nope"})).expect_err("unknown device").contains("no device matches"));
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert_eq!(f.start(json!({"device": "iphone", "whip_url": URL})).expect("free again")["stream_id"], "stream-4");
        for id in ["stream-2", "stream-3", "stream-4"] {
            f.call("stream_stop", json!({"stream_id": id})).expect("stop");
        }
    }

    #[test]
    fn stop_ends_the_loop_then_sends_the_delete() {
        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("start");
        f.wait_for("stream-1", |s| s["stats"]["sent"].as_u64() >= Some(2));
        let stopped = f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert_eq!((&stopped["state"], &stopped["deleted"]), (&json!("ended"), &json!(true)), "{stopped}");
        assert_eq!(stopped["reason"], "stopped by stream_stop");
        assert_eq!(stage_names(&stopped), ["requested", "first_encoded_frame", "whip_connected", "ended"]);
        assert_eq!(f.whip.log(), [format!("POST {URL}"), format!("DELETE {URL}/session-0")]);
        assert!(f.call("stream_stop", json!({"stream_id": "stream-1"})).expect_err("twice").contains("no stream"));
        assert!(f.call("stream_status", json!({"stream_id": "stream-1"})).is_err());
        assert!(f.call("stream_stop", json!({})).expect_err("no id").contains("stream_id"));
    }

    #[test]
    fn refusals_leave_nothing_running() {
        let f = fixture();
        let refused = |p: Value, want: &str| {
            let err = f.start(p.clone()).expect_err(&p.to_string());
            assert!(err.contains(want), "{p}: {err}");
            assert!(!err.contains("s3cret"), "{err}");
        };
        refused(json!({"whip_url": URL, "audio": true}), "#265");
        refused(json!({}), "whip_url");
        refused(json!({"whip_url": "ws://127.0.0.1/whip"}), "bad whip_url");
        #[cfg(not(feature = "tls"))]
        refused(json!({"whip_url": "https://127.0.0.1/whip"}), "https");
        let lan = "http://192.168.1.20:8889/sim/whip";
        refused(json!({"whip_url": lan}), "allow_plaintext: true");
        refused(json!({"whip_url": lan, "token": "s3cret"}), "never sent in the clear");
        refused(json!({"whip_url": lan, "token": "s3cret", "allow_plaintext": true}), "never sent in the clear");
        refused(json!({"whip_url": URL, "fps": 0}), "fps");
        refused(json!({"whip_url": URL, "fps": "fast"}), "whole number");
        refused(json!({"whip_url": URL, "max_size": 8}), "max_size");
        refused(json!({"whip_url": URL, "device": "off"}), "isn't booted");
        refused(json!({"whip_url": URL, "device": "nope"}), "no device matches");
        assert!(f.whip.log().is_empty(), "nothing reached WHIP");

        let denied = fixture_with(FakeWhip { refuse: Some(401), ..FakeWhip::default() }, FakeMedia::default());
        let err = denied.start(json!({"whip_url": URL, "token": "s3cret"})).expect_err("401");
        assert!(err.contains("refused the credentials") && err.contains("401") && err.contains("`token`"), "{err}");
        assert!(!err.contains("s3cret"), "{err}");
        assert_eq!(denied.call("streams", json!({})).expect("streams"), json!([]), "a failed start is forgotten");
        assert_eq!(denied.whip.log(), [format!("POST {URL}")], "no resource, so no DELETE");

        let linux = fixture_with(FakeWhip::default(), FakeMedia { unavailable: true, ..FakeMedia::default() });
        assert!(linux.start(json!({"whip_url": URL})).expect_err("no encoder").starts_with("unsupported"));
        assert_eq!(linux.call("streams", json!({})).expect("streams"), json!([]));
    }

    #[test]
    fn a_stream_leaves_the_host_over_plaintext_when_told_and_over_https() {
        let f = fixture();
        let lan = "http://192.168.1.20:8889/sim/whip";
        f.start(json!({"whip_url": lan, "allow_plaintext": true})).expect("a LAN endpoint");
        assert_eq!(f.whip.log(), [format!("POST {lan}")]);
        #[cfg(feature = "tls")]
        f.start(json!({"whip_url": "https://media.example.com/sim/whip", "token": "s3cret"})).expect("https");
    }

    const OTHER_URL: &str = "http://127.0.0.1:8889/other/whip";

    fn encodes(f: &Fixture) -> usize {
        f.media.configs.lock().expect("configs").len()
    }

    #[test]
    fn a_second_stream_to_a_device_shares_its_encoder_and_the_last_one_out_stops_it() {
        let f = fixture();
        let first = f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        let second = f.start(json!({"device": "iphone", "whip_url": OTHER_URL})).expect("second");
        assert_eq!((&first["shared"], &second["shared"]), (&json!(false), &json!(true)));
        assert_eq!((&second["fps"], &second["max_size"]), (&json!(30), &json!(1280)), "the size and rate in force");
        assert!(second.get("reason").is_none(), "{second}");
        assert_eq!(encodes(&f), 1, "one encode loop for two streams");
        // Both are fed from it, the late one from an IDR.
        let a = f.wait_for("stream-1", |s| s["stats"]["sent"].as_u64() >= Some(3));
        let b = f.wait_for("stream-2", |s| s["stats"]["sent"].as_u64() >= Some(3));
        assert!(b["stats"]["keyframes"].as_u64() >= Some(1), "{b}");
        assert!(a["stats"]["encoded"].as_u64() >= Some(3));
        // One leaving keeps the encoder for the other; the last stops it.
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop first");
        assert_eq!(f.media.finished.load(Ordering::SeqCst), 0);
        let sent = f.status("stream-2")["stats"]["sent"].as_u64();
        f.wait_for("stream-2", |s| s["stats"]["sent"].as_u64() > sent);
        f.call("stream_stop", json!({"stream_id": "stream-2"})).expect("stop second");
        assert_eq!(f.media.finished.load(Ordering::SeqCst), 1, "the source and encoder are released");
        // A later stream opens a new one.
        assert_eq!(f.start(json!({"device": "iphone", "whip_url": URL})).expect("again")["shared"], false);
        assert_eq!(encodes(&f), 2);
        f.call("stream_stop", json!({"stream_id": "stream-3"})).expect("stop");
    }

    #[test]
    fn a_stream_that_omits_fps_and_size_takes_the_ones_in_force() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL, "fps": 15, "max_size": 640})).expect("first");
        let second = f.start(json!({"device": "iphone", "whip_url": OTHER_URL})).expect("second");
        assert_eq!((&second["shared"], &second["fps"], &second["max_size"]), (&json!(true), &json!(15), &json!(640)), "{second}");
        // Asking for what is in force shares too.
        let third = f.start(json!({"device": "iphone", "whip_url": "http://127.0.0.1:8889/third/whip", "fps": 15, "max_size": 640}));
        assert_eq!(third.expect("third")["shared"], true);
        assert_eq!(encodes(&f), 1);
        for id in ["stream-1", "stream-2", "stream-3"] {
            f.call("stream_stop", json!({"stream_id": id})).expect("stop");
        }
    }

    #[test]
    fn a_stream_that_joins_is_told_the_bitrate_the_encoder_was_opened_with() {
        let f = fixture();
        let first = f.start(json!({"device": "iphone", "whip_url": URL, "bitrate": 1_000_000})).expect("first");
        assert_eq!((&first["bitrate"], first.get("bitrate_note")), (&json!(1_000_000), None), "{first}");
        let second = f.start(json!({"device": "iphone", "whip_url": OTHER_URL, "bitrate": 4_000_000})).expect("second");
        assert_eq!((&second["shared"], &second["bitrate"]), (&json!(true), &json!(1_000_000)), "{second}");
        let note = second["bitrate_note"].as_str().expect("a note");
        assert!(note.contains("4000000 wasn't used") && note.contains("1000000 bit/s") && note.contains("own_encoder"), "{note}");
        // Nothing to say to one that named none, or the one in force.
        for (path, p) in [("third", json!({})), ("fourth", json!({"bitrate": 1_000_000}))] {
            let mut p = p;
            p["device"] = json!("iphone");
            p["whip_url"] = json!(format!("http://127.0.0.1:8889/{path}/whip"));
            let joined = f.start(p).expect(path);
            assert_eq!((&joined["shared"], &joined["bitrate"], joined.get("bitrate_note")), (&json!(true), &json!(1_000_000), None));
        }
        // An encoder of its own takes the one asked for.
        let own = json!({"device": "iphone", "whip_url": "http://127.0.0.1:8889/own/whip", "bitrate": 4_000_000, "own_encoder": true});
        let own = f.start(own).expect("own");
        assert_eq!((&own["bitrate"], own.get("bitrate_note")), (&json!(4_000_000), None), "{own}");
        f.streams.stop_all();
    }

    #[test]
    fn a_stream_that_asks_for_another_size_or_rate_gets_an_encoder_of_its_own() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        let full = f.start(json!({"device": "iphone", "whip_url": OTHER_URL, "max_size": 0})).expect("full size");
        assert_eq!((&full["shared"], &full["max_size"], &full["fps"]), (&json!(false), &json!(null), &json!(30)), "{full}");
        assert!(full["reason"].as_str().is_some_and(|r| r.contains("full size") && r.contains("1280")), "{full}");
        let fast = f.start(json!({"device": "iphone", "whip_url": "http://127.0.0.1:8889/third/whip", "fps": 60})).expect("60 fps");
        assert_eq!((&fast["shared"], &fast["fps"]), (&json!(false), &json!(60)));
        assert!(fast["reason"].as_str().is_some_and(|r| r.contains("60 fps")), "{fast}");
        let sizes: Vec<(Option<u32>, u32)> = f.media.configs.lock().expect("configs").iter().map(|(_, c)| (c.max_size, c.fps)).collect();
        assert_eq!(sizes, [(Some(1280), 30), (None, 30), (Some(1280), 60)], "three encoders");
        for id in ["stream-1", "stream-2", "stream-3"] {
            f.call("stream_stop", json!({"stream_id": id})).expect("stop");
        }
        assert_eq!(f.media.finished.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn own_encoder_keeps_a_private_encode_beside_a_shared_one() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        let own = f.start(json!({"device": "iphone", "whip_url": OTHER_URL, "own_encoder": true})).expect("own");
        assert_eq!(own["shared"], false);
        assert!(own["reason"].as_str().is_some_and(|r| r.contains("own_encoder")), "{own}");
        assert_eq!(encodes(&f), 2);
        // Its PLI reaches its own loop, not the shared one's.
        f.wait_for("stream-2", |s| s["stats"]["sent"].as_u64() >= Some(2));
        f.whip.session(1).fire(PublisherEvent::KeyframeRequested(KeyframeKind::Pli));
        f.wait_for("stream-2", |s| s["stats"]["keyframes"].as_u64() >= Some(2));
        assert_eq!(f.status("stream-1")["stats"]["keyframes"], 1);
        for id in ["stream-1", "stream-2"] {
            f.call("stream_stop", json!({"stream_id": id})).expect("stop");
        }
    }

    #[test]
    fn a_viewers_keyframe_request_on_a_shared_encoder_reaches_it() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        f.start(json!({"device": "iphone", "whip_url": OTHER_URL})).expect("second");
        f.wait_for("stream-2", |s| s["stats"]["sent"].as_u64() >= Some(2));
        let before = f.status("stream-1")["stats"]["keyframes"].as_u64();
        f.whip.session(1).fire(PublisherEvent::KeyframeRequested(KeyframeKind::Pli));
        // The IDR is the same unit for both streams.
        f.wait_for("stream-1", |s| s["stats"]["keyframes"].as_u64() > before);
        f.wait_for("stream-2", |s| s["stats"]["keyframes"].as_u64() >= Some(2));
        for id in ["stream-1", "stream-2"] {
            f.call("stream_stop", json!({"stream_id": id})).expect("stop");
        }
    }

    #[test]
    fn one_stream_ending_leaves_the_shared_encoder_to_the_others() {
        let f = fixture();
        f.start(json!({"device": "iphone", "whip_url": URL})).expect("first");
        f.start(json!({"device": "iphone", "whip_url": OTHER_URL})).expect("second");
        f.whip.session(0).fire(PublisherEvent::Disconnected);
        f.wait_for("stream-1", |s| s["state"] == "ended");
        // The other goes on: one stream's end is not the encoder's.
        assert_eq!(f.status("stream-2")["state"], "running");
        f.call("stream_stop", json!({"stream_id": "stream-2"})).expect("stop");
        assert_eq!(f.media.finished.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn keyframe_requests_and_estimates_reach_the_encoder_and_the_stats() {
        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("start");
        f.wait_for("stream-1", |s| s["stats"]["sent"].as_u64() >= Some(2));
        let session = f.whip.session(0);
        session.fire(PublisherEvent::KeyframeRequested(KeyframeKind::Pli));
        session.fire(PublisherEvent::BitrateEstimate { bps: 1_200_000, source: sim_rtc::BitrateSource::Twcc });
        let status = f.wait_for("stream-1", |s| s["stats"]["keyframes"].as_u64() >= Some(2));
        assert_eq!((&status["stats"]["pli"], &status["stats"]["bitrate_estimate_bps"]), (&json!(1), &json!(1_200_000)));
        session.fire(PublisherEvent::KeyframeRequested(KeyframeKind::Fir));
        let status = f.wait_for("stream-1", |s| s["stats"]["keyframes"].as_u64() >= Some(3));
        assert_eq!(status["stats"]["fir"], 1);
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn a_peer_that_disconnects_ends_the_stream_which_stays_listed_until_its_lease_lapses() {
        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("start");
        f.whip.session(0).fire(PublisherEvent::Disconnected);
        let ended = f.wait_for("stream-1", |s| s["state"] == "ended");
        assert_eq!(ended["reason"], "the WHIP peer disconnected");
        assert_eq!(f.streams.running(), 0, "still listed, no longer running");
        assert_eq!(f.whip.log().last(), Some(&format!("DELETE {URL}/session-0")));
        f.clock.advance(Duration::from_secs(10));
        assert_eq!(f.status("stream-1")["lease_expires_in_s"], 20.0, "an ended stream's lease isn't renewed");
        // The same destination can be streamed to again; the ended stream is replaced.
        assert_eq!(f.start(json!({"whip_url": URL})).expect("again")["stream_id"], "stream-2");
        assert_eq!(f.call("streams", json!({})).expect("streams").as_array().map(Vec::len), Some(1));
        f.call("stream_stop", json!({"stream_id": "stream-2"})).expect("stop");
    }

    #[test]
    fn a_server_that_refuses_the_input_channel_streams_without_input_and_says_why() {
        let f = fixture_with(FakeWhip { refuse_input: true, ..FakeWhip::default() }, FakeMedia::default());
        let started = f.start(json!({"whip_url": URL, "input": true})).expect("start");
        assert_eq!(started["input"], false, "{started}");
        let note = started["input_note"].as_str().expect("input_note");
        assert!(note.contains("refused the input data channel"), "{note}");
        let status = f.status("stream-1");
        assert_eq!((&status["input"], &status["input_note"]), (&json!(false), &json!(note)), "{status}");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn a_stream_above_the_answered_level_runs_and_says_so() {
        let low = FakeWhip { answers: Some(ProfileLevelId::CONSTRAINED_BASELINE_3_1), ..FakeWhip::default() };
        let f = fixture_with(low, FakeMedia::default());
        f.start(json!({"whip_url": URL})).expect("start");
        let status = f.wait_for("stream-1", |s| s.get("level_note").is_some());
        assert_eq!(status["state"], "running", "{status}");
        let note = status["level_note"].as_str().expect("a note");
        assert!(note.contains("level 5.2") && note.contains("answered level 3.1") && note.contains("max_size"), "{note}");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");

        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("start");
        let status = f.wait_for("stream-1", |s| s["stats"]["sent"].as_u64() > Some(1));
        assert!(status.get("level_note").is_none(), "{status}");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn start_reports_input_only_when_it_was_asked_for() {
        let f = fixture();
        let plain = f.start(json!({"whip_url": URL})).expect("start");
        assert!(plain.get("input").is_none() && plain.get("input_note").is_none(), "{plain}");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        let with = f.start(json!({"whip_url": URL, "input": true})).expect("start");
        assert_eq!(with["input"], true, "{with}");
        assert!(with.get("input_note").is_none(), "{with}");
        f.call("stream_stop", json!({"stream_id": "stream-2"})).expect("stop");
    }

    #[test]
    fn viewer_input_reaches_the_device_through_the_display_map() {
        let f = fixture();
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        // A 1179x2556 iPhone streamed with its longest side at 1280 is a 590x1280 frame.
        assert_eq!(DisplayMap::new(1179, 2556).stream_size(Some(1280)), FrameSize::new(590, 1280));
        let t = Instant::now();
        let at = |n: u64| t + ms(n);
        let script = [
            r#"{"v":1,"kind":"touch","phase":"down","id":0,"x":0.5,"y":0.25,"w":590,"h":1280}"#,
            r#"{"v":1,"kind":"touch","phase":"move","id":0,"x":0.25,"y":0.5,"w":590,"h":1280}"#,
            r#"{"v":1,"kind":"touch","phase":"up","id":0}"#,
            r#"{"v":1,"kind":"key","phase":"down","usage":4}"#,
            r#"{"v":1,"kind":"key","phase":"up","usage":4}"#,
            r#"{"v":1,"kind":"text","text":"hi"}"#,
            r#"{"v":1,"kind":"button","button":"home"}"#,
            r#"{"v":1,"kind":"button","button":"power","phase":"down"}"#,
        ];
        for (i, message) in script.iter().enumerate() {
            assert_eq!(session.viewer(at(20 * i as u64), message), [], "{message}");
        }
        // The viewer holds power for 700 ms.
        f.clock.advance(ms(700));
        let tail = [
            r#"{"v":1,"kind":"button","button":"power","phase":"up"}"#,
            r#"{"v":1,"kind":"wheel","x":0.5,"y":0.5,"w":590,"h":1280,"dx":0,"dy":128}"#,
        ];
        for (i, message) in tail.iter().enumerate() {
            assert_eq!(session.viewer(at(200 + 20 * i as u64), message), [], "{message}");
        }
        let got = f.device_calls(8);
        let dy = got[7].1["dy"].as_f64().expect("dy");
        assert!((dy - 255.6).abs() < 1e-6, "a 128-pixel scroll of the 1280-high frame is 255.6 device pixels: {dy}");
        let want = [
            ("touch", json!({"x": 589.5, "y": 639.0, "phase": "down"})),
            ("touch", json!({"x": 294.75, "y": 1278.0, "phase": "move"})),
            ("touch", json!({"x": 294.75, "y": 1278.0, "phase": "up"})),
            ("key", json!({"usage": 4})),
            ("type", json!({"text": "hi"})),
            ("button", json!({"button": "home"})),
            ("button", json!({"button": "lock", "hold_ms": 700})),
            ("scroll", json!({"x": 589.5, "y": 1278.0, "dx": 0.0, "dy": dy})),
        ];
        let got: Vec<(&str, Value)> = got.iter().map(|(m, p)| (m.as_str(), p.clone())).collect();
        assert_eq!(got, want);

        // A rotation: the device answers its new size, and points map onto that shape.
        *f.screen.lock().expect("screen") = (2556, 1179);
        assert_eq!(session.viewer(at(300), r#"{"v":1,"kind":"rotate","orientation":"landscape_left"}"#), []);
        assert_eq!(f.device_calls(1), [("rotate".to_owned(), json!({"orientation": "landscape-left"}))]);
        let landscape = r#"{"v":1,"kind":"touch","phase":"down","id":1,"x":0.5,"y":0.5,"w":1280,"h":590}"#;
        let deadline = Instant::now() + Duration::from_secs(5);
        // Refused (a stale frame) until the input thread has read the new size.
        while !session.viewer(at(320), landscape).is_empty() {
            assert!(Instant::now() < deadline, "the map never took the new size");
            std::thread::sleep(ms(5));
        }
        assert_eq!(f.device_calls(1), [("touch".to_owned(), json!({"x": 1278.0, "y": 589.5, "phase": "down"}))]);
        // A second finger while one is down is the sink's refusal.
        let second = session.viewer(at(340), r#"{"v":1,"kind":"touch","phase":"down","id":2,"x":0.1,"y":0.1,"w":1280,"h":590}"#);
        assert!(
            matches!(&second[..], [Reply::Error { code: ErrorCode::Sink, message, .. }] if message.contains("one touch at a time")),
            "{second:?}"
        );
        // Stopping lifts the finger still down.
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert_eq!(f.device_calls(1), [("touch".to_owned(), json!({"x": 1278.0, "y": 589.5, "phase": "up"}))]);
    }

    /// An SPS of a `width` by `height` macroblock picture, constrained baseline.
    fn sps(width: u32, height: u32) -> Vec<u8> {
        fn golomb(bits: &mut Vec<bool>, v: u32) {
            let len = (v + 1).ilog2();
            bits.extend((0..len).map(|_| false));
            bits.extend((0..=len).rev().map(|i| (v + 1) >> i & 1 == 1));
        }
        let mut bits = Vec::new();
        // sps id, log2_max_frame_num, poc type 2, one reference frame, no gaps.
        [0, 0, 2, 1].into_iter().for_each(|v| golomb(&mut bits, v));
        bits.push(false);
        [width - 1, height - 1].into_iter().for_each(|v| golomb(&mut bits, v));
        // Frames only, direct 8x8, no cropping, no VUI, then the stop bit.
        bits.extend([true, true, false, false, true]);
        let mut out = vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e];
        out.extend(bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, &x)| b | u8::from(x) << (7 - i))));
        out
    }

    /// The device turned with no word from the viewer (its own app, another client): the first
    /// keyframe of the new shape has the size read again, once.
    #[test]
    fn frames_of_a_new_shape_have_the_screen_read_again() {
        let map = Arc::new(Mutex::new(DisplayMap::new(1200, 2560)));
        let queue = Arc::new(InputQueue::new(4));
        let mut shape = ShapeWatch { map: map.clone(), queue: queue.clone(), asked: None };
        let unit = |(w, h): (u32, u32), keyframe| AccessUnit {
            data: sps(w, h),
            pts: Duration::ZERO,
            keyframe,
            heartbeat: false,
            encode_time: Duration::ZERO,
        };
        assert_eq!(frame_size(&sps(75, 160)), Some((1200, 2560)));
        let mut asked = |size, keyframe| {
            shape.see(&unit(size, keyframe));
            queue.lock().calls.drain(..).map(|q| q.call.0).collect::<Vec<_>>()
        };
        assert!(asked((75, 160), true).is_empty(), "the shape the map has");
        assert!(asked((160, 75), false).is_empty(), "only a keyframe says a size");
        assert_eq!(asked((160, 75), true), ["screen"]);
        assert!(asked((160, 75), true).is_empty(), "asked about once");
        *map.lock().expect("map") = DisplayMap::new(2560, 1200);
        assert!(asked((160, 75), true).is_empty(), "read");
        assert_eq!(asked((75, 160), true), ["screen"], "and back");
    }

    #[test]
    fn a_viewer_s_touch_doesn_t_wait_behind_a_slow_rotate() {
        let f = fixture();
        f.slow_turns.store(3_000, Ordering::Relaxed);
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        let t = Instant::now();
        let at = |n: u64| t + ms(n);
        assert_eq!(session.viewer(at(0), r#"{"v":1,"kind":"rotate","orientation":"landscape_left"}"#), []);
        assert_eq!(f.device_calls(1), [("rotate".to_owned(), json!({"orientation": "landscape-left"}))]);
        let started = Instant::now();
        assert_eq!(session.viewer(at(20), r#"{"v":1,"kind":"key","phase":"down","usage":4}"#), []);
        assert_eq!(session.viewer(at(30), r#"{"v":1,"kind":"key","phase":"up","usage":4}"#), []);
        assert_eq!(f.device_calls(1), [("key".to_owned(), json!({"usage": 4}))]);
        assert!(started.elapsed() < Duration::from_secs(2), "the key went while the rotate still ran: {:?}", started.elapsed());
        f.slow_turns.store(0, Ordering::Relaxed);
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn a_viewer_cannot_queue_more_turns_than_the_turns_thread_takes() {
        let f = fixture();
        f.slow_turns.store(1_500, Ordering::Relaxed);
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        let t = Instant::now();
        for i in 0..20u64 {
            session.viewer(t + ms(i), r#"{"v":1,"kind":"rotate","orientation":"landscape_left"}"#);
        }
        let refused: Vec<u64> = (0..20u64)
            .filter(|i| busy(&session.viewer(t + ms(100 + i), r#"{"v":1,"kind":"rotate","orientation":"landscape_left"}"#)))
            .collect();
        assert!(refused.len() >= 10, "the viewer is told `device busy` for the turns past the bound: {refused:?}");
        f.slow_turns.store(0, Ordering::Relaxed);
        let began = Instant::now();
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert!(began.elapsed() < Duration::from_secs(10), "stop dropped the queued turns");
    }

    #[test]
    fn wheel_events_behind_a_waiting_scroll_add_up_into_it() {
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let mut sink = DeviceSink::new(Platform::Ios, map, queue.clone(), Arc::new(SystemClock));
        let frame = FrameSize::new(2556, 1179);
        let wheel = |dy: f64| InputEvent::Wheel { point: Point { x: 0.5, y: 0.5, frame }, dx: 0.0, dy };
        // A trackpad's second of events: far more than the queue holds.
        for _ in 0..4 * INPUT_QUEUE {
            sink.input(&wheel(1.0)).expect("coalesced, never busy");
        }
        let stopping = AtomicBool::new(false);
        let (method, first) = queue.pop(&stopping).expect("one scroll");
        assert_eq!(method, "scroll");
        let per = first["dy"].as_f64().expect("dy") / (4 * INPUT_QUEUE) as f64;
        assert!(per > 0.0, "{first}");
        // Taken: the device is playing it, so the next wheel waits as a scroll of its own, and a
        // touch queues behind that one.
        sink.input(&wheel(1.0)).expect("queued");
        sink.input(&wheel(1.0)).expect("coalesced");
        sink.input(&InputEvent::Key { phase: KeyPhase::Down, usage: 4 }).expect("a key");
        sink.input(&wheel(1.0)).expect("a scroll after the key");
        let (method, second) = queue.pop(&stopping).expect("the next scroll");
        assert_eq!(method, "scroll");
        assert!((second["dy"].as_f64().expect("dy") - 2.0 * per).abs() < 1e-9, "{second}");
        assert_eq!(queue.pop(&stopping).expect("the key").0, "key");
        assert_eq!(queue.pop(&stopping).expect("the last scroll").0, "scroll");
    }

    #[test]
    fn wheel_events_that_cancel_out_are_dropped_not_input_errors() {
        let f = fixture();
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        let t = Instant::now();
        let wheel = |dy: i32| format!(r#"{{"v":1,"kind":"wheel","x":0.5,"y":0.5,"w":590,"h":1280,"dx":0,"dy":{dy}}}"#);
        // The device is busy with a key, so the two wheels queue behind it and merge to 0/0.
        f.slow.store(300, Ordering::Relaxed);
        assert_eq!(session.viewer(t, r#"{"v":1,"kind":"key","phase":"down","usage":4}"#), []);
        assert_eq!(f.device_calls(1), [("key".to_owned(), json!({"usage": 4}))]);
        assert_eq!(session.viewer(t + ms(20), &wheel(40)), []);
        assert_eq!(session.viewer(t + ms(40), &wheel(-40)), []);
        // A lone 0/0 wheel too.
        assert_eq!(session.viewer(t + ms(60), &wheel(0)), []);
        f.slow.store(0, Ordering::Relaxed);
        assert_eq!(session.viewer(t + ms(80), r#"{"v":1,"kind":"key","phase":"down","usage":5}"#), []);
        assert_eq!(f.device_calls(1), [("key".to_owned(), json!({"usage": 5}))], "no scroll reached the device");
        let s = f.wait_for("stream-1", |s| s["stats"]["input_events"].as_u64() >= Some(2));
        assert_eq!(s["stats"]["input_errors"], 0, "{s}");
        assert!(s["stats"]["last_input_error"].is_null(), "{s}");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
    }

    #[test]
    fn a_long_flick_merges_up_to_what_one_scroll_plans_and_never_errors() {
        let device = DisplayMap::new(1179, 2556);
        let map = Arc::new(Mutex::new(device));
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let mut sink = DeviceSink::new(Platform::Ios, map, queue.clone(), Arc::new(SystemClock));
        // A viewer at a third of the device's size: each wheel pixel is three device pixels.
        let frame = FrameSize::new(393, 852);
        let wheel = |dx: f64, dy: f64| InputEvent::Wheel { point: Point { x: 0.5, y: 0.9, frame }, dx, dy };
        let (max_x, max_y) = scroll_max(&device);
        let screen = sim_core::geometry::Size::new(1179.0, 2556.0);
        let stopping = AtomicBool::new(false);
        // Three seconds of a 120 Hz trackpad flicking hard, both ways, while the device is busy.
        for sign in [1.0, -1.0] {
            for i in 0..360 {
                sink.input(&wheel(sign * 4.0, sign * 40.0)).expect("coalesced, never refused");
                let state = queue.lock();
                assert_eq!(state.calls.len(), 1, "one scroll waits, however long the flick");
                let p = &state.calls[0].call.1;
                let (dx, dy) = (p["dx"].as_f64().expect("dx"), p["dy"].as_f64().expect("dy"));
                assert!(dx.abs() <= max_x && dy.abs() <= max_y, "event {i}: ({dx}, {dy}) past ({max_x}, {max_y})");
            }
            let (method, p) = queue.pop(&stopping).expect("the merged scroll");
            assert_eq!(method, "scroll");
            assert_eq!(p["dy"].as_f64(), Some(sign * max_y), "the excess is dropped: {p}");
            let at = sim_core::geometry::Point::new(p["x"].as_f64().expect("x"), p["y"].as_f64().expect("y"));
            sim_core::scroll::plan(screen, at, p["dx"].as_f64().expect("dx"), p["dy"].as_f64().expect("dy")).expect("one scroll plans it");
        }
    }

    #[test]
    fn the_sink_refuses_a_turn_past_the_bound_at_once_and_a_finished_turn_frees_its_place() {
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let mut sink = DeviceSink::new(Platform::Ios, map, queue.clone(), Arc::new(SystemClock));
        let rotate = InputEvent::Rotate(Orientation::LandscapeLeft);
        for _ in 0..TURN_QUEUE {
            sink.input(&rotate).expect("queued");
        }
        let err = sink.input(&InputEvent::Fold(Posture::HalfOpen)).expect_err("a fifth turn");
        assert!(err.contains("device busy"), "{err}");
        // Other calls are not turns.
        sink.input(&InputEvent::Key { phase: KeyPhase::Down, usage: 4 }).expect("a key still fits");
        queue.turn_done();
        sink.input(&rotate).expect("a finished turn frees its place");
    }

    #[test]
    fn a_panicking_turn_gives_back_every_place_it_and_the_turns_behind_it_held() {
        /// Each call waits for the test's go, then panics, as a bug in `rotate` would.
        struct PanicInput(Arc<Mutex<Receiver<()>>>);
        impl DeviceInput for PanicInput {
            fn call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
                let _ = self.0.lock().unwrap_or_else(|p| p.into_inner()).recv();
                panic!("{method} panicked");
            }
        }
        let (go, gate) = std::sync::mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let make: MakeInput = Arc::new(move || Box::new(PanicInput(gate.clone())));
        let shared = Arc::new(Shared {
            progress: Mutex::default(),
            controls: Controls::default(),
            clock: Arc::new(SystemClock),
            stopping: AtomicBool::new(false),
            link: Mutex::default(),
        });
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let (tx, handle) = spawn_turns(make, map, shared, queue.clone(), json!({"device": "iphone"})).expect("turns thread");
        // One running, three waiting in the channel: every place taken.
        for _ in 0..TURN_QUEUE {
            queue.reserve_turn().expect("a place");
            lock_turns(&tx).as_ref().expect("sender").send(("rotate", json!({}))).expect("queued");
        }
        assert!(queue.reserve_turn().expect_err("full").contains("running or waiting"));
        go.send(()).expect("go");
        assert!(handle.join().is_err(), "the turn panicked");
        assert_eq!(queue.turns.load(Ordering::SeqCst), 0, "the running turn's place and the queued ones' are free");
        assert!(lock_turns(&tx).is_none(), "a later turn finds the thread gone and frees its own place");
        for _ in 0..TURN_QUEUE {
            queue.reserve_turn().expect("places again");
        }
    }

    #[test]
    fn a_panicking_turn_and_those_behind_it_report_the_loss_and_the_next_turn_runs() {
        /// The first `rotate` waits for the test's go and panics, as a bug in it would; every
        /// call after answers.
        struct OncePanics(Arc<AtomicBool>, Arc<Mutex<Receiver<()>>>, std::sync::mpsc::Sender<String>);
        impl DeviceInput for OncePanics {
            fn call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
                if method == "rotate" && self.0.swap(false, Ordering::SeqCst) {
                    let _ = self.1.lock().unwrap_or_else(|p| p.into_inner()).recv();
                    panic!("rotate panicked");
                }
                let _ = self.2.send(method.to_owned());
                Ok(Value::Null)
            }
        }
        let (seen_tx, seen) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let armed = Arc::new(AtomicBool::new(true));
        let seen_tx = Mutex::new(seen_tx);
        let make: MakeInput = Arc::new(move || {
            let tx = seen_tx.lock().unwrap_or_else(|p| p.into_inner()).clone();
            Box::new(OncePanics(armed.clone(), gate.clone(), tx))
        });
        let shared = Arc::new(Shared {
            progress: Mutex::default(),
            controls: Controls::default(),
            clock: Arc::new(SystemClock),
            stopping: AtomicBool::new(false),
            link: Mutex::default(),
        });
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let target = device("iphone", Platform::Ios, DeviceState::Booted);
        let (handle, done) = spawn_input(queue.clone(), make, map, shared.clone(), &target).expect("input thread");
        let turn = || {
            queue.reserve_turn().expect("a place");
            queue.push(vec![Queued { call: ("rotate", json!({})), release: false, scroll_max: None }]).expect("queued");
        };
        let wait = |what: &str, cond: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !cond() {
                assert!(began.elapsed() < Duration::from_secs(10), "timed out: {what}");
                std::thread::sleep(ms(5));
            }
        };
        // Turn 1 is running (held), turns 2 and 3 wait behind it in the turns thread's channel.
        for _ in 0..3 {
            turn();
        }
        wait("the input thread took the turns", &|| queue.lock().calls.is_empty());
        // The input thread is in order: once it has made a plain call, it has sent the turns.
        queue.push(vec![Queued { call: ("key", json!({})), release: false, scroll_max: None }]).expect("queued");
        assert_eq!(seen.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("key"));
        go.send(()).expect("go");
        wait("all three lost turns were reported", &|| shared.lock().input_errors == 3);
        let error = shared.lock().last_input_error.clone().expect("error");
        assert!(error.contains("turns thread stopped"), "{error}");
        wait("their places are free", &|| queue.turns.load(Ordering::SeqCst) == 0);
        // A healthy turn after the panic goes to a new turns thread and runs.
        turn();
        assert_eq!(seen.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("rotate"));
        queue.close();
        done.recv_timeout(Duration::from_secs(10)).expect("input thread ended");
        let _ = handle.join();
        let p = shared.lock();
        assert_eq!(p.input_errors, 3, "only the three lost turns failed");
        assert_eq!(p.input_events, 5, "the key and the fourth turn ran");
    }

    #[test]
    fn a_turn_finding_two_turns_threads_gone_is_lost() {
        let dead = || {
            let (tx, rx) = sync_channel::<Call>(1);
            drop(rx);
            let handle = std::thread::spawn(|| {});
            Some((Arc::new(Mutex::new(Some(tx))), handle))
        };
        let mut spawned = 0;
        let mut turns = dead();
        let sent = send_turn(&mut turns, ("rotate", json!({})), || {
            spawned += 1;
            dead()
        });
        assert!(matches!(sent, TurnSent::Lost));
        assert_eq!(spawned, 1, "replaced once");
        assert!(turns.is_none(), "the dead thread was reaped");
        // No thread to start: the caller makes the call.
        let sent = send_turn(&mut turns, ("rotate", json!({})), || None);
        assert!(matches!(sent, TurnSent::Unsent(("rotate", _))));
    }

    #[test]
    fn a_turns_thread_that_dies_twice_reports_the_turn_lost_and_the_input_thread_stays_free() {
        /// Records what the input thread is asked to make.
        struct Records(std::sync::mpsc::Sender<String>);
        impl DeviceInput for Records {
            fn call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
                let _ = self.0.send(method.to_owned());
                Ok(Value::Null)
            }
        }
        let (seen_tx, seen) = std::sync::mpsc::channel();
        let seen_tx = Mutex::new(seen_tx);
        let made = Arc::new(AtomicUsize::new(0));
        // The input thread's input is made; every turns thread's `make` panics.
        let make: MakeInput = Arc::new(move || {
            if made.fetch_add(1, Ordering::SeqCst) > 0 {
                panic!("make panicked");
            }
            Box::new(Records(seen_tx.lock().unwrap_or_else(|p| p.into_inner()).clone()))
        });
        let shared = Arc::new(Shared {
            progress: Mutex::default(),
            controls: Controls::default(),
            clock: Arc::new(SystemClock),
            stopping: AtomicBool::new(false),
            link: Mutex::default(),
        });
        let queue = Arc::new(InputQueue::new(INPUT_QUEUE));
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let target = device("iphone", Platform::Ios, DeviceState::Booted);
        let (handle, done) = spawn_input(queue.clone(), make, map, shared.clone(), &target).expect("input thread");
        queue.reserve_turn().expect("a place");
        queue.push(vec![Queued { call: ("rotate", json!({})), release: false, scroll_max: None }]).expect("queued");
        // A plain call after it: when it has run, the turn has been dealt with.
        queue.push(vec![Queued { call: ("key", json!({})), release: false, scroll_max: None }]).expect("queued");
        assert_eq!(seen.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("key"), "the turn didn't run on the input thread");
        let began = Instant::now();
        while shared.lock().input_errors < 1 {
            assert!(began.elapsed() < Duration::from_secs(10), "timed out: the lost turn was reported");
            std::thread::sleep(ms(5));
        }
        let error = shared.lock().last_input_error.clone().expect("error");
        assert!(error.contains("turns thread stopped"), "{error}");
        assert_eq!(queue.turns.load(Ordering::SeqCst), 0, "its place is free");
        queue.close();
        done.recv_timeout(Duration::from_secs(10)).expect("input thread ended");
        let _ = handle.join();
        assert!(seen.try_recv().is_err(), "nothing else ran on the input thread");
    }

    #[test]
    fn a_point_from_a_frame_of_another_shape_is_refused() {
        let map = Arc::new(Mutex::new(DisplayMap::new(2556, 1179)));
        let mut sink = DeviceSink::new(Platform::Ios, map, Arc::new(InputQueue::new(INPUT_QUEUE)), Arc::new(SystemClock));
        let point = Point { x: 0.5, y: 0.5, frame: FrameSize::new(590, 1280) };
        let err = sink.translate(&InputEvent::Touch { pointer: 0, phase: TouchPhase::Down, point }).expect_err("stale");
        assert!(err.contains("590x1280"), "{err}");
        let err = sink.translate(&InputEvent::Touch { pointer: 0, phase: TouchPhase::Move, point }).expect_err("not down");
        assert!(err.contains("isn't down"), "{err}");
    }

    #[test]
    fn android_input_maps_what_it_can_and_refuses_the_rest() {
        let map = Arc::new(Mutex::new(DisplayMap::new(1080, 2400)));
        let mut sink = DeviceSink::new(Platform::Android, map, Arc::new(InputQueue::new(INPUT_QUEUE)), Arc::new(SystemClock));
        assert!(sink.translate(&InputEvent::Rotate(Orientation::LandscapeLeft)).expect_err("no target orientation").contains("90°"));
        assert!(sink.translate(&InputEvent::Button { button: Button::Assistant, phase: ButtonPhase::Press }).is_err());
        assert_eq!(sink.translate(&InputEvent::Fold(Posture::HalfOpen)).expect("fold"), Some(("fold", json!({"posture": "half-opened"}))));
        let recents = InputEvent::Button { button: Button::AppSwitch, phase: ButtonPhase::Press };
        assert_eq!(sink.translate(&recents).expect("recents"), Some(("button", json!({"button": "recents"}))));
        // A cancel lifts the finger where it was, even from a frame of another shape.
        let down = Point { x: 0.5, y: 0.5, frame: FrameSize::new(540, 1200) };
        let pressed = sink.translate(&InputEvent::Touch { pointer: 3, phase: TouchPhase::Down, point: down }).expect("down");
        assert_eq!(pressed, Some(("touch", json!({"x": 540.0, "y": 1200.0, "phase": "down"}))));
        let rotated = Point { x: 0.1, y: 0.1, frame: FrameSize::new(1200, 540) };
        let cancel = sink.translate(&InputEvent::Touch { pointer: 3, phase: TouchPhase::Cancel, point: rotated }).expect("cancel");
        assert_eq!(cancel, Some(("touch", json!({"x": 540.0, "y": 1200.0, "phase": "up"}))));
    }

    fn busy(replies: &[Reply]) -> bool {
        replies.iter().any(|r| matches!(r, Reply::Error { code: ErrorCode::Sink, message, .. } if message.contains("device busy")))
    }

    #[test]
    fn a_viewer_cannot_queue_more_device_calls_than_the_bound_and_stop_does_not_wait_for_them() {
        let f = fixture();
        f.slow.store(300, Ordering::Relaxed);
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        let t = Instant::now();
        let refused = (0..60u64)
            .filter(|i| busy(&session.viewer(t + ms(*i), &format!(r#"{{"v":1,"kind":"key","phase":"down","usage":{}}}"#, 4 + i))))
            .count();
        assert!(refused >= 20, "only {refused} of 60 were refused with `device busy`");
        // 32 calls of 300 ms would be ten seconds: stop drops what is queued.
        let began = Instant::now();
        let stopped = f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert!(began.elapsed() < Duration::from_secs(2), "stop took {:?}", began.elapsed());
        assert_eq!(stopped["deleted"], true, "{stopped}");
        assert!(stopped["stats"]["input_events"].as_u64() < Some(10), "{stopped}");
    }

    #[test]
    fn stop_sends_the_delete_without_waiting_out_a_long_device_call() {
        let f = fixture();
        f.slow.store(6_000, Ordering::Relaxed);
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        assert_eq!(session.viewer(Instant::now(), r#"{"v":1,"kind":"button","button":"home"}"#), []);
        std::thread::sleep(ms(100));
        let began = Instant::now();
        let stopped = f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        assert!(began.elapsed() < FIXTURE_INPUT_JOIN * 5, "stop took {:?}", began.elapsed());
        assert_eq!(stopped["deleted"], true, "{stopped}");
        assert_eq!(f.whip.log().last().map(String::as_str), Some(format!("DELETE {URL}/session-0").as_str()));
    }

    #[test]
    fn a_release_is_never_refused_nor_dropped_by_stop() {
        let f = fixture();
        f.slow.store(150, Ordering::Relaxed);
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let session = f.whip.session(0);
        let t = Instant::now();
        let down = r#"{"v":1,"kind":"touch","phase":"down","id":0,"x":0.5,"y":0.5,"w":590,"h":1280}"#;
        assert_eq!(session.viewer(t, down), []);
        let refused = (1..=50u64)
            .filter(|i| busy(&session.viewer(t + ms(*i), &format!(r#"{{"v":1,"kind":"key","phase":"down","usage":{}}}"#, 4 + i))))
            .count();
        assert!(refused > 0, "the queue never filled");
        assert_eq!(session.viewer(t + ms(60), r#"{"v":1,"kind":"touch","phase":"up","id":0}"#), [], "a lift is never `device busy`");
        f.call("stream_stop", json!({"stream_id": "stream-1"})).expect("stop");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (method, params) =
                f.calls.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("a lift reaches the device");
            if method == "touch" && params["phase"] == "up" {
                break;
            }
        }
    }

    #[test]
    fn text_reaches_the_device_in_chunks_a_device_types_in_a_moment() {
        let f = fixture();
        f.start(json!({"whip_url": URL, "input": true})).expect("start");
        let text = "ab".repeat(300);
        let message = format!(r#"{{"v":1,"kind":"text","text":"{text}"}}"#);
        assert_eq!(f.whip.session(0).viewer(Instant::now(), &message), []);
        let got = f.device_calls(3);
        assert!(
            got.iter().all(|(m, p)| m == "type" && p["text"].as_str().is_some_and(|t| t.chars().count() <= INPUT_CHUNK_CHARS)),
            "{got:?}"
        );
        let joined: String = got.iter().map(|(_, p)| p["text"].as_str().expect("text")).collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn stop_all_stops_every_stream_with_its_delete() {
        let f = fixture();
        f.start(json!({"whip_url": URL})).expect("first");
        f.start(json!({"whip_url": "http://127.0.0.1:8889/other/whip"})).expect("second");
        f.streams.stop_all();
        let deletes = f.whip.log().iter().filter(|l| l.starts_with("DELETE ")).count();
        assert_eq!(deletes, 2, "{:?}", f.whip.log());
        assert_eq!(f.call("streams", json!({})).expect("streams"), json!([]));
    }

    #[test]
    fn a_worker_orphaned_by_a_racing_stop_is_joined_without_the_registry_lock() {
        let f = fixture();
        let streams = Arc::new(f.streams);
        let got_lock = Arc::new(AtomicBool::new(false));
        let worker_saw = Arc::new(AtomicBool::new(false));
        let (flag, saw) = (got_lock.clone(), worker_saw.clone());
        let worker = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(3);
            while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(ms(5));
            }
            saw.store(flag.load(Ordering::SeqCst), Ordering::SeqCst);
        });
        let other = streams.clone();
        let flag = got_lock.clone();
        let taker = std::thread::spawn(move || {
            std::thread::sleep(ms(100));
            drop(other.entries());
            flag.store(true, Ordering::SeqCst);
        });
        // No entry `stream-9`: the join happens in `adopt`, and another call must get through it.
        streams.adopt("stream-9", worker);
        taker.join().expect("taker");
        assert!(worker_saw.load(Ordering::SeqCst), "the registry stayed locked while the worker was joined");
    }

    #[test]
    fn a_canceled_start_tears_down_and_returns_canceled() {
        let f = fixture_with(FakeWhip::default(), FakeMedia { stall: true, ..FakeMedia::default() });
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let timer = std::thread::spawn(move || {
            std::thread::sleep(ms(150));
            flag.store(true, Ordering::SeqCst);
        });
        let seen = cancel.clone();
        let hooks =
            sim_api_core::progress::CallHooks { canceled: Box::new(move || seen.load(Ordering::SeqCst)), progress: Box::new(|_| {}) };
        let began = Instant::now();
        let err = sim_api_core::progress::with_call_hooks(hooks, || f.start(json!({"whip_url": URL}))).expect_err("canceled");
        timer.join().expect("timer");
        assert!(err.contains("canceled"), "{err}");
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        assert_eq!(f.call("streams", json!({})).expect("streams"), json!([]));
    }
}

/// The Linux media path end to end on a fake emulator display (no device): `HostMedia::run` on an
/// Android target reads frames off the display socket, encodes them with OpenH264 and hands the
/// sink Annex B access units that decode.
#[cfg(all(test, target_os = "linux", feature = "openh264"))]
mod linux_media {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;

    use sim_core::stream::FrameHeader;
    use sim_encode::annexb::{self, NAL_IDR, NAL_PPS, NAL_SPS};

    use super::*;

    const SIZE: (u32, u32) = (96, 160);

    /// A display socket in a fresh AVD directory that sends `frames` different solid frames, then
    /// holds the connection open (a static screen) until dropped.
    struct FakeDisplay {
        dir: sim_core::scratch::Scratch,
        done: Option<std::sync::mpsc::Sender<()>>,
        /// The client's `hello` lines.
        hellos: Arc<Mutex<Vec<String>>>,
    }

    impl FakeDisplay {
        fn new(frames: u8) -> FakeDisplay {
            FakeDisplay::honoring(frames, false)
        }

        /// An emu whose frames are shrunk by the whole factor the first `hello` asks for when it
        /// `honors` that, and full size otherwise.
        fn honoring(frames: u8, honors: bool) -> FakeDisplay {
            // Not under TMPDIR: a socket path has to fit in SUN_LEN.
            let dir = sim_core::scratch::Scratch::short("simee-api");
            let state = emu_avd::state_dir(&dir);
            std::fs::create_dir_all(&state).expect("state dir");
            let listener = UnixListener::bind(state.join("display.sock")).expect("bind");
            let (done, done_rx) = std::sync::mpsc::channel::<()>();
            let hellos = Arc::new(Mutex::new(Vec::<String>::new()));
            let seen = hellos.clone();
            std::thread::spawn(move || {
                let Ok((mut conn, _)) = listener.accept() else { return };
                let lines = conn.try_clone().expect("clone");
                let recorded = seen.clone();
                std::thread::spawn(move || {
                    for line in std::io::BufReader::new(lines).lines().map_while(Result::ok) {
                        if line.starts_with("hello ") {
                            recorded.lock().expect("hellos").push(line);
                        }
                    }
                });
                // The client's request lines come first: frames go once its `hello` is in.
                let hello = loop {
                    let first = seen.lock().expect("hellos").first().and_then(|l| l.strip_prefix("hello ")?.parse::<u32>().ok());
                    if let Some(h) = first {
                        break h;
                    }
                    if done_rx.try_recv() == Err(std::sync::mpsc::TryRecvError::Disconnected) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                let factor = if honors { sim_core::pixels::downscale_factor(SIZE.0, hello) } else { 1 };
                let (w, h) = sim_core::pixels::downscaled_size(SIZE.0, SIZE.1, factor);
                for i in 0..frames {
                    let header = FrameHeader::new(w, h, SIZE.0, SIZE.1, u64::from(i)).expect("header");
                    let mut out = header.encode().to_vec();
                    // The same gradient with a bar moving down it: a small change, not a scene cut
                    // (OpenH264 starts its own IDR when most of the screen changes at once).
                    let stride = w as usize * 4;
                    out.extend((0..header.len as usize).map(|p| {
                        let (row, col) = (p / stride, p % stride / 4);
                        if p % 4 == 3 || row / 8 == usize::from(i) { 255 } else { (col + row) as u8 }
                    }));
                    if conn.write_all(&out).is_err() {
                        return;
                    }
                }
                let _ = done_rx.recv();
            });
            FakeDisplay { dir, done: Some(done), hellos }
        }

        fn target(&self, platform: Platform) -> Target {
            Target {
                platform,
                udid: "emulator-5554".into(),
                name: "Pixel".into(),
                state: DeviceState::Booted,
                avd_dir: Some(self.dir.path().to_path_buf()),
                screen: None,
                set: None,
                external: false,
            }
        }
    }

    impl Drop for FakeDisplay {
        fn drop(&mut self) {
            // Let the serving thread finish: release its wait, and wake an `accept` no client
            // reached (a connection it reads as closed at once), so no thread outlives the test.
            self.done.take();
            let _ = std::os::unix::net::UnixStream::connect(emu_avd::state_dir(&self.dir).join("display.sock"));
        }
    }

    fn nal_types(unit: &AccessUnit) -> Vec<u8> {
        annexb::annex_b_units(&unit.data).iter().map(|n| annexb::nal_type(n)).collect()
    }

    #[test]
    fn an_android_device_streams_decodable_h264_with_keyframes_on_request_and_a_heartbeat() {
        assert!(HostMedia.available().is_ok(), "built with the encoder");
        let display = FakeDisplay::new(3);
        let config = EncoderConfig { keyframe_interval: Duration::from_secs(60), ..EncoderConfig::default() };
        let controls = Controls::default();
        let mut units: Vec<AccessUnit> = Vec::new();
        HostMedia
            .run(&display.target(Platform::Android), &config, Pacing::new(60, Some(Duration::from_millis(10))), &controls, &mut |unit| {
                units.push(unit);
                // After the three frames, the screen is static: the next units are heartbeats.
                if units.len() == 6 {
                    controls.request_keyframe();
                }
                Ok(if units.len() == 9 { Flow::Stop } else { Flow::Continue })
            })
            .expect("run");
        assert_eq!(units.len(), 9);
        assert!(units.iter().any(|u| u.heartbeat), "a static screen is re-encoded");
        let keys: Vec<usize> = units.iter().enumerate().filter(|(_, u)| u.keyframe).map(|(i, _)| i).collect();
        assert_eq!(keys.len(), 2, "the first picture and the requested one: {keys:?}");
        assert_eq!(keys[0], 0);
        assert!(keys[1] >= 6, "the request comes after the sixth unit: {keys:?}");
        for &k in &keys {
            assert_eq!(&nal_types(&units[k])[..3], &[NAL_SPS, NAL_PPS, NAL_IDR], "unit {k}: SPS and PPS cached in front of every IDR");
        }
        for (i, unit) in units.iter().enumerate().filter(|(i, _)| !keys.contains(i)) {
            let types = nal_types(unit);
            assert!(
                !types.iter().any(|t| [NAL_SPS, NAL_PPS, NAL_IDR].contains(t)),
                "unit {i} is a P frame, with no SPS, PPS or IDR: {types:?}"
            );
        }
        let mut decoder = sim_encode::Decoder::new().expect("decoder");
        for (i, unit) in units.iter().enumerate() {
            assert_eq!(decoder.decode(&unit.data).unwrap_or_else(|e| panic!("unit {i}: {e}")), SIZE, "unit {i}");
        }
        assert!(units.windows(2).all(|w| w[1].pts > w[0].pts), "strictly increasing timestamps");
    }

    /// Runs a stream capped at `max_size` for three pictures on `display`, and returns the size
    /// the decoder saw in each access unit.
    fn decoded_sizes(display: &FakeDisplay, max_size: Option<u32>) -> Vec<(u32, u32)> {
        let config = EncoderConfig { max_size, keyframe_interval: Duration::from_secs(60), ..EncoderConfig::default() };
        let target = Target { screen: Some(SIZE), ..display.target(Platform::Android) };
        let mut units: Vec<AccessUnit> = Vec::new();
        HostMedia
            .run(&target, &config, Pacing::new(60, Some(Duration::from_millis(10))), &Controls::default(), &mut |unit| {
                units.push(unit);
                Ok(if units.len() == 3 { Flow::Stop } else { Flow::Continue })
            })
            .expect("run");
        let mut decoder = sim_encode::Decoder::new().expect("decoder");
        units.iter().map(|u| decoder.decode(&u.data).expect("decodes")).collect()
    }

    #[test]
    fn a_capped_stream_asks_emu_for_frames_at_its_size_and_a_full_size_stream_asks_for_full_frames() {
        let display = FakeDisplay::honoring(3, true);
        decoded_sizes(&display, Some(80));
        assert_eq!(*display.hellos.lock().expect("hellos"), ["hello 48"], "factor 2 leaves the 160-pixel side at 80");
        let display = FakeDisplay::honoring(3, true);
        assert_eq!(decoded_sizes(&display, None), [SIZE; 3]);
        assert_eq!(*display.hellos.lock().expect("hellos"), [format!("hello {}", u32::MAX)]);
    }

    #[test]
    fn frames_come_out_at_the_streams_size_whether_emu_shrinks_them_or_the_encoder_does() {
        // Shrunk by emu to 48x80, which the encoder takes as it is.
        let honored = FakeDisplay::honoring(3, true);
        assert_eq!(decoded_sizes(&honored, Some(80)), [(48, 80); 3]);
        // Sent at 96x160 by an emu that ignores the request: the encoder scales to the same size.
        let ignored = FakeDisplay::honoring(3, false);
        assert_eq!(decoded_sizes(&ignored, Some(80)), [(48, 80); 3]);
        assert_eq!(ignored.hellos.lock().expect("hellos").len(), 1, "an ignored request isn't repeated");
    }

    #[test]
    fn an_ios_device_and_an_android_device_with_no_display_are_refused_with_a_reason() {
        let display = FakeDisplay::new(0);
        let config = EncoderConfig::default();
        let run = |target: &Target| {
            HostMedia.run(target, &config, Pacing::new(30, None), &Controls::default(), &mut |_| Ok(Flow::Stop)).expect_err("refused")
        };
        let err = run(&display.target(Platform::Ios));
        assert!(err.starts_with("unsupported") && err.contains("only on macOS"), "{err}");
        let err = run(&Target { avd_dir: None, ..display.target(Platform::Android) });
        assert!(err.contains("no AVD directory"), "{err}");
        let err = run(&Target { avd_dir: Some(display.dir.join("missing")), ..display.target(Platform::Android) });
        assert!(err.starts_with("frame source"), "{err}");
    }
}

/// What `stream_start` says on a Linux build without the encoder.
#[cfg(all(test, target_os = "linux", not(feature = "openh264")))]
mod linux_without_the_encoder {
    use super::*;

    #[test]
    fn the_refusal_says_how_to_get_an_encoder() {
        let err = HostMedia.available().expect_err("no encoder in this build");
        assert!(err.starts_with("unsupported") && err.contains("--features openh264"), "{err}");
        let target = Target {
            platform: Platform::Android,
            udid: "emulator-5554".into(),
            name: "Pixel".into(),
            state: DeviceState::Booted,
            avd_dir: None,
            screen: None,
            set: None,
            external: false,
        };
        let run = HostMedia.run(&target, &EncoderConfig::default(), Pacing::new(30, None), &Controls::default(), &mut |_| Ok(Flow::Stop));
        assert_eq!(run, Err(err), "run refuses with the same reason");
    }
}
