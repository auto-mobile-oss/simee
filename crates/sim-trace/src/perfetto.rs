//! A reader for the parts of a Perfetto trace simee needs, and nothing else: ftrace `print` events
//! (the lines `android.os.Trace` writes: `B|pid|name`, `E|pid`) and track events (what an app's own
//! tracing library writes: slices and instants with a name, on a thread's track) and CPU profile
//! samples (`PerfSample`: what `traced_perf` writes, and what emu's whole-system profiler writes,
//! `crate::profile::trace`), each with its interned call stack.
//!
//! A trace is a protobuf `Trace { repeated TracePacket packet = 1; }`. The reader walks the wire
//! format by field number and skips every field it has no use for, so it reads traces from any
//! Perfetto version without the schema, without `trace_processor_shell` and without a protobuf
//! crate. Field numbers are from Perfetto's `protos/perfetto/trace/*.proto` (Apache-2.0).
//!
//! Timestamps come out in nanoseconds on the boot clock: ftrace events as written (the kernel's
//! trace clock is `boot` on Android), track events through the sequence's clock when it has one
//! (the Perfetto SDK writes deltas on a clock of its own and snapshots it against the boot clock).

use std::collections::HashMap;
use std::sync::Arc;

/// One field of a protobuf message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value<'a> {
    /// Wire types 0, 1 and 5: a varint, a fixed64 or a fixed32.
    Int(u64),
    /// Wire type 2: bytes, a string or a nested message.
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    fn int(self) -> Option<u64> {
        match self {
            Value::Int(v) => Some(v),
            Value::Bytes(_) => None,
        }
    }

    fn bytes(self) -> Option<&'a [u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            Value::Int(_) => None,
        }
    }

    fn text(self) -> Option<String> {
        self.bytes().map(|b| String::from_utf8_lossy(b).into_owned())
    }
}

/// The fields of one message, in order. Ends at the first malformed field (`bad` says so).
struct Fields<'a> {
    buf: &'a [u8],
    at: usize,
    bad: bool,
}

fn fields(buf: &[u8]) -> Fields<'_> {
    Fields { buf, at: 0, bad: false }
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.buf.get(self.at)?;
            self.at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let bytes = self.buf.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    fn field(&mut self) -> Option<(u32, Value<'a>)> {
        let key = self.varint()?;
        let number = u32::try_from(key >> 3).ok()?;
        let value = match key & 7 {
            0 => Value::Int(self.varint()?),
            1 => Value::Int(u64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            2 => {
                let len = usize::try_from(self.varint()?).ok()?;
                Value::Bytes(self.take(len)?)
            }
            5 => Value::Int(u64::from(u32::from_le_bytes(self.take(4)?.try_into().ok()?))),
            _ => return None,
        };
        Some((number, value))
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u32, Value<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.bad || self.at >= self.buf.len() {
            return None;
        }
        let field = self.field();
        self.bad = field.is_none();
        field
    }
}

/// An ftrace `print` event: one line a process wrote to the kernel's trace marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Print {
    /// Boot-clock nanoseconds.
    pub ts: u64,
    /// The thread that wrote it.
    pub tid: u32,
    /// The line, without its trailing newline: `B|1234|Recomposer:recompose`.
    pub text: String,
}

/// What a track event marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Begin,
    End,
    Instant,
}

/// One frame of a call stack attached to a track event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackFrame {
    pub function: String,
    pub file: Option<String>,
    pub line: Option<u32>,
}

/// A track event: a slice's begin or end, or an instant, on a thread's track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackEvent {
    /// Boot-clock nanoseconds.
    pub ts: u64,
    /// The event's track: slices nest per track.
    pub track: u64,
    /// The process and thread of the event's track, when the trace describes the track (the tail
    /// of a trace doesn't: a track is described once, when it is first used).
    pub pid: Option<u32>,
    pub tid: Option<u32>,
    pub phase: Phase,
    /// Empty on a slice's end, and on an event whose interned name the trace lost. An interned
    /// name is shared by every event that names it, not copied into each.
    pub name: Arc<str>,
    pub categories: Vec<Arc<str>>,
    /// The call stack the writer attached (androidx.tracing 2 does, on instants).
    pub stack: Vec<StackFrame>,
}

/// The mode a CPU was in when it was sampled (`Profiling.CpuMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuMode {
    Unknown,
    Kernel,
    User,
    /// Hypervisor or guest modes, which a guest's own profile never has.
    Other(u64),
}

/// A CPU profile sample (`PerfSample`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfSample {
    /// Boot-clock nanoseconds.
    pub ts: u64,
    pub cpu: u32,
    pub pid: u32,
    pub tid: u32,
    pub mode: CpuMode,
    /// The call stack's function names, root first; empty for a frame whose name the trace lost.
    pub frames: Vec<Arc<str>>,
    /// Each frame's mapping path, as `trace_processor` joins its components (`/system/lib64/libc.so`).
    pub mappings: Vec<Arc<str>>,
    /// `Profiling.StackUnwindError`, when the writer says the stack is incomplete.
    pub unwind_error: Option<u64>,
}

/// One app frame SurfaceFlinger's FrameTimeline judged: an `ActualSurfaceFrameStart` event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameJank {
    /// Boot-clock nanoseconds.
    pub ts: u64,
    pub pid: Option<u32>,
    /// `FrameTimelineEvent.JankType`'s bit mask: 1 is none, the other bits are reasons.
    pub jank_type: u32,
}

/// What [`read`] found in a trace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    /// In time order.
    pub prints: Vec<Print>,
    /// In time order.
    pub track_events: Vec<TrackEvent>,
    /// In time order.
    pub perf_samples: Vec<PerfSample>,
    /// The app frames FrameTimeline judged, in time order; empty where the image records no
    /// FrameTimeline (the emulator's).
    pub frame_timeline: Vec<FrameJank>,
    /// The boot-clock time of the tracing service's first clock snapshot: when the capture began
    /// (the service snapshots its clocks as it starts; nothing marks the end). `None` for a trace
    /// an app wrote itself.
    pub start: Option<u64>,
    /// The trace says it lost data: an ftrace buffer overran, or a writer's packets were dropped.
    pub lost: bool,
    /// Packets were compressed (`compressed_packets`), which this reader doesn't inflate.
    pub compressed: bool,
}

