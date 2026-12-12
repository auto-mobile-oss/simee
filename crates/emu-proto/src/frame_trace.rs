//! The frame trace: when each stage of the Android rendering pipeline saw each frame, in
//! nanoseconds of the host's monotonic clock, so a stage can be optimized with evidence instead
//! of from the two ends (a frame reaching `display.sock`, the desktop HUD's fps).
//!
//! Off by default. [`enable`] (or [`enable_from_env`], `SIMEE_FRAME_TRACE=<prefix>`) turns it on
//! for the process; until then [`mark`] is one acquire load and a branch. On, a mark is the
//! clock read and three atomic stores into a fixed ring of [`CAPACITY`] frames (no allocation,
//! lock or syscall besides the clock), so the pipeline's timing isn't what's measured.
//!
//! Each process traces the stages it sees and keys them by the frame's number (the
//! `FrameHeader::frame` the emulator counts and the stream carries), so no wire change is
//! needed: `emu` records [`Stage::Post`] to [`Stage::Sent`], the desktop [`Stage::Recv`] to
//! [`Stage::Presented`], and [`analyze`] joins their files by frame number. The clock is injected
//! (`sim_hostclock::mono_ns`, comparable across processes on macOS and Linux) so this crate
//! stays free of FFI.
//!
//! A trace file is JSON lines: a header (`{"simee_frame_trace":1,"process":..,"pid":..}`), then
//! one object per frame with its number and each stage it reached, by [`Stage::name`].
//! [`analyze`] reads them back (`cargo run -p simee-core --example frame_trace -- <files>`).

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering, fence};

/// Frames the ring keeps (about 68 s at 60 fps). A power of two.
pub const CAPACITY: usize = 4096;
/// A frame later than this since its post missed a 60 Hz vsync.
pub const DEADLINE_NS: u64 = 16_666_667;
/// The file format's version.
pub const VERSION: u64 = 1;

/// The stages, in the order a frame passes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Stage {
    /// The guest's post was noticed (`FrameStore`'s stamp).
    Post,
    /// The display server's stream thread woke for the frame.
    Woken,
    /// Its pacing wait (GCRA) is over: the frame is being taken.
    Paced,
    /// A readback of the frame began.
    ReadStart,
    /// It ended.
    ReadEnd,
    /// The frame is in the ring slot (or the socket buffer), ready to announce.
    RingWrite,
    /// The announcement has been written to the client's socket.
    Sent,
    /// The client decoded the announcement.
    Recv,
    /// The client has the frame's pixels (copied out of the ring).
    Ready,
    /// The pixels were handed to the toolkit.
    Handed,
    /// The window's view was built with the frame (a view build, not a draw: a frame can be
    /// drawn without a build, and a build can draw nothing).
    Shown,
    /// A window frame that drew it reached the display (the toolkit's presented report, Metal's
    /// presented handler on macOS): the frame was on screen. Stamped once, at the first
    /// presentation; see [`Presenter`].
    Presented,
}

/// Number of stages.
pub const STAGES: usize = 12;

const ALL: [Stage; STAGES] = [
    Stage::Post,
    Stage::Woken,
    Stage::Paced,
    Stage::ReadStart,
    Stage::ReadEnd,
    Stage::RingWrite,
    Stage::Sent,
    Stage::Recv,
    Stage::Ready,
    Stage::Handed,
    Stage::Shown,
    Stage::Presented,
];

impl Stage {
    /// The name in trace files and reports.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Post => "post",
            Stage::Woken => "woken",
            Stage::Paced => "paced",
            Stage::ReadStart => "read_start",
            Stage::ReadEnd => "read_end",
            Stage::RingWrite => "ring_write",
            Stage::Sent => "sent",
            Stage::Recv => "recv",
            Stage::Ready => "ready",
            Stage::Handed => "handed",
            Stage::Shown => "shown",
            Stage::Presented => "presented",
        }
    }

    pub fn from_name(name: &str) -> Option<Stage> {
        ALL.into_iter().find(|s| s.name() == name)
    }
}

struct Slot {
    /// The key (lane and frame number, see [`key`]) the stage times belong to; 0 for none.
    frame: AtomicU64,
    at: [AtomicU64; STAGES],
}

/// One frame's stage times, 0 for a stage not reached (or not seen by this process).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// Who stamped it: 0 for the process's shared stages, else one stream or client of several
    /// that stamp the same frame numbers (see [`FrameTrace::mark_lane`]).
    pub lane: u16,
    pub frame: u64,
    pub at: [u64; STAGES],
}

/// Rings a trace keeps: the shared lane's and seven streams' or clients'.
const REGIONS: usize = 8;

const LANE_SHIFT: u32 = 48;

/// A slot's key: the lane above the frame number (frames never reach 2^48).
fn key(lane: u16, frame: u64) -> u64 {
    (u64::from(lane) << LANE_SHIFT) | (frame & ((1 << LANE_SHIFT) - 1))
}

/// A ring of the last [`CAPACITY`] frames' stage times.
pub struct FrameTrace {
    clock: fn() -> u64,
    slots: Box<[Slot]>,
    /// Which device each client lane connected to (see [`FrameTrace::name_lane`]).
    names: std::sync::Mutex<BTreeMap<u16, String>>,
}

impl FrameTrace {
    pub fn new(clock: fn() -> u64) -> FrameTrace {
        let slots =
            (0..CAPACITY * REGIONS).map(|_| Slot { frame: AtomicU64::new(0), at: std::array::from_fn(|_| AtomicU64::new(0)) }).collect();
        FrameTrace { clock, slots, names: std::sync::Mutex::new(BTreeMap::new()) }
    }

    /// Stamps `stage` of `frame` with the clock now. Frame 0 is no frame.
    #[inline]
    pub fn mark(&self, frame: u64, stage: Stage) {
        self.mark_at(frame, stage, (self.clock)());
    }

    /// [`FrameTrace::mark`] with a time the caller already read.
    #[inline]
    pub fn mark_at(&self, frame: u64, stage: Stage, ns: u64) {
        self.mark_lane_at(0, frame, stage, ns);
    }

    /// [`FrameTrace::mark`] for one of several streams (or clients) that stamp the same frame
    /// numbers: each lane keeps its own times, so the last to stamp doesn't overwrite the rest.
    /// Lane 0 is the shared one.
    #[inline]
    pub fn mark_lane(&self, lane: u16, frame: u64, stage: Stage) {
        self.mark_lane_at(lane, frame, stage, (self.clock)());
    }

