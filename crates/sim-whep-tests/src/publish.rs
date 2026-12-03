//! The stream under test: a device's frames (here, a [`crate::display::FakeDisplay`]) through
//! `AndroidSource`, the host's H.264 encoder, and `simee-rtc`'s WHIP publisher into MediaMTX. It
//! is the loop `stream_start` runs (`sim-api`'s stream worker) with the stages timed and a way to
//! stall the network: the same crates, the same pacing, the same keyframe and bitrate feedback.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use sim_encode::pacing::Pacing;
use sim_encode::stream::{self, Controls, Flow};
use sim_encode::{AccessUnit, AndroidSource, EncoderConfig};
use sim_rtc::{ProfileLevelId, Publisher, PublisherConfig, PublisherEvent, Sent};

use crate::timeline::epoch_ms;

/// The host's encoder: VideoToolbox on macOS, OpenH264 on Linux with the `openh264` feature.
#[cfg(target_os = "macos")]
pub(crate) type Host = sim_encode::VtEncoder;
#[cfg(all(target_os = "linux", feature = "openh264"))]
pub(crate) type Host = sim_encode::OpenH264Encoder;
#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
pub(crate) type Host = NoEncoder;

/// The encoder of a build that has none: it can't be made, so it never runs.
#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
pub(crate) enum NoEncoder {}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
impl<P> sim_encode::Encoder<P> for NoEncoder {
    fn encode(&mut self, _: &P, _: Duration, _: bool) -> sim_encode::Result<Vec<AccessUnit>> {
        match *self {}
    }

    fn set_bitrate(&mut self, _: u64) -> sim_encode::Result<()> {
        match *self {}
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn host_encoder(config: EncoderConfig) -> sim_encode::Result<Host> {
    sim_encode::VtEncoder::new(config)
}

#[cfg(all(target_os = "linux", feature = "openh264"))]
pub(crate) fn host_encoder(config: EncoderConfig) -> sim_encode::Result<Host> {
    sim_encode::OpenH264Encoder::new(config)
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))))]
pub(crate) fn host_encoder(_: EncoderConfig) -> sim_encode::Result<Host> {
    Err(sim_encode::Error::Unsupported("this build has no H.264 encoder; build with --features openh264".into()))
}

/// Why this build can't publish, if it can't: no encoder, or no DTLS backend.
pub fn unavailable() -> Option<String> {
    if !sim_encode::available() {
        return Some("no H.264 encoder in this build (Linux needs --features openh264)".into());
    }
    if !sim_rtc::crypto_available() {
        return Some("no DTLS backend in this build (Linux needs --features openh264, which also enables simee-rtc's rust-crypto)".into());
    }
    None
}

/// What the stream runs with.
#[derive(Clone, Debug)]
pub struct Options {
    pub fps: u32,
    /// The longest time between IDRs; the stream's `keyframe_interval`.
    pub keyframe_interval: Duration,
    /// How often a still screen is re-encoded (`stream_start`'s heartbeat is 500 ms).
    pub heartbeat: Duration,
    pub bitrate_bps: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options { fps: 30, keyframe_interval: Duration::from_secs(2), heartbeat: Duration::from_millis(500), bitrate_bps: 1_500_000 }
    }
}

/// When each stage was reached, as epoch milliseconds, and what the stream has done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marks {
    /// The start request: before the frame source connects and the encoder is made.
    pub requested: Option<f64>,
    pub first_encoded_frame: Option<f64>,
    pub whip_connected: Option<f64>,
    /// Access units out of the encoder, heartbeats and keyframes among them.
    pub encoded: u64,
    pub keyframes: u64,
    pub heartbeats: u64,
    /// Access units handed to the publisher (not those dropped while stalled).
    pub sent: u64,
    /// Access units dropped because the stream was stalled.
    pub stalled: u64,
    /// Keyframe requests from the viewers' side (PLI and FIR).
    pub keyframe_requests: u64,
    /// The publisher's latest bandwidth estimate, in bits per second.
    pub bitrate_estimate: Option<u64>,
    /// When each keyframe request arrived and each IDR left the encoder (epoch ms; the first
    /// [`EVENTS`] of each).
    pub request_times: Vec<f64>,
    pub keyframe_times: Vec<f64>,
}