// TracePacket
const PACKET_FTRACE_EVENTS: u32 = 1;
const PACKET_CLOCK_SNAPSHOT: u32 = 6;
const PACKET_TIMESTAMP: u32 = 8;
const PACKET_SEQUENCE_ID: u32 = 10;
const PACKET_TRACK_EVENT: u32 = 11;
const PACKET_INTERNED_DATA: u32 = 12;
const PACKET_SEQUENCE_FLAGS: u32 = 13;
const PACKET_PREVIOUS_PACKET_DROPPED: u32 = 42;
const PACKET_COMPRESSED: u32 = 50;
const PACKET_TIMESTAMP_CLOCK_ID: u32 = 58;
const PACKET_DEFAULTS: u32 = 59;
const PACKET_TRACK_DESCRIPTOR: u32 = 60;
const PACKET_PERF_SAMPLE: u32 = 66;
const PACKET_FRAME_TIMELINE: u32 = 76;
/// `SEQ_INCREMENTAL_STATE_CLEARED`: the sequence's interned names and incremental clocks start over.
const FLAG_STATE_CLEARED: u64 = 1;
/// Perfetto's builtin boot clock.
const CLOCK_BOOTTIME: u64 = 6;
/// Clock ids from here up belong to one packet sequence.
const FIRST_SEQUENCE_CLOCK: u64 = 64;

/// A sequence-scoped clock, as its last snapshot fixed it against the boot clock.
#[derive(Clone, Copy)]
struct SeqClock {
    /// The clock's own value at the snapshot.
    at: u64,
    /// The boot clock at the snapshot.
    boot: u64,
    /// Timestamps on it are deltas from the previous one.
    incremental: bool,
    /// Nanoseconds per unit.
    unit_ns: u64,
    /// The running value, for an incremental clock.
    now: u64,
}

/// What one writer (a packet sequence) has said so far.
#[derive(Default)]
struct Sequence {
    /// It has written a packet before this one.
    started: bool,
    default_clock: Option<u64>,
    default_track: Option<u64>,
    names: HashMap<u64, Arc<str>>,
    categories: HashMap<u64, Arc<str>>,
    /// The name of an event that has none, shared by all of them.
    empty: Arc<str>,
    clocks: HashMap<u64, SeqClock>,
    profile: ProfileInterned,
}

impl Sequence {
    /// `SEQ_INCREMENTAL_STATE_CLEARED`. New maps: clearing one costs its capacity each time.
    fn clear(&mut self) {
        self.names = HashMap::new();
        self.categories = HashMap::new();
        self.profile = ProfileInterned::default();
        for c in self.clocks.values_mut() {
            c.now = c.at;
        }
    }
}

/// A sequence's interned profile data: `InternedData`'s `function_names = 5`, `frames = 6`,
/// `callstacks = 7`, `mapping_paths = 17` and `mappings = 19`.
#[derive(Default)]
struct ProfileInterned {
    function_names: HashMap<u64, Arc<str>>,
    mapping_paths: HashMap<u64, Arc<str>>,
    /// A mapping's path component ids, resolved when a sample names it: the components may be
    /// interned after the mapping.
    mappings: HashMap<u64, Vec<u64>>,
    /// A frame's function name and mapping ids.
    frames: HashMap<u64, (u64, u64)>,
    /// A callstack's frame ids, root first.
    callstacks: HashMap<u64, Vec<u64>>,
}

/// What the trace's track descriptors say.
#[derive(Default)]
struct Tracks {
    /// The process and thread of a track that names its owner.
    owners: HashMap<u64, (Option<u32>, Option<u32>)>,
    /// The parent of a track that names one.
    parents: HashMap<u64, u64>,
}

/// How many parents a track's process is looked for in: a file may name a loop of them.
const MAX_TRACK_PARENTS: usize = 16;

impl Tracks {
    /// `track`'s process and thread. A track that names neither is its parent's process's, but not
    /// its thread's: what nests there isn't what the thread runs.
    fn owner(&self, track: u64) -> (Option<u32>, Option<u32>) {
        if let Some(&ids) = self.owners.get(&track) {
            return ids;
        }
        let mut at = track;
        for _ in 0..MAX_TRACK_PARENTS {
            let Some(&parent) = self.parents.get(&at) else { break };
            if let Some(&(pid, _)) = self.owners.get(&parent) {
                return (pid, None);
            }
            at = parent;
        }
        (None, None)
    }
}

/// How much [`track_events`] reads. Each is a total: a trace says a name once and uses it in any number of events.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub events: usize,
    /// The bytes of the events' names and first categories, each counted once for every event.
    pub text: usize,
    /// The longest name and category.
    pub name: usize,
    /// The interned names, track descriptors and clocks.
    pub entries: usize,
}

/// The most writers, and clocks of one writer (it has the IDs 64 to 127), that [`track_events`] follows.
const MAX_SEQUENCES: usize = 1 << 16;
const MAX_SEQUENCE_CLOCKS: usize = 64;

/// Why [`track_events`] gave nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It isn't a Perfetto trace.
    NotATrace,
    /// It has more than the limits allow: of what.
    TooLarge(&'static str),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NotATrace => f.write_str("not a Perfetto trace"),
            Refused::TooLarge(what) => write!(f, "too many or too long {what} in the trace"),
        }
    }
}

/// The track events of a trace nobody vouches for, in time order: those of [`read`], without their stacks and
/// with their first category alone. Everything else is skipped, and the limits hold while it reads.
pub fn track_events(bytes: &[u8], limits: &Limits) -> Result<Vec<TrackEvent>, Refused> {
    let over = |is: bool, what| if is { Err(Refused::TooLarge(what)) } else { Ok(()) };
    let mut sequences: HashMap<u64, Sequence> = HashMap::new();
    let mut tracks = Tracks::default();
    let mut events: Vec<TrackEvent> = Vec::new();
    let (mut packets, mut entries, mut text) = (false, 0usize, 0usize);
    for (number, value) in fields(bytes) {
        let (1, Some(packet)) = (number, value.bytes()) else { continue };
        packets = true;
        let head = Head::of(packet);
        let sequence = sequences.entry(head.sequence_id).or_default();
        if head.flags & FLAG_STATE_CLEARED != 0 {
            sequence.clear();
        }
        for (number, value) in fields(packet) {
            let Some(body) = value.bytes() else { continue };
            match number {
                PACKET_DEFAULTS => read_defaults(body, sequence),
                PACKET_INTERNED_DATA => {
                    for (kind, value) in fields(body) {
                        if let (1 | 2, Some(entry)) = (kind, value.bytes()) {
                            entries += 1;
                            over(entries > limits.entries, "names")?;
                            read_interned_name(kind, entry, sequence);
                        }
                    }
                }
                PACKET_CLOCK_SNAPSHOT => read_clock_snapshot(body, sequence, &mut None),
                PACKET_TRACK_DESCRIPTOR => {
                    entries += 1;
                    over(entries > limits.entries, "tracks")?;
                    read_track_descriptor(body, &mut tracks);
                }
                _ => {}
            }
        }
        over(sequence.clocks.len() > MAX_SEQUENCE_CLOCKS, "clocks")?;
        for (number, value) in fields(packet) {
            let (PACKET_TRACK_EVENT, Some(body)) = (number, value.bytes()) else { continue };
            let Some(ts) = head.time(sequence) else { continue };
            over(events.len() >= limits.events, "events")?;
            let (track, mut event) = read_track_event(body, ts, sequence, true);
            let category = event.categories.first().map_or(0, |c| c.len());
            text = text.saturating_add(event.name.len()).saturating_add(category);
            over(event.name.len().max(category) > limits.name || text > limits.text, "names")?;
            event.track = track;
            events.push(event);
        }
        over(sequences.len() > MAX_SEQUENCES, "writers")?;
    }
    if !packets {
        return Err(Refused::NotATrace);
    }
    for event in &mut events {
        (event.pid, event.tid) = tracks.owner(event.track);
    }
    events.sort_by_key(|e| e.ts);
    Ok(events)
}

