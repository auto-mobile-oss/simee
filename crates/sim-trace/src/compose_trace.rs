//! Jetpack Compose's own trace sections, read from a Perfetto trace of a running app and turned
//! into recomposition passes, per-frame work and, where the app can name them, per-composable
//! counts. No change to the app: the Compose runtime writes these sections in every build
//! whenever the app's trace tag is on (docs/research/compose-trace.md).
//!
//! What the runtime writes by default (`android.os.Trace`, so ftrace `print` events):
//! `Recomposer:recompose` once per frame that recomposes anything, and inside it one
//! `Compose:recompose` per composition recomposed and `Compose:applyChanges`. Per-composable
//! slices need the app to bundle `androidx.compose.runtime:runtime-tracing`; they arrive as track
//! events named `com.example.Screen (Screen.kt:42)`, in the same trace (Compose up to 1.12, through
//! the Perfetto SDK) or in a trace the app writes itself (Compose 1.13, through androidx.tracing 2).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::perfetto::{Phase, Print, StackFrame, Trace, TrackEvent};

/// One per frame in which the Recomposer ran: an update pass. A pass can find nothing to
/// recompose (a scroll moves state the Recomposer watches without invalidating a composition).
pub const PASS: &str = "Recomposer:recompose";
/// One per composition (the activity's content, each lazy-list item, a dialog) recomposed.
pub const COMPOSE: &str = "Compose:recompose";
/// The changes of a composition applied to the UI tree.
pub const APPLY: &str = "Compose:applyChanges";
/// The framework's frame callback, on the app's main thread (the `view` tag). Not every callback
/// draws: a coroutine resuming on Compose's dispatcher runs in one, so an idle Compose app whose
/// code wakes once a second has one empty callback a second.
const FRAME: &str = "Choreographer#doFrame";
/// A window's view tree recorded for drawing, inside the frame callback that drew.
const DRAW: &str = "Record View#draw()";

/// The tracing-perfetto broadcast (Compose up to 1.12 with runtime-tracing): it loads the Perfetto
/// SDK in the app, which then serves the `track_event` data source. Sent to [`SDK_RECEIVER`].
pub const SDK_ENABLE: &str = "androidx.tracing.perfetto.action.ENABLE_TRACING";
pub const SDK_RECEIVER: &str = "androidx.tracing.perfetto.TracingReceiver";
/// The category the Perfetto SDK build of runtime-tracing writes composables under.
const SDK_CATEGORY: &str = "rendering";
/// androidx.tracing 2's in-process trace (Compose 1.13 with runtime-tracing): start, then flush
/// (which answers the directory the trace files were copied to, readable by the shell), then stop.
pub const WIRE_START: &str = "androidx.tracing.profiler.action.START";
pub const WIRE_FLUSH: &str = "androidx.tracing.profiler.action.FLUSH_TRACES_GET_PATH";
pub const WIRE_STOP: &str = "androidx.tracing.profiler.action.STOP";
pub const WIRE_RECEIVER: &str = "androidx.tracing.profiler.ConnectedProfilerTracingReceiver";
/// Compose 1.13's recomposition tracer: state reads and writes as instants with call stacks.
pub const CAUSES_START: &str = "androidx.compose.tracing.action.START_RECOMPOSE_TRACING";
pub const CAUSES_STOP: &str = "androidx.compose.tracing.action.STOP_RECOMPOSE_TRACING";
pub const CAUSES_RECEIVER: &str = "androidx.compose.runtime.tracing.RecompositionTracingReceiver";

/// The trace config `perfetto -c - --txt` takes: the app's trace sections and the framework's
/// frame callbacks as ftrace print events, and with `track_events` the app's Perfetto SDK events.
/// `package` must already be a checked package name.
pub fn config(package: &str, duration_ms: u64, track_events: bool) -> String {
    // Measured on a 60 Hz phone: 17 KB/s for a counter changing 20 times a second, 245 KB/s for an
    // app recomposing every frame, 55 KB/s more with per-composable events. 1 MB/s of room, at
    // least 8 MB, at most 128.
    let size_kb = (duration_ms.div_ceil(1000) * 1024).clamp(8 * 1024, 128 * 1024);
    let mut text = format!(
        "buffers {{ size_kb: {size_kb} fill_policy: DISCARD }}\n\
         data_sources {{ config {{ name: \"linux.ftrace\" ftrace_config {{ ftrace_events: \"ftrace/print\" atrace_categories: \"view\" atrace_apps: \"{package}\" }} }} }}\n"
    );
    if track_events {
        text.push_str(&format!(
            "data_sources {{ config {{ name: \"track_event\" track_event_config {{ disabled_categories: \"*\" enabled_categories: \"{SDK_CATEGORY}\" }} }} producer_name_filter: \"{package}\" }}\n"
        ));
    }
    text.push_str(&format!("duration_ms: {duration_ms}\n"));
    text
}

