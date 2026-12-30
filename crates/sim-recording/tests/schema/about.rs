//! What each field of the recording format is, for the tables of docs/recording-format.md. `tests/schema.rs` fails when
//! a field has no words here, or words have no field.

/// Starts the words of a field that nothing in simee writes yet.
pub const RESERVED: &str = "(reserved) ";

pub const MANIFEST: &[(&str, &str)] = &[
    ("schema_version", "The version of this format"),
    ("id", "`rec-<UTC yyyymmddThhmmss>-<4 hex>`; the directory's name"),
    ("simee_version", "The simee that made the recording"),
    ("state", "`recording` and `finalizing` while it is made, `complete`, or `partial` when it was cut off or a write failed"),
    ("keep", "`false`: simee may delete it when recordings use too much disk"),
    ("label", "A name a person gave it"),
    ("transcode_off", "The video stays segments"),
    ("markers", "How many markers `events.jsonl` has"),
    ("warnings", "What went wrong or is missing: `<word>` or `<word>:<detail>`"),
    ("device", "The device"),
    ("device.id", "Its simulator UDID, or its adb serial"),
    ("device.name", "Its name"),
    ("device.platform", "The platform; `null` when it isn't known"),
    ("device.form_factor", "The form factor; `null` when it isn't known"),
    ("device.sub_platform", "The system it runs; `null` when it isn't known"),
    ("device.runtime", "The system's version"),
    ("device.screen", "The screen in use at the start"),
    ("device.screen.width", "Pixels"),
    ("device.screen.height", "Pixels"),
    ("device.screen.scale", "Pixels per point or dp"),
    ("device.displays", "(reserved) The screens of a device with two"),
    ("device.displays[].name", "(reserved) `inner` or `outer`"),
    ("device.displays[].width", "(reserved) The panel's pixels, held naturally"),
    ("device.displays[].height", "(reserved) The panel's pixels, held naturally"),
    ("origin", "What made the recording"),
    ("origin.kind", "`manual`: someone started it. `ring_save`: saved from the running ring. `trigger` is reserved"),
    ("origin.reason", "Why, in the words of whoever saved it"),
    ("span", "The recording's start and end"),
    ("span.t0_ns", "0"),
    ("span.t1_ns", "Where it ends"),
    ("clock", "The recording's clock"),
    ("clock.base", "`host-monotonic`"),
    ("clock.source", "The host clock that was read"),
    ("clock.origin_mono_ns", "That clock at `t` 0"),
    ("clock.origin_unix_ns", "Unix time at `t` 0"),
    ("clock.snapshots", "Both clocks read together, in order; the first is the origin"),
    ("clock.snapshots[].mono_ns", "The host clock"),
    ("clock.snapshots[].unix_ns", "Unix time then"),
    ("clock.guest", "How an Android device's own clock was mapped"),
    ("clock.guest.kind", "How it was read"),
    ("clock.guest.monotonic_pair", "The pair of readings that log times were mapped by"),
    ("clock.guest.monotonic_pair.guest_ns", "The device's monotonic clock"),
    ("clock.guest.monotonic_pair.host_mono_ns", "The host's, then"),
    ("clock.guest.monotonic_pair.bracket_ns", "How long the reading took; the pair is right to half of it"),
    ("clock.guest.monotonic_pair.reads", "How many readings it is the best of"),
    ("clock.guest.vtimer", "The hypervisor's own relation of the two clocks"),
    ("clock.guest.vtimer.offset_ticks", "Host ticks less guest ticks"),
    ("clock.guest.vtimer.cntfrq_hz", "Ticks a second"),
    ("clock.guest.vtimer.timebase", "Nanoseconds a host tick, as a fraction"),
    ("clock.guest.vtimer.timebase.numer", "Its numerator"),
    ("clock.guest.vtimer.timebase.denom", "Its denominator"),
    ("clock.guest.stop_pair", "The same reading at the end"),
    ("clock.guest.stop_pair.guest_ns", "The device's monotonic clock"),
    ("clock.guest.stop_pair.host_mono_ns", "The host's, then"),
    ("clock.guest.stop_pair.bracket_ns", "How long the reading took"),
    ("clock.guest.stop_pair.reads", "How many readings it is the best of"),
    ("video", "The video; absent until its first keyframe"),
    ("video.state", "Which form it has: see \"Which video to play\""),
    ("video.codec", "`h264` in segments, `vp9` in a WebM"),
    ("video.file", "The WebM, once there is one"),
    ("video.width", "The first picture's size, pixels; in a ring save, the picture's when the ring began. 0 when it isn't known"),
    ("video.height", "As `width`"),
    ("video.max_size", "Its longest side"),
    ("video.max_size_requested", "The longest side that was asked for"),
    ("video.offset_ns", "The first frame's `t`"),
    ("video.tfdt_base_ns", "What to take off a segment's own times to get `t`"),
    ("video.fps_max", "The most frames a second"),
    ("video.keyframe_interval_ms", "How often the live H.264 encoder was asked for a keyframe. It says nothing of the WebM"),
    ("video.bitrate_min_bps", "(reserved) Always `null`"),
    ("video.bytes", "The video's size"),
    ("video.shared_encoder", "A live stream used the same encoder"),
    ("video.transcode", "What made, or will make, the WebM"),
    ("video.transcode.preset", "`size`, `fast` or `off`"),
    ("video.transcode.tool", "The program, once it ran"),
    ("video.transcode.seconds", "How long it took"),
    ("video.pictures", "(reserved) The picture's size and screen over time, each until the next"),
    ("video.pictures[].t_ns", "(reserved) From when"),
    ("video.pictures[].display", "(reserved) Which of `device.displays` it shows"),
    ("video.pictures[].width", "(reserved) Its size in the segments"),
    ("video.pictures[].height", "(reserved) Its size in the segments"),
    ("video.pictures[].rect", "(reserved) Where it lies in the WebM's frame"),
    ("video.pictures[].rect.x", "(reserved) Pixels from the left"),
    ("video.pictures[].rect.y", "(reserved) Pixels from the top"),
    ("video.pictures[].rect.width", "(reserved) Pixels"),
    ("video.pictures[].rect.height", "(reserved) Pixels"),
    ("audio", "The sound; absent when none was recorded"),
    ("audio.state", "`segments`: PCM in `audio/`. `webm`: in the WebM"),
    ("audio.codec", "`pcm` or `opus`"),
    ("audio.bitrate_bps", "The Opus bitrate"),
    ("audio.sample_rate", "The PCM's rate; a line of `audio/index.jsonl` says its own"),
    ("audio.offset_ms", "How much later than the app played it the sound is in the track. Nothing is shifted by it"),
    ("tracks", "The tracks there are"),
    ("tracks.events", "Calls, input and markers"),
    ("tracks.events.file", "Its file"),
    ("tracks.events.count", "Its lines"),
    ("tracks.logs", "The device's logs, one entry a source"),
    ("tracks.logs[].source", "`logcat` or `unified-log`"),
    ("tracks.logs[].file", "Its file"),
    ("tracks.logs[].count", "Its lines"),
    (
        "tracks.logs[].clock",
        "The clock `src_t` is on, and with it its unit: `guest-monotonic`, `host-wall` or `host-ticks` (see \"A log line's own stamp\")",
    ),
    ("tracks.network", "Network flows"),
    ("tracks.network.file", "Its file"),
    ("tracks.network.count", "Its lines"),
    ("tracks.network.bodies", "(reserved) Always `false`: no body is kept"),
    ("tracks.network.kind", "`inspect`: some requests were decrypted. `proxy`: none were, or it is a ring save, which doesn't say"),
    ("tracks.network.dropped", "Flows that never reached the recording"),
    ("tracks.perf", "Performance samples"),
    ("tracks.perf.file", "Its file"),
    ("tracks.perf.metrics", "The metrics in it; empty when they aren't known"),
    ("tracks.device_state", "(reserved) The hinge, posture and screen over time"),
    ("tracks.device_state.file", "(reserved) Its file"),
    ("tracks.device_state.count", "(reserved) Its lines"),
    ("tracks.device_state.source", "(reserved) What the device was read with"),
    ("tracks.client", "(reserved) Lines from the program that drove the device, one entry a track"),
    ("tracks.client[].name", "(reserved) The track's name"),
    ("tracks.client[].label", "(reserved) A title for it"),
    ("tracks.client[].color", "(reserved) `#rrggbb`"),
    ("tracks.client[].file", "(reserved) Its file"),
    ("tracks.client[].count", "(reserved) Its lines"),
    ("tracks.client[].redacted_fields", "(reserved) How many secret values were left out"),
    ("attachments", "Traces and other captures"),
    ("attachments[].name", "Its name"),
    ("attachments[].path", "`attachments/<name>`, a file or a directory"),
    ("attachments[].kind", "What it is: `perfetto`, `xctrace`, `hprof` and others"),
    ("attachments[].t0_ns", "Where it starts"),
    ("attachments[].t1_ns", "Where it ends"),
    ("attachments[].record_id", "Its entry in simee's performance store"),
    ("redaction", "Whether secrets were taken out"),
    ("redaction.state", "`raw`, or `redacted` in a bundle"),
    ("redaction.rules", "The version of the redaction rules"),
    ("redaction.tracks", "The tracks that were redacted"),
    ("redaction.omitted", "What the bundle left out"),
];