    /// [`FrameTrace::mark_lane`] with a time the caller already read.
    #[inline]
    pub fn mark_lane_at(&self, lane: u16, frame: u64, stage: Stage, ns: u64) {
        if frame == 0 {
            return;
        }
        let frame = key(lane, frame);
        // Each lane has its ring (lane 0 its own, lanes past [`REGIONS`] share), so a lane's
        // frames never evict another's.
        let region = if lane == 0 { 0 } else { 1 + (usize::from(lane) - 1) % (REGIONS - 1) };
        let slot = &self.slots[region * CAPACITY + (frame as usize & (CAPACITY - 1))];
        if slot.frame.load(Ordering::Relaxed) != frame {
            // A new frame takes the slot of the one CAPACITY before it. Cleared before the new
            // number lands, so a reader that sees the number sees no older times.
            slot.frame.store(0, Ordering::Relaxed);
            fence(Ordering::Release);
            for a in &slot.at {
                a.store(0, Ordering::Relaxed);
            }
            slot.frame.store(frame, Ordering::Release);
        }
        slot.at[stage as usize].store(ns, Ordering::Relaxed);
    }

    /// The frames held, oldest first. A slot being rewritten as it is read is left out.
    pub fn snapshot(&self) -> Vec<Record> {
        let mut out: Vec<Record> = self
            .slots
            .iter()
            .filter_map(|s| {
                let frame = s.frame.load(Ordering::Acquire);
                if frame == 0 {
                    return None;
                }
                let at = std::array::from_fn(|i| s.at[i].load(Ordering::Relaxed));
                fence(Ordering::Acquire);
                (s.frame.load(Ordering::Relaxed) == frame).then_some(Record {
                    lane: (frame >> LANE_SHIFT) as u16,
                    frame: frame & ((1 << LANE_SHIFT) - 1),
                    at,
                })
            })
            .collect();
        out.sort_by_key(|r| (r.frame, r.lane));
        out
    }

    /// Records which device `lane` is (an AVD name or a serial), written to the file as a
    /// `lane_name` line. A lane named again takes the new label.
    pub fn name_lane(&self, lane: u16, label: &str) {
        if lane != 0 {
            self.names.lock().unwrap_or_else(|e| e.into_inner()).insert(lane, label.to_owned());
        }
    }

    /// The trace file's text for the frames held, and the lane names given.
    pub fn to_jsonl(&self, process: &str, pid: u32) -> String {
        let names = self.names.lock().unwrap_or_else(|e| e.into_inner()).clone();
        to_jsonl_named(process, pid, &self.snapshot(), &names)
    }
}

/// A trace file's text: the header, then a line per record that reached any stage.
pub fn to_jsonl(process: &str, pid: u32, records: &[Record]) -> String {
    to_jsonl_named(process, pid, records, &BTreeMap::new())
}

/// [`to_jsonl`] with a `{"lane_name":N,"device":"..."}` line per named lane after the header.
pub fn to_jsonl_named(process: &str, pid: u32, records: &[Record], names: &BTreeMap<u16, String>) -> String {
    use std::fmt::Write;
    let mut out = format!("{{\"simee_frame_trace\":{VERSION},\"process\":{},\"pid\":{pid}}}\n", serde_json::Value::from(process));
    for (lane, label) in names {
        let _ = writeln!(out, "{{\"lane_name\":{lane},\"device\":{}}}", serde_json::Value::from(label.as_str()));
    }
    for r in records {
        let _ = write!(out, "{{\"frame\":{}", r.frame);
        if r.lane != 0 {
            let _ = write!(out, ",\"lane\":{}", r.lane);
        }
        for (s, &ns) in ALL.iter().zip(&r.at) {
            if ns != 0 {
                let _ = write!(out, ",\"{}\":{ns}", s.name());
            }
        }
        out.push_str("}\n");
    }
    out
}

static TRACE: OnceLock<FrameTrace> = OnceLock::new();

/// Turns the process's trace on, reading `clock` for each mark. A second call changes nothing.
pub fn enable(clock: fn() -> u64) -> &'static FrameTrace {
    TRACE.get_or_init(|| FrameTrace::new(clock))
}

/// The process's trace, when on.
pub fn get() -> Option<&'static FrameTrace> {
    TRACE.get()
}

/// Whether the process's trace is on.
pub fn enabled() -> bool {
    TRACE.get().is_some()
}

/// [`mark`] on `lane` (see [`FrameTrace::mark_lane`]).
#[inline]
pub fn mark_lane(lane: u16, frame: u64, stage: Stage) {
    if let Some(t) = TRACE.get() {
        t.mark_lane(lane, frame, stage);
    }
}

/// Names `lane` (see [`client_lane`]) for the process's trace: the device it connected to, as an
/// AVD name or a serial. Nothing when the trace is off.
pub fn name_lane(lane: u16, label: &str) {
    if let Some(t) = TRACE.get() {
        t.name_lane(lane, label);
    }
}

/// Stamps `stage` of `frame` in the process's trace: one load and a branch when it is off.
#[inline]
pub fn mark(frame: u64, stage: Stage) {
    if let Some(t) = TRACE.get() {
        t.mark(frame, stage);
    }
}

/// Hands out lanes (see [`FrameTrace::mark_lane`]) to the clients of one process, 1 up: two
/// devices' display clients in one desktop each stamp their own frames' stages, since their frame
/// numbers overlap (each emulator counts from 1).
///
/// Past the seventh lane the numbers keep counting and the rings are shared: lane 8 stamps into
/// lane 1's ring, under its own key. Clients that share a ring evict each other's frames, and two
/// threads racing on one slot can rarely put a stage down to the other's lane, so a trace with
/// more than seven lanes in a process (lanes are never reused) keeps fewer, less certain frames. After `u16::MAX`
/// lanes the count starts again at 1 (never 0, the shared lane).
#[derive(Debug)]
pub struct Lanes(AtomicU16);

impl Lanes {
    pub const fn new() -> Lanes {
        Lanes(AtomicU16::new(1))
    }

    /// The next lane, never 0.
    pub fn next(&self) -> u16 {
        loop {
            let lane = self.0.fetch_add(1, Ordering::Relaxed);
            if lane != 0 {
                return lane;
            }
        }
    }
}

impl Default for Lanes {
    fn default() -> Lanes {
        Lanes::new()
    }
}