/// What `am broadcast` printed: the receiver's result code and data. Code 0 is what the system
/// answers when no receiver took the broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broadcast {
    pub result: i32,
    pub data: Option<String>,
}

/// Parses `Broadcast completed: result=1, data="..."`. `None` when the broadcast didn't complete.
pub fn parse_broadcast(output: &str) -> Option<Broadcast> {
    let rest = &output[output.find("Broadcast completed: result=")? + "Broadcast completed: result=".len()..];
    let digits = rest.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(rest.len());
    let result = rest[..digits].parse().ok()?;
    let data = rest[digits..].strip_prefix(", data=\"").and_then(|d| d.trim_end().strip_suffix('"')).map(str::to_owned);
    Some(Broadcast { result, data })
}

/// How the tracing-perfetto handshake ([`SDK_ENABLE`]) ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SdkHandshake {
    /// The SDK is loaded (now, or already).
    Enabled,
    /// The app bundles the tracing library but not its native half: it needs
    /// `libtracing_perfetto.so` of this version, pushed and named in the broadcast.
    BinaryMissing {
        version: String,
    },
    /// The app doesn't have the receiver: runtime-tracing (up to 1.12) isn't bundled.
    NotBundled,
    Failed(String),
}

/// Reads the handshake's answer: `{"exitCode":1,"requiredVersion":"1.0.1","message":"..."}` as the
/// broadcast's data (1 enabled, 2 already enabled, 11 binary missing; androidx
/// `tracing-perfetto-handshake`'s `ResponseResultCodes`).
pub fn sdk_handshake(output: &str) -> SdkHandshake {
    let Some(broadcast) = parse_broadcast(output) else { return SdkHandshake::Failed(output.trim().to_owned()) };
    let Some(data) = broadcast.data.filter(|_| broadcast.result != 0) else { return SdkHandshake::NotBundled };
    let field = |key: &str| {
        let rest = &data[data.find(&format!("\"{key}\":"))? + key.len() + 3..];
        let rest = rest.trim_start();
        Some(match rest.strip_prefix('"') {
            Some(quoted) => &quoted[..quoted.find('"')?],
            None => &rest[..rest.find([',', '}']).unwrap_or(rest.len())],
        })
    };
    match field("exitCode").and_then(|c| c.trim().parse::<i32>().ok()) {
        Some(1 | 2) => SdkHandshake::Enabled,
        Some(11) => SdkHandshake::BinaryMissing { version: field("requiredVersion").unwrap_or("").to_owned() },
        Some(code) => SdkHandshake::Failed(format!("exit code {code}{}", field("message").map(|m| format!(": {m}")).unwrap_or_default())),
        None => SdkHandshake::Failed(data),
    }
}

/// A slice of a thread's time: a trace section, or a composable's run.
#[derive(Clone, Debug, PartialEq)]
struct Slice {
    tid: u32,
    name: Arc<str>,
    start: u64,
    end: u64,
    /// No enclosing slice of the kind being measured (update work; a composable): its time counts.
    outermost: bool,
}