pub const EVENT: &[(&str, &str)] = &[
    ("t", "When it began"),
    ("d", "How long it took, nanoseconds"),
    ("track", "`input`, `device`, `app` or `marker`"),
    ("type", "What it was: the call's name, or `marker`"),
    ("src", "Who did it: `api`, `desktop`, `display`, `mcp`, or `guest` for the device itself"),
    ("args", "The call's own parameters; a marker's `label`"),
    ("ok", "Whether the call worked"),
];

pub const LOG: &[(&str, &str)] = &[
    ("t", "When it was logged"),
    ("src_t", "The source's own stamp. Its unit is its clock's, which `tracks.logs[].clock` names"),
    ("lvl", "`V`, `D`, `I`, `W`, `E` or `F`"),
    ("tag", "The tag, or the subsystem and category"),
    ("pid", "The process"),
    ("msg", "The message, which may have line breaks"),
];

pub const FLOW: &[(&str, &str)] = &[
    ("t", "When it began"),
    ("end", "When it ended"),
    ("method", "The HTTP method"),
    ("url", "The URL, or a tunnel's `host:port`"),
    ("status", "The status; absent without an answer"),
    ("bytes_in", "Bytes the device received"),
    ("bytes_out", "Bytes it sent"),
    ("ttfb_ms", "Milliseconds to the first byte of the answer"),
    ("http_version", "(reserved) The HTTP version"),
    ("headers", "The request's headers"),
];