static CLIENT_LANES: Lanes = Lanes::new();

/// A lane for one display client of this process (see [`Lanes`]): a client that stamps
/// [`Stage::Recv`] to [`Stage::Presented`] takes one, once, and stamps them with [`mark_lane`].
pub fn client_lane() -> u16 {
    CLIENT_LANES.next()
}

/// Window frames a [`Presenter`] holds between their draw and their presentation report: as many
/// as the toolkit keeps waiting for a report (64), so a late report never finds its frame evicted.
pub const PENDING: usize = 64;

/// Says which device frame each window frame put on the display, for [`Stage::Presented`].
///
/// The toolkit reports each of a window's frames on its UI thread: [`Presenter::encoded`] with the
/// frame's sequence number once it was drawn and submitted, [`Presenter::drew`] with the device
/// frame the window held as it drew, and, a refresh or two later and in submission order,
/// [`Presenter::presented`] with whether the frame reached the display or the system discarded
/// it. A device frame several window frames drew (the window redrew for something else) is
/// presented once, at the first of them that reached the display; one that only discarded window
/// frames drew, or that a newer device frame replaced before any draw, never is: the window never
/// showed it. Pure: the desktop feeds it from Rune's frame hooks and stamps what it returns.
#[derive(Debug, Default)]
pub struct Presenter {
    /// The last window frame encoded, until a draw claims it.
    encoded: Option<u64>,
    /// `(window frame, lane, device frame)` drawn and not yet reported, oldest first.
    pending: VecDeque<(u64, u16, u64)>,
    /// The newest device frame presented on each lane.
    last: BTreeMap<u16, u64>,
    presented: u64,
}

impl Presenter {
    /// Window frame `seq` was drawn and submitted.
    pub fn encoded(&mut self, seq: u64) {
        self.encoded = Some(seq);
    }

    /// The window frame last [`encoded`](Presenter::encoded) drew device frame `frame` of `lane`
    /// (0: none yet). A draw with no encoded frame before it is ignored.
    pub fn drew(&mut self, lane: u16, frame: u64) {
        let Some(seq) = self.encoded.take() else { return };
        if frame == 0 {
            return;
        }
        if self.pending.len() == PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, lane, frame));
    }

    /// Window frame `seq` reached the display (`on_screen`) or was discarded. Returns the device
    /// frame to stamp [`Stage::Presented`]: one this window frame drew that no earlier
    /// presentation showed. Frames drawn before `seq` and never reported are let go.
    pub fn presented(&mut self, seq: u64, on_screen: bool) -> Option<(u16, u64)> {
        while self.pending.front().is_some_and(|&(s, ..)| s < seq) {
            self.pending.pop_front();
        }
        let &(s, lane, frame) = self.pending.front()?;
        if s != seq {
            return None;
        }
        self.pending.pop_front();
        if !on_screen || self.last.get(&lane).is_some_and(|&last| last >= frame) {
            return None;
        }
        self.last.insert(lane, frame);
        self.presented += 1;
        Some((lane, frame))
    }

    /// Device frames presented so far, over every lane.
    pub fn count(&self) -> u64 {
        self.presented
    }
}

/// The environment variable that turns the trace on: the path prefix of its files.
pub const ENV: &str = "SIMEE_FRAME_TRACE";

/// The environment variable that sets how often the trace file is written, in milliseconds
/// (default [`PERIOD`]): tests shorten it to see a writer's first write sooner.
pub const PERIOD_ENV: &str = "SIMEE_FRAME_TRACE_PERIOD_MS";

/// How often the trace file is written unless [`PERIOD_ENV`] says otherwise.
pub const PERIOD: std::time::Duration = std::time::Duration::from_secs(1);

/// The write period [`PERIOD_ENV`]'s value asks for: a positive whole number of milliseconds,
/// else [`PERIOD`].
pub fn period_from(value: Option<&str>) -> std::time::Duration {
    value.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&ms| ms > 0).map_or(PERIOD, std::time::Duration::from_millis)
}

/// Where `process`'s trace goes for a prefix: `<prefix>-<process>-<pid>.jsonl`.
pub fn file_for(prefix: &str, process: &str, pid: u32) -> String {
    format!("{prefix}-{process}-{pid}.jsonl")
}

/// With [`ENV`] set, turns the trace on and keeps `<prefix>-<process>-<pid>.jsonl` current (see
/// [`keep_written`], every [`PERIOD_ENV`]). Returns whether it is on.
#[cfg(not(target_family = "wasm"))]
pub fn enable_from_env(process: &'static str, clock: fn() -> u64) -> bool {
    let Some(prefix) = std::env::var(ENV).ok().filter(|p| !p.is_empty()) else { return false };
    let trace = enable(clock);
    let pid = std::process::id();
    let period = period_from(std::env::var(PERIOD_ENV).ok().as_deref());
    keep_written(trace, process, pid, file_for(&prefix, process, pid), period);
    true
}

/// Writes `trace` to `path` every `period`, when it changed, through a rename so a reader never
/// sees half a file. The file is current to within `period`: a process that ends loses at most
/// that much.
#[cfg(not(target_family = "wasm"))]
pub fn keep_written(trace: &'static FrameTrace, process: &'static str, pid: u32, path: String, period: std::time::Duration) {
    let spawned = std::thread::Builder::new().name("simee-frame-trace".into()).spawn(move || {
        let mut last = String::new();
        loop {
            std::thread::sleep(period);
            let text = trace.to_jsonl(process, pid);
            if text != last {
                let tmp = format!("{path}.tmp");
                if std::fs::write(&tmp, &text).and_then(|()| std::fs::rename(&tmp, &path)).is_err() {
                    eprintln!("simee: frame trace: can't write {path}");
                }
                last = text;
            }
        }
    });
    if let Err(e) = spawned {
        eprintln!("simee: frame trace: {e}");
    }
}

/// A trace file read back.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Trace {
    pub process: String,
    pub pid: u32,
    pub records: Vec<Record>,
    /// The device each client lane was, for the lanes the file names (none in older files).
    pub names: BTreeMap<u16, String>,
}

impl Trace {
    /// The trace with one lane's records and the shared lane's: one device's client of several
    /// in a desktop trace (see [`client_lane`]), to join with that device's `emu` trace.
    pub fn only_lane(&self, lane: u16) -> Trace {
        let records = self.records.iter().filter(|r| r.lane == lane || r.lane == 0).copied().collect();
        let names = self.names.iter().filter(|(l, _)| **l == lane).map(|(l, n)| (*l, n.clone())).collect();
        Trace { process: self.process.clone(), pid: self.pid, records, names }
    }
}