/// The scalars of a packet, which its other fields need and may come before.
struct Head {
    timestamp: Option<u64>,
    clock: Option<u64>,
    sequence_id: u64,
    flags: u64,
    dropped: bool,
}

impl Head {
    fn of(packet: &[u8]) -> Head {
        let mut head = Head { timestamp: None, clock: None, sequence_id: 0, flags: 0, dropped: false };
        for (number, value) in fields(packet) {
            match (number, value.int()) {
                (PACKET_TIMESTAMP, Some(v)) => head.timestamp = Some(v),
                (PACKET_TIMESTAMP_CLOCK_ID, Some(v)) => head.clock = Some(v),
                (PACKET_SEQUENCE_ID, Some(v)) => head.sequence_id = v,
                (PACKET_SEQUENCE_FLAGS, Some(v)) => head.flags = v,
                (PACKET_PREVIOUS_PACKET_DROPPED, Some(v)) => head.dropped = v != 0,
                _ => {}
            }
        }
        head
    }

    /// The packet's boot-clock time. Asked once for each event: an incremental clock moves on.
    fn time(&self, sequence: &mut Sequence) -> Option<u64> {
        resolve(self.timestamp?, self.clock.or(sequence.default_clock), sequence)
    }
}

/// Reads a Perfetto trace. Fails only when `bytes` isn't one at all; a trace cut short gives what
/// was read up to the cut.
pub fn read(bytes: &[u8]) -> Result<Trace, String> {
    let mut trace = Trace::default();
    let mut sequences: HashMap<u64, Sequence> = HashMap::new();
    let mut tracks = Tracks::default();
    // Track events wait for the whole trace: a track's descriptor may follow its first events.
    let mut pending: Vec<(u64, TrackEvent)> = Vec::new();
    let mut packets = 0usize;
    let mut top = fields(bytes);
    for (number, value) in top.by_ref() {
        let (1, Some(packet)) = (number, value.bytes()) else { continue };
        packets += 1;
        read_packet(packet, &mut trace, &mut sequences, &mut tracks, &mut pending);
    }
    if packets == 0 {
        return Err(if bytes.is_empty() { "the trace is empty".into() } else { "not a Perfetto trace (no packets)".into() });
    }
    for (track, mut event) in pending {
        event.track = track;
        (event.pid, event.tid) = tracks.owner(track);
        trace.track_events.push(event);
    }
    trace.prints.sort_by_key(|p| p.ts);
    trace.track_events.sort_by_key(|e| e.ts);
    trace.perf_samples.sort_by_key(|s| s.ts);
    trace.frame_timeline.sort_by_key(|f| f.ts);
    Ok(trace)
}

fn read_packet(
    packet: &[u8],
    trace: &mut Trace,
    sequences: &mut HashMap<u64, Sequence>,
    tracks: &mut Tracks,
    pending: &mut Vec<(u64, TrackEvent)>,
) {
    // A packet's fields come in any order: the scalars first, then what they qualify.
    let head = Head::of(packet);
    let sequence = sequences.entry(head.sequence_id).or_default();
    // A writer's first packet always says the one before it was dropped: it can't know of any.
    trace.lost |= head.dropped && sequence.started;
    sequence.started = true;
    if head.flags & FLAG_STATE_CLEARED != 0 {
        sequence.clear();
    }
    // Defaults, interned strings and clocks apply to the events of their own packet too.
    for (number, value) in fields(packet) {
        let Some(body) = value.bytes() else { continue };
        match number {
            PACKET_DEFAULTS => read_defaults(body, sequence),
            PACKET_INTERNED_DATA => read_interned(body, sequence),
            PACKET_CLOCK_SNAPSHOT => read_clock_snapshot(body, sequence, &mut trace.start),
            PACKET_TRACK_DESCRIPTOR => read_track_descriptor(body, tracks),
            PACKET_COMPRESSED => trace.compressed = true,
            _ => {}
        }
    }
    for (number, value) in fields(packet) {
        let Some(body) = value.bytes() else { continue };
        match number {
            PACKET_FTRACE_EVENTS => read_ftrace_bundle(body, trace),
            PACKET_TRACK_EVENT => {
                let Some(ts) = head.time(sequence) else { continue };
                pending.push(read_track_event(body, ts, sequence, false));
            }
            PACKET_PERF_SAMPLE => {
                let Some(ts) = head.time(sequence) else { continue };
                trace.perf_samples.push(read_perf_sample(body, ts, sequence));
            }
            PACKET_FRAME_TIMELINE => {
                let Some(ts) = head.time(sequence) else { continue };
                trace.frame_timeline.extend(read_frame_timeline(body, ts));
            }
            _ => {}
        }
    }
}

/// `FrameTimelineEvent { actual_surface_frame_start = 4 { pid = 4; jank_type = 9 } }`: the app's
/// frames. The other events (expected timelines, display frames, ends) say nothing of why.
fn read_frame_timeline(body: &[u8], ts: u64) -> Option<FrameJank> {
    let (_, Value::Bytes(frame)) = fields(body).find(|(n, v)| *n == 4 && v.bytes().is_some())? else { return None };
    let (mut pid, mut jank_type) = (None, 0u32);
    for (n, v) in fields(frame) {
        match (n, v.int()) {
            (4, Some(p)) => pid = u32::try_from(p).ok(),
            (9, Some(j)) => jank_type = u32::try_from(j).unwrap_or(0),
            _ => {}
        }
    }
    Some(FrameJank { ts, pid, jank_type })
}