pub const SAMPLE: &[(&str, &str)] = &[("t", "When"), ("m", "The metric"), ("v", "Its value, in the metric's unit")];

pub const METRICS: &[(&str, &str)] = &[
    ("frames.fps", "Frames the device showed in the last second"),
    ("frames.long", "Frames of that second that took over 1.5 screen refreshes while something moved"),
    ("cpu.pct", "Host CPU of the simulator or emulator since the sample before; over 100 with several cores busy"),
    ("mem.footprint", "Host memory of the simulator or emulator"),
];

pub const SOUND: &[(&str, &str)] = &[
    ("seq", "The segment `audio/seg-<seq, six digits>.pcm`"),
    ("t_ns", "Its first sample's time"),
    ("samples", "Its frames: a sample for each of the two channels"),
    ("rate", "Frames a second; 48000 when absent"),
];

/// A field that no type of this crate has: written by `sim-api-record`, whose `format_tests.rs` holds what it writes to
/// this, or by a track whose type isn't in the crate yet.
pub struct Elsewhere {
    /// `manifest.json`, or the lines' file.
    pub file: &'static str,
    pub path: &'static str,
    pub kind: &'static str,
    pub required: bool,
    pub nullable: bool,
    pub about: &'static str,
}

const fn elsewhere(file: &'static str, path: &'static str, kind: &'static str, about: &'static str) -> Elsewhere {
    Elsewhere { file, path, kind, required: false, nullable: false, about }
}