/// What the report's `--lane` option does to files: keeps `lane` (and the shared lane) of every
/// trace but `emu`'s, whose lanes number its own streams and are not the desktop's.
pub fn select_lane(traces: Vec<Trace>, lane: u16) -> Vec<Trace> {
    traces.into_iter().map(|t| if t.process == "emu" { t } else { t.only_lane(lane) }).collect()
}

/// Reads a trace file's text.
pub fn parse(text: &str) -> Result<Trace, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let head: serde_json::Value = serde_json::from_str(lines.next().ok_or("empty trace")?).map_err(|e| e.to_string())?;
    match head.get("simee_frame_trace").and_then(|v| v.as_u64()) {
        Some(VERSION) => {}
        Some(v) => return Err(format!("frame trace version {v} (this reads {VERSION})")),
        None => return Err("not a frame trace".into()),
    }
    let process = head.get("process").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let pid = head.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let mut records = Vec::new();
    let mut names = BTreeMap::new();
    for (n, line) in lines.enumerate() {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 2))?;
        if let Some(lane) = v.get("lane_name").and_then(|l| l.as_u64()) {
            let device = v.get("device").and_then(|d| d.as_str()).ok_or_else(|| format!("line {}: no device", n + 2))?;
            let lane = u16::try_from(lane).map_err(|_| format!("line {}: lane {lane} is past u16", n + 2))?;
            names.insert(lane, device.to_owned());
            continue;
        }
        let frame = v.get("frame").and_then(|f| f.as_u64()).ok_or_else(|| format!("line {}: no frame", n + 2))?;
        let at = std::array::from_fn(|i| v.get(ALL[i].name()).and_then(|t| t.as_u64()).unwrap_or(0));
        let lane = v.get("lane").and_then(|l| l.as_u64()).unwrap_or(0) as u16;
        records.push(Record { lane, frame, at });
    }
    Ok(Trace { process, pid, records, names })
}

/// Percentiles of a set of nanosecond values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dist {
    pub n: usize,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

impl Dist {
    fn of(mut v: Vec<u64>) -> Option<Dist> {
        if v.is_empty() {
            return None;
        }
        v.sort_unstable();
        let at = |p: usize| v[((v.len() * p).div_ceil(100)).clamp(1, v.len()) - 1];
        Some(Dist { n: v.len(), p50: at(50), p90: at(90), p99: at(99), max: v[v.len() - 1] })
    }
}

/// What a frame spent between two stages it reached one after the other.
#[derive(Debug, Clone, PartialEq)]
pub struct Interval {
    pub from: Stage,
    pub to: Stage,
    pub dist: Dist,
    /// This interval's time over all frames' end-to-end time, in percent.
    pub share: f64,
    /// Frames whose time here alone was over [`DEADLINE_NS`].
    pub over: usize,
}

/// How late frames were at a stage: time since their post.
#[derive(Debug, Clone, PartialEq)]
pub struct Cumulative {
    pub stage: Stage,
    pub dist: Dist,
    /// Frames that reached this stage after [`DEADLINE_NS`].
    pub missed: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// Frames with at least two stages.
    pub frames: usize,
    pub intervals: Vec<Interval>,
    pub cumulative: Vec<Cumulative>,
    /// Post (or the first stage) to the last stage reached.
    pub end_to_end: Option<Dist>,
    /// The device each named client lane was, over all the traces.
    pub lanes: BTreeMap<u16, String>,
    /// How many frames reached each stage, in stage order, for the stages any frame reached:
    /// `sent` against `handed` against `presented` says where frames went missing. A frame
    /// left out of the intervals still counts here; a stage two lanes stamped for one frame is
    /// cleared before counting, so it counts for neither.
    pub reached: Vec<(Stage, usize)>,
}

/// Refuses traces that are not one run: two files of the same process (an `emu` from an earlier
/// run among the glob's matches) would join frames of different boots by number.
pub fn check_one_run(traces: &[Trace]) -> Result<(), String> {
    let mut seen: BTreeMap<&str, u32> = BTreeMap::new();
    for t in traces {
        if let Some(&pid) = seen.get(t.process.as_str()) {
            return Err(format!("two `{}` traces (pids {pid} and {}): pass one file per process, from the same run", t.process, t.pid));
        }
        seen.insert(&t.process, t.pid);
    }
    Ok(())
}

/// Joins traces by frame number and measures each stage. A frame's stages are walked in order:
/// the time between two that it reached one after the other is an interval (a stage a frame
/// skipped, like a readback another reader already did, widens the interval over it). Times that
/// go backwards (a stage another process stamped on a different clock) are left out, and so is a
/// stage that more than one lane stamped for a frame (two streams sending it): which of them the
/// other process's stages follow can't be told, and a wrong pairing reads as a negative time.
pub fn analyze(traces: &[Trace]) -> Report {
    let mut joined: BTreeMap<u64, [u64; STAGES]> = BTreeMap::new();
    let mut claimed: BTreeMap<u64, [Option<(usize, u16)>; STAGES]> = BTreeMap::new();
    for (ti, t) in traces.iter().enumerate() {
        for r in &t.records {
            let at = joined.entry(r.frame).or_insert([0; STAGES]);
            let by = claimed.entry(r.frame).or_insert([None; STAGES]);
            for (i, &b) in r.at.iter().enumerate() {
                if b == 0 {
                    continue;
                }
                match by[i] {
                    Some(source) if source != (ti, r.lane) => at[i] = u64::MAX,
                    _ => {
                        by[i] = Some((ti, r.lane));
                        if at[i] != u64::MAX {
                            at[i] = b;
                        }
                    }
                }
            }
        }
    }
    for at in joined.values_mut() {
        for a in at.iter_mut().filter(|a| **a == u64::MAX) {
            *a = 0;
        }
    }
    let mut spans: BTreeMap<(Stage, Stage), Vec<u64>> = BTreeMap::new();
    let mut since: BTreeMap<Stage, Vec<u64>> = BTreeMap::new();
    let (mut total, mut e2e, mut frames) = (0u128, Vec::new(), 0);
    for at in joined.values() {
        let reached: Vec<(Stage, u64)> = ALL.iter().zip(at).filter(|(_, ns)| **ns != 0).map(|(s, ns)| (*s, *ns)).collect();
        if reached.len() < 2 || reached.windows(2).any(|w| w[1].1 < w[0].1) {
            continue;
        }
        frames += 1;
        let (first_stage, first) = reached[0];
        let last = reached[reached.len() - 1].1;
        e2e.push(last - first);
        total += u128::from(last - first);
        for w in reached.windows(2) {
            spans.entry((w[0].0, w[1].0)).or_default().push(w[1].1 - w[0].1);
        }
        for &(s, ns) in &reached[1..] {
            // Only frames that start at the post are late against the post.
            if first_stage == Stage::Post {
                since.entry(s).or_default().push(ns - first);
            }
        }
    }
    let intervals = spans
        .into_iter()
        .filter_map(|((from, to), v)| {
            let sum: u128 = v.iter().map(|&x| u128::from(x)).sum();
            let over = v.iter().filter(|&&x| x > DEADLINE_NS).count();
            Some(Interval { from, to, dist: Dist::of(v)?, share: if total == 0 { 0.0 } else { sum as f64 * 100.0 / total as f64 }, over })
        })
        .collect();
    let cumulative = since
        .into_iter()
        .filter_map(|(stage, v)| {
            let missed = v.iter().filter(|&&x| x > DEADLINE_NS).count();
            Some(Cumulative { stage, dist: Dist::of(v)?, missed })
        })
        .collect();
    let lanes = traces.iter().flat_map(|t| t.names.iter().map(|(l, n)| (*l, n.clone()))).collect();
    let reached =
        ALL.iter().enumerate().map(|(i, s)| (*s, joined.values().filter(|at| at[i] != 0).count())).filter(|(_, n)| *n != 0).collect();
    Report { frames, intervals, cumulative, end_to_end: Dist::of(e2e), lanes, reached }
}