/// `timestamp` on `clock` as boot-clock nanoseconds. `None` for a sequence clock no snapshot has
/// fixed yet (its events can't be placed).
fn resolve(timestamp: u64, clock: Option<u64>, sequence: &mut Sequence) -> Option<u64> {
    match clock {
        Some(id) if id >= FIRST_SEQUENCE_CLOCK => {
            let c = sequence.clocks.get_mut(&id)?;
            let value = if c.incremental {
                c.now = c.now.wrapping_add(timestamp);
                c.now
            } else {
                timestamp
            };
            Some(c.boot.wrapping_add(value.wrapping_sub(c.at).wrapping_mul(c.unit_ns)))
        }
        // The boot clock, or no clock named: the trace clock, which is the boot clock on Android.
        _ => Some(timestamp),
    }
}

/// `TracePacketDefaults { timestamp_clock_id = 58; track_event_defaults = 11 { track_uuid = 11 } }`.
fn read_defaults(body: &[u8], sequence: &mut Sequence) {
    for (number, value) in fields(body) {
        match (number, value) {
            (58, Value::Int(v)) => sequence.default_clock = Some(v),
            (11, Value::Bytes(defaults)) => {
                for (n, v) in fields(defaults) {
                    if let (11, Some(track)) = (n, v.int()) {
                        sequence.default_track = Some(track);
                    }
                }
            }
            _ => {}
        }
    }
}

/// `InternedData { event_categories = 1; event_names = 2 }`, each `{ iid = 1; name = 2 }`, and
/// the profile's entries ([`ProfileInterned`]).
fn read_interned(body: &[u8], sequence: &mut Sequence) {
    for (number, value) in fields(body) {
        let Some(entry) = value.bytes() else { continue };
        if !matches!(number, 1 | 2) {
            read_profile_interned(number, entry, &mut sequence.profile);
            continue;
        }
        read_interned_name(number, entry, sequence);
    }
}

/// An interned category (`kind` 1) or event name (2).
fn read_interned_name(kind: u32, entry: &[u8], sequence: &mut Sequence) {
    let (mut iid, mut name) = (None, None);
    for (n, v) in fields(entry) {
        match n {
            1 => iid = v.int(),
            2 => name = v.text(),
            _ => {}
        }
    }
    if let (Some(iid), Some(name)) = (iid, name) {
        if kind == 1 { &mut sequence.categories } else { &mut sequence.names }.insert(iid, Arc::from(name));
    }
}

/// The varints of a repeated field, packed (one bytes field) or not (an int).
fn repeated(value: Value<'_>, out: &mut Vec<u64>) {
    match value {
        Value::Int(v) => out.push(v),
        Value::Bytes(packed) => {
            let mut f = fields(packed);
            while f.at < packed.len() {
                let Some(v) = f.varint() else { break };
                out.push(v);
            }
        }
    }
}

/// One profile entry of `InternedData`: `InternedString { iid = 1; str = 2 }` for names and
/// paths, `Mapping { iid = 1; path_string_ids = 7 }`, `Frame { iid = 1; function_name_id = 2;
/// mapping_id = 3 }`, `Callstack { iid = 1; frame_ids = 2 }`.
fn read_profile_interned(number: u32, entry: &[u8], profile: &mut ProfileInterned) {
    let (mut iid, mut a, mut b, mut list, mut text) = (None, 0u64, 0u64, Vec::new(), None);
    for (n, v) in fields(entry) {
        match (number, n) {
            (_, 1) => iid = v.int(),
            (5 | 17, 2) => text = v.text(),
            (6, 2) => a = v.int().unwrap_or(0),
            (6, 3) => b = v.int().unwrap_or(0),
            (7, 2) | (19, 7) => repeated(v, &mut list),
            _ => {}
        }
    }
    let Some(iid) = iid else { return };
    match number {
        5 => drop(profile.function_names.insert(iid, Arc::from(text.unwrap_or_default()))),
        17 => drop(profile.mapping_paths.insert(iid, Arc::from(text.unwrap_or_default()))),
        19 => drop(profile.mappings.insert(iid, list)),
        6 => drop(profile.frames.insert(iid, (a, b))),
        7 => drop(profile.callstacks.insert(iid, list)),
        _ => {}
    }
}

/// `PerfSample { cpu = 1; pid = 2; tid = 3; callstack_iid = 4; cpu_mode = 5; unwind_error = 16 }`.
fn read_perf_sample(body: &[u8], ts: u64, sequence: &Sequence) -> PerfSample {
    let mut sample =
        PerfSample { ts, cpu: 0, pid: 0, tid: 0, mode: CpuMode::Unknown, frames: Vec::new(), mappings: Vec::new(), unwind_error: None };
    let small = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    let mut stack = None;
    for (number, value) in fields(body) {
        let Some(v) = value.int() else { continue };
        match number {
            1 => sample.cpu = small(v),
            2 => sample.pid = small(v),
            3 => sample.tid = small(v),
            5 => {
                sample.mode = match v {
                    0 => CpuMode::Unknown,
                    1 => CpuMode::Kernel,
                    2 => CpuMode::User,
                    other => CpuMode::Other(other),
                }
            }
            16 => sample.unwind_error = Some(v),
            4 => stack = Some(v),
            _ => {}
        }
    }
    // One field: of several, the last counts.
    let profile = &sequence.profile;
    for frame in stack.and_then(|iid| profile.callstacks.get(&iid)).into_iter().flatten() {
        let (name, mapping) = profile.frames.get(frame).copied().unwrap_or_default();
        sample.frames.push(profile.function_names.get(&name).cloned().unwrap_or_else(|| Arc::clone(&sequence.empty)));
        // `trace_processor` joins a mapping's path components each after a `/`.
        let path = profile
            .mappings
            .get(&mapping)
            .map(|ids| ids.iter().map(|id| format!("/{}", profile.mapping_paths.get(id).map_or("", |s| s))).collect::<String>());
        sample.mappings.push(path.map_or_else(|| Arc::clone(&sequence.empty), Arc::from));
    }
    sample
}

/// `ClockSnapshot { clocks = 1 { clock_id = 1; timestamp = 2; is_incremental = 3;
/// unit_multiplier_ns = 4 } }`: the same instant on each clock.
fn read_clock_snapshot(body: &[u8], sequence: &mut Sequence, start: &mut Option<u64>) {
    let clock = |(number, value): (u32, Value<'_>)| {
        let (1, Some(entry)) = (number, value.bytes()) else { return None };
        let (mut id, mut timestamp, mut incremental, mut unit_ns) = (0, 0, false, 1);
        for (n, v) in fields(entry) {
            match (n, v.int()) {
                (1, Some(v)) => id = v,
                (2, Some(v)) => timestamp = v,
                (3, Some(v)) => incremental = v != 0,
                (4, Some(v)) if v != 0 => unit_ns = v,
                _ => {}
            }
        }
        Some((id, timestamp, incremental, unit_ns))
    };
    let clocks = || fields(body).filter_map(clock);
    let Some((_, boot, ..)) = clocks().find(|c| c.0 == CLOCK_BOOTTIME) else { return };
    for (id, at, incremental, unit_ns) in clocks().filter(|c| c.0 >= FIRST_SEQUENCE_CLOCK) {
        sequence.clocks.insert(id, SeqClock { at, boot, incremental, unit_ns, now: at });
    }
    // The service's own snapshots have the builtin clocks alone.
    if clocks().all(|c| c.0 < FIRST_SEQUENCE_CLOCK) {
        *start = Some(start.map_or(boot, |first| first.min(boot)));
    }
}

