//! ART method traces (`am profile start`, `Debug.startMethodTracing`), read on the host, and the
//! composables in them.
//!
//! Two layouts carry the same records. Both are little-endian.
//!
//! **Classic** (written at the end of a trace): text, then binary.
//!
//! ```text
//! *version\n3\n key=value lines (clock=dual|thread-cpu|wall, data-file-overflow=…)
//! *threads\n <id>\t<name> lines
//! *methods\n 0x<id>\t<class>\t<method>\t<signature>\t<file> lines
//! *end\n
//! "SLOW" u16 version  u16 offset-to-records  u64 start-µs  [v3: u16 record-size]  padding
//! records: thread (u8 in v1, else u16)  u32 method-id|action  u32 time [u32 second time]
//! ```
//!
//! **Streaming** (`--streaming`, written as the app runs): the binary header first, with
//! `0xF0 | version`, then records; a record whose thread id is 0 is in-band data instead:
//! `u8 1, u16 length, a *methods line` (a method, before its first record), `u8 2, u16 id, u16
//! length, name` (a thread), `u8 3, u32 length, text` (the classic text section, at the end).
//!
//! An action is the method id's low two bits: 0 enter, 1 exit, 2 unwound by an exception. With
//! `clock=dual` (the default) a record has the thread's CPU time and then the wall time, both as
//! differences from the trace's start; times here are the first of them.
//!
//! [`composables`] turns a trace into per-composable calls, skips and inclusive time. A
//! composable is told from any other method by its signature: the Compose compiler ends every
//! composable's parameters with the `Composer` and one or more `int`s (`…Composer;I)V`).

use std::collections::HashMap;
use std::io::{self, BufRead, Read};

const MAGIC: &[u8; 4] = b"SLOW";
const COMPOSER: &str = "Landroidx/compose/runtime/Composer;";
/// The runtime's own wrapper around every composable lambda: it starts the lambda's group and
/// calls the lambda, whose body is the node.
const LAMBDA_IMPL: &str = "androidx.compose.runtime.internal.ComposableLambdaImpl";

/// What a record says its method did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Enter,
    Exit,
    /// Left by an exception passing through.
    Unwind,
}

/// One piece of a trace, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// A `key=value` line of the text section (`clock`, `data-file-overflow`, …).
    Header { key: &'a str, value: &'a str },
    Thread { id: u16, name: &'a str },
    Method { id: u32, class: &'a str, name: &'a str, signature: &'a str, file: &'a str },
    /// `time` is the record's first clock, `second` its second when it has two (dual: thread CPU
    /// then wall).
    Record { thread: u16, method: u32, action: Action, time: u32, second: Option<u32> },
}