/// The sections process `pid` wrote: `B|pid|name` to the matching `E|pid` (or a bare `E`, as
/// older releases write), per thread. A section open when the trace began or ended is left out.
fn sections(prints: &[Print], pid: u32) -> Vec<Slice> {
    let mut open: HashMap<u32, Vec<(&str, u64, bool)>> = HashMap::new();
    let mut work_depth: HashMap<u32, u32> = HashMap::new();
    let mut out = Vec::new();
    let mine = |field: &str| field.trim().parse::<u32>() == Ok(pid);
    for print in prints {
        let mut parts = print.text.splitn(3, '|');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("B"), Some(owner), Some(name)) if mine(owner) => {
                let depth = work_depth.entry(print.tid).or_default();
                let work = is_work(name);
                open.entry(print.tid).or_default().push((name, print.ts, work && *depth == 0));
                *depth += u32::from(work);
            }
            (Some("E"), owner, _) if owner.is_none_or(mine) => {
                let Some((name, start, outermost)) = open.get_mut(&print.tid).and_then(Vec::pop) else { continue };
                if is_work(name) {
                    *work_depth.entry(print.tid).or_default() -= 1;
                }
                out.push(Slice { tid: print.tid, name: Arc::from(name), start, end: print.ts, outermost });
            }
            _ => {}
        }
    }
    out.sort_by_key(|s| s.start);
    out
}

/// The composition phase's own sections: their outermost time is the time spent updating.
fn is_work(name: &str) -> bool {
    matches!(name, PASS | COMPOSE | APPLY)
}

/// A composable's trace name, `com.example.Screen (Screen.kt:42)`, as the Compose compiler writes
/// it into the app: the function, its source file and line. `None` for any other slice name.
pub fn node_name(name: &str) -> Option<(&str, &str, u32)> {
    let (function, source) = name.strip_suffix(')')?.rsplit_once(" (")?;
    let (file, line) = source.rsplit_once(':')?;
    (!function.is_empty() && !file.is_empty()).then_some((function, file, line.parse().ok()?))
}

/// One composable's updates in the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub updates: u64,
    /// Time in its runs, callees included.
    pub total_ms: f64,
    /// State the composable read that had been written: why it ran again (Compose 1.13's
    /// recomposition tracer only).
    pub causes: Vec<String>,
}

/// One frame that did update work.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// From the window's start.
    pub t_ms: f64,
    pub updates: u32,
    pub update_ms: f64,
}

/// What a window of an app's traces says about its Compose updates. The fields are
/// `sim_core::ui_updates::UiUpdates`' (docs/research/ui-updates.md).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub duration_ms: u64,
    /// False when the trace lost events.
    pub exact: bool,
    /// Frames the app drew: `Choreographer#doFrame` callbacks on its main thread that recorded a
    /// draw (`Record View#draw()`).
    pub frames: u32,
    /// Recomposer passes.
    pub passes: u32,
    /// Composable runs when the app names them, else compositions recomposed.
    pub updates: u64,
    /// Outermost time in the composition phase (recompose and apply changes), every thread.
    pub update_ms: f64,
    /// Sections the Compose runtime or its UI layer wrote (`Recomposer:`, `Compose:`,
    /// `AndroidOwner:`), on any thread: zero from an app that drew frames means it doesn't use
    /// Compose, or nothing in its Compose UI changed, or its sections aren't recorded.
    pub compose_sections: u32,
    /// Whether per-composable events were found (`nodes` is then every composable that ran).
    pub named: bool,
    /// Most updates first, at most `top`.
    pub nodes: Vec<Node>,
    pub truncated: u32,
    /// The frames that did update work, in time order.
    pub per_frame: Vec<Frame>,
    pub limits: Vec<String>,
}