const fn required(e: Elsewhere) -> Elsewhere {
    Elsewhere { required: true, ..e }
}

const fn nullable(e: Elsewhere) -> Elsewhere {
    Elsewhere { nullable: true, ..e }
}

const SEGMENT: &str = "video/index.jsonl";
const FLOWS: &str = "network/flows.jsonl";
const STATE: &str = "device_state.jsonl";

pub const ELSEWHERE: &[Elsewhere] = &[
    elsewhere("manifest.json", "video.backend", "string", "`stock` when the platform's own tool made the video; absent otherwise"),
    elsewhere(
        "manifest.json",
        "attachments[].source",
        "string",
        "`signposts` when the capture holds the app's signposts; absent otherwise",
    ),
    required(elsewhere(SEGMENT, "seq", "u32", "The segment `video/seg-<seq, six digits>.m4s`")),
    required(elsewhere(SEGMENT, "t_ns", "u64", "Its first frame's time")),
    required(elsewhere(SEGMENT, "end_ns", "u64", "Where the next would start")),
    required(elsewhere(SEGMENT, "bytes", "u64", "The file's size")),
    required(elsewhere(SEGMENT, "idr_t_ns", "list of u64", "Its keyframes' times")),
    required(elsewhere(SEGMENT, "samples", "u32", "Its frames")),
    elsewhere(SEGMENT, "init", "string", "The init segment from here on; `init.mp4` before the first line that has one"),
    elsewhere(FLOWS, "seq", "u64", "The flow's number; a WebSocket's two lines have the same"),
    elsewhere(FLOWS, "closed", "bool", "`true` in the second line of a WebSocket, written when it closed"),
    elsewhere(FLOWS, "clipped", "bool", "`true` when it began before the recording; `t` is 0 then"),
    // The types are `State` and `Row` of #6295; when they are here, probe them instead.
    required(elsewhere(STATE, "t", "i64", "(reserved) From when, until the next row")),
    nullable(elsewhere(STATE, "angle", "f64", "(reserved) The hinge's angle in degrees: 0 closed, 180 flat")),
    nullable(elsewhere(STATE, "display", "string", "(reserved) The screen that shows: `outer`, `inner` or `both`")),
    elsewhere(STATE, "moving", "bool", "(reserved) `true`: the hinge moves from here to the next row"),
    nullable(elsewhere(STATE, "posture", "string", "(reserved) `closed`, `half_open`, `open`, `flipped`, `tent` or `unknown`")),
    nullable(elsewhere(STATE, "rotation", "u16", "(reserved) Degrees clockwise from the natural orientation: 0, 90, 180 or 270")),
    nullable(elsewhere(STATE, "screen", "string", "(reserved) `on`, `off`, or `locked`: on, at the lock screen")),
    elsewhere(STATE, "src", "object", "(reserved) Where the reading came from"),
    nullable(elsewhere(
        STATE,
        "src.angle",
        "string",
        "(reserved) `console`, `pose_log`, `call`, or `lit`: inferred from the screen that is lit, so closed or open only",
    )),
    nullable(elsewhere(STATE, "src.display", "string", "(reserved) `console` or `lit`")),
    nullable(elsewhere(STATE, "state", "string", "(reserved) The device's own name for its posture")),
    elsewhere(STATE, "unknown", "bool", "(reserved) `true`: the device couldn't be read from here to the next row; nothing else is set"),
];