/// How a trace ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct End {
    pub records: u64,
    /// The file stops inside a record or an in-band block: the app died, or the file was copied
    /// while it was still being written.
    pub cut_short: bool,
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// Reads exactly `buf`, or says the input ended first (`Ok(false)`, with nothing useful in `buf`).
fn fill(r: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut have = 0;
    while have < buf.len() {
        match r.read(&mut buf[have..]) {
            Ok(0) => return Ok(false),
            Ok(n) => have += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// One `*methods` line, as an event.
fn method_line(line: &str) -> Option<Event<'_>> {
    let mut f = line.trim_end_matches(['\n', '\r']).split('\t');
    let id = u32::from_str_radix(f.next()?.strip_prefix("0x")?, 16).ok()?;
    let (class, name, signature) = (f.next()?, f.next()?, f.next()?);
    Some(Event::Method { id, class, name, signature, file: f.next().unwrap_or("") })
}

/// The text section (classic: before `*end`; streaming: the summary block), as events.
fn text_section(text: &str, sink: &mut dyn FnMut(Event<'_>)) {
    let mut section = "";
    for line in text.lines() {
        if let Some(name) = line.strip_prefix('*') {
            section = name;
            continue;
        }
        match section {
            "version" => {
                if let Some((key, value)) = line.split_once('=') {
                    sink(Event::Header { key, value });
                }
            }
            "threads" => {
                if let Some((id, name)) = line.split_once('\t').and_then(|(id, name)| Some((id.parse().ok()?, name))) {
                    sink(Event::Thread { id, name });
                }
            }
            "methods" => {
                if let Some(method) = method_line(line) {
                    sink(method);
                }
            }
            _ => {}
        }
    }
}

/// The binary header after its magic: (version, streaming, record size, bytes of it still unread).
fn binary_header(r: &mut impl Read) -> io::Result<(u16, bool, usize)> {
    let mut head = [0u8; 12];
    if !fill(r, &mut head)? {
        return Err(bad("the trace ends inside its header"));
    }
    let (raw, offset) = (le16(&head[0..2]), usize::from(le16(&head[2..4])));
    let streaming = raw & 0xf0 == 0xf0;
    let version = raw & 0x0f;
    let mut read = 16;
    let record = match version {
        1 => 9,
        2 => 10,
        3 => {
            let mut size = [0u8; 2];
            if !fill(r, &mut size)? {
                return Err(bad("the trace ends inside its header"));
            }
            read += 2;
            usize::from(le16(&size))
        }
        v => return Err(bad(format!("method trace version {v} is not one this reads (1 to 3)"))),
    };
    if offset < read || !(9..=64).contains(&record) {
        return Err(bad("the trace's header is damaged"));
    }
    let mut padding = vec![0u8; offset - read];
    if !fill(r, &mut padding)? {
        return Err(bad("the trace ends inside its header"));
    }
    Ok((version, streaming, record))
}

/// Reads a trace from `input`, handing each piece to `sink` in file order.
pub fn read(mut input: impl BufRead, sink: &mut dyn FnMut(Event<'_>)) -> io::Result<End> {
    let mut magic = [0u8; 4];
    if !fill(&mut input, &mut magic)? {
        return Err(bad("not a method trace: it is empty"));
    }
    if &magic != MAGIC {
        // Classic: text up to `*end`, then the binary part.
        if &magic != b"*ver" {
            return Err(bad("not a method trace (it starts with neither `*version` nor `SLOW`)"));
        }
        let mut text = magic.to_vec();
        loop {
            let before = text.len();
            if input.read_until(b'\n', &mut text)? == 0 {
                return Err(bad("the trace ends before its `*end` line"));
            }
            if &text[before..] == b"*end\n" {
                text.truncate(before);
                break;
            }
        }
        text_section(&String::from_utf8_lossy(&text), sink);
        if !fill(&mut input, &mut magic)? || &magic != MAGIC {
            return Err(bad("no `SLOW` records after the trace's `*end` line"));
        }
    }
    let (version, streaming, size) = binary_header(&mut input)?;
    let thread_bytes = if version == 1 { 1 } else { 2 };
    let mut end = End::default();
    let mut record = vec![0u8; size];
    let mut block = Vec::new();
    loop {
        if !fill(&mut input, &mut record[..thread_bytes])? {
            return Ok(end);
        }
        let thread = if version == 1 { u16::from(record[0]) } else { le16(&record) };
        if streaming && thread == 0 {
            // In-band data: an opcode, then a block whose length it gives.
            let mut op = [0u8; 1];
            let mut lengths = [0u8; 4];
            let whole = fill(&mut input, &mut op)?
                && match op[0] {
                    1 => fill(&mut input, &mut lengths[..2])?,
                    2 | 3 => fill(&mut input, &mut lengths)?,
                    other => return Err(bad(format!("unknown block {other} in a streaming trace"))),
                };
            let (id, length) = match op[0] {
                1 => (0, usize::from(le16(&lengths))),
                2 => (le16(&lengths), usize::from(le16(&lengths[2..]))),
                _ => (0, le32(&lengths) as usize),
            };
            block.resize(length, 0);
            if !whole || !fill(&mut input, &mut block)? {
                end.cut_short = true;
                return Ok(end);
            }
            let text = String::from_utf8_lossy(&block);
            match op[0] {
                1 => {
                    if let Some(method) = method_line(&text) {
                        sink(method);
                    }
                }
                2 => sink(Event::Thread { id, name: &text }),
                _ => text_section(&text, sink),
            }
            continue;
        }
        if !fill(&mut input, &mut record[thread_bytes..])? {
            end.cut_short = true;
            return Ok(end);
        }
        let rest = &record[thread_bytes..];
        let word = le32(rest);
        let action = match word & 3 {
            0 => Action::Enter,
            1 => Action::Exit,
            _ => Action::Unwind,
        };
        let second = (rest.len() >= 12).then(|| le32(&rest[8..]));
        sink(Event::Record { thread, method: word & !3, action, time: le32(&rest[4..]), second });
        end.records += 1;
    }
}

/// One composable in a trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Composable {
    /// The declaring class, dotted (`dev.example.MainKt`).
    pub class: String,
    pub method: String,
    pub signature: String,
    /// The class's source file, as the trace names it.
    pub file: String,
    /// A lambda's body rather than a named function.
    pub lambda: bool,
    /// Times it was called.
    pub calls: u64,
    /// Calls that skipped the body (it called the composer's `skipToGroupEnd` itself).
    pub skips: u64,
    /// Calls that started a restart group: 0 for a composable that isn't restartable.
    pub starts: u64,
    /// Time inside it and everything it called, in the trace's first clock (µs).
    pub inclusive_us: u64,
}

impl Composable {
    /// Times the body ran.
    pub fn updates(&self) -> u64 {
        self.calls.saturating_sub(self.skips)
    }
}

/// One `Recomposer.performRecompose` call: one composition recomposed in one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    /// When it began, in the trace's wall clock (its second clock; the first when it has one).
    pub at: u32,
    /// Composable bodies that ran in it.
    pub updates: u32,
    /// Its length in the trace's first clock (µs).
    pub micros: u32,
}

/// What a trace says about composables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub records: u64,
    pub methods: usize,
    pub cut_short: bool,
    /// The trace's own `data-file-overflow=true`: its buffer filled and records were lost.
    pub overflow: bool,
    /// `clock=` from the trace (`dual`, `thread-cpu`, `wall`); empty when it didn't say.
    pub clock: String,
    /// The trace has `androidx.compose.runtime.Composer` in some signature: a Compose app whose
    /// names R8 did not rename.
    pub compose_seen: bool,
    /// Composables that were called, most calls first.
    pub composables: Vec<Composable>,
    /// Recomposer passes, by when they began.
    pub passes: Vec<Pass>,
    /// Time inside outermost composable calls, over all threads (µs of the first clock).
    pub compose_us: u64,
    /// The smallest and largest wall-clock values seen.
    pub wall: Option<(u32, u32)>,
}

/// Whether a JVM signature is a composable's: its parameters end with the `Composer` and then
/// only `int`s (`$changed`, more of them for many parameters, `$default`).
pub fn is_composable_signature(signature: &str) -> bool {
    let Some(params) = signature.strip_prefix('(').and_then(|s| s.split_once(')')).map(|(params, _)| params) else { return false };
    let Some(at) = params.rfind(COMPOSER) else { return false };
    let tail = &params[at + COMPOSER.len()..];
    !tail.is_empty() && tail.bytes().all(|b| b == b'I')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Other,
    Composable,
    /// A composable-shaped method that is the runtime's plumbing, not a node.
    Plumbing,
    /// `ComposableLambdaImpl.invoke`: the runtime's wrapper that starts a lambda's group and calls
    /// the lambda.
    LambdaImpl,
    /// A lambda class's erased `invoke(Object, …)Object`. Called by the wrapper it is the lambda:
    /// its body when R8 inlined the typed `invoke` into it, else a step on the way to the body.
    Bridge,
    Start,
    Skip,
    Recompose,
}

struct MethodInfo {
    kind: Kind,
    class: String,
    name: String,
    signature: String,
    file: String,
    calls: u64,
    skips: u64,
    starts: u64,
    inclusive: u64,
}

/// A call in progress.
struct Frame {
    method: u32,
    entered: u32,
    skipped: bool,
    started: bool,
    /// Composables it called directly, and the first of them.
    children: u32,
    first_child: u32,
    kind: Kind,
}

#[derive(Default)]
struct ThreadState {
    stack: Vec<Frame>,
    /// How many composable-shaped frames are on the stack, and when the outermost was entered.
    depth: u32,
    outer_entered: u32,
    /// The pass in progress: its index in `passes`.
    pass: Option<usize>,
    /// Erased `invoke`s that were entered from somewhere other than the lambda wrapper: ordinary
    /// function calls, whose exits must not be taken for a lambda's.
    ignored: Vec<u32>,
}

/// `X$lambda$3` is the restart callback of `X` when all it does is call `X` again: the compiler
/// writes one per restartable composable, with a composable's own signature.
fn restarts(lambda: &str, callee: &str) -> bool {
    lambda.split_once("$lambda$").is_some_and(|(enclosing, n)| enclosing == callee && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `invoke(Object, Object, …)Object` with at least two parameters: what a `Function2` and up
/// looks like once its types are erased.
fn is_erased_invoke(name: &str, signature: &str) -> bool {
    const OBJECT: &str = "Ljava/lang/Object;";
    let Some(params) = signature.strip_prefix('(').and_then(|s| s.strip_suffix(")Ljava/lang/Object;")) else { return false };
    name == "invoke" && params.len() >= 2 * OBJECT.len() && params.len() % OBJECT.len() == 0 && params.matches(OBJECT).count() * OBJECT.len() == params.len()
}

/// Whether a bridge that called only `callee` merely forwarded to the lambda's body: the typed
/// `invoke` of its own class, or the static method a desugared lambda's body lives in.
fn forwards(bridge: &MethodInfo, callee: &MethodInfo) -> bool {
    (callee.name == "invoke" && callee.class == bridge.class) || callee.name.contains("$lambda$") || callee.name.contains("lambda-")
}

#[derive(Default)]
struct Collector {
    methods: HashMap<u32, MethodInfo>,
    threads: HashMap<u16, ThreadState>,
    summary: Summary,
}

impl Collector {
    fn method(&mut self, id: u32, class: &str, name: &str, signature: &str, file: &str) {
        let runtime = class.starts_with("androidx.compose.runtime.");
        // The composer itself (`ComposerImpl`, `GapComposer`, `LinkComposer`), not the slot
        // reader and writer, which have a `skipToGroupEnd` of their own.
        let composer = runtime && class.rsplit('.').next().is_some_and(|simple| simple.contains("Composer"));
        let kind = if composer && name == "startRestartGroup" {
            Kind::Start
        } else if composer && name == "skipToGroupEnd" {
            Kind::Skip
        } else if class == "androidx.compose.runtime.Recomposer" && name == "performRecompose" {
            Kind::Recompose
        } else if is_erased_invoke(name, signature) && class != LAMBDA_IMPL {
            Kind::Bridge
        } else if !is_composable_signature(signature) {
            Kind::Other
        } else if class == LAMBDA_IMPL {
            Kind::LambdaImpl
        } else if name.starts_with("access$") {
            Kind::Plumbing
        } else {
            Kind::Composable
        };
        self.summary.compose_seen |= signature.contains(COMPOSER);
        // A streaming trace names its methods again in its closing summary: keep the counts.
        self.methods.entry(id).or_insert_with(|| MethodInfo {
            kind,
            class: class.to_owned(),
            name: name.to_owned(),
            signature: signature.to_owned(),
            file: file.to_owned(),
            calls: 0,
            skips: 0,
            starts: 0,
            inclusive: 0,
        });
    }

    fn kind(&self, method: u32) -> Kind {
        self.methods.get(&method).map_or(Kind::Other, |m| m.kind)
    }

    fn record(&mut self, thread: u16, method: u32, action: Action, time: u32, second: Option<u32>) {
        let wall = second.unwrap_or(time);
        // Threads flush their records in batches, so file order is time order only within a thread.
        self.summary.wall = Some(self.summary.wall.map_or((wall, wall), |(first, last)| (first.min(wall), last.max(wall))));
        let kind = self.kind(method);
        if kind == Kind::Other {
            return;
        }
        let state = self.threads.entry(thread).or_default();
        if action == Action::Enter {
            match kind {
                Kind::Start | Kind::Skip => {
                    // The caller is the frame on top, when it is a composable.
                    if let Some(top) = state.stack.last_mut() {
                        if kind == Kind::Start {
                            top.started = true;
                        } else {
                            top.skipped = true;
                        }
                    }
                }
                Kind::Recompose => {
                    state.pass = Some(self.summary.passes.len());
                    self.summary.passes.push(Pass { at: wall, updates: 0, micros: time });
                }
                _ => {
                    if kind == Kind::Bridge && state.stack.last().is_none_or(|top| top.kind != Kind::LambdaImpl) {
                        state.ignored.push(method);
                        return;
                    }
                    if kind == Kind::Composable
                        && let Some(top) = state.stack.last_mut()
                    {
                        if top.children == 0 {
                            top.first_child = method;
                        }
                        top.children += 1;
                    }
                    if state.depth == 0 {
                        state.outer_entered = time;
                    }
                    state.depth += 1;
                    state.stack.push(Frame { method, entered: time, skipped: false, started: false, children: 0, first_child: 0, kind });
                }
            }
            return;
        }
        match kind {
            Kind::Start | Kind::Skip => {}
            Kind::Recompose => {
                if let Some(pass) = state.pass.take().and_then(|i| self.summary.passes.get_mut(i)) {
                    pass.micros = time.wrapping_sub(pass.micros);
                }
            }
            _ => {
                if kind == Kind::Bridge && state.ignored.last() == Some(&method) {
                    state.ignored.pop();
                    return;
                }
                // An exit for a call that began before the trace did has no frame: skip it.
                let Some(at) = state.stack.iter().rposition(|f| f.method == method) else { return };
                // Frames above it were left without an exit record (an exception): close them too.
                while state.stack.len() > at {
                    let Some(frame) = state.stack.pop() else { break };
                    state.depth = state.depth.saturating_sub(1);
                    if state.depth == 0 {
                        self.summary.compose_us += u64::from(time.wrapping_sub(state.outer_entered));
                    }
                    let pass = state.pass;
                    Self::close(&mut self.methods, &mut self.summary.passes, pass, &frame, time);
                }
            }
        }
    }

    /// Counts a finished call.
    fn close(methods: &mut HashMap<u32, MethodInfo>, passes: &mut [Pass], pass: Option<usize>, frame: &Frame, time: u32) {
        let passes_through = (frame.children == 1).then(|| methods.get(&frame.first_child)).flatten().is_some_and(|callee| {
            methods.get(&frame.method).is_some_and(|m| if m.kind == Kind::Bridge { forwards(m, callee) } else { restarts(&m.name, &callee.name) })
        });
        let Some(method) = methods.get_mut(&frame.method) else { return };
        if !matches!(method.kind, Kind::Composable | Kind::Bridge) || passes_through {
            return;
        }
        method.calls += 1;
        method.skips += u64::from(frame.skipped);
        method.starts += u64::from(frame.started);
        method.inclusive += u64::from(time.wrapping_sub(frame.entered));
        if !frame.skipped
            && let Some(pass) = pass.and_then(|i| passes.get_mut(i))
        {
            pass.updates += 1;
        }
    }

    fn finish(mut self, end: End) -> Summary {
        // Calls still running when the trace stopped were called: count them, with no time.
        for state in self.threads.values_mut() {
            while let Some(frame) = state.stack.pop() {
                Self::close(&mut self.methods, &mut self.summary.passes, None, &frame, frame.entered);
            }
        }
        self.summary.passes.sort_by_key(|p| p.at);
        self.summary.records = end.records;
        self.summary.cut_short = end.cut_short;
        self.summary.methods = self.methods.len();
        let mut composables: Vec<Composable> = self
            .methods
            .into_values()
            .filter(|m| m.calls > 0)
            .map(|m| Composable {
                lambda: m.name.contains("$lambda$") || (m.name == "invoke" && m.class.contains('$')),
                class: m.class,
                method: m.name,
                signature: m.signature,
                file: m.file,
                calls: m.calls,
                skips: m.skips,
                starts: m.starts,
                inclusive_us: m.inclusive,
            })
            .collect();
        composables.sort_by(|a, b| (b.calls, &a.class, &a.method, &a.signature).cmp(&(a.calls, &b.class, &b.method, &b.signature)));
        self.summary.composables = composables;
        self.summary
    }
}

/// Reads a trace and sums up its composables.
pub fn composables(input: impl BufRead) -> io::Result<Summary> {
    let mut collector = Collector::default();
    let end = read(input, &mut |event| match event {
        Event::Header { key: "clock", value } => value.clone_into(&mut collector.summary.clock),
        Event::Header { key: "data-file-overflow", value } => collector.summary.overflow = value == "true",
        Event::Header { .. } | Event::Thread { .. } => {}
        Event::Method { id, class, name, signature, file } => collector.method(id, class, name, signature, file),
        Event::Record { thread, method, action, time, second } => collector.record(thread, method, action, time, second),
    })?;
    Ok(collector.finish(end))
}

/// How many µs one unit of a trace's wall clock is, judged against the window the caller knows it
/// covered. The format says µs; the API 36 arm64 guest this was built on wrote milliseconds
/// (6,552 units for a 7 s trace), so the unit is chosen by which of the two fits `window_us`.
pub fn wall_unit_us(span: u32, window_us: u64) -> u64 {
    let as_micros = u64::from(span).abs_diff(window_us);
    let as_millis = (u64::from(span) * 1000).abs_diff(window_us);
    if as_millis < as_micros { 1000 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample app's scripted interaction (`tests/compose-sample`, #722), traced with `am
    /// profile start --streaming` on an API 36 guest while the inspector agent counted the same
    /// window, and cut down to the methods that matter (docs/research/method-trace-trim.py).
    const STREAMING: &[u8] = include_bytes!("../testdata/method-trace-sample-streaming-api36.trace");
    /// The inspector agent's report of that same window.
    const INSPECTOR: &str = include_str!("../testdata/method-trace-sample-streaming-api36.inspector.txt");
    /// Three counter taps traced without `--streaming` on the same guest, cut down the same way.
    const CLASSIC: &[u8] = include_bytes!("../testdata/method-trace-sample-classic-api36.trace");

    fn named<'a>(s: &'a Summary, method: &str) -> &'a Composable {
        s.composables.iter().find(|c| c.method == method).unwrap_or_else(|| panic!("no composable {method}"))
    }

    #[test]
    fn a_streaming_trace_gives_the_sample_apps_calls_skips_and_time() {
        let s = composables(STREAMING).expect("trace");
        assert!(!s.cut_short && !s.overflow && s.compose_seen);
        assert_eq!((s.records, s.clock.as_str()), (15_486, "dual"));
        let counts = |method: &str| {
            let c = named(&s, method);
            (c.calls, c.starts, c.skips, c.updates())
        };
        assert_eq!(counts("Screen"), (12, 12, 0, 12));
        assert_eq!(counts("CounterLabel"), (12, 12, 2, 10));
        assert_eq!(counts("StaticLabel"), (12, 12, 12, 0));
        assert_eq!(counts("StableLabel"), (12, 12, 12, 0));
        assert_eq!(counts("UnstableLabel"), (12, 12, 0, 12));
        assert_eq!(counts("TapButton"), (24, 24, 24, 0));
        assert_eq!(counts("AnimationSlot"), (12, 12, 10, 2));
        assert_eq!(counts("Pulse"), (131, 131, 0, 131));
        assert_eq!(counts("PulseBar"), (131, 131, 0, 131));
        // Not restartable, so no restart group, and still a call: the inspector can't see these.
        assert_eq!(counts("rememberInfiniteTransition"), (131, 0, 0, 131));
        // A lambda's body is a node of its own; the runtime's wrapper around it is not.
        let row = named(&s, "lambda__1516751211$lambda$0");
        assert!(row.lambda);
        assert_eq!((row.calls, row.skips), (24, 0));
        assert!(!s.composables.iter().any(|c| c.class == LAMBDA_IMPL || c.method.starts_with("access$")));
        // `Screen$lambda$7` only calls Screen again: the restart callback, not a composable.
        assert!(!s.composables.iter().any(|c| c.method == "Screen$lambda$7"));
        // Time is inclusive: Screen holds its children's.
        let (screen, label) = (named(&s, "Screen"), named(&s, "CounterLabel"));
        assert_eq!((screen.inclusive_us, label.inclusive_us), (105_209, 55_268));
        assert_eq!(screen.file, "MainActivity.kt");
        assert!(s.compose_us >= screen.inclusive_us);
    }

    /// The same window, counted two ways: every restartable composable has the same starts and
    /// skips in the trace as in the inspector agent's report.
    #[test]
    fn the_trace_and_the_inspector_agent_agree_on_every_start_and_skip() {
        let s = composables(STREAMING).expect("trace");
        let mut compared = 0;
        for line in INSPECTOR.lines().filter(|l| l.starts_with("node fn ")) {
            let f: Vec<&str> = line.split(' ').collect();
            let (starts, skips, class, method, signature) = (f[2], f[3], f[5], f[6], f[7]);
            let class = class.trim_start_matches('L').trim_end_matches(';').replace('/', ".");
            let traced = s
                .composables
                .iter()
                .find(|c| c.class == class && c.method == method && c.signature == signature)
                .unwrap_or_else(|| panic!("{class}.{method} is in the inspector's report and not in the trace"));
            assert_eq!((traced.starts.to_string().as_str(), traced.skips.to_string().as_str()), (starts, skips), "{class}.{method}");
            compared += 1;
        }
        assert_eq!(compared, 21);
        // Lambdas: the agent counts a lambda's starts, the trace its body's calls. The same number.
        for line in INSPECTOR.lines().filter(|l| l.starts_with("node lambda ")) {
            let f: Vec<&str> = line.split(' ').collect();
            let traced = named(&s, f[6]);
            assert_eq!((traced.calls.to_string().as_str(), traced.skips.to_string().as_str()), (f[2], f[3]), "{}", f[6]);
        }
    }

    #[test]
    fn recomposer_passes_come_out_in_order_with_their_updates() {
        let s = composables(STREAMING).expect("trace");
        // The 12 recompositions of Screen (the one that turned the animation on composed Pulse for
        // the first time) and one pass for each of Pulse's 130 recompositions.
        assert_eq!(s.passes.len(), 142);
        assert!(s.passes.windows(2).all(|w| w[0].at <= w[1].at));
        assert!(s.passes.iter().all(|p| p.updates > 0), "a pass recomposes something");
        let in_passes: u64 = s.passes.iter().map(|p| u64::from(p.updates)).sum();
        let all: u64 = s.composables.iter().map(Composable::updates).sum();
        // Rows composed while the list scrolls are subcompositions, outside any Recomposer pass.
        assert!(in_passes < all && in_passes > all / 2, "{in_passes} of {all}");
        let (first, last) = s.wall.expect("wall");
        // 9.2 s of wall time, written in milliseconds by this guest.
        assert_eq!(wall_unit_us(last - first, 9_200_000), 1000);
        assert_eq!(wall_unit_us(9_100_000, 9_200_000), 1);
    }

    #[test]
    fn a_classic_trace_reads_the_same_way() {
        let s = composables(CLASSIC).expect("trace");
        assert_eq!((s.records, s.clock.as_str(), s.overflow, s.cut_short), (546, "dual", false, false));
        let screen = named(&s, "Screen");
        assert_eq!((screen.calls, screen.starts, screen.skips), (3, 3, 0));
        assert_eq!(named(&s, "StaticLabel").skips, 3);
        assert_eq!(named(&s, "TapButton").calls, 6);
    }

    #[test]
    fn events_arrive_in_file_order() {
        let mut methods = 0;
        let mut first_record = None;
        let mut threads = Vec::new();
        let end = read(STREAMING, &mut |event| match event {
            Event::Thread { id, name } => threads.push((id, name.to_owned())),
            Event::Method { .. } => methods += 1,
            Event::Record { thread, method, action, time, second } => {
                first_record.get_or_insert((thread, method, action, time, second.is_some()));
            }
            Event::Header { .. } => {}
        })
        .expect("read");
        assert_eq!(end, End { records: 15_486, cut_short: false });
        assert_eq!(threads.first(), Some(&(1, "main".to_owned())));
        // Each method once in-band and once more in the closing summary.
        assert_eq!(methods, 71 * 2);
        let (thread, _, action, _, dual) = first_record.expect("a record");
        assert_eq!((thread, action, dual), (1, Action::Enter, true));
    }

    #[test]
    fn a_trace_cut_mid_record_keeps_what_came_before() {
        let whole = composables(STREAMING).expect("trace");
        let cut = composables(&STREAMING[..STREAMING.len() / 2 + 3]).expect("cut trace");
        assert!(cut.cut_short);
        assert!(cut.records > 0 && cut.records < whole.records);
        assert!(!cut.composables.is_empty());
        // A classic trace cut inside its records, the same.
        let cut = composables(&CLASSIC[..CLASSIC.len() - 5]).expect("cut classic");
        assert!(cut.cut_short);
        assert_eq!(cut.records, 545);
    }

    #[test]
    fn what_is_not_a_trace_is_refused() {
        let err = |bytes: &[u8]| composables(bytes).expect_err("an error").to_string();
        assert_eq!(err(b""), "not a method trace: it is empty");
        assert_eq!(err(b"hello world"), "not a method trace (it starts with neither `*version` nor `SLOW`)");
        assert_eq!(err(b"*version\n3\n*threads\n"), "the trace ends before its `*end` line");
        assert_eq!(err(b"*version\n3\n*end\nnope"), "no `SLOW` records after the trace's `*end` line");
        assert_eq!(err(b"SLOW\x03\x00"), "the trace ends inside its header");
        assert_eq!(err(b"SLOW\x07\x00\x20\x00\0\0\0\0\0\0\0\0"), "method trace version 7 is not one this reads (1 to 3)");
        assert_eq!(err(b"SLOW\x03\x00\x04\x00\0\0\0\0\0\0\0\0\x0e\x00"), "the trace's header is damaged");
        let mut unknown = b"SLOW\xf3\x00\x12\x00\0\0\0\0\0\0\0\0\x0e\x00".to_vec();
        unknown.extend_from_slice(&[0, 0, 9]);
        assert_eq!(err(&unknown), "unknown block 9 in a streaming trace");
    }

    /// Versions 1 and 2 (one clock; a one-byte thread id in version 1), built by hand: API 29+
    /// guests write version 3, so there is no recorded one.
    #[test]
    fn older_versions_with_one_clock_read() {
        let text = "*version\n2\nclock=wall\n*threads\n1\tmain\n*methods\n0x10\tx.MainKt\tA\t(Landroidx/compose/runtime/Composer;I)V\tMain.kt\n*end\n";
        let record = |thread: &[u8], word: u32, time: u32| [thread, &word.to_le_bytes()[..], &time.to_le_bytes()[..]].concat();
        let mut v2 = text.as_bytes().to_vec();
        v2.extend_from_slice(b"SLOW\x02\x00\x10\x00\0\0\0\0\0\0\0\0");
        v2.extend(record(&[1, 0], 0x10, 100));
        v2.extend(record(&[1, 0], 0x11, 350));
        let s = composables(&v2[..]).expect("v2");
        assert_eq!((s.records, s.clock.as_str()), (2, "wall"));
        assert_eq!((s.composables[0].calls, s.composables[0].inclusive_us), (1, 250));
        assert_eq!(s.wall, Some((100, 350)));

        let mut v1 = text.replace("\n2\n", "\n1\n").into_bytes();
        v1.extend_from_slice(b"SLOW\x01\x00\x10\x00\0\0\0\0\0\0\0\0");
        v1.extend(record(&[1], 0x10, 5));
        // Unwound by an exception: the call still ended.
        v1.extend(record(&[1], 0x12, 9));
        let s = composables(&v1[..]).expect("v1");
        assert_eq!((s.composables[0].calls, s.composables[0].inclusive_us), (1, 4));
    }

    #[test]
    fn a_composable_is_told_by_its_signature() {
        assert!(is_composable_signature("(Landroidx/compose/runtime/Composer;I)V"));
        assert!(is_composable_signature("(ILjava/lang/String;Landroidx/compose/runtime/Composer;II)V"));
        assert!(is_composable_signature("(Landroidx/compose/runtime/Composer;I)Ljava/lang/Object;"));
        assert!(is_composable_signature("(Lx/A;Landroidx/compose/runtime/Composer;III)J"));
        // The runtime's helpers take the composer first, or more after the ints.
        assert!(!is_composable_signature("(Landroidx/compose/runtime/Composer;ILjava/lang/String;)V"));
        assert!(!is_composable_signature("(Landroidx/compose/runtime/Composer;)V"));
        assert!(!is_composable_signature("(I)Landroidx/compose/runtime/Composer;"));
        assert!(!is_composable_signature("()V"));
        assert!(!is_composable_signature("(Luo;I)V"), "R8 renamed the composer: nothing to tell it by");
        assert!(is_erased_invoke("invoke", "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;"));
        assert!(is_erased_invoke("invoke", "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;"));
        assert!(!is_erased_invoke("invoke", "(Ljava/lang/Object;)Ljava/lang/Object;"), "a Function1 is no composable lambda");
        assert!(!is_erased_invoke("invoke", "(Ljava/lang/Object;I)Ljava/lang/Object;"));
        assert!(!is_erased_invoke("call", "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;"));
        assert!(restarts("Screen$lambda$7", "Screen"));
        assert!(!restarts("Screen$lambda$7", "Other"));
        assert!(!restarts("Screen$lambda$6$0$0", "Screen"));
        assert!(!restarts("Screen", "Screen"));
    }

    /// The three shapes a composable lambda has in a trace, built by hand from what the sample
    /// (Compose 1.8 and 1.13) and the photo picker (R8, names kept) showed: the wrapper calls the
    /// lambda class's erased `invoke`, which is the body (R8 inlined the typed one), or forwards
    /// to its typed `invoke`, or to a static method.
    #[test]
    fn a_lambda_is_one_node_however_its_class_was_compiled() {
        let object2 = "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;";
        let typed = "(Landroidx/compose/runtime/Composer;I)V";
        let text = format!(
            "*version\n3\nclock=dual\n*threads\n1\tmain\n*methods\n\
             0x10\tandroidx.compose.runtime.internal.ComposableLambdaImpl\tinvoke\t(Landroidx/compose/runtime/Composer;I)Ljava/lang/Object;\tComposableLambda.kt\n\
             0x20\tx.AppKt$Sheet$2$1\tinvoke\t{object2}\tgo/retraceme 9d91\n\
             0x30\tx.MainKt$Screen$1\tinvoke\t{object2}\tMain.kt\n\
             0x34\tx.MainKt$Screen$1\tinvoke\t{typed}\tMain.kt\n\
             0x40\tx.MainKt$$ExternalSyntheticLambda0\tinvoke\t{object2}\tD8$$SyntheticClass\n\
             0x44\tx.MainKt\tScreen$lambda$5$lambda$4\t(Landroidx/compose/runtime/Composer;I)Lkotlin/Unit;\tMain.kt\n\
             0x50\tandroidx.compose.runtime.ComposerImpl\tskipToGroupEnd\t()V\tComposer.kt\n\
             0x60\tx.MainKt\tLabel\t{typed}\tMain.kt\n*end\n"
        );
        let mut bytes = text.into_bytes();
        bytes.extend_from_slice(b"SLOW\x03\x00\x20\x00\0\0\0\0\0\0\0\0\x0e\x00");
        bytes.extend_from_slice(&[0; 14]);
        let mut time = 0u32;
        let mut record = |word: u32| {
            time += 10;
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&word.to_le_bytes());
            bytes.extend_from_slice(&time.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
        };
        // An erased invoke called by anything but the wrapper is an ordinary function call.
        for word in [0x20, 0x21] {
            record(word);
        }
        // R8: the erased invoke is the body. It skips once and runs once, calling Label.
        for word in [0x10, 0x20, 0x50, 0x51, 0x21, 0x11, 0x10, 0x20, 0x60, 0x61, 0x21, 0x11] {
            record(word);
        }
        // A lambda class: erased invoke, typed invoke, which is the body.
        for word in [0x10, 0x30, 0x34, 0x60, 0x61, 0x35, 0x31, 0x11] {
            record(word);
        }
        // A desugared lambda: the class forwards to a static method, which is the body.
        for word in [0x10, 0x40, 0x44, 0x50, 0x51, 0x45, 0x41, 0x11] {
            record(word);
        }
        let s = composables(&bytes[..]).expect("trace");
        let node = |class: &str, signature: &str| {
            let found: Vec<&Composable> = s.composables.iter().filter(|c| c.class == class && c.signature == signature).collect();
            assert_eq!(found.len(), 1, "{class} {signature}");
            (found[0].calls, found[0].skips, found[0].lambda)
        };
        assert_eq!(node("x.AppKt$Sheet$2$1", object2), (2, 1, true));
        assert_eq!(node("x.MainKt$Screen$1", typed), (1, 0, true));
        assert_eq!(node("x.MainKt", "(Landroidx/compose/runtime/Composer;I)Lkotlin/Unit;"), (1, 1, true));
        assert_eq!(node("x.MainKt", typed), (2, 0, false));
        // The wrapper and the two forwarding invokes are no nodes.
        assert_eq!(s.composables.len(), 4, "{:?}", s.composables);
    }

    #[test]
    fn calls_running_when_the_trace_stopped_and_exits_without_an_enter_are_handled() {
        let text = "*version\n3\nclock=dual\ndata-file-overflow=true\n*threads\n1\tmain\n*methods\n\
                    0x10\tx.MainKt\tA\t(Landroidx/compose/runtime/Composer;I)V\tMain.kt\n\
                    0x20\tx.MainKt\tB\t(Landroidx/compose/runtime/Composer;I)V\tMain.kt\n\
                    0x30\tandroidx.compose.runtime.ComposerImpl\tskipToGroupEnd\t()V\tComposer.kt\n\
                    0x40\tandroidx.compose.runtime.SlotReader\tskipToGroupEnd\t()V\tSlotTable.kt\n*end\n";
        let mut bytes = text.as_bytes().to_vec();
        bytes.extend_from_slice(b"SLOW\x03\x00\x20\x00\0\0\0\0\0\0\0\0\x0e\x00");
        bytes.extend_from_slice(&[0; 14]);
        let mut record = |word: u32, cpu: u32| {
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&word.to_le_bytes());
            bytes.extend_from_slice(&cpu.to_le_bytes());
            bytes.extend_from_slice(&(cpu / 1000).to_le_bytes());
        };
        record(0x21, 5); // B exits: it was entered before the trace began
        record(0x10, 10); // A
        record(0x40, 11); // the slot reader's skip is not a composable's skip
        record(0x41, 12);
        record(0x20, 20); // A calls B
        record(0x30, 21); // B skips
        record(0x31, 22);
        record(0x11, 40); // A exits with B still open: B is closed with it
        record(0x20, 50); // B again, still running at the end
        let s = composables(&bytes[..]).expect("trace");
        assert!(s.overflow);
        let (a, b) = (named(&s, "A"), named(&s, "B"));
        assert_eq!((a.calls, a.skips, a.inclusive_us), (1, 0, 30));
        assert_eq!((b.calls, b.skips, b.inclusive_us), (2, 1, 20));
        assert_eq!(s.compose_us, 30);
    }
}