/// The most request and keyframe times [`Marks`] keeps.
pub const EVENTS: usize = 64;

/// A stream publishing on its own thread.
pub struct Publishing {
    controls: Arc<Controls>,
    marks: Arc<Mutex<Marks>>,
    stalled: Arc<AtomicBool>,
    resource: Arc<Mutex<Option<String>>>,
    failure: Arc<Mutex<Option<String>>>,
    ended: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Publishing {
    /// Starts publishing the display in `avd_dir` to `whip_url`.
    pub fn start(avd_dir: &Path, whip_url: &str, options: Options) -> Publishing {
        let controls = Arc::new(Controls::default());
        let marks = Arc::new(Mutex::new(Marks { requested: Some(epoch_ms(SystemTime::now())), ..Marks::default() }));
        let stalled = Arc::new(AtomicBool::new(false));
        let resource = Arc::new(Mutex::new(None));
        let failure = Arc::new(Mutex::new(None));
        let ended = Arc::new(AtomicBool::new(false));
        let run = Run {
            dir: avd_dir.to_owned(),
            url: whip_url.to_owned(),
            options,
            controls: controls.clone(),
            marks: marks.clone(),
            stalled: stalled.clone(),
            resource: resource.clone(),
        };
        let (fail, done) = (failure.clone(), ended.clone());
        let thread = std::thread::Builder::new()
            .name("whep-test-publisher".into())
            .spawn(move || {
                if let Err(e) = run.go() {
                    *fail.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                }
                done.store(true, Ordering::SeqCst);
            })
            .expect("spawn the publisher");
        Publishing { controls, marks, stalled, resource, failure, ended, thread: Some(thread) }
    }

    /// The stages reached and the counters so far.
    pub fn marks(&self) -> Marks {
        self.marks.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The WHIP resource, once connected.
    pub fn resource(&self) -> Option<String> {
        self.resource.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Why the stream ended on its own, if it did.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Whether the publishing thread has ended.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Waits until the WHIP session is up (or the stream failed first).
    pub fn wait_connected(&self, timeout: Duration) -> Result<(), String> {
        let end = std::time::Instant::now() + timeout;
        loop {
            if self.marks().whip_connected.is_some() {
                return Ok(());
            }
            if let Some(e) = self.failure() {
                return Err(e);
            }
            if std::time::Instant::now() > end {
                return Err(format!("not connected to WHIP after {timeout:?}: {:?}", self.marks()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stalls the stream: access units are encoded and dropped instead of sent, as if the network
    /// stopped carrying them. Ending the stall asks for a keyframe, since a viewer has missed
    /// the pictures the next ones refer to.
    pub fn set_stalled(&self, stalled: bool) {
        self.stalled.store(stalled, Ordering::SeqCst);
        if !stalled {
            self.controls.request_keyframe();
        }
    }

    /// Ends the stream: the publisher's WHIP DELETE is sent before this returns. `Err` carries the
    /// reason when it had failed before.
    pub fn stop(mut self) -> Result<Marks, String> {
        self.controls.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        match self.failure() {
            Some(e) => Err(e),
            None => Ok(self.marks()),
        }
    }
}

impl Drop for Publishing {
    fn drop(&mut self) {
        self.controls.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Run {
    dir: PathBuf,
    url: String,
    options: Options,
    controls: Arc<Controls>,
    marks: Arc<Mutex<Marks>>,
    stalled: Arc<AtomicBool>,
    resource: Arc<Mutex<Option<String>>>,
}

impl Run {
    fn mark(&self, f: impl FnOnce(&mut Marks)) {
        f(&mut self.marks.lock().unwrap_or_else(|p| p.into_inner()));
    }

    fn go(&self) -> Result<(), String> {
        let text = |e: sim_encode::Error| e.to_string();
        let o = &self.options;
        let config = EncoderConfig {
            fps: o.fps,
            keyframe_interval: o.keyframe_interval,
            bitrate_bps: o.bitrate_bps,
            max_bitrate_bps: Some(o.bitrate_bps.saturating_mul(2)),
            ..EncoderConfig::default()
        };
        let mut source = AndroidSource::connect(&self.dir, 0).map_err(text)?;
        let mut encoder = host_encoder(config.clone()).map_err(text)?;
        let mut publisher: Option<Publisher> = None;
        let result = stream::run(&mut source, &mut encoder, Pacing::new(o.fps, Some(o.heartbeat)), &self.controls, |unit: AccessUnit| {
            self.mark(|m| {
                m.first_encoded_frame.get_or_insert_with(|| epoch_ms(SystemTime::now()));
                m.encoded += 1;
                m.keyframes += u64::from(unit.keyframe);
                if unit.keyframe && m.keyframe_times.len() < EVENTS {
                    m.keyframe_times.push(epoch_ms(SystemTime::now()));
                }
                m.heartbeats += u64::from(unit.heartbeat);
            });
            if publisher.is_none() {
                // Connect on the first access unit, an IDR, offering its SPS's own profile and
                // level (the level follows the picture size).
                let profile = sim_rtc::h264::nal_units(&unit.data)
                    .into_iter()
                    .find_map(ProfileLevelId::from_sps)
                    .ok_or_else(|| sim_encode::Error::Encoder("the first access unit has no SPS".into()))?;
                let mut rtc = PublisherConfig::new(self.url.clone());
                rtc.profile = profile;
                rtc.start_bitrate_bps = Some(u64::from(config.bitrate_bps));
                rtc.max_bitrate_bps = u64::from(config.max_bitrate_bps.unwrap_or(config.bitrate_bps));
                let (controls, marks) = (self.controls.clone(), self.marks.clone());
                let connected = Publisher::connect(rtc, move |event| match event {
                    PublisherEvent::KeyframeRequested(_) => {
                        let mut m = marks.lock().unwrap_or_else(|p| p.into_inner());
                        m.keyframe_requests += 1;
                        if m.request_times.len() < EVENTS {
                            m.request_times.push(epoch_ms(SystemTime::now()));
                        }
                        drop(m);
                        controls.request_keyframe();
                    }
                    PublisherEvent::BitrateEstimate { bps, .. } => {
                        marks.lock().unwrap_or_else(|p| p.into_inner()).bitrate_estimate = Some(bps);
                        controls.set_bitrate(bps);
                    }
                    PublisherEvent::Disconnected => controls.stop(),
                    PublisherEvent::Connected => {}
                })
                .map_err(|e| sim_encode::Error::Encoder(format!("WHIP {}: {e}", self.url)))?;
                *self.resource.lock().unwrap_or_else(|p| p.into_inner()) = Some(connected.resource().to_string());
                self.mark(|m| m.whip_connected = Some(epoch_ms(SystemTime::now())));
                publisher = Some(connected);
            }
            let Some(p) = publisher.as_mut() else { return Ok(Flow::Stop) };
            if self.stalled.load(Ordering::SeqCst) {
                self.mark(|m| m.stalled += 1);
                return Ok(Flow::Continue);
            }
            match p.send(&unit.data, unit.pts).map_err(|e| sim_encode::Error::Encoder(format!("WHIP {}: {e}", self.url)))? {
                Sent::Queued { .. } => self.mark(|m| m.sent += 1),
                Sent::WaitingForKeyframe => {}
            }
            Ok(Flow::Continue)
        });
        // The WHIP DELETE, whether the loop ended by request or by failure.
        let closed = publisher.map(|p| p.close().map_err(|e| format!("closing WHIP session: {e}"))).transpose();
        result.map_err(text)?;
        closed.map(drop)
    }
}