/// How many causes a node keeps.
const MAX_CAUSES: usize = 5;

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// Summarizes process `pid`'s Compose updates over the capture's window: `duration_ms` from when
/// the capture began. `system` is the capture (`perfetto` with [`config`]); `in_process` the
/// trace the app wrote itself, when it has one (it may cover more time than the capture: only the
/// window counts, and it may be only the tail of that trace, whose events then name no process:
/// every event of the app's own trace is the app's). At most `top` nodes are kept.
pub fn summarize(system: &Trace, in_process: Option<&Trace>, pid: u32, duration_ms: u64, top: usize) -> Summary {
    let all = sections(&system.prints, pid);
    let start = system.start.or_else(|| Some(system.prints.first()?.ts)).unwrap_or(0);
    let window = (start, start.saturating_add(duration_ms.saturating_mul(1_000_000)));
    let inside = |t: u64| (window.0..=window.1).contains(&t);
    let sections: Vec<&Slice> = all.iter().filter(|s| inside(s.start)).collect();

    let mut summary = Summary { duration_ms, exact: !(system.lost || in_process.is_some_and(|t| t.lost)), ..Summary::default() };
    if !summary.exact {
        summary.limits.push("the trace lost events (a buffer overran): counts are a lower bound".into());
    }
    if system.compressed || in_process.is_some_and(|t| t.compressed) {
        summary.limits.push("the trace has compressed packets, which aren't read".into());
    }
    summary.passes = sections.iter().filter(|s| &*s.name == PASS).count() as u32;
    summary.compose_sections = sections.iter().filter(|s| is_compose(&s.name)).count() as u32;
    summary.limits.push("a skipped composable writes no trace section: skips aren't counted".into());
    let work: Vec<&Slice> = sections.iter().copied().filter(|s| s.outermost && is_work(&s.name)).collect();
    summary.update_ms = ms(work.iter().map(|s| s.end - s.start).sum());

    // Per-composable runs: track events of the app, from either trace.
    let captured = system.track_events.iter().filter(|e| e.pid == Some(pid)).map(|e| (0, e));
    let own = in_process.iter().flat_map(|t| &t.track_events).filter(|e| e.pid.is_none_or(|p| p == pid)).map(|e| (1, e));
    let mut runs = composables(captured.chain(own));
    runs.slices.retain(|(s, _)| inside(s.start));
    summary.named = !runs.slices.is_empty();
    if summary.named {
        summary.limits.push("composables are traced as they run: update_ms and each total_ms include the tracer's own time".into());
    }
    if let Some(map) = &runs.obfuscated {
        let id: String = map.chars().take(12).collect();
        summary.limits.push(format!(
            "the app is minified: where state was written is obfuscated (R8 map id {id}), so causes name the state's type alone"
        ));
    }

    // What counts as one update: a composable's run when the app names them, else a composition.
    let mut units: Vec<u64> = if summary.named {
        runs.slices.iter().map(|(s, _)| s.start).collect()
    } else {
        sections.iter().filter(|s| &*s.name == COMPOSE).map(|s| s.start).collect()
    };
    units.sort_unstable();
    summary.updates = units.len() as u64;

    let frames: Vec<&Slice> = sections.iter().copied().filter(|s| s.tid == pid && is_frame(&s.name)).collect();
    let draws: Vec<u64> = sections.iter().filter(|s| s.tid == pid && &*s.name == DRAW).map(|s| s.start).collect();
    for frame in frames {
        let drew = draws.partition_point(|&t| t <= frame.end) > draws.partition_point(|&t| t < frame.start);
        summary.frames += u32::from(drew);
        let updates = units.partition_point(|&t| t <= frame.end) - units.partition_point(|&t| t < frame.start);
        let from = work.partition_point(|s| s.start < frame.start);
        let spent: u64 = work[from..].iter().take_while(|s| s.start <= frame.end).map(|s| s.end - s.start).sum();
        if updates > 0 || spent > 0 {
            summary.per_frame.push(Frame { t_ms: ms(frame.start - window.0), updates: updates as u32, update_ms: ms(spent) });
        }
    }

    let mut nodes: HashMap<&str, Node> = HashMap::new();
    for (slice, causes) in &runs.slices {
        let Some((function, file, line)) = node_name(&slice.name) else { continue };
        let node = nodes.entry(&slice.name).or_insert_with(|| Node {
            name: function.into(),
            file: file.into(),
            line,
            updates: 0,
            total_ms: 0.0,
            causes: Vec::new(),
        });
        node.updates += 1;
        node.total_ms += ms(slice.end - slice.start);
        for cause in causes {
            if node.causes.len() < MAX_CAUSES && !node.causes.contains(cause) {
                node.causes.push(cause.clone());
            }
        }
    }
    let mut nodes: Vec<Node> = nodes.into_values().collect();
    nodes.sort_by(|a, b| b.updates.cmp(&a.updates).then(b.total_ms.total_cmp(&a.total_ms)).then_with(|| a.name.cmp(&b.name)));
    summary.truncated = nodes.len().saturating_sub(top) as u32;
    nodes.truncate(top);
    summary.nodes = nodes;
    summary
}

/// A section the Compose runtime, its UI layer or its lazy layouts write.
fn is_compose(name: &str) -> bool {
    ["Recomposer:", "Compose:", "AndroidOwner:", "compose:"].iter().any(|p| name.starts_with(p))
}

