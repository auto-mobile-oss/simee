//! `manifest.json`: what a recording is, as the design's JSON (docs/design/record-playback.md,
//! "The manifest"). Every struct that a newer simee may add fields to keeps the ones it doesn't
//! know in `extra`, so an older simee that rewrites a manifest does not drop them.
//!
//! Times in the track files are nanoseconds from [`Clock::origin_mono_ns`]; the manifest's own
//! `span` and `attachments` use the same origin.

use std::collections::{BTreeMap, HashSet};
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
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// One of the screens of a device that has two.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceDisplay {
    /// `inner` or `outer`; what [`Picture::display`] names. Text, so a reader keeps a name it doesn't know.
    pub name: String,
    /// The panel's own pixels, in its natural orientation.
    pub width: u32,
    pub height: u32,
    #[serde(flatten)]
    pub extra: Extra,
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
    /// Its screens, only on a device with two. `screen` stays the one in use at the start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub displays: Vec<DeviceDisplay>,
    /// The video is of the device's external display (#6423), not the screen its touches are on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The recording's span, nanoseconds from the clock's origin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub t0_ns: u64,
    pub t1_ns: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The recording clock ([`sim_core::clock`]) as the manifest keeps it. `extra` keeps unknown fields
/// of the clock itself only: `snapshots` and `guest` are `sim_core::clock`'s types, which drop them.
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

/// A rectangle in the WebM's frame, in its pixels from the top left.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    #[serde(flatten)]
    pub extra: Extra,
}