/// `TrackDescriptor { uuid = 1; process = 3 { pid = 1 }; thread = 4 { pid = 1; tid = 2 }; parent_uuid = 5 }`.
fn read_track_descriptor(body: &[u8], tracks: &mut Tracks) {
    let (mut uuid, mut ids, mut parent) = (0, None, None);
    for (number, value) in fields(body) {
        match (number, value) {
            (1, Value::Int(v)) => uuid = v,
            (3 | 4, Value::Bytes(owner)) => {
                let (mut pid, mut tid) = (None, None);
                for (n, v) in fields(owner) {
                    match (n, v.int().and_then(|v| u32::try_from(v).ok())) {
                        (1, Some(v)) => pid = Some(v),
                        (2, Some(v)) if number == 4 => tid = Some(v),
                        _ => {}
                    }
                }
                ids = Some((pid, tid));
            }
            (5, Value::Int(v)) => parent = Some(v),
            _ => {}
        }
    }
    if let Some(ids) = ids {
        tracks.owners.insert(uuid, ids);
    }
    if let Some(parent) = parent {
        tracks.parents.insert(uuid, parent);
    }
}

/// `TrackEvent { category_iids = 3; type = 9; name_iid = 10; track_uuid = 11; categories = 22;
/// name = 23; callstack = 55 { frames = 1 { function_name = 1; source_file = 2; line_number = 3 } } }`.
/// Returns the event and its track. A `slim` one has no stack and its first category alone.
fn read_track_event(body: &[u8], ts: u64, sequence: &Sequence, slim: bool) -> (u64, TrackEvent) {
    let mut event = TrackEvent {
        ts,
        track: 0,
        pid: None,
        tid: None,
        phase: Phase::Instant,
        name: Arc::clone(&sequence.empty),
        categories: Vec::new(),
        stack: Vec::new(),
    };
    let mut track = sequence.default_track.unwrap_or(0);
    for (number, value) in fields(body) {
        match (number, value) {
            (3 | 22, _) if slim && !event.categories.is_empty() => {}
            (55, _) if slim => {}
            (3, Value::Int(iid)) => event.categories.extend(sequence.categories.get(&iid).map(Arc::clone)),
            (9, Value::Int(kind)) => {
                event.phase = match kind {
                    1 => Phase::Begin,
                    2 => Phase::End,
                    _ => Phase::Instant,
                }
            }
            (10, Value::Int(iid)) => event.name = Arc::clone(sequence.names.get(&iid).unwrap_or(&sequence.empty)),
            (11, Value::Int(uuid)) => track = uuid,
            (22, Value::Bytes(_)) => event.categories.extend(value.text().map(Arc::from)),
            (23, Value::Bytes(_)) => event.name = value.text().map_or_else(|| Arc::clone(&sequence.empty), Arc::from),
            (55, Value::Bytes(stack)) => {
                for (n, v) in fields(stack) {
                    let (1, Some(frame)) = (n, v.bytes()) else { continue };
                    let mut out = StackFrame { function: String::new(), file: None, line: None };
                    for (fnum, fval) in fields(frame) {
                        match fnum {
                            1 => out.function = fval.text().unwrap_or_default(),
                            2 => out.file = fval.text(),
                            3 => out.line = fval.int().and_then(|v| u32::try_from(v).ok()),
                            _ => {}
                        }
                    }
                    event.stack.push(out);
                }
            }
            _ => {}
        }
    }
    (track, event)
}

