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
    ("device.displays", "The screens of a foldable, `outer` first; absent on a device with one, and where they couldn't be read"),
    ("device.displays[].name", "`inner` or `outer`"),
    ("device.displays[].width", "The panel's pixels, held naturally"),
    ("device.displays[].height", "The panel's pixels, held naturally"),
    ("device.external", "The video is of the device's external display; absent when it is of its own screen"),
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
    (
        "video.width",
        "The WebM's frame, pixels. For segments the first picture's size; in a ring save, the picture's when the ring began. 0 when it isn't known",
    ),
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
    (
        "video.pictures",
        "The picture's size and screen over time, each until the next. Absent when the size never changed and the screen isn't known",
    ),
    ("video.pictures[].t_ns", "Its first frame's `t`, exactly as the file with the video gives it"),
    ("video.pictures[].display", "Which of `device.displays` it shows; absent when that isn't certain"),
    ("video.pictures[].width", "Its size in the segments"),
    ("video.pictures[].height", "Its size in the segments"),
    ("video.pictures[].rect", "Where it lies in the WebM's frame, maybe smaller than its size; absent while the video is segments"),
    ("video.pictures[].rect.x", "Pixels from the left"),
    ("video.pictures[].rect.y", "Pixels from the top"),
    ("video.pictures[].rect.width", "Pixels"),
    ("video.pictures[].rect.height", "Pixels"),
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
    ("tracks.device_state", "The hinge, posture and screen over time"),
    ("tracks.device_state.file", "Its file"),
    ("tracks.device_state.count", "Its lines"),
    ("tracks.device_state.source", "What the device was read with: `console` or `pose_log`; each row's `src` says it field by field"),
    ("tracks.client", "Lines from the program that drove the device, one entry a track"),
    ("tracks.client[].name", "The track's name: lowercase letters, digits, `_` and `-`"),
    ("tracks.client[].label", "A title for it"),
    ("tracks.client[].color", "`#rrggbb`"),
    ("tracks.client[].file", "Its file"),
    ("tracks.client[].count", "Its lines; while the recording runs it may be behind the file"),
    ("tracks.client[].redacted_fields", "How many secret values were left out; it may be behind as `count` may"),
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
    ("redaction.omitted", "What of the recording isn't in the bundle: paths, a directory for all that is in it"),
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

pub const STATE: &[(&str, &str)] = &[
    ("t", "From when, until the next row"),
    ("angle", "The hinge's angle in degrees, to a tenth: 0 closed, 180 flat"),
    ("display", "The screen that shows: `outer`, `inner` or `both`"),
    ("moving", "`true`: the hinge moves from here to the next row. The row where it rests hasn't got it"),
    ("posture", "`closed`, `half_open`, `open`, `flipped`, `tent`, or `unknown`: one that is none of these"),
    ("rotation", "Degrees clockwise from the natural orientation: 0, 90, 180 or 270"),
    ("screen", "`on`, `off`, or `locked`: on, at the lock screen"),
    ("src", "Where the angle and the display were read"),
    (
        "src.angle",
        "`console` (the emulator's), `pose_log` (the simulator's log), `call` (simee's own `fold`), or `lit`: inferred from the screen that is lit, so closed or open only",
    ),
    ("src.display", "`console` or `lit`"),
    ("state", "The device's own name for its posture"),
    ("unknown", "`true`: the device couldn't be read from here to the next row. The row has nothing else"),
];

pub const CLIENT: &[(&str, &str)] = &[
    ("t", "When; for a `span` or `call`, when it began"),
    ("kind", "`point`, `span`, `text`, `call` (of a tool), `log`, or `end`, which closes an open `span` or `call`"),
    ("id", "The `span`'s or `call`'s own name in this track; in an `end`, the one it closes"),
    ("parent", "The `id` of the `span` or `call` it is inside"),
    ("d", "How long it took, as the program said: it may pass the recording's end"),
    ("open", "`true` when its end wasn't known: a later `end` with its `id` says it, or nothing does"),
    ("title", "A short name for it, such as the tool's"),
    ("role", "Who said a `text`, in the program's own word"),
    ("level", "A `log`'s: `trace`, `debug`, `info`, `warn`, `error` or `fatal`"),
    ("source", "What a `log` came from"),
    ("body", "The text"),
    ("ok", "Whether it went well"),
    ("args", "What a `call` was given"),
    ("result", "What a `call` gave back"),
    ("error", "Why it failed"),
    ("data", "Anything else the program sent"),
    ("at", "The program's own time, when `t` had to be another"),
    ("redacted", "JSON pointers to the values of this line that the program marked secret: `[redacted]` is there instead"),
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
/// this.
pub struct Elsewhere {
    /// `manifest.json`, or the lines' file.
    pub file: &'static str,
    pub path: &'static str,
    pub kind: &'static str,
    pub required: bool,
    pub about: &'static str,
}

const fn elsewhere(file: &'static str, path: &'static str, kind: &'static str, about: &'static str) -> Elsewhere {
    Elsewhere { file, path, kind, required: false, about }
}

const fn required(e: Elsewhere) -> Elsewhere {
    Elsewhere { required: true, ..e }
}

const SEGMENT: &str = "video/index.jsonl";
const FLOWS: &str = "network/flows.jsonl";

pub const ELSEWHERE: &[Elsewhere] = &[
    elsewhere("manifest.json", "video.backend", "string", "`stock` when the platform's own tool made the video; absent otherwise"),
    elsewhere(
        "manifest.json",
        "attachments[].source",
        "string",
        "`signposts` when the capture holds the app's signposts; absent otherwise",
    ),
    elsewhere("manifest.json", "redaction.omitted_why", "map of strings", "Why, for each path in `omitted`: see [The bundle](#the-bundle)"),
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
];
