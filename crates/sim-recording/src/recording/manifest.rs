//! `manifest.json`: what a recording is, as the design's JSON (docs/design/record-playback.md,
//! "The manifest"). Every struct that a newer simee may add fields to keeps the ones it doesn't
//! know in `extra`, so an older simee that rewrites a manifest does not drop them.
//!
//! Times in the track files are nanoseconds from [`Clock::origin_mono_ns`]; the manifest's own
//! `span` and `attachments` use the same origin.

use std::collections::BTreeMap;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use sim_core::clock::{ClockMap, GuestClock, Snapshot};
use sim_core::form_factor::FormFactor;
use sim_core::platform::{Platform, SubPlatform};

/// The manifest layout this simee writes. A reader refuses a higher one.
pub const SCHEMA_VERSION: u32 = 1;

/// Fields a newer simee wrote that this one doesn't know, kept as they were.
pub type Extra = BTreeMap<String, Value>;

/// Where a recording is in its life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Live: its owner is appending.
    #[default]
    Recording,
    /// Stop seen, files closing.
    Finalizing,
    Complete,
    /// Found `recording` or `finalizing` after a crash: the tracks read as far as they go.
    Partial,
}

impl State {
    /// Whether an owner may still be writing it.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Recording | Self::Finalizing)
    }
}

/// What the video is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoState {
    /// H.264 segments, playable, waiting for the transcode.
    #[default]
    Segments,
    Transcoding,
    Webm,
    /// The transcode failed: the segments are kept and `warnings` says why.
    Failed,
}

/// What made a recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    /// The record button or `record_start`.
    #[default]
    Manual,
    RingSave,
    /// A budget breach or a crash seen in logs.
    Trigger,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    pub kind: OriginKind,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// The device a recording is of. `platform`, `form_factor` and `sub_platform` are `None` only in
/// a manifest rebuilt from files ([`super::RecordingStore::recover`]), which can't know them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default)]
    pub form_factor: Option<FormFactor>,
    #[serde(default)]
    pub sub_platform: Option<SubPlatform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<Screen>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The recording's span, nanoseconds from the clock's origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub t0_ns: u64,
    pub t1_ns: u64,
}

/// The recording clock ([`sim_core::clock`]) as the manifest keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clock {
    /// Always `host-monotonic`.
    pub base: String,
    /// The reading behind it (`CLOCK_UPTIME_RAW`, `CLOCK_MONOTONIC`).
    pub source: String,
    pub origin_mono_ns: u64,
    pub origin_unix_ns: u64,
    #[serde(default)]
    pub snapshots: Vec<Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<GuestClock>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Clock {
    /// A clock that starts at `(origin_mono_ns, origin_unix_ns)` with that as its first snapshot.
    pub fn start(source: &str, origin_mono_ns: u64, origin_unix_ns: u64) -> Self {
        Self {
            base: "host-monotonic".into(),
            source: source.into(),
            origin_mono_ns,
            origin_unix_ns,
            snapshots: vec![Snapshot { mono_ns: origin_mono_ns, unix_ns: origin_unix_ns }],
            guest: None,
            extra: Extra::new(),
        }
    }

    /// The snapshots as a [`ClockMap`] for wall/mono conversion.
    pub fn map(&self) -> ClockMap {
        ClockMap { snapshots: self.snapshots.clone() }
    }
}