/// `FtraceEventBundle { event = 2 { timestamp = 1; pid = 2; print = 3 { buf = 2 } }; lost_events = 3 }`.
fn read_ftrace_bundle(body: &[u8], trace: &mut Trace) {
    for (number, value) in fields(body) {
        match (number, value) {
            (2, Value::Bytes(event)) => {
                let (mut ts, mut tid, mut text) = (0, 0, None);
                for (n, v) in fields(event) {
                    match (n, v) {
                        (1, Value::Int(v)) => ts = v,
                        (2, Value::Int(v)) => tid = u32::try_from(v).unwrap_or(0),
                        (3, Value::Bytes(print)) => {
                            for (pn, pv) in fields(print) {
                                if pn == 2 {
                                    text = pv.text();
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(mut text) = text {
                    text.truncate(text.trim_end_matches('\n').len());
                    trace.prints.push(Print { ts, tid, text });
                }
            }
            (3, Value::Int(lost)) if lost != 0 => trace.lost = true,
            _ => {}
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A protobuf writer for tests: builds the packets a reader test needs, field by field.

    pub fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    pub fn int(out: &mut Vec<u8>, field: u32, v: u64) {
        varint(out, u64::from(field) << 3);
        varint(out, v);
    }

    pub fn bytes(out: &mut Vec<u8>, field: u32, body: &[u8]) {
        varint(out, u64::from(field) << 3 | 2);
        varint(out, body.len() as u64);
        out.extend_from_slice(body);
    }

    /// A message from `(field, int)` and `(field, bytes)` parts.
    pub fn message(ints: &[(u32, u64)], subs: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(f, v) in ints {
            int(&mut out, f, v);
        }
        for &(f, b) in subs {
            bytes(&mut out, f, b);
        }
        out
    }

    /// A trace of `packets`.
    pub fn trace(packets: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in packets {
            bytes(&mut out, 1, p);
        }
        out
    }

    /// A packet with one ftrace bundle of print events `(ts, tid, line)`.
    pub fn prints(events: &[(u64, u32, &str)]) -> Vec<u8> {
        let mut bundle = Vec::new();
        for &(ts, tid, line) in events {
            let print = message(&[], &[(2, format!("{line}\n").as_bytes())]);
            bytes(&mut bundle, 2, &message(&[(1, ts), (2, u64::from(tid))], &[(3, &print)]));
        }
        message(&[], &[(1, &bundle)])
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{bytes, int, message, prints, trace};
    use super::*;

    const LIMITS: Limits = Limits { events: 100, text: 1_000, name: 100, entries: 100 };

    /// A packet at `ts` with this event.
    fn event_at(ts: u64, event: &[u8]) -> Vec<u8> {
        message(&[(PACKET_TIMESTAMP, ts), (PACKET_SEQUENCE_ID, 1)], &[(PACKET_TRACK_EVENT, event)])
    }

    #[test]
    fn the_reader_of_track_events_gives_those_of_the_whole_trace() {
        let name = |kind, iid, name: &str| (kind, message(&[(1, iid)], &[(2, name.as_bytes())]));
        let interned: Vec<_> = [name(1, 4, "view"), name(2, 7, "draw")].into();
        let interned = message(&[], &interned.iter().map(|(k, b)| (*k, b.as_slice())).collect::<Vec<_>>());
        let owner = message(&[(1, 9)], &[(4, &message(&[(1, 30), (2, 31)], &[]))]);
        // A clock of the writer's own, 1000 ns a unit, from 5 units at 1_000_000 on the boot clock.
        let clock = |id, at, more: &[(u32, u64)]| message(&[&[(1, id), (2, at)], more].concat(), &[]);
        let clocks = message(&[], &[(1, &clock(6, 1_000_000, &[])), (1, &clock(64, 5, &[(3, 1), (4, 1_000)]))]);
        let bytes = trace(&[
            message(
                &[(PACKET_SEQUENCE_ID, 1), (PACKET_SEQUENCE_FLAGS, 1)],
                &[(PACKET_INTERNED_DATA, &interned), (PACKET_CLOCK_SNAPSHOT, &clocks)],
            ),
            event_at(50, &message(&[(9, 1), (10, 7), (3, 4), (11, 9)], &[])),
            event_at(40, &message(&[(9, 3), (11, 9)], &[(23, b"now")])),
            message(
                &[(PACKET_TIMESTAMP, 2), (PACKET_TIMESTAMP_CLOCK_ID, 64), (PACKET_SEQUENCE_ID, 1)],
                &[(PACKET_TRACK_EVENT, &message(&[(9, 2), (11, 9)], &[]))],
            ),
            message(&[(PACKET_SEQUENCE_ID, 1)], &[(PACKET_TRACK_DESCRIPTOR, &owner)]),
        ]);
        let events = track_events(&bytes, &LIMITS).expect("events");
        assert_eq!(events, read(&bytes).expect("trace").track_events);
        assert_eq!(
            events.iter().map(|e| (e.ts, &*e.name, e.tid)).collect::<Vec<_>>(),
            [(40, "now", Some(31)), (50, "draw", Some(31)), (1_002_000, "", Some(31))]
        );
        // What the timeline doesn't show is left out: the stack, and any category but the first.
        let more = event_at(1, &message(&[], &[(22, b"a"), (22, b"b"), (55, &message(&[], &[(1, b"")]))]));
        let slim = &track_events(&trace(&[more]), &LIMITS).expect("events")[0];
        assert_eq!((slim.categories.len(), slim.stack.len()), (1, 0));
        assert_eq!(track_events(b"", &LIMITS), Err(Refused::NotATrace));
    }

    #[test]
    fn the_limits_on_track_events_hold_while_it_reads() {
        let refused = |packets: &[Vec<u8>], limits| track_events(&trace(packets), limits).err();
        let empty = event_at(1, &[]);
        assert_eq!(refused(&vec![empty.clone(); 100], &LIMITS), None);
        assert_eq!(refused(&vec![empty; 101], &LIMITS), Some(Refused::TooLarge("events")));
        // Several events in one packet count too.
        let many = [message(&[(PACKET_TIMESTAMP, 1)], &[]), [0x5a, 0].repeat(101)].concat();
        assert_eq!(refused(&[many], &LIMITS), Some(Refused::TooLarge("events")));
        let interned = |name: &str| {
            let entry = message(&[(1, 7)], &[(2, name.as_bytes())]);
            message(&[(PACKET_SEQUENCE_ID, 1)], &[(PACKET_INTERNED_DATA, &message(&[], &[(2, &entry)]))])
        };
        let named = event_at(1, &message(&[(10, 7)], &[]));
        let uses = |n, name: &str| [vec![interned(name)], vec![named.clone(); n]].concat();
        assert_eq!(refused(&uses(10, &"x".repeat(100)), &LIMITS), None);
        assert_eq!(refused(&uses(11, &"x".repeat(100)), &LIMITS), Some(Refused::TooLarge("names")));
        assert_eq!(refused(&uses(1, &"x".repeat(101)), &LIMITS), Some(Refused::TooLarge("names")));
        assert_eq!(refused(&vec![interned(""); 101], &LIMITS), Some(Refused::TooLarge("names")));
        let track = message(&[], &[(PACKET_TRACK_DESCRIPTOR, &message(&[(1, 9)], &[]))]);
        assert_eq!(refused(&vec![track; 101], &LIMITS), Some(Refused::TooLarge("tracks")));
        let clocks: Vec<_> = (0..66).map(|i| message(&[(1, if i == 0 { 6 } else { 63 + i })], &[])).collect();
        let clocks = message(&[], &clocks.iter().map(|c| (1, c.as_slice())).collect::<Vec<_>>());
        assert_eq!(refused(&[message(&[], &[(PACKET_CLOCK_SNAPSHOT, &clocks)])], &LIMITS), Some(Refused::TooLarge("clocks")));
    }

    /// A stack is one field. A sample that names a long one again and again had it that many times.
    #[test]
    fn a_sample_has_its_last_stack_once() {
        let ids: Vec<u8> = [1].repeat(50_000);
        let stacks = [message(&[(1, 1)], &[(2, &ids)]), message(&[(1, 2)], &[(2, &ids[..3])])];
        let interned = message(&[], &[(7, &stacks[0]), (7, &stacks[1])]);
        let sample = |last| message(&[], &[(PACKET_PERF_SAMPLE, &[[0x20, 1].repeat(50_000), vec![0x20, last]].concat())]);
        let packet = |body: Vec<u8>| [message(&[(PACKET_TIMESTAMP, 1)], &[]), body].concat();
        let t = read(&trace(&[message(&[], &[(PACKET_INTERNED_DATA, &interned)]), packet(sample(1)), packet(sample(2))])).expect("trace");
        assert_eq!(t.perf_samples.iter().map(|s| (s.frames.len(), s.mappings.len())).collect::<Vec<_>>(), [(50_000, 50_000), (3, 3)]);
    }

    #[test]
    fn print_events_come_out_in_time_order_without_their_newline() {
        let t =
            read(&trace(&[prints(&[(30, 7, "E|7"), (10, 7, "B|7|Compose:recompose")]), prints(&[(20, 8, "C|7|heap|12")])])).expect("trace");
        let lines: Vec<(u64, u32, &str)> = t.prints.iter().map(|p| (p.ts, p.tid, p.text.as_str())).collect();
        assert_eq!(lines, [(10, 7, "B|7|Compose:recompose"), (20, 8, "C|7|heap|12"), (30, 7, "E|7")]);
        assert!(!t.lost && !t.compressed && t.start.is_none() && t.track_events.is_empty());
    }

    #[test]
    fn unknown_fields_of_every_wire_type_are_skipped() {
        let mut packet = prints(&[(5, 1, "B|1|x")]);
        bytes(&mut packet, 901, b"whatever");
        super::testing::varint(&mut packet, 902 << 3 | 1);
        packet.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        super::testing::varint(&mut packet, 903 << 3 | 5);
        packet.extend_from_slice(&[1, 2, 3, 4]);
        int(&mut packet, 900, 77);
        let t = read(&trace(&[packet])).expect("trace");
        assert_eq!(t.prints.len(), 1);
    }

    #[test]
    fn lost_events_compression_and_dropped_packets_are_reported() {
        let mut bundle = Vec::new();
        int(&mut bundle, 3, 1);
        assert!(read(&trace(&[message(&[], &[(1, &bundle)])])).expect("trace").lost);
        // A writer's first packet says the one before it was dropped whatever happened; a later one means it.
        let packet = |sequence: u64, dropped: u64| message(&[(10, sequence), (42, dropped)], &[]);
        assert!(!read(&trace(&[packet(5, 1)])).expect("trace").lost);
        assert!(read(&trace(&[packet(5, 1), packet(5, 1)])).expect("trace").lost);
        assert!(!read(&trace(&[packet(5, 1), packet(6, 1), packet(5, 0)])).expect("trace").lost);
        assert!(read(&trace(&[message(&[], &[(50, b"zz")])])).expect("trace").compressed);
    }

    #[test]
    fn what_is_not_a_trace_is_refused_and_a_cut_trace_gives_what_it_had() {
        assert_eq!(read(b"").expect_err("empty"), "the trace is empty");
        assert!(read(b"hello, world").expect_err("text").contains("not a Perfetto trace"));
        let mut cut = trace(&[prints(&[(1, 1, "B|1|a")]), prints(&[(2, 1, "E|1")])]);
        cut.truncate(cut.len() - 3);
        assert_eq!(read(&cut).expect("cut").prints.len(), 1);
    }

    /// A clock snapshot packet: `(clock id, timestamp, incremental, unit ns)`.
    fn snapshot(sequence: u64, clocks: &[(u64, u64, bool, u64)]) -> Vec<u8> {
        let mut body = Vec::new();
        for &(id, ts, incremental, unit) in clocks {
            bytes(&mut body, 1, &message(&[(1, id), (2, ts), (3, u64::from(incremental)), (4, unit)], &[]));
        }
        message(&[(10, sequence)], &[(6, &body)])
    }

    fn event(sequence: u64, ts: u64, ints: &[(u32, u64)], subs: &[(u32, &[u8])]) -> Vec<u8> {
        message(&[(8, ts), (10, sequence)], &[(11, &message(ints, subs))])
    }

    #[test]
    fn perf_samples_resolve_their_interned_callstacks_packed_or_not() {
        let name = |iid: u64, s: &str| message(&[(1, iid)], &[(2, s.as_bytes())]);
        let mut interned = Vec::new();
        bytes(&mut interned, 5, &name(1, "root"));
        bytes(&mut interned, 5, &name(2, "leaf"));
        bytes(&mut interned, 17, &name(1, "system"));
        bytes(&mut interned, 17, &name(2, "libc.so"));
        bytes(&mut interned, 19, &message(&[(1, 1), (7, 1), (7, 2)], &[]));
        bytes(&mut interned, 6, &message(&[(1, 1), (2, 1), (3, 1)], &[]));
        bytes(&mut interned, 6, &message(&[(1, 2), (2, 2), (3, 1)], &[]));
        // Packed frame ids.
        bytes(&mut interned, 7, &message(&[(1, 1)], &[(2, &[1, 2])]));
        let sample = message(&[(1, 3), (2, 10), (3, 11), (4, 1), (5, 2), (16, 6)], &[]);
        let first = message(&[(8, 50), (10, 1), (13, 3)], &[(12, &interned), (66, &sample)]);
        let later = message(&[(8, 40), (10, 1), (13, 2)], &[(66, &sample)]);
        // After a reset the sequence's ids name nothing until it interns them again.
        let reset = message(&[(8, 60), (10, 1), (13, 1)], &[(66, &sample)]);
        let t = read(&trace(&[first, later, reset])).expect("trace");
        let s = &t.perf_samples;
        assert_eq!(s.iter().map(|s| s.ts).collect::<Vec<_>>(), [40, 50, 60]);
        assert_eq!((s[0].cpu, s[0].pid, s[0].tid, s[0].mode, s[0].unwind_error), (3, 10, 11, CpuMode::User, Some(6)));
        assert_eq!(s[1].frames.iter().map(|f| f.to_string()).collect::<Vec<_>>(), ["root", "leaf"]);
        assert_eq!(&*s[1].mappings[1], "/system/libc.so");
        assert!(s[2].frames.is_empty());
    }

    #[test]
    fn a_mapping_interned_before_its_path_components_still_names_them() {
        let name = |iid: u64, s: &str| message(&[(1, iid)], &[(2, s.as_bytes())]);
        let mut interned = Vec::new();
        bytes(&mut interned, 19, &message(&[(1, 1), (7, 1), (7, 2)], &[]));
        bytes(&mut interned, 17, &name(1, "system"));
        bytes(&mut interned, 17, &name(2, "libc.so"));
        bytes(&mut interned, 5, &name(1, "f"));
        bytes(&mut interned, 6, &message(&[(1, 1), (2, 1), (3, 1)], &[]));
        bytes(&mut interned, 7, &message(&[(1, 1), (2, 1)], &[]));
        let sample = message(&[(4, 1)], &[]);
        let t = read(&trace(&[message(&[(8, 5), (10, 1), (13, 3)], &[(12, &interned), (66, &sample)])])).expect("trace");
        assert_eq!(&*t.perf_samples[0].mappings[0], "/system/libc.so");
    }

    #[test]
    fn the_services_first_snapshot_is_the_captures_start() {
        let t = read(&trace(&[snapshot(1, &[(6, 505, false, 1), (1, 9, false, 1)]), snapshot(1, &[(6, 500, false, 1)])])).expect("trace");
        assert_eq!(t.start, Some(500));
    }

    #[test]
    fn track_events_take_their_thread_from_the_tracks_descriptor_wherever_it_is() {
        let thread = message(&[(1, 40), (2, 41)], &[]);
        let descriptor = message(&[(10, 3)], &[(60, &message(&[(1, 77)], &[(4, &thread)]))]);
        let t = read(&trace(&[
            event(3, 100, &[(9, 1), (11, 77)], &[(22, b"androidx.compose"), (23, b"app.Screen (Main.kt:5)")]),
            event(3, 180, &[(9, 2), (11, 77)], &[]),
            descriptor,
        ]))
        .expect("trace");
        assert_eq!(t.track_events.len(), 2);
        let begin = &t.track_events[0];
        assert_eq!((begin.ts, begin.track, begin.pid, begin.tid, begin.phase), (100, 77, Some(40), Some(41), Phase::Begin));
        assert_eq!((&*begin.name, &*begin.categories), ("app.Screen (Main.kt:5)", &[Arc::from("androidx.compose")][..]));
        assert_eq!((t.track_events[1].phase, &*t.track_events[1].name), (Phase::End, ""));
    }

    #[test]
    fn a_track_with_no_owner_belongs_to_its_parents_process_and_no_thread() {
        let describe = |fields: &[(u32, u64)], owner: &[(u32, &[u8])]| message(&[(10, 3)], &[(60, &message(fields, owner))]);
        let process = message(&[(1, 40)], &[]);
        let thread = message(&[(1, 40), (2, 41)], &[]);
        let begin = |track| event(3, 100, &[(9, 1), (11, track)], &[(23, b"s")]);
        let t = read(&trace(&[
            describe(&[(1, 1)], &[(3, &process)]),
            describe(&[(1, 2)], &[(4, &thread)]),
            describe(&[(1, 10), (5, 1)], &[]),
            describe(&[(1, 11), (5, 10)], &[]),
            describe(&[(1, 12), (5, 2)], &[]),
            // Parents that name each other, and one the trace never describes.
            describe(&[(1, 20), (5, 21)], &[]),
            describe(&[(1, 21), (5, 20)], &[]),
            describe(&[(1, 22), (5, 99)], &[]),
            begin(1),
            begin(10),
            begin(11),
            begin(12),
            begin(20),
            begin(22),
        ]))
        .expect("trace");
        let owners: Vec<_> = t.track_events.iter().map(|e| (e.track, e.pid, e.tid)).collect();
        let pid = Some(40);
        assert_eq!(owners, [(1, pid, None), (10, pid, None), (11, pid, None), (12, pid, None), (20, None, None), (22, None, None)]);
    }

    #[test]
    fn interned_names_default_tracks_and_incremental_clocks_resolve_per_sequence() {
        let name = message(&[(1, 5)], &[(2, b"app.Row (List.kt:9)")]);
        let category = message(&[(1, 2)], &[(2, b"rendering")]);
        let interned = message(&[], &[(2, &name), (1, &category)]);
        let defaults = message(&[(58, 64)], &[(11, &message(&[(11, 9)], &[]))]);
        let process = message(&[(1, 12)], &[]);
        let packets = [
            // Clock 64 counts microseconds from 1000 at boot time 5_000_000, as deltas.
            snapshot(4, &[(6, 5_000_000, false, 1), (64, 1000, true, 1000)]),
            message(&[(10, 4), (13, 1)], &[(59, &defaults), (60, &message(&[(1, 9)], &[(3, &process)]))]),
            message(&[(8, 10), (10, 4)], &[(12, &interned), (11, &message(&[(9, 1), (10, 5), (3, 2)], &[]))]),
            event(4, 5, &[(9, 2)], &[]),
            // Another sequence knows nothing of sequence 4's names or clock.
            event(6, 7_000_000, &[(9, 3), (10, 5)], &[]),
        ];
        let t = read(&trace(&packets)).expect("trace");
        let got: Vec<(u64, Phase, &str, Option<u32>)> = t.track_events.iter().map(|e| (e.ts, e.phase, &*e.name, e.pid)).collect();
        assert_eq!(
            got,
            [
                (5_010_000, Phase::Begin, "app.Row (List.kt:9)", Some(12)),
                (5_015_000, Phase::End, "", Some(12)),
                (7_000_000, Phase::Instant, "", None)
            ]
        );
        assert_eq!(t.track_events[0].categories, [Arc::from("rendering")]);
        // The sequence's snapshot isn't the service's: it says nothing of when the capture began.
        assert_eq!(t.start, None);
    }

    #[test]
    fn events_that_name_one_interned_string_share_it() {
        let name = message(&[(1, 5)], &[(2, b"app.Row (List.kt:9)")]);
        let category = message(&[(1, 2)], &[(2, b"rendering")]);
        let interned = message(&[], &[(2, &name), (1, &category)]);
        let named = |ts| message(&[(8, ts), (10, 4)], &[(11, &message(&[(9, 3), (10, 5), (3, 2)], &[]))]);
        let packets = [message(&[(8, 1), (10, 4), (13, 1)], &[(12, &interned)]), named(10), named(20), named(30)];
        let t = read(&trace(&packets)).expect("trace");
        assert_eq!(t.track_events.len(), 3);
        let first = &t.track_events[0];
        assert_eq!((&*first.name, &*first.categories[0]), ("app.Row (List.kt:9)", "rendering"));
        for e in &t.track_events[1..] {
            assert!(Arc::ptr_eq(&e.name, &first.name) && Arc::ptr_eq(&e.categories[0], &first.categories[0]), "copied into {e:?}");
        }
    }

    #[test]
    fn an_event_on_a_sequence_clock_nothing_fixed_is_left_out() {
        let t = read(&trace(&[message(&[(8, 10), (10, 4), (58, 64)], &[(11, &message(&[(9, 1)], &[(23, b"x")]))])])).expect("trace");
        assert!(t.track_events.is_empty());
    }

    #[test]
    fn a_call_stack_keeps_its_frames_in_order() {
        let frame = |function: &str, file: Option<&str>, line: u64| {
            let mut out = message(&[], &[(1, function.as_bytes())]);
            if let Some(file) = file {
                bytes(&mut out, 2, file.as_bytes());
            }
            int(&mut out, 3, line);
            out
        };
        let stack = message(
            &[],
            &[(1, &frame("androidx.compose.runtime.Recomposer.x", Some("Recomposer.kt"), 1472)), (1, &frame("app.MainKt.Screen", None, 0))],
        );
        let t =
            read(&trace(&[event(1, 9, &[(9, 3)], &[(23, b"State write of MutableIntState(value=2)@7"), (55, &stack)])])).expect("trace");
        let frames: Vec<(&str, Option<&str>, Option<u32>)> =
            t.track_events[0].stack.iter().map(|f| (f.function.as_str(), f.file.as_deref(), f.line)).collect();
        assert_eq!(
            frames,
            [("androidx.compose.runtime.Recomposer.x", Some("Recomposer.kt"), Some(1472)), ("app.MainKt.Screen", None, Some(0))]
        );
    }
}