fn is_frame(name: &str) -> bool {
    // `Choreographer#doFrame 27163` is a frame; `Choreographer#doFrame - resynced to ...` is a note.
    name.strip_prefix(FRAME).is_some_and(|rest| !rest.starts_with(" - "))
}

#[derive(Default)]
struct Composables {
    /// Each composable run with the causes found inside it.
    slices: Vec<(Slice, Vec<String>)>,
    /// The R8 map id of a minified app, when a state write's call stack carried one.
    obfuscated: Option<String>,
}

/// Pairs the app's track events (each with the trace it came from) into composable runs, per
/// track, and attaches to each run the written state it read (the recomposition tracer's `State
/// write of ...` and `State read of ...` instants, matched by the state object's id).
fn composables<'a>(events: impl Iterator<Item = (u8, &'a TrackEvent)>) -> Composables {
    // Per track of each trace: the open slices, each with its index in `out` when it is a composable's.
    let mut open: HashMap<(u8, u64), Vec<Option<usize>>> = HashMap::new();
    let mut out: Vec<(Slice, Vec<String>)> = Vec::new();
    let mut closed: HashSet<usize> = HashSet::new();
    // State object id -> where it was last written.
    let mut written: HashMap<&str, String> = HashMap::new();
    let mut obfuscated = None;
    for (source, event) in events {
        let tid = event.tid.unwrap_or(0);
        let stack = open.entry((source, event.track)).or_default();
        match event.phase {
            Phase::Begin => {
                let index = node_name(&event.name).map(|_| {
                    let outermost = !stack.iter().any(Option::is_some);
                    out.push((Slice { tid, name: event.name.clone(), start: event.ts, end: event.ts, outermost }, Vec::new()));
                    out.len() - 1
                });
                stack.push(index);
            }
            Phase::End => {
                if let Some(Some(index)) = stack.pop() {
                    out[index].0.end = event.ts;
                    closed.insert(index);
                }
            }
            Phase::Instant => {
                if let Some((state, id)) = state_event(&event.name, "State write of ") {
                    obfuscated = obfuscated.or_else(|| r8_map_id(&event.stack));
                    written.insert(id, written_at(state, &event.stack));
                } else if let Some((_, id)) = state_event(&event.name, "State read of ")
                    && let Some(cause) = written.get(id)
                    && let Some(index) = stack.iter().rev().find_map(|i| *i)
                    && !out[index].1.contains(cause)
                {
                    out[index].1.push(cause.clone());
                }
            }
        }
    }
    // A run still open when the trace ended has no duration to report.
    let mut index = 0;
    out.retain(|_| {
        index += 1;
        closed.contains(&(index - 1))
    });
    Composables { slices: out, obfuscated }
}

/// `State write of MutableIntState(value=2)@40499906` -> (`MutableIntState`, `40499906`).
fn state_event<'a>(name: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let (state, id) = name.strip_prefix(prefix)?.rsplit_once('@')?;
    Some((state.split('(').next().unwrap_or(state), id))
}

/// R8 names a minified class's source file `r8-map-id-<hash>`, for retracing: the hash, when any
/// frame of `stack` has one.
fn r8_map_id(stack: &[StackFrame]) -> Option<String> {
    stack.iter().find_map(|f| f.file.as_deref()?.strip_prefix("r8-map-id-").map(str::to_owned))
}

/// `MutableIntState written at com.example.Screen$1.invokeSuspend (Screen.kt:66)`: the first
/// frame of the write's call stack that is the app's own, not the runtime's or the platform's.
/// A minified app's frames can't be told apart (the libraries' are renamed too): the state alone.
fn written_at(state: &str, stack: &[StackFrame]) -> String {
    if r8_map_id(stack).is_some() {
        return format!("{state} written");
    }
    const LIBRARY: [&str; 9] = ["androidx.", "kotlin.", "kotlinx.", "java.", "javax.", "android.", "dalvik.", "com.android.", "sun."];
    match stack.iter().find(|f| !LIBRARY.iter().any(|p| f.function.starts_with(p))) {
        Some(frame) => match (&frame.file, frame.line) {
            (Some(file), Some(line)) if line > 0 => format!("{state} written at {} ({file}:{line})", frame.function),
            _ => format!("{state} written at {}", frame.function),
        },
        None => format!("{state} written"),
    }
}

#[cfg(test)]
mod tests;