/// From `t_ns` until the next one, the picture has this size and shows this display.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    /// On the recording clock, like every `t`; in the WebM it is `t_ns - Video::offset_ns`.
    pub t_ns: u64,
    /// The [`DeviceDisplay::name`] it shows; absent on a device with one screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// The size as encoded in the segments.
    pub width: u32,
    pub height: u32,
    /// Where the picture lies in the WebM's frame, which may be larger; the transcode writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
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
    /// The picture's size and display over time, in time order; empty when neither is known to change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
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
    #[serde(flatten)]
    pub extra: Extra,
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
    #[serde(flatten)]
    pub extra: Extra,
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
    #[serde(flatten)]
    pub extra: Extra,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PerfTrack {
    pub file: String,
    #[serde(default)]
    pub metrics: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// How the device was over time: hinge, posture, lit display, rotation, screen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceStateTrack {
    /// `device_state.jsonl`.
    pub file: String,
    #[serde(default)]
    pub count: u64,
    /// What read the device (`console`, `pose_log`); each row's `src` says it field by field. Empty when unknown.
    #[serde(default)]
    pub source: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Rows the program driving the device added.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientTrack {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `#rrggbb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// `client/<name>.jsonl`.
    pub file: String,
    #[serde(default)]
    pub count: u64,
    /// How many values the caller marked secret, so they were never written; the rows say which.
    #[serde(default)]
    pub redacted_fields: u64,
    #[serde(flatten)]
    pub extra: Extra,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_state: Option<DeviceStateTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client: Vec<ClientTrack>,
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
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for Redaction {
    fn default() -> Self {
        Self { state: "raw".into(), rules: 0, tracks: Vec::new(), omitted: Vec::new(), extra: Extra::new() }
    }
}

/// Whether `path` names something inside the recording's directory on every host: parts joined by
/// `/`, none of them empty, `.` or `..`, and no `\`, `:` or control character.
pub fn valid_relative_path(path: &str) -> bool {
    path.split('/').all(|part| !matches!(part, "" | "." | "..")) && !path.contains(|c: char| matches!(c, '\\' | ':') || c.is_control())
}

/// Whether `bytes` are a manifest cut short or damaged: not the shape of JSON. Whole JSON this
/// simee can't read is another simee's, and not to be replaced. Only the shape is checked: a
/// string with invalid UTF-8 or a lone surrogate isn't torn, so such a manifest is left alone too.
#[cfg(not(target_family = "wasm"))]
pub(super) fn is_torn(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_err()
}

/// Entries of the newer fields this simee couldn't use, kept as they were for the next write.
#[derive(Clone, Debug, Default, PartialEq)]
struct SetAside(Vec<Aside>);

/// More entries were set aside than the caller allows.
struct TooMany;

#[derive(Clone, Debug, PartialEq)]
struct Aside {
    /// The object the field is in, and the field.
    parent: &'static str,
    field: &'static str,
    /// Its place in the list; `None` when the whole field is set aside.
    index: Option<usize>,
    raw: Value,
    warning: String,
}

/// `entry` as a `T`. From a copy: reading it by reference is another copy of all of serde's code for each type, in the
/// module that the web player's page loads.
fn read<T: for<'de> Deserialize<'de>>(entry: &Value) -> Option<T> {
    serde_json::from_value(entry.clone()).ok()
}

impl SetAside {
    /// Takes the entries this simee can't use out of `manifest`.
    fn take_from(manifest: &mut Value, max: usize) -> Result<SetAside, TooMany> {
        let mut out = SetAside::default();
        out.list::<DeviceDisplay>(manifest, "/device", "displays", max, |_| true)?;
        out.list::<Picture>(manifest, "/video", "pictures", max, |_| true)?;
        out.list::<ClientTrack>(manifest, "/tracks", "client", max, |t| valid_relative_path(&t.file))?;
        let track = manifest.pointer("/tracks/device_state").filter(|v| !v.is_null());
        if track.is_some_and(|v| read::<DeviceStateTrack>(v).is_none_or(|t| !valid_relative_path(&t.file))) {
            out.whole(manifest, "/tracks", "device_state");
        }
        Ok(out)
    }

    fn list<T: for<'de> Deserialize<'de>>(
        &mut self,
        manifest: &mut Value,
        parent: &'static str,
        field: &'static str,
        max: usize,
        usable: impl Fn(&T) -> bool,
    ) -> Result<(), TooMany> {
        match manifest.pointer_mut(parent).and_then(|p| p.get_mut(field)) {
            None => {}
            Some(Value::Array(items)) => {
                for (i, raw) in std::mem::take(items).into_iter().enumerate() {
                    if read(&raw).is_some_and(|t| usable(&t)) {
                        items.push(raw);
                    } else if self.0.len() >= max {
                        return Err(TooMany);
                    } else {
                        self.add(parent, field, Some(i), raw);
                    }
                }
            }
            Some(_) => self.whole(manifest, parent, field),
        }
        Ok(())
    }

    fn whole(&mut self, manifest: &mut Value, parent: &'static str, field: &'static str) {
        if let Some(raw) = manifest.pointer_mut(parent).and_then(Value::as_object_mut).and_then(|p| p.remove(field)) {
            self.add(parent, field, None, raw);
        }
    }

    /// The warning doesn't quote the entry, which may name a path of another host.
    fn add(&mut self, parent: &'static str, field: &'static str, index: Option<usize>, raw: Value) {
        let at = index.map_or_else(String::new, |i| format!("[{i}]"));
        let warning = format!("unreadable:{}.{field}{at}: this simee can't use this entry and left it out", &parent[1..]);
        self.0.push(Aside { parent, field, index, raw, warning });
    }

    /// Puts the entries back where they were, and takes out the warnings about them.
    fn put_back(&self, manifest: &mut Value) {
        if let Some(Value::Array(warnings)) = manifest.get_mut("warnings") {
            let ours: HashSet<&str> = self.0.iter().map(|a| a.warning.as_str()).collect();
            warnings.retain(|w| !w.as_str().is_some_and(|w| ours.contains(w)));
        }
        for aside in &self.0 {
            // A part a writer removed (the video) takes its entries with it.
            let Some(parent) = manifest.pointer_mut(aside.parent).and_then(Value::as_object_mut) else { continue };
            let raw = aside.raw.clone();
            match (aside.index, parent.get_mut(aside.field)) {
                (Some(i), Some(Value::Array(items))) => items.insert(i.min(items.len()), raw),
                (Some(_), _) => drop(parent.insert(aside.field.into(), Value::Array(vec![raw]))),
                (None, None) => drop(parent.insert(aside.field.into(), raw)),
                // A list written since: what was there stays beside it.
                (None, Some(Value::Array(items))) => items.insert(0, raw),
                // This simee wrote the one track anew.
                (None, Some(_)) => {}
            }
        }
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
    /// What [`Manifest::parse`] left out, for [`Manifest::to_bytes`].
    #[serde(skip)]
    aside: SetAside,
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
            aside: SetAside::default(),
            extra: Extra::new(),
        }
    }

    /// Where a finished recording ends on its own clock: rows may come after the last frame, up to the
    /// clock reading its stop took.
    pub fn end_ns(&self) -> u64 {
        let read = self.clock.snapshots.iter().map(|s| s.mono_ns.saturating_sub(self.clock.origin_mono_ns)).max();
        self.span.t1_ns.max(read.unwrap_or(0))
    }

    /// Reads a manifest, refusing one a newer simee wrote (naming it) so this simee never
    /// rewrites a layout it doesn't know. An unusable entry among the client tracks, the device
    /// state track, the pictures or the displays costs only itself: it is left out with an
    /// `unreadable:` warning, and [`Manifest::to_bytes`] writes it back as it was.
    pub fn parse(bytes: &[u8]) -> io::Result<Manifest> {
        Manifest::parse_within(bytes, usize::MAX)
    }

    /// [`Manifest::parse`] that refuses one with more than `max_unusable` such entries
    /// ([`io::ErrorKind::FileTooLarge`]): each takes many times its bytes.
    pub fn parse_within(bytes: &[u8], max_unusable: usize) -> io::Result<Manifest> {
        let bad = |e: serde_json::Error| io::Error::new(io::ErrorKind::InvalidData, format!("manifest.json: {e}"));
        let mut value: Value = serde_json::from_slice(bytes).map_err(bad)?;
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
        let aside = SetAside::take_from(&mut value, max_unusable).map_err(|TooMany| {
            io::Error::new(io::ErrorKind::FileTooLarge, format!("manifest.json: more than {max_unusable} entries this simee can't use"))
        })?;
        let mut manifest: Manifest = serde_json::from_value(value).map_err(bad)?;
        let known: HashSet<String> = manifest.warnings.iter().cloned().collect();
        // Each names its own place, so they differ.
        manifest.warnings.extend(aside.0.iter().map(|a| &a.warning).filter(|w| !known.contains(*w)).cloned());
        manifest.aside = aside;
        Ok(manifest)
    }

    /// Refuses to write a client or device state track whose file isn't inside the recording. The
    /// older tracks' files aren't checked: what is on disk reads as it always did.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn check_paths(&self) -> io::Result<()> {
        let files = self.tracks.client.iter().map(|t| &t.file).chain(self.tracks.device_state.iter().map(|t| &t.file));
        match files.into_iter().find(|f| !valid_relative_path(f)) {
            None => Ok(()),
            Some(f) => Err(io::Error::new(io::ErrorKind::InvalidData, format!("manifest.json: {f:?} isn't a path inside the recording"))),
        }
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        if self.aside.0.is_empty() {
            return serde_json::to_vec_pretty(self).map_err(io::Error::other);
        }
        let mut value = serde_json::to_value(self).map_err(io::Error::other)?;
        self.aside.put_back(&mut value);
        serde_json::to_vec_pretty(&value).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// Every entry that is set aside has a warning, and none of them is compared with all others.
    #[test]
    fn many_unusable_entries_take_no_longer_than_their_number() {
        let mut m: Value = serde_json::to_value(sample()).unwrap();
        m["device"]["displays"] = vec![0; 100_000].into();
        let bytes = serde_json::to_vec(&m).unwrap();
        let start = std::time::Instant::now();
        let read = Manifest::parse(&bytes).unwrap();
        assert_eq!((read.warnings.len(), read.device.displays.len()), (sample().warnings.len() + 100_000, 0));
        assert_eq!(serde_json::from_slice::<Value>(&read.to_bytes().unwrap()).unwrap()["device"]["displays"], m["device"]["displays"]);
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        assert_eq!(Manifest::parse_within(&bytes, 99_999).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert!(Manifest::parse_within(&bytes, 100_000).is_ok());
    }

    pub(crate) fn sample() -> Manifest {
        let device = Device {
            id: "emulator-pixel".into(),
            name: "Pixel 9".into(),
            platform: Some(Platform::Android),
            form_factor: Some(FormFactor::Phone),
            sub_platform: None,
            runtime: Some("android-36".into()),
            screen: Some(Screen { width: 1080, height: 2400, scale: 2.625, extra: Extra::new() }),
            displays: Vec::new(),
            external: false,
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
        let clip = Manifest::new(
            "rec-x".into(),
            Device::default(),
            Origin { kind: OriginKind::RingSave, reason: None, extra: Extra::new() },
            m.clock,
        );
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
    /// Every object of a manifest, by JSON pointer.
    fn objects(v: &Value, at: &str, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                out.push(at.to_owned());
                map.iter().for_each(|(k, v)| objects(v, &format!("{at}/{k}"), out));
            }
            Value::Array(items) => items.iter().enumerate().for_each(|(i, v)| objects(v, &format!("{at}/{i}"), out)),
            _ => {}
        }
    }

    /// A manifest with every part, the reserved ones included.
    fn full() -> Value {
        let mut v = serde_json::to_value(sample()).unwrap();
        v["device"]["displays"] = serde_json::json!([
            {"name": "inner", "width": 2076, "height": 2152}, {"name": "outer", "width": 1080, "height": 2424}]);
        v["video"] = serde_json::json!({"state": "webm", "codec": "vp9", "file": "video.webm",
            "transcode": {"preset": "size", "tool": "ffmpeg 7.1", "seconds": 38.0},
            "pictures": [{"t_ns": 0, "display": "outer", "width": 576, "height": 1280,
                          "rect": {"x": 330, "y": 0, "width": 576, "height": 1280}},
                         {"t_ns": 5, "width": 1236, "height": 1280}]});
        v["audio"] = serde_json::json!({"state": "webm", "codec": "opus"});
        v["tracks"] = serde_json::json!({
            "events": {"file": "events.jsonl"}, "logs": [{"source": "logcat", "file": "logs/logcat.jsonl"}],
            "network": {"file": "network/flows.jsonl"}, "perf": {"file": "perf/samples.jsonl"},
            "device_state": {"file": "device_state.jsonl", "count": 9, "source": "console"},
            "client": [{"name": "agent", "label": "Agent", "color": "#3366ff", "file": "client/agent.jsonl",
                        "count": 4, "redacted_fields": 1}]});
        v["attachments"] = serde_json::json!([{"name": "t", "path": "attachments/t", "kind": "perfetto", "t0_ns": 0, "t1_ns": 1}]);
        v
    }

    /// An older simee that rewrites a newer one's manifest drops nothing, whichever part it was added to.
    #[test]
    fn an_unknown_field_survives_in_every_part() {
        let mut v = full();
        let mut parts = Vec::new();
        objects(&v, "", &mut parts);
        // `sim_core::clock`'s types, not the manifest's.
        parts.retain(|p| !p.starts_with("/clock/"));
        for at in ["/origin", "/span", "/redaction", "/device/screen", "/device/displays/1", "/video/pictures/0/rect", "/tracks/client/0"] {
            assert!(parts.iter().any(|p| p == at), "{at} isn't covered: {parts:?}");
        }
        for at in &parts {
            v.pointer_mut(at).unwrap()["from_the_future"] = serde_json::json!({"at": at});
        }
        let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        for at in &parts {
            assert_eq!(out.pointer(at).unwrap()["from_the_future"]["at"], **at, "dropped in {at:?}");
        }
    }

    #[test]
    fn the_reserved_fields_are_typed_and_written_back_as_they_were() {
        let v = full();
        let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(m.schema_version, 1);
        assert_eq!((m.device.displays[1].name.as_str(), m.device.displays[1].height), ("outer", 2424));
        let pictures = &m.video.as_ref().unwrap().pictures;
        assert_eq!((pictures[0].display.as_deref(), pictures[0].rect.as_ref().unwrap().x), (Some("outer"), 330));
        assert_eq!((pictures[1].t_ns, &pictures[1].display, &pictures[1].rect), (5, &None, &None));
        let state = m.tracks.device_state.as_ref().unwrap();
        assert_eq!((state.file.as_str(), state.count, state.source.as_str()), ("device_state.jsonl", 9, "console"));
        let client = &m.tracks.client[0];
        assert_eq!((client.color.as_deref(), client.count, client.redacted_fields), (Some("#3366ff"), 4, 1));
        assert!(m.tracks.extra.is_empty() && m.device.extra.is_empty() && m.video.as_ref().unwrap().extra.is_empty());
        let out = serde_json::to_value(&m).unwrap();
        for at in ["/device/displays", "/video/pictures", "/tracks/device_state", "/tracks/client"] {
            assert_eq!(out.pointer(at), v.pointer(at), "{at}");
        }
    }

    /// Only the fields a manifest always had to have: it reads, and nothing new is written to it.
    #[test]
    fn a_manifest_with_only_old_fields_reads_and_gains_none_of_the_new_ones() {
        let json = br#"{"schema_version": 1, "id": "rec-1", "simee_version": "0.1.0", "device": {"id": "d"},
            "state": "complete", "origin": {"kind": "ring_save"},
            "clock": {"base": "host-monotonic", "source": "CLOCK_MONOTONIC", "origin_mono_ns": 1, "origin_unix_ns": 2},
            "video": {"state": "segments", "codec": "h264"}, "tracks": {"events": {"file": "events.jsonl"}}}"#;
        let m = Manifest::parse(json).unwrap();
        assert_eq!((m.span.t1_ns, m.redaction.state.as_str(), m.origin.kind), (0, "raw", OriginKind::RingSave));
        let text = String::from_utf8(m.to_bytes().unwrap()).unwrap();
        for new in ["displays", "pictures", "device_state", "client", "extra"] {
            assert!(!text.contains(&format!("\"{new}\"")), "{new} in {text}");
        }
    }

    /// `tracks` with `v`'s own value at `at` put back.
    fn merged(mut tracks: Value, v: &Value, at: &str) -> Value {
        let field = if at.ends_with("0") { "client" } else { "device_state" };
        tracks[field] = v["tracks"][field].clone();
        tracks
    }

    /// One bad entry costs only itself, is said, and is written back where it was.
    #[test]
    fn an_unusable_entry_of_a_new_field_is_left_out_and_kept() {
        let mut v = full();
        let good = v["tracks"]["client"][0].clone();
        v["tracks"]["client"] = serde_json::json!([good, {"name": 7}, {"name": "b", "file": "client/b.jsonl"}, "x"]);
        v["device"]["displays"][0]["width"] = "wide".into();
        v["video"]["pictures"][1] = serde_json::json!({"t_ns": -1});
        let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(m.tracks.client.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["agent", "b"]);
        assert_eq!((m.device.displays.len(), m.video.as_ref().unwrap().pictures.len()), (1, 1));
        let said: Vec<&str> = m.warnings.iter().filter_map(|w| w.split(": ").next()).collect();
        let want =
            ["unreadable:device.displays[0]", "unreadable:video.pictures[1]", "unreadable:tracks.client[1]", "unreadable:tracks.client[3]"];
        assert_eq!(said, want);
        let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        for at in ["/tracks/client/1", "/tracks/client/3", "/device/displays/0", "/video/pictures/1"] {
            assert_eq!(out.pointer(at), v.pointer(at), "{at}");
        }
        assert_eq!(out["tracks"]["client"][2]["name"], "b");
        assert_eq!(out["warnings"], serde_json::json!([]), "the warning is this simee's view, not the recording's");
        assert_eq!(Manifest::parse(&serde_json::to_vec(&out).unwrap()).unwrap(), m);
        // A whole field of another shape, beside a track added since.
        let mut v = full();
        v["tracks"]["client"] = serde_json::json!({"agent": {}});
        let mut m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        assert_eq!(out["tracks"]["client"], v["tracks"]["client"]);
        m.tracks.client.push(ClientTrack { name: "b".into(), file: "client/b.jsonl".into(), ..ClientTrack::default() });
        let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        assert_eq!((&out["tracks"]["client"][0], &out["tracks"]["client"][1]["name"]), (&v["tracks"]["client"], &"b".into()));
    }

    #[test]
    fn a_new_tracks_file_must_be_inside_the_recording() {
        for ok in ["device_state.jsonl", "client/agent.jsonl", "a/b/c", "..x"] {
            assert!(valid_relative_path(ok), "{ok:?}");
        }
        for bad in ["", "/etc/passwd", "../x", "client/../../x", "client//x", "client/", "./x", "a\\b", "C:/x", "C:x", "a\0b", "a\nb"] {
            assert!(!valid_relative_path(bad), "{bad:?}");
            for at in ["/tracks/device_state", "/tracks/client/0"] {
                let mut v = full();
                v.pointer_mut(at).unwrap()["file"] = bad.into();
                let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
                assert_eq!((m.tracks.device_state.is_none(), m.tracks.client.is_empty()), (at.ends_with("state"), at.ends_with("0")));
                assert!(m.warnings.len() == 1 && m.warnings[0].starts_with("unreadable:tracks."), "{:?}", m.warnings);
                let out: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
                assert_eq!(out["tracks"], serde_json::to_value(&m.tracks).map(|t| merged(t, &v, at)).unwrap(), "{at} {bad:?}");
            }
        }
        // The tracks that were always there read as before, whatever their file says.
        let mut v = full();
        v["tracks"]["events"]["file"] = "/old/events.jsonl".into();
        assert!(Manifest::parse(&serde_json::to_vec(&v).unwrap()).is_ok());
    }
}