/// What the transcode did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcode {
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub seconds: f64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Video {
    pub state: VideoState,
    pub codec: String,
    /// The WebM's file name once committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// The longest side as encoded, and as asked for (they differ when the encoder clamped it).
    #[serde(default)]
    pub max_size: u32,
    #[serde(default)]
    pub max_size_requested: u32,
    /// The first sample's `t`: the WebM's presentation time is `t - offset_ns`.
    #[serde(default)]
    pub offset_ns: u64,
    /// Taken off the segments' `tfdt` to get `t`: a ring save's epoch is this far from its new origin (0 for takes).
    #[serde(default)]
    pub tfdt_base_ns: u64,
    #[serde(default)]
    pub fps_max: u32,
    #[serde(default)]
    pub keyframe_interval_ms: u32,
    #[serde(default)]
    pub bitrate_min_bps: Option<u64>,
    #[serde(default)]
    pub bytes: u64,
    /// Whether a WHIP stream's encoder fed the recording too.
    #[serde(default)]
    pub shared_encoder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcode: Option<Transcode>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub state: VideoState,
    pub codec: String,
    #[serde(default)]
    pub bitrate_bps: u64,
    /// The live PCM's rate (`audio/`, s16le stereo; [`super::audio`]), while `state` is `segments`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// How much later than the app played it the sound is in the track, as measured for this kind of
    /// device ([`Audio::offset_ms_on`]). Nothing is shifted by it: a player that wants
    /// the two closer plays the audio this much earlier. Absent where it wasn't measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<u32>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Audio {
    /// The simulator's own output latency ahead of the tap (#1057): tone bursts in Safari on an
    /// iPhone 17 Pro, iOS 27.2, came 54.8 to 55.6 ms after the page's own time for them, in three
    /// recordings. The recorder itself adds under 0.1 ms. Android wasn't measured.
    pub fn offset_ms_on(platform: Option<Platform>) -> Option<u32> {
        (platform == Some(Platform::Ios)).then_some(55)
    }

    /// The track once a transcode has muxed `live` into the WebM.
    pub fn in_webm(live: Option<&Audio>) -> Audio {
        Audio {
            state: VideoState::Webm,
            codec: "opus".into(),
            bitrate_bps: 48_000,
            offset_ms: live.and_then(|a| a.offset_ms),
            ..Audio::default()
        }
    }
}