impl Report {
    /// The report as the example prints it.
    pub fn to_text(&self) -> String {
        use std::fmt::Write;
        let mut o = String::new();
        let _ = writeln!(o, "{} frames with two or more stages; deadline {:.1} ms\n", self.frames, DEADLINE_NS as f64 / 1e6);
        for (lane, device) in &self.lanes {
            let _ = writeln!(o, "lane {lane}: {device}");
        }
        if !self.lanes.is_empty() {
            o.push('\n');
        }
        if !self.reached.is_empty() {
            let counts: Vec<String> = self.reached.iter().map(|(s, n)| format!("{} {n}", s.name())).collect();
            let _ = writeln!(o, "frames reaching each stage: {}\n", counts.join(", "));
        }
        let _ = writeln!(
            o,
            "{:<22} {:>6} {:>12} {:>12} {:>12} {:>12} {:>7} {:>6}",
            "interval", "n", "p50 ns", "p90 ns", "p99 ns", "max ns", "share", "over"
        );
        for i in &self.intervals {
            let name = format!("{} -> {}", i.from.name(), i.to.name());
            let d = i.dist;
            let _ = writeln!(
                o,
                "{name:<22} {:>6} {:>12} {:>12} {:>12} {:>12} {:>6.1}% {:>6}",
                d.n, d.p50, d.p90, d.p99, d.max, i.share, i.over
            );
        }
        if let Some(d) = self.end_to_end {
            let _ = writeln!(o, "{:<22} {:>6} {:>12} {:>12} {:>12} {:>12}", "end to end", d.n, d.p50, d.p90, d.p99, d.max);
        }
        let _ = writeln!(
            o,
            "\n{:<22} {:>6} {:>12} {:>12} {:>12} {:>12} {:>7}",
            "since post, at", "n", "p50 ns", "p90 ns", "p99 ns", "max ns", "missed"
        );
        for c in &self.cumulative {
            let d = c.dist;
            let _ =
                writeln!(o, "{:<22} {:>6} {:>12} {:>12} {:>12} {:>12} {:>7}", c.stage.name(), d.n, d.p50, d.p90, d.p99, d.max, c.missed);
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    fn zero() -> u64 {
        0
    }

    #[test]
    fn the_write_period_is_a_second_unless_the_environment_says_otherwise() {
        assert_eq!(period_from(None), PERIOD);
        assert_eq!(period_from(Some("50")), std::time::Duration::from_millis(50));
        assert_eq!(period_from(Some(" 50 ")), std::time::Duration::from_millis(50));
        for bad in ["", "0", "-5", "soon", "1.5"] {
            assert_eq!(period_from(Some(bad)), PERIOD, "{bad:?}");
        }
    }

    #[test]
    fn marks_land_by_frame_and_stage() {
        let t = FrameTrace::new(zero);
        t.mark_at(7, Stage::Post, 100);
        t.mark_at(7, Stage::Sent, 250);
        t.mark_at(8, Stage::Post, 300);
        t.mark_at(0, Stage::Post, 5);
        let s = t.snapshot();
        assert_eq!(s.len(), 2, "frame 0 is no frame");
        assert_eq!((s[0].frame, s[0].at[Stage::Post as usize], s[0].at[Stage::Sent as usize]), (7, 100, 250));
        assert_eq!((s[1].frame, s[1].at[Stage::Sent as usize]), (8, 0));
    }

    #[test]
    fn the_ring_wraps_and_a_new_frame_inherits_nothing() {
        let t = FrameTrace::new(zero);
        let n = CAPACITY as u64;
        t.mark_at(5, Stage::Post, 1);
        t.mark_at(5, Stage::Shown, 9);
        t.mark_at(5 + n, Stage::Post, 2);
        let s = t.snapshot();
        assert_eq!(s.len(), 1, "the new frame took the old one's slot");
        assert_eq!((s[0].frame, s[0].at[Stage::Post as usize], s[0].at[Stage::Shown as usize]), (5 + n, 2, 0));
        for f in 1..=3 * n {
            t.mark_at(f, Stage::Post, f);
        }
        let s = t.snapshot();
        assert_eq!(s.len(), CAPACITY);
        assert_eq!((s[0].frame, s[CAPACITY - 1].frame), (2 * n + 1, 3 * n), "the newest CAPACITY frames, oldest first");
    }

    #[test]
    fn concurrent_writers_lose_nothing_and_never_tear() {
        let t = Arc::new(FrameTrace::new(zero));
        let stages = [Stage::Post, Stage::Woken, Stage::Sent, Stage::Recv];
        let writers: Vec<_> = stages
            .iter()
            .map(|&st| {
                let t = t.clone();
                std::thread::spawn(move || {
                    for f in 1..=2000u64 {
                        t.mark_at(f, st, f * 10 + st as u64);
                    }
                })
            })
            .collect();
        // Reads while they write: a record is whole (each time is its frame's own) or absent.
        for _ in 0..50 {
            for r in t.snapshot() {
                for (i, &ns) in r.at.iter().enumerate() {
                    assert!(ns == 0 || ns == r.frame * 10 + i as u64, "torn record {r:?}");
                }
            }
        }
        for w in writers {
            w.join().expect("writer");
        }
        // Writers raced to claim each slot, so a time may have been cleared by a claim; what
        // is there is always right.
        let s = t.snapshot();
        assert_eq!(s.len(), 2000);
        for r in &s {
            for (i, &ns) in r.at.iter().enumerate() {
                assert!(ns == 0 || ns == r.frame * 10 + i as u64);
            }
        }
    }

    #[test]
    fn a_frame_in_order_keeps_every_stage_from_one_writer() {
        // The pipeline's stages for a frame come one after another, so the claim by the first
        // is never raced: every later one stays.
        let t = FrameTrace::new(zero);
        for (i, st) in ALL.iter().enumerate() {
            t.mark_at(42, *st, 1000 + i as u64);
        }
        let r = t.snapshot()[0];
        assert!(r.at.iter().enumerate().all(|(i, &ns)| ns == 1000 + i as u64));
    }

    #[test]
    fn the_clock_is_read_by_mark() {
        static NOW: AtomicU64 = AtomicU64::new(777);
        let t = FrameTrace::new(|| NOW.load(Ordering::Relaxed));
        t.mark(3, Stage::Post);
        assert_eq!(t.snapshot()[0].at[0], 777);
    }

    #[test]
    fn files_round_trip_and_are_checked() {
        let t = FrameTrace::new(zero);
        t.mark_at(1, Stage::Post, 10);
        t.mark_at(1, Stage::Sent, 25);
        t.mark_at(2, Stage::Recv, 40);
        let text = t.to_jsonl("emu", 99);
        assert!(text.starts_with("{\"simee_frame_trace\":1,\"process\":\"emu\",\"pid\":99}\n"));
        assert!(text.contains("{\"frame\":1,\"post\":10,\"sent\":25}\n"));
        let back = parse(&text).expect("parses");
        assert_eq!((back.process.as_str(), back.records), ("emu", t.snapshot()));
        assert_eq!(parse(""), Err("empty trace".into()));
        assert_eq!(parse("{\"x\":1}"), Err("not a frame trace".into()));
        assert!(parse("{\"simee_frame_trace\":2}").is_err_and(|e| e.contains("version 2")));
        assert!(parse("{\"simee_frame_trace\":1}\n{\"post\":1}").is_err_and(|e| e.contains("line 2")));
        assert_eq!(Stage::from_name("ring_write"), Some(Stage::RingWrite));
        assert_eq!(Stage::from_name("nope"), None);
        assert_eq!(file_for("/tmp/t", "emu", 5), "/tmp/t-emu-5.jsonl");
    }

    fn rec(frame: u64, stages: &[(Stage, u64)]) -> Record {
        let mut at = [0; STAGES];
        for (s, ns) in stages {
            at[*s as usize] = *ns;
        }
        Record { lane: 0, frame, at }
    }

    #[test]
    fn analysis_joins_the_two_processes_and_measures_each_interval() {
        let ms = 1_000_000;
        let emu = Trace {
            names: Default::default(),
            pid: 1,
            process: "emu".into(),
            records: (1..=10)
                .map(|f| {
                    rec(f, &[(Stage::Post, f * 100 * ms), (Stage::ReadStart, f * 100 * ms + ms), (Stage::Sent, f * 100 * ms + 3 * ms)])
                })
                .collect(),
        };
        // Frame 10's client side is slow: 20 ms from sent to recv.
        let desktop = Trace {
            names: Default::default(),
            pid: 2,
            process: "desktop".into(),
            records: (1..=10)
                .map(|f| {
                    rec(
                        f,
                        &[
                            (Stage::Recv, f * 100 * ms + 3 * ms + if f == 10 { 20 * ms } else { ms }),
                            (Stage::Shown, f * 100 * ms + 10 * ms + if f == 10 { 20 * ms } else { 0 }),
                        ],
                    )
                })
                .collect(),
        };
        let r = analyze(&[emu, desktop]);
        assert_eq!(r.frames, 10);
        let get = |a, b| r.intervals.iter().find(|i| (i.from, i.to) == (a, b)).unwrap_or_else(|| panic!("{a:?}->{b:?}"));
        let read = get(Stage::Post, Stage::ReadStart);
        assert_eq!((read.dist.p50, read.dist.max, read.over), (ms, ms, 0));
        let wire = get(Stage::Sent, Stage::Recv);
        assert_eq!((wire.dist.p50, wire.dist.max, wire.over), (ms, 20 * ms, 1), "one frame's wire time missed a deadline by itself");
        let e2e = r.end_to_end.expect("e2e");
        assert_eq!((e2e.p50, e2e.max), (10 * ms, 30 * ms));
        let shares: f64 = r.intervals.iter().map(|i| i.share).sum();
        assert!((shares - 100.0).abs() < 1e-6, "the intervals add up to the end-to-end time: {shares}");
        let shown = r.cumulative.iter().find(|c| c.stage == Stage::Shown).expect("shown");
        assert_eq!((shown.dist.n, shown.missed), (10, 1), "frame 10 reached the screen 30 ms after its post");
        assert_eq!(r.cumulative.iter().find(|c| c.stage == Stage::Sent).expect("sent").missed, 0);
        let text = r.to_text();
        assert!(text.contains("sent -> recv") && text.contains("end to end") && text.contains("since post, at"), "{text}");
    }

    #[test]
    fn a_device_frame_is_presented_once_by_the_first_window_frame_on_screen() {
        let mut p = Presenter::default();
        // Window frames 0 to 4: device frame 7 drawn twice (a redraw for something else), 8
        // drawn by a frame the system discarded and then by one it showed, 9 by a discarded one only.
        for (seq, frame) in [(0, 7), (1, 7), (2, 8), (3, 8), (4, 9)] {
            p.encoded(seq);
            p.drew(1, frame);
        }
        assert_eq!(p.presented(0, true), Some((1, 7)));
        assert_eq!(p.presented(1, true), None, "7 was already on screen");
        assert_eq!(p.presented(2, false), None, "discarded");
        assert_eq!(p.presented(3, true), Some((1, 8)));
        assert_eq!(p.presented(4, false), None, "9 never reached the display");
        assert_eq!(p.count(), 2);
    }

    #[test]
    fn a_window_frame_reported_late_or_never_stamps_nothing_it_did_not_draw() {
        let mut p = Presenter::default();
        // A draw with no encoded frame (a hidden window's) and a frame with no device frame yet.
        p.drew(1, 5);
        p.encoded(0);
        p.drew(1, 0);
        assert_eq!(p.presented(0, true), None);
        // Frame 1's report never comes (the system kept no time for it): frame 2's still lands.
        for (seq, frame) in [(1, 5), (2, 6)] {
            p.encoded(seq);
            p.drew(1, frame);
        }
        assert_eq!(p.presented(2, true), Some((1, 6)));
        assert_eq!(p.presented(1, true), None, "let go once a later frame was reported");
        // An older device frame drawn after a newer one was shown is no new frame on screen.
        p.encoded(3);
        p.drew(1, 5);
        assert_eq!(p.presented(3, true), None);
        // Lanes count apart: another device's frame 6 is its own.
        p.encoded(4);
        p.drew(2, 6);
        assert_eq!(p.presented(4, true), Some((2, 6)));
        // Unreported draws never pile up past PENDING.
        for seq in 5..5 + 3 * PENDING as u64 {
            p.encoded(seq);
            p.drew(1, seq);
        }
        assert_eq!(p.pending.len(), PENDING);
        assert_eq!(p.count(), 2);
    }

    #[test]
    fn the_report_counts_the_frames_reaching_each_stage() {
        // emu sent 10 frames, the desktop was handed 9 and presented 7 of them.
        let emu =
            Trace { process: "emu".into(), records: (1..=10).map(|f| rec(f, &[(Stage::Sent, f * 10)])).collect(), ..Trace::default() };
        let desktop = Trace {
            process: "desktop".into(),
            records: (1..=9)
                .map(|f| {
                    let mut stages = vec![(Stage::Handed, f * 10 + 2)];
                    if f > 2 {
                        stages.push((Stage::Presented, f * 10 + 9));
                    }
                    rec(f, &stages)
                })
                .collect(),
            ..Trace::default()
        };
        let r = analyze(&[emu, desktop]);
        assert_eq!(r.reached, vec![(Stage::Sent, 10), (Stage::Handed, 9), (Stage::Presented, 7)]);
        assert!(r.to_text().contains("frames reaching each stage: sent 10, handed 9, presented 7"), "{}", r.to_text());
        assert_eq!(Stage::from_name("presented"), Some(Stage::Presented));
        assert!(analyze(&[]).reached.is_empty());
    }

    #[test]
    fn analysis_skips_what_cannot_be_measured() {
        let r = analyze(&[]);
        assert_eq!((r.frames, r.end_to_end, r.intervals.len()), (0, None, 0));
        // One stage, and a clock that went backwards: neither is a measurement.
        let t = Trace {
            names: Default::default(),
            pid: 0,
            process: String::new(),
            records: vec![
                rec(1, &[(Stage::Post, 5)]),
                rec(2, &[(Stage::Post, 50), (Stage::Sent, 40)]),
                rec(3, &[(Stage::Post, 1), (Stage::Sent, 2)]),
            ],
        };
        let r = analyze(&[t]);
        assert_eq!(r.frames, 1);
        assert_eq!(r.end_to_end.map(|d| d.max), Some(1));
        // A frame that skipped a stage widens the interval over it.
        let t = Trace {
            names: Default::default(),
            pid: 0,
            process: String::new(),
            records: vec![rec(1, &[(Stage::Post, 1), (Stage::Recv, 11)])],
        };
        assert_eq!(analyze(&[t]).intervals[0].to, Stage::Recv);
    }

    #[test]
    fn lanes_keep_their_own_stamps_for_one_frame_number() {
        let t = FrameTrace::new(zero);
        t.mark_lane_at(1, 5, Stage::Sent, 100);
        t.mark_lane_at(2, 5, Stage::Sent, 900);
        t.mark_lane_at(1, 5, Stage::Woken, 50);
        let s = t.snapshot();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].lane, s[0].at[Stage::Sent as usize], s[0].at[Stage::Woken as usize]), (1, 100, 50));
        assert_eq!((s[1].lane, s[1].at[Stage::Sent as usize]), (2, 900));
        let back = parse(&t.to_jsonl("emu", 1)).expect("parses");
        assert_eq!(back.records, s, "lanes survive the file");
    }

    #[test]
    fn lanes_never_evict_each_other_across_a_long_run() {
        let t = FrameTrace::new(zero);
        let frames = 3000u64;
        for f in 1..=frames {
            t.mark_lane_at(1, f, Stage::Sent, f);
            t.mark_lane_at(2, f, Stage::Sent, f + 1);
            t.mark_at(f, Stage::Post, f + 2);
        }
        let s = t.snapshot();
        for lane in 0..3u16 {
            assert_eq!(s.iter().filter(|r| r.lane == lane).count(), frames as usize, "lane {lane} lost frames");
        }
        assert!(s.iter().filter(|r| r.lane == 1).all(|r| r.at[Stage::Sent as usize] == r.frame));
    }

    #[test]
    fn a_stage_two_streams_stamped_is_left_out_not_mixed() {
        let ms = 1_000_000;
        let emu = Trace {
            names: Default::default(),
            pid: 1,
            process: "emu".into(),
            records: vec![
                rec(1, &[(Stage::Post, 10 * ms)]),
                Record { lane: 1, ..rec(1, &[(Stage::Sent, 12 * ms)]) },
                // The second stream sent it later than the client received it from the first.
                Record { lane: 2, ..rec(1, &[(Stage::Sent, 40 * ms)]) },
            ],
        };
        let desktop =
            Trace { names: Default::default(), pid: 2, process: "desktop".into(), records: vec![rec(1, &[(Stage::Recv, 13 * ms)])] };
        let r = analyze(&[emu, desktop]);
        assert!(r.intervals.iter().all(|i| i.to != Stage::Sent && i.from != Stage::Sent), "{:?}", r.intervals);
        assert_eq!(r.frames, 1);
        assert_eq!(r.end_to_end.map(|d| d.max), Some(3 * ms), "post to recv still measures");
    }

    #[test]
    fn client_lanes_are_distinct_never_shared_and_wrap_past_zero() {
        let lanes = Lanes::new();
        let got: Vec<u16> = (0..9).map(|_| lanes.next()).collect();
        assert_eq!(got, (1..=9).collect::<Vec<u16>>());
        let near_end = Lanes(AtomicU16::new(u16::MAX));
        assert_eq!((near_end.next(), near_end.next()), (u16::MAX, 1), "0 is the shared lane, never handed out");
        let (a, b) = (client_lane(), client_lane());
        assert!(a != 0 && b != 0 && a != b, "{a} {b}");
    }

    #[test]
    fn lanes_past_the_last_ring_share_it_but_never_mix_stamps() {
        let t = FrameTrace::new(zero);
        let lanes = Lanes::new();
        let all: Vec<u16> = (0..REGIONS as u16).map(|_| lanes.next()).collect();
        let (first, eighth) = (all[0], all[REGIONS - 1]);
        t.mark_lane_at(first, 5, Stage::Recv, 100);
        t.mark_lane_at(eighth, 5, Stage::Recv, 900);
        t.mark_lane_at(eighth, 5, Stage::Ready, 950);
        let s = t.snapshot();
        assert_eq!(s.len(), 1, "the eighth client evicted the first's frame from their shared ring");
        assert_eq!((s[0].lane, s[0].at[Stage::Recv as usize], s[0].at[Stage::Ready as usize]), (eighth, 900, 950));
    }

    #[test]
    fn two_clients_stamping_one_frame_number_keep_their_own_times_and_runs() {
        let ms = 1_000_000;
        let t = FrameTrace::new(zero);
        let lanes = Lanes::new();
        let (a, b) = (lanes.next(), lanes.next());
        // Two devices, both on their frame 5: device a's client is fast, b's slow.
        for (lane, base, step) in [(a, 100 * ms, ms), (b, 200 * ms, 10 * ms)] {
            for (i, stage) in [Stage::Recv, Stage::Ready, Stage::Handed, Stage::Shown].into_iter().enumerate() {
                t.mark_lane_at(lane, 5, stage, base + i as u64 * step);
            }
        }
        let s = t.snapshot();
        assert_eq!(s.len(), 2, "one slot each");
        let desktop = parse(&t.to_jsonl("desktop", 2)).expect("parses");
        // All of a frame's client stages were stamped twice: none of them is measured mixed.
        assert_eq!(analyze(std::slice::from_ref(&desktop)).frames, 0);
        for (lane, step) in [(a, ms), (b, 10 * ms)] {
            let r = analyze(&[desktop.only_lane(lane)]);
            assert_eq!(r.frames, 1, "lane {lane}");
            assert_eq!(r.end_to_end.map(|d| d.max), Some(3 * step), "lane {lane}");
            assert!(r.intervals.iter().all(|i| i.dist.max == step), "lane {lane}: {:?}", r.intervals);
        }
    }

    #[test]
    fn two_runs_of_a_process_are_refused() {
        let run = |process: &str, pid| Trace { names: Default::default(), pid, process: process.into(), records: vec![] };
        assert_eq!(check_one_run(&[run("emu", 1), run("desktop", 2)]), Ok(()));
        let e = check_one_run(&[run("emu", 1), run("desktop", 2), run("emu", 3)]).expect_err("two emu traces");
        assert!(e.contains("two `emu` traces") && e.contains('1') && e.contains('3'), "{e}");
    }

    #[test]
    fn percentiles_are_nearest_rank() {
        let d = Dist::of((1..=100).collect()).expect("dist");
        assert_eq!((d.n, d.p50, d.p90, d.p99, d.max), (100, 50, 90, 99, 100));
        let one = Dist::of(vec![7]).expect("dist");
        assert_eq!((one.p50, one.p99), (7, 7));
        assert_eq!(Dist::of(vec![]), None);
    }

    #[test]
    fn lane_names_round_trip_and_old_files_parse() {
        let t = FrameTrace::new(|| 0);
        t.mark_lane_at(1, 5, Stage::Recv, 10);
        t.mark_lane_at(2, 5, Stage::Recv, 20);
        t.name_lane(1, "Pixel_9");
        t.name_lane(2, "emulator-5556 \"x\"");
        t.name_lane(0, "ignored");
        let text = t.to_jsonl("desktop", 7);
        let back = parse(&text).expect("parses");
        assert_eq!(back.names.get(&1).map(String::as_str), Some("Pixel_9"));
        assert_eq!(back.names.get(&2).map(String::as_str), Some("emulator-5556 \"x\""));
        assert_eq!(back.names.len(), 2);
        assert_eq!(back.records.len(), 2, "name lines are not records");
        assert_eq!(back.only_lane(2).names.keys().copied().collect::<Vec<_>>(), vec![2]);
        let text_report = analyze(&[back]).to_text();
        assert!(text_report.contains("lane 1: Pixel_9") && text_report.contains("lane 2: "), "{text_report}");
        // A file from before name records has none, and the report prints no lane lines.
        let old = "{\"simee_frame_trace\":1,\"process\":\"desktop\",\"pid\":3}\n{\"frame\":5,\"lane\":1,\"recv\":10}\n";
        let old = parse(old).expect("old file parses");
        assert!(old.names.is_empty() && old.records.len() == 1);
        assert!(!analyze(&[old]).to_text().contains("lane 1:"));
    }

    #[test]
    fn select_lane_keeps_one_client_lane_but_all_of_emus() {
        let ms = 1_000_000;
        let emu = Trace { process: "emu".into(), records: vec![Record { lane: 2, ..rec(1, &[(Stage::Sent, ms)]) }], ..Default::default() };
        let desktop = Trace {
            process: "desktop".into(),
            records: vec![Record { lane: 1, ..rec(1, &[(Stage::Recv, 2 * ms)]) }, Record { lane: 2, ..rec(1, &[(Stage::Recv, 9 * ms)]) }],
            names: [(1, "a".to_owned()), (2, "b".to_owned())].into(),
            ..Default::default()
        };
        let got = select_lane(vec![emu, desktop], 2);
        assert_eq!(got[0].records.len(), 1, "emu's own lanes stay");
        assert_eq!(got[1].records.iter().map(|r| r.lane).collect::<Vec<_>>(), vec![2]);
        assert_eq!(got[1].names.keys().copied().collect::<Vec<_>>(), vec![2]);
    }
}