/// One track file and how many rows it holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EventsTrack {
    pub file: String,
    #[serde(default)]
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogTrack {
    pub source: String,
    pub file: String,
    #[serde(default)]
    pub count: u64,
    /// The clock the source's own stamps are on (`guest-monotonic`, `host-wall`).
    #[serde(default)]
    pub clock: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkTrack {
    pub file: String,
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub bodies: bool,
    /// What the flows are: `inspect` (the proxy decrypted them: one per request) or `proxy` (the
    /// proxy's connections and tunnels, by host). Absent from a recording that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Flows that were meant for this recording and never reached it (a full queue, a failed
    /// send, or still unsent when the recording stopped).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PerfTrack {
    pub file: String,
    #[serde(default)]
    pub metrics: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tracks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<EventsTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<LogTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perf: Option<PerfTrack>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A Perfetto or xctrace capture placed on the timeline.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    /// `attachments/<name>`.
    pub path: String,
    pub kind: String,
    pub t0_ns: u64,
    pub t1_ns: u64,
    /// The perf store's record for it, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Redaction {
    /// `raw` until an export redacts.
    pub state: String,
    #[serde(default)]
    pub rules: u32,
    /// The tracks an export redacted (`events`, `logs`, `network`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<String>,
    /// What an export left out (an attachment's `attachments/<name>`), so a reader knows it existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted: Vec<String>,
}

impl Default for Redaction {
    fn default() -> Self {
        Self { state: "raw".into(), rules: 0, tracks: Vec::new(), omitted: Vec::new() }
    }
}

/// `manifest.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    /// The simee that created it (a reader names it when it can't read the manifest).
    pub simee_version: String,
    pub device: Device,
    pub state: State,
    pub origin: Origin,
    /// Whether quota pruning leaves it alone: true for takes, false for ring saves and triggers.
    #[serde(default)]
    pub keep: bool,
    /// A name the person gave it (`recording {id, label}`); listings show it before the device's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The recording was made with `transcode: "off"`: its video stays segments for good.
    #[serde(default)]
    pub transcode_off: bool,
    #[serde(default)]
    pub span: Span,
    pub clock: Clock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<Video>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<Audio>,
    #[serde(default)]
    pub tracks: Tracks,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Only the count of marker events, for listings.
    #[serde(default)]
    pub markers: u64,
    #[serde(default)]
    pub redaction: Redaction,
    /// Machine-readable strings: `clock_skew:logcat`, `transcode_failed`, `gap:video:12.0-13.5`.
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Manifest {
    /// A new live manifest.
    pub fn new(id: String, device: Device, origin: Origin, clock: Clock) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            id,
            simee_version: env!("CARGO_PKG_VERSION").into(),
            device,
            state: State::Recording,
            keep: origin.kind == OriginKind::Manual,
            origin,
            label: None,
            transcode_off: false,
            span: Span::default(),
            clock,
            video: None,
            audio: None,
            tracks: Tracks::default(),
            attachments: Vec::new(),
            markers: 0,
            redaction: Redaction::default(),
            warnings: Vec::new(),
            extra: Extra::new(),
        }
    }

    /// Reads a manifest, refusing one a newer simee wrote (naming it) so this simee never
    /// rewrites a layout it doesn't know.
    pub fn parse(bytes: &[u8]) -> io::Result<Manifest> {
        let bad = |e: serde_json::Error| io::Error::new(io::ErrorKind::InvalidData, format!("manifest.json: {e}"));
        let value: Value = serde_json::from_slice(bytes).map_err(bad)?;
        let version = value
            .get("schema_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "manifest.json has no schema_version"))?;
        if version > u64::from(SCHEMA_VERSION) {
            let writer = value.get("simee_version").and_then(Value::as_str).unwrap_or("an unknown version");
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "this recording has manifest schema_version {version}, written by simee {writer}; this simee reads up to {SCHEMA_VERSION}: update simee to open it"
                ),
            ));
        }
        serde_json::from_value(value).map_err(bad)
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec_pretty(self).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    pub(crate) fn sample() -> Manifest {
        let device = Device {
            id: "emulator-pixel".into(),
            name: "Pixel 9".into(),
            platform: Some(Platform::Android),
            form_factor: Some(FormFactor::Phone),
            sub_platform: None,
            runtime: Some("android-36".into()),
            screen: Some(Screen { width: 1080, height: 2400, scale: 2.625 }),
            extra: Extra::new(),
        };
        Manifest::new(
            "rec-20261130T121500-a3f9".into(),
            device,
            Origin::default(),
            Clock::start("CLOCK_UPTIME_RAW", 912_345_678_901_234, 1_795_000_000_000_000_000),
        )
    }

    #[test]
    fn design_json_round_trips() {
        let json = r#"{
          "schema_version": 1, "id": "rec-20261130T121500-a3f9", "simee_version": "0.1.0",
          "device": {"id": "x", "name": "Pixel 9", "platform": "android", "form_factor": "phone",
                     "sub_platform": "android", "runtime": "android-36",
                     "screen": {"width": 1080, "height": 2400, "scale": 2.625}},
          "state": "complete", "origin": {"kind": "manual", "reason": null}, "keep": true, "transcode_off": false,
          "span": {"t0_ns": 0, "t1_ns": 61230000000},
          "clock": {"base": "host-monotonic", "source": "CLOCK_UPTIME_RAW", "origin_mono_ns": 912345678901234,
                    "origin_unix_ns": 1795000000000000000,
                    "snapshots": [{"mono_ns": 912345678901234, "unix_ns": 1795000000000000000}],
                    "guest": {"kind": "adb-pair",
                              "monotonic_pair": {"guest_ns": 5300000000, "host_mono_ns": 912350000000000, "bracket_ns": 800000, "reads": 8},
                              "vtimer": {"offset_ticks": 123456789, "cntfrq_hz": 24000000, "timebase": {"numer": 125, "denom": 3}}}},
          "video": {"state": "webm", "codec": "vp9", "file": "video.webm", "width": 1280, "height": 576,
                    "max_size": 1280, "max_size_requested": 1280, "offset_ns": 33000000, "tfdt_base_ns": 0,
                    "fps_max": 30, "keyframe_interval_ms": 1000, "bitrate_min_bps": 500000, "bytes": 4100000,
                    "shared_encoder": false, "transcode": {"preset": "size", "tool": "ffmpeg 7.1", "seconds": 38}},
          "audio": {"state": "webm", "codec": "opus", "bitrate_bps": 48000},
          "tracks": {"events": {"file": "events.jsonl", "count": 412},
                     "logs": [{"source": "logcat", "file": "logs/logcat.jsonl", "count": 51230, "clock": "guest-monotonic"}],
                     "network": {"file": "network/flows.jsonl", "count": 87, "bodies": false},
                     "perf": {"file": "perf/samples.jsonl", "metrics": ["cpu.pct", "mem.footprint"]}},
          "attachments": [{"name": "trace.perfetto", "path": "attachments/trace.perfetto", "kind": "perfetto",
                           "t0_ns": 4000000000, "t1_ns": 19000000000, "record_id": "r1"}],
          "markers": 3, "redaction": {"state": "raw", "rules": 1}, "warnings": ["transcode_failed"]
        }"#;
        let m = Manifest::parse(json.as_bytes()).unwrap();
        assert_eq!(m.video.as_ref().unwrap().state, VideoState::Webm);
        assert_eq!(m.video.as_ref().unwrap().offset_ns, 33_000_000);
        assert_eq!(m.video.as_ref().unwrap().bitrate_min_bps, Some(500_000));
        assert_eq!(m.clock.guest.unwrap().vtimer.unwrap().timebase.numer, 125);
        assert!(m.keep && !m.transcode_off);
        assert_eq!(m.tracks.logs[0].clock, "guest-monotonic");
        assert!(m.extra.is_empty() && m.video.as_ref().unwrap().extra.is_empty());
        // Serializing and parsing again changes nothing.
        let again = Manifest::parse(&m.to_bytes().unwrap()).unwrap();
        assert_eq!(again, m);
        assert_eq!(again.clock.map().snapshots.len(), 1);
    }

    #[test]
    fn unknown_fields_survive_a_rewrite() {
        let mut v: Value = serde_json::from_slice(&sample().to_bytes().unwrap()).unwrap();
        v["from_the_future"] = serde_json::json!({"a": [1, 2]});
        v["clock"]["drift_ppm"] = serde_json::json!(3);
        v["device"]["serial"] = serde_json::json!("abc");
        let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(m.extra["from_the_future"]["a"][1], 2);
        let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        assert_eq!(out["from_the_future"], v["from_the_future"]);
        assert_eq!(out["clock"]["drift_ppm"], 3);
        assert_eq!(out["device"]["serial"], "abc");
    }

    #[test]
    fn a_newer_schema_is_refused_naming_its_writer() {
        let mut v: Value = serde_json::from_slice(&sample().to_bytes().unwrap()).unwrap();
        v["schema_version"] = 2.into();
        v["simee_version"] = "9.9.9".into();
        let e = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert!(e.to_string().contains("9.9.9") && e.to_string().contains("schema_version 2"), "{e}");
        assert!(Manifest::parse(b"{}").is_err());
        assert!(Manifest::parse(b"{\"schema_version\":1,\"id\"").is_err());
    }

    #[test]
    fn takes_are_kept_and_clips_are_not() {
        let m = sample();
        assert!(m.keep);
        let clip = Manifest::new("rec-x".into(), Device::default(), Origin { kind: OriginKind::RingSave, reason: None }, m.clock);
        assert!(!clip.keep);
    }

    /// Only what was measured says an offset, and a manifest without one stays without it.
    #[test]
    fn an_ios_recordings_audio_says_how_late_it_is() {
        assert_eq!(Audio::offset_ms_on(Some(Platform::Ios)), Some(55));
        assert_eq!((Audio::offset_ms_on(Some(Platform::Android)), Audio::offset_ms_on(None)), (None, None));
        let live = Audio { offset_ms: Some(55), sample_rate: Some(48_000), ..Audio::default() };
        let v = serde_json::to_value(Audio::in_webm(Some(&live))).unwrap();
        assert_eq!(v, serde_json::json!({"state": "webm", "codec": "opus", "bitrate_bps": 48000, "offset_ms": 55}));
        assert!(serde_json::to_value(Audio::in_webm(None)).unwrap().get("offset_ms").is_none());
    }
}
