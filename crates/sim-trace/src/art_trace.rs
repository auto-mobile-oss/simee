//! ART's streaming method trace (`am profile start --streaming`, instrumentation: every method
//! entry and exit, no sampling), read on the host for `method_trace` (#723,
//! docs/research/compose-method-trace.md). Pure logic over any `Read`; a malformed or cut-off
//! trace is an error or a `truncated` result, never a panic.
//!
//! The format, all little endian (ART's `runtime/trace.cc`, version 3, as an API 36 guest writes it):
//! - A 32-byte header: `SLOW`, the version (`0xf3`: streaming, clock version 3), the offset of the
//!   data (32), the start time (u64, microseconds) and the record size (14), then padding.
//! - A stream of items. A u16 thread id of 0 escapes to an opcode byte: 1 = a new method (u16
//!   length, then `<hex id>\t<class>\t<name>\t<signature>\t<file>\n`), 2 = a new thread (u16 id,
//!   u16 length, the name), 3 = the summary, a text block (`*version`, `*threads`, `*methods`,
//!   `*end`) that ends the data. Any other thread id starts a record: u16 thread, u32 method with
//!   the action in its low two bits (0 enter, 1 exit, 2 unwind), u32 thread CPU time and u32 wall
//!   time, both in microseconds, the CPU time since that thread's first event and the wall time
//!   since the trace started. (A 10-byte record, an older writer's, has no CPU time.)

use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read};

/// The magic every trace starts with.
const MAGIC: &[u8; 4] = b"SLOW";
const HEADER_LEN: usize = 32;
/// The record sizes this reads: with and without the thread CPU time.
const RECORD_WITH_CPU: usize = 14;
const RECORD_WALL_ONLY: usize = 10;

const OP_METHOD: u8 = 1;
const OP_THREAD: u8 = 2;

/// A method the trace names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Method {
    /// The class, as ART prints it (`com.example.MainActivityKt`).
    pub class: String,
    pub name: String,
    /// The JNI signature (`(ILandroidx/compose/runtime/Composer;I)V`).
    pub signature: String,
    /// The source file, empty when the method has none.
    pub file: String,
}

impl Method {
    /// `Class.name`, the way a stack frame reads.
    pub fn qualified(&self) -> String {
        format!("{}.{}", self.class, self.name)
    }

    /// Whether this is a composable function: it takes the Compose compiler's `Composer` and is
    /// not the runtime's own code (whose methods take one too). The compiler adds that parameter
    /// to every composable, lambdas included.
    pub fn is_composable(&self) -> bool {
        self.signature.contains("Landroidx/compose/runtime/Composer;") && !is_runtime_class(&self.class)
    }
}

/// A class of the Compose runtime itself (`androidx.compose.runtime.ComposerImpl`).
fn is_runtime_class(class: &str) -> bool {
    class.strip_prefix("androidx.compose.runtime.").or_else(|| class.strip_prefix("androidx/compose/runtime/")).is_some()
}

/// What one method did over the trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodStat {
    pub method: Method,
    /// The id the trace gave it.
    pub id: u32,
    /// Entries.
    pub calls: u64,
    /// Wall time inside it and what it called, microseconds; a recursive call's time is counted once.
    pub total_us: u64,
    /// Wall time inside it alone.
    pub self_us: u64,
    /// Thread CPU time inside it and what it called, microseconds (0 without a CPU clock).
    pub cpu_us: u64,
    /// The threads that called it, by id.
    pub threads: Vec<u16>,
}

/// One thread of the trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadStat {
    pub id: u16,
    /// Empty when the trace never named it.
    pub name: String,
    /// Method entries on it.
    pub calls: u64,
}

/// How a trace ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The summary block, as the writer ends a stopped trace.
    Summary,
    /// The data ended with no summary: the capture was cut (a size cap, a killed process).
    Cut,
    /// More records than the reader's cap: the rest was not read.
    Capped,
}

/// A trace, read.
#[derive(Clone, Debug)]
pub struct Profile {
    /// The trace's start, Unix microseconds when the writer's clock says so, else its own epoch.
    pub start_us: u64,
    /// Records read (entries, exits and unwinds).
    pub records: u64,
    /// Method entries.
    pub entries: u64,
    pub unwinds: u64,
    /// Exits (and unwinds) of a call that began before the trace: counted nowhere else.
    pub orphan_exits: u64,
    /// The last wall time seen, microseconds since the start.
    pub window_us: u64,
    pub end: End,
    pub methods: Vec<MethodStat>,
    pub threads: Vec<ThreadStat>,
}

/// Why a trace can't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Fewer than a header's bytes, or not `SLOW`: not a method trace (a non-debuggable app's
    /// `am profile` writes an empty file).
    NotATrace,
    /// A method trace this reader doesn't know.
    Unsupported(String),
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotATrace => write!(f, "not an ART method trace (no `SLOW` header)"),
            Error::Unsupported(why) => write!(f, "{why}"),
            Error::Io(e) => write!(f, "reading the trace: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// One open call on a thread's stack.
struct Frame {
    method: u32,
    entered_us: u64,
    entered_cpu: u64,
    /// Wall time its callees have used.
    child_us: u64,
}

#[derive(Default)]
struct Acc {
    calls: u64,
    total_us: u64,
    self_us: u64,
    cpu_us: u64,
    threads: Vec<u16>,
}

#[derive(Default)]
struct ThreadState {
    stack: Vec<Frame>,
    /// How many frames of each method are open: a recursive call adds no time of its own.
    open: HashMap<u32, u32>,
    calls: u64,
    last_us: u64,
}

struct Reader<R> {
    input: R,
    /// The last item read. Kept from one to the next: a trace has millions, each a few bytes.
    item: Vec<u8>,
}

impl<R: Read> Reader<R> {
    /// `n` bytes, or `None` when the input ends first (cleanly or mid-item).
    fn take(&mut self, n: usize) -> Result<Option<&[u8]>, Error> {
        self.item.resize(n, 0);
        let mut filled = 0;
        while filled < n {
            match self.input.read(&mut self.item[filled..]) {
                Ok(0) => return Ok(None),
                Ok(k) => filled += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::Io(e.to_string())),
            }
        }
        Ok(Some(&self.item))
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// A method line: `<id>\t<class>\t<name>\t<signature>\t<file>`.
fn parse_method(line: &str) -> Option<(u32, Method)> {
    let mut parts = line.trim_end_matches('\n').splitn(5, '\t');
    let id = parts.next()?.trim();
    let id = u32::from_str_radix(id.strip_prefix("0x").or_else(|| id.strip_prefix("0X")).unwrap_or(id), 16).ok()?;
    let method = Method {
        class: parts.next()?.replace('/', "."),
        name: parts.next()?.to_owned(),
        signature: parts.next().unwrap_or_default().to_owned(),
        file: parts.next().unwrap_or_default().to_owned(),
    };
    Some((id, method))
}

/// Reads a trace, stopping after `max_records` records (the result says so: [`End::Capped`]).
pub fn read(input: impl Read, max_records: u64) -> Result<Profile, Error> {
    let mut r = Reader { input, item: Vec::new() };
    let header = r.take(HEADER_LEN)?.ok_or(Error::NotATrace)?;
    if &header[..4] != MAGIC {
        return Err(Error::NotATrace);
    }
    let version = u16_at(header, 4);
    // The low nibble is the format, the high one says the writer streams.
    if version & 0xf0 != 0xf0 || !(2..=3).contains(&(version & 0x0f)) {
        return Err(Error::Unsupported(format!(
            "method trace version {version:#x}: this reads the streaming format (0xf2 and 0xf3), which `am profile start --streaming` writes"
        )));
    }
    let data_at = usize::from(u16_at(header, 6));
    let start_us = u64::from_le_bytes(header[8..16].try_into().expect("8 bytes"));
    let record_len = usize::from(u16_at(header, 16));
    if record_len != RECORD_WITH_CPU && record_len != RECORD_WALL_ONLY {
        return Err(Error::Unsupported(format!(
            "method trace records of {record_len} bytes: this reads {RECORD_WALL_ONLY} and {RECORD_WITH_CPU}"
        )));
    }
    if data_at < HEADER_LEN {
        return Err(Error::Unsupported(format!("the trace's data starts at {data_at}, inside its header")));
    }
    // The header may be longer than the fixed part.
    if data_at > HEADER_LEN && r.take(data_at - HEADER_LEN)?.is_none() {
        return Err(Error::NotATrace);
    }
    let has_cpu = record_len == RECORD_WITH_CPU;

    let mut methods: HashMap<u32, Method> = HashMap::new();
    let mut names: BTreeMap<u16, String> = BTreeMap::new();
    let mut threads: BTreeMap<u16, ThreadState> = BTreeMap::new();
    let mut acc: HashMap<u32, Acc> = HashMap::new();
    let (mut records, mut entries, mut unwinds, mut orphans, mut window_us) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut end = End::Cut;

    while let Some(tid) = r.take(2)? {
        let tid = u16_at(tid, 0);
        if tid == 0 {
            let Some(op) = r.take(1)? else { break };
            match op[0] {
                OP_METHOD => {
                    let Some(len) = r.take(2)? else { break };
                    let len = usize::from(u16_at(len, 0));
                    let Some(text) = r.take(len)? else { break };
                    if let Some((id, method)) = parse_method(&String::from_utf8_lossy(text)) {
                        methods.insert(id, method);
                    }
                }
                OP_THREAD => {
                    let Some(head) = r.take(4)? else { break };
                    let (id, len) = (u16_at(head, 0), usize::from(u16_at(head, 2)));
                    let Some(text) = r.take(len)? else { break };
                    names.insert(id, String::from_utf8_lossy(text).trim_end_matches('\0').trim_end().to_owned());
                }
                // The summary (and anything this reader doesn't know) ends the data.
                _ => {
                    end = End::Summary;
                    break;
                }
            }
            continue;
        }
        let Some(rest) = r.take(record_len - 2)? else { break };
        if records >= max_records {
            end = End::Capped;
            break;
        }
        records += 1;
        let word = u32_at(rest, 0);
        let (id, action) = (word & !3, word & 3);
        let (cpu, wall) = if has_cpu { (u64::from(u32_at(rest, 4)), u64::from(u32_at(rest, 8))) } else { (0, u64::from(u32_at(rest, 4))) };
        window_us = window_us.max(wall);
        let t = threads.entry(tid).or_default();
        t.last_us = wall;
        match action {
            0 => {
                entries += 1;
                t.calls += 1;
                let a = acc.entry(id).or_default();
                a.calls += 1;
                if !a.threads.contains(&tid) {
                    a.threads.push(tid);
                }
                *t.open.entry(id).or_default() += 1;
                t.stack.push(Frame { method: id, entered_us: wall, entered_cpu: cpu, child_us: 0 });
            }
            _ => {
                if action == 2 {
                    unwinds += 1;
                }
                // An exit names the method it leaves; one that isn't on the stack began before the
                // trace did. A method that unwound through frames above it leaves them too.
                let Some(depth) = t.stack.iter().rposition(|f| f.method == id) else {
                    orphans += 1;
                    continue;
                };
                while t.stack.len() > depth {
                    close(t, &mut acc, wall, cpu);
                }
            }
        }
    }

    // What was still running when the data ended ran until the last thing the thread did.
    for t in threads.values_mut() {
        let (last, cpu) = (t.last_us, t.stack.last().map_or(0, |f| f.entered_cpu));
        while !t.stack.is_empty() {
            close(t, &mut acc, last, cpu);
        }
    }

    let mut stats: Vec<MethodStat> = acc
        .into_iter()
        .map(|(id, a)| {
            let method = methods.get(&id).cloned().unwrap_or_else(|| Method {
                class: String::new(),
                name: format!("{id:#x}"),
                signature: String::new(),
                file: String::new(),
            });
            let mut threads = a.threads;
            threads.sort_unstable();
            MethodStat { method, id, calls: a.calls, total_us: a.total_us, self_us: a.self_us, cpu_us: a.cpu_us, threads }
        })
        .collect();
    stats.sort_by(|a, b| (b.calls, a.id).cmp(&(a.calls, b.id)));
    let thread_stats =
        threads.iter().map(|(id, t)| ThreadStat { id: *id, name: names.get(id).cloned().unwrap_or_default(), calls: t.calls }).collect();
    Ok(Profile { start_us, records, entries, unwinds, orphan_exits: orphans, window_us, end, methods: stats, threads: thread_stats })
}

/// Pops the thread's top frame, which left at `wall` (and `cpu`).
fn close(t: &mut ThreadState, acc: &mut HashMap<u32, Acc>, wall: u64, cpu: u64) {
    let Some(frame) = t.stack.pop() else { return };
    let total = wall.saturating_sub(frame.entered_us);
    let open = t.open.entry(frame.method).or_default();
    *open = open.saturating_sub(1);
    let a = acc.entry(frame.method).or_default();
    a.self_us += total.saturating_sub(frame.child_us);
    // A recursive call's time is already inside its outermost caller's.
    if *open == 0 {
        a.total_us += total;
        a.cpu_us += cpu.saturating_sub(frame.entered_cpu);
    }
    if let Some(parent) = t.stack.last_mut() {
        parent.child_us += total;
    }
}

/// How to rank [`Profile::top`]'s list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rank {
    Calls,
    /// Inclusive wall time.
    Time,
}

/// How ART's wall-clock field relates to microseconds.
///
/// The format says microseconds, but an API 36 guest (and the stock emulator on the same image)
/// writes milliseconds in some traces: a 2 s window spans about 2,000 wall units, not 2,000,000,
/// while the CPU time next to it stays in microseconds (`docs/research/compose-method-trace.md`).
/// The header names no unit, so the unit is the one that makes the span fit the window that was
/// traced, and where it is unknown, the one that keeps wall time at or above CPU time.
pub fn wall_unit_us(span: u64, expected_us: Option<u64>, max_thread_cpu_us: u64) -> u64 {
    if span == 0 {
        return 1;
    }
    // CPU time is always microseconds: more of it than wall time can only mean wall is in ms.
    if max_thread_cpu_us > span {
        return 1000;
    }
    match expected_us.filter(|e| *e > 0) {
        Some(expected) => {
            // Milliseconds only if the scaled span fits the window plus the time tracing took to
            // stop: an idle app's microsecond trace ends long before its window does.
            let ms_wall = span as f64 * 1000.0;
            if ms_wall > (expected + STOP_SLACK_US) as f64 {
                return 1;
            }
            // Both fit: the closer reading to the traced window, on a log scale.
            let off = |wall: f64| (wall / expected as f64).ln().abs();
            if off(ms_wall) < off(span as f64) { 1000 } else { 1 }
        }
        None => 1,
    }
}

/// How far past the traced window a trace's last record may fall (tracing stops after the window).
const STOP_SLACK_US: u64 = 2_000_000;

impl Profile {
    /// Converts the wall times (not the CPU times) from the trace's own unit to microseconds, by
    /// [`wall_unit_us`] against the traced window. Returns the factor applied (1 or 1000).
    pub fn normalize_wall(&mut self, expected_window_us: Option<u64>) -> u64 {
        let cpu = self.methods.iter().map(|m| m.cpu_us).max().unwrap_or(0);
        let unit = wall_unit_us(self.window_us, expected_window_us, cpu);
        if unit != 1 {
            self.window_us *= unit;
            for m in &mut self.methods {
                m.total_us *= unit;
                m.self_us *= unit;
            }
        }
        unit
    }

    /// The `top` methods by `rank`, ties by the other measure, then name. `composables` keeps the
    /// composable functions only.
    pub fn top(&self, rank: Rank, composables: bool, top: usize) -> Vec<&MethodStat> {
        let mut list: Vec<&MethodStat> = self.methods.iter().filter(|m| !composables || m.method.is_composable()).collect();
        list.sort_by(|a, b| {
            let key = |m: &MethodStat| match rank {
                Rank::Calls => (m.calls, m.total_us),
                Rank::Time => (m.total_us, m.calls),
            };
            key(b).cmp(&key(a)).then_with(|| a.method.qualified().cmp(&b.method.qualified()))
        });
        list.truncate(top);
        list
    }

    /// The thread's name, `""` when the trace didn't name it.
    pub fn thread_name(&self, id: u16) -> &str {
        self.threads.iter().find(|t| t.id == id).map_or("", |t| t.name.as_str())
    }
}

/// Encodes traces in the format above, for tests here and in the crates that read them.
pub mod testing {
    /// A trace being written.
    pub struct Writer {
        pub bytes: Vec<u8>,
    }

    impl Writer {
        pub fn new(record_len: u16) -> Writer {
            let mut bytes = b"SLOW".to_vec();
            bytes.extend(0xf3u16.to_le_bytes());
            bytes.extend(32u16.to_le_bytes());
            bytes.extend(1_700_000_000_000_000u64.to_le_bytes());
            bytes.extend(record_len.to_le_bytes());
            bytes.resize(32, 0);
            Writer { bytes }
        }

        pub fn thread(&mut self, id: u16, name: &str) {
            self.bytes.extend([0, 0, 2]);
            self.bytes.extend(id.to_le_bytes());
            self.bytes.extend((name.len() as u16).to_le_bytes());
            self.bytes.extend(name.as_bytes());
        }

        pub fn method(&mut self, id: u32, class: &str, name: &str, signature: &str, file: &str) {
            let line = format!("{id:#x}\t{class}\t{name}\t{signature}\t{file}\n");
            self.bytes.extend([0, 0, 1]);
            self.bytes.extend((line.len() as u16).to_le_bytes());
            self.bytes.extend(line.as_bytes());
        }

        /// A record: `action` 0 enter, 1 exit, 2 unwind.
        pub fn record(&mut self, tid: u16, id: u32, action: u32, cpu: u32, wall: u32) {
            self.bytes.extend(tid.to_le_bytes());
            self.bytes.extend((id | action).to_le_bytes());
            self.bytes.extend(cpu.to_le_bytes());
            self.bytes.extend(wall.to_le_bytes());
        }

        pub fn summary(&mut self) {
            self.bytes.extend([0, 0, 3]);
            self.bytes.extend(b"*version\n3\n*threads\n*methods\n*end\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Writer;
    use super::*;

    const COMPOSER: &str = "(ILandroidx/compose/runtime/Composer;I)V";

    fn sample() -> Writer {
        let mut w = Writer::new(14);
        w.thread(1, "main");
        w.thread(7, "RenderThread");
        w.method(0x100, "com.example.MainActivityKt", "Pulse", COMPOSER, "MainActivity.kt");
        w.method(0x200, "com.example.MainActivityKt", "PulseBar", COMPOSER, "MainActivity.kt");
        w.method(0x300, "androidx.compose.runtime.ComposerImpl", "startRestartGroup", "(I)Landroidx/compose/runtime/Composer;", "");
        w.method(0x400, "android.view.View", "draw", "(Landroid/graphics/Canvas;)V", "View.java");
        // Pulse (100 us) calls PulseBar twice (10 us and 20 us) and startRestartGroup once.
        w.record(1, 0x100, 0, 0, 1000);
        w.record(1, 0x300, 0, 0, 1005);
        w.record(1, 0x300, 1, 0, 1009);
        w.record(1, 0x200, 0, 0, 1010);
        w.record(1, 0x200, 1, 0, 1020);
        w.record(1, 0x200, 0, 0, 1040);
        w.record(1, 0x200, 1, 0, 1060);
        w.record(1, 0x100, 1, 0, 1100);
        // Another thread draws once.
        w.record(7, 0x400, 0, 0, 1200);
        w.record(7, 0x400, 1, 0, 1250);
        w.summary();
        w
    }

    /// The file under `testdata/art-trace`: a synthetic trace in the format (no device wrote it),
    /// kept as bytes for the readers in other crates. `SIMEE_REGEN_FIXTURES=1` rewrites it.
    #[test]
    fn the_fixture_is_what_the_writer_makes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/art-trace/compose-tiny.trace");
        let made = sample().bytes;
        if std::env::var_os("SIMEE_REGEN_FIXTURES").is_some() {
            std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
            std::fs::write(&path, &made).expect("write");
        }
        let kept = std::fs::read(&path).expect("fixture");
        assert_eq!(kept, made);
        let p = read(std::fs::File::open(&path).expect("open"), u64::MAX).expect("read");
        assert_eq!((p.entries, p.threads.len()), (5, 2));
    }

    /// A 2 s window as the API 36 guest wrote it: the wall clock in milliseconds (about 2,000 of
    /// them), the CPU clock in microseconds. Modeled on the sizes in #744 and #4201, not a capture.
    fn ms_clock_trace() -> Vec<u8> {
        let mut w = Writer::new(14);
        w.thread(1, "main");
        w.method(0x100, "android.view.View", "draw", "(Landroid/graphics/Canvas;)V", "View.java");
        w.record(1, 0x100, 0, 0, 5);
        w.record(1, 0x100, 1, 37_000, 1_000);
        w.record(1, 0x100, 0, 37_000, 1_900);
        w.record(1, 0x100, 1, 40_000, 2_052);
        w.summary();
        w.bytes
    }

    #[test]
    fn a_millisecond_wall_clock_is_scaled_to_the_traced_window() {
        let mut p = read(ms_clock_trace().as_slice(), u64::MAX).expect("read");
        assert_eq!(p.window_us, 2_052);
        assert_eq!(p.normalize_wall(Some(2_000_000)), 1000);
        assert_eq!(p.window_us, 2_052_000);
        let draw = stat(&p, "draw");
        assert_eq!(draw.total_us, 1_147_000);
        assert!(draw.total_us >= draw.cpu_us, "wall is at least CPU");
    }

    #[test]
    fn a_microsecond_wall_clock_is_left_alone() {
        let mut p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!(p.normalize_wall(Some(10_000)), 1);
        assert_eq!(p.window_us, 1250);
        let mut p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!(p.normalize_wall(None), 1);
    }

    #[test]
    fn without_a_window_cpu_above_wall_says_milliseconds() {
        assert_eq!(wall_unit_us(2_052, None, 40_000), 1000);
        assert_eq!(wall_unit_us(2_052_000, None, 40_000), 1);
        assert_eq!(wall_unit_us(0, Some(1), 5), 1);
    }

    #[test]
    fn an_idle_microsecond_trace_is_not_scaled_to_the_window() {
        // 8 s window, the last record at 200 ms, CPU below wall: microseconds.
        assert_eq!(wall_unit_us(200_000, Some(8_000_000), 150_000), 1);
        assert_eq!(wall_unit_us(200_000, Some(8_000_000), 0), 1);
        // The ms trace of a 2 s window still scales, with or without CPU to say so.
        assert_eq!(wall_unit_us(2_052, Some(2_000_000), 0), 1000);
        assert_eq!(wall_unit_us(2_052, Some(2_000_000), 40_000), 1000);
        // CPU above wall wins even when the scaled span overshoots the window.
        assert_eq!(wall_unit_us(500, Some(100_000), 40_000), 1000);
    }

    fn stat<'a>(p: &'a Profile, name: &str) -> &'a MethodStat {
        p.methods.iter().find(|m| m.method.name == name).unwrap_or_else(|| panic!("{name}"))
    }

    #[test]
    fn counts_calls_per_method_and_names_them() {
        let p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!((p.records, p.entries, p.unwinds, p.orphan_exits), (10, 5, 0, 0));
        assert_eq!(p.end, End::Summary);
        assert_eq!(stat(&p, "Pulse").calls, 1);
        assert_eq!(stat(&p, "PulseBar").calls, 2);
        assert_eq!(stat(&p, "startRestartGroup").calls, 1);
        let bar = stat(&p, "PulseBar");
        assert_eq!(bar.method.qualified(), "com.example.MainActivityKt.PulseBar");
        assert_eq!((bar.method.file.as_str(), bar.method.signature.as_str()), ("MainActivity.kt", COMPOSER));
        assert_eq!(p.start_us, 1_700_000_000_000_000);
    }

    #[test]
    fn times_are_total_and_self_wall_microseconds() {
        let p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        let pulse = stat(&p, "Pulse");
        assert_eq!((pulse.total_us, pulse.self_us), (100, 100 - 4 - 10 - 20));
        let bar = stat(&p, "PulseBar");
        assert_eq!((bar.total_us, bar.self_us), (30, 30));
        assert_eq!(p.window_us, 1250);
    }

    #[test]
    fn threads_are_named_and_count_their_own_calls() {
        let p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        let by: Vec<_> = p.threads.iter().map(|t| (t.id, t.name.as_str(), t.calls)).collect();
        assert_eq!(by, [(1, "main", 4), (7, "RenderThread", 1)]);
        assert_eq!(stat(&p, "draw").threads, [7]);
        assert_eq!(stat(&p, "Pulse").threads, [1]);
        assert_eq!(p.thread_name(7), "RenderThread");
        assert_eq!(p.thread_name(99), "");
    }

    #[test]
    fn composables_are_told_from_the_runtime_and_plain_methods() {
        let p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        let names: Vec<_> = p.top(Rank::Calls, true, 10).iter().map(|m| m.method.name.as_str()).collect();
        assert_eq!(names, ["PulseBar", "Pulse"], "the runtime's own startRestartGroup and View.draw are not composables");
        let all: Vec<_> = p.top(Rank::Time, false, 2).iter().map(|m| m.method.name.as_str()).collect();
        assert_eq!(all, ["Pulse", "draw"]);
    }

    #[test]
    fn an_unwind_leaves_the_frames_above_it() {
        let mut w = Writer::new(14);
        w.method(0x100, "A", "outer", "()V", "");
        w.method(0x200, "A", "inner", "()V", "");
        w.record(1, 0x100, 0, 0, 10);
        w.record(1, 0x200, 0, 0, 20);
        // inner throws through outer: only outer's unwind is written.
        w.record(1, 0x100, 2, 0, 50);
        let p = read(w.bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!(p.unwinds, 1);
        assert_eq!((stat(&p, "inner").total_us, stat(&p, "outer").total_us, stat(&p, "outer").self_us), (30, 40, 10));
        assert_eq!(p.end, End::Cut, "no summary");
    }

    #[test]
    fn a_recursive_call_is_counted_once_in_total_time() {
        let mut w = Writer::new(14);
        w.method(0x100, "A", "rec", "()V", "");
        w.record(1, 0x100, 0, 0, 0);
        w.record(1, 0x100, 0, 0, 10);
        w.record(1, 0x100, 1, 0, 30);
        w.record(1, 0x100, 1, 0, 50);
        let p = read(w.bytes.as_slice(), u64::MAX).expect("read");
        let rec = stat(&p, "rec");
        assert_eq!((rec.calls, rec.total_us, rec.self_us), (2, 50, 50));
    }

    #[test]
    fn an_exit_of_a_call_from_before_the_trace_is_an_orphan() {
        let mut w = Writer::new(14);
        w.method(0x100, "A", "early", "()V", "");
        w.record(1, 0x100, 1, 0, 10);
        let p = read(w.bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!((p.orphan_exits, p.entries, p.methods.len()), (1, 0, 0));
    }

    #[test]
    fn calls_still_open_at_the_end_run_to_the_threads_last_event() {
        let mut w = Writer::new(14);
        w.method(0x100, "A", "long", "()V", "");
        w.record(1, 0x100, 0, 0, 10);
        w.record(2, 0x100, 0, 0, 10);
        w.record(2, 0x100, 1, 0, 90);
        let p = read(w.bytes.as_slice(), u64::MAX).expect("read");
        let long = stat(&p, "long");
        assert_eq!((long.calls, long.total_us, long.threads.clone()), (2, 80, vec![1, 2]));
    }

    #[test]
    fn an_unnamed_method_keeps_its_id() {
        let mut w = Writer::new(14);
        w.record(1, 0x1230, 0, 0, 1);
        w.record(1, 0x1230, 1, 0, 2);
        let p = read(w.bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!((p.methods[0].method.name.as_str(), p.methods[0].calls), ("0x1230", 1));
    }

    #[test]
    fn cpu_time_is_read_from_a_14_byte_record_and_absent_from_a_10_byte_one() {
        let p = read(sample().bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!(stat(&p, "Pulse").cpu_us, 0, "the sample's CPU clock is zero");
        let mut w = Writer::new(14);
        w.method(0x100, "A", "m", "()V", "");
        w.record(1, 0x100, 0, 5, 100);
        w.record(1, 0x100, 1, 45, 400);
        assert_eq!(stat(&read(w.bytes.as_slice(), u64::MAX).expect("read"), "m").cpu_us, 40);
        // A 10-byte record: tid, method, wall.
        let mut short = Writer::new(10);
        short.method(0x100, "A", "m", "()V", "");
        for (id, wall) in [(0x100u32, 100u32), (0x101, 150)] {
            short.bytes.extend(1u16.to_le_bytes());
            short.bytes.extend(id.to_le_bytes());
            short.bytes.extend(wall.to_le_bytes());
        }
        let p = read(short.bytes.as_slice(), u64::MAX).expect("read");
        assert_eq!((stat(&p, "m").total_us, stat(&p, "m").cpu_us), (50, 0));
    }

    #[test]
    fn the_record_cap_stops_the_read_and_says_so() {
        let p = read(sample().bytes.as_slice(), 3).expect("read");
        assert_eq!((p.records, p.end), (3, End::Capped));
    }

    #[test]
    fn a_cut_trace_reads_what_it_has() {
        let w = sample();
        // Cut in the middle of a record.
        let cut = &w.bytes[..w.bytes.len() - 40];
        let p = read(cut, u64::MAX).expect("read");
        assert_eq!(p.end, End::Cut);
        assert!(p.records > 0 && p.records < 10);
    }

    #[test]
    fn what_is_not_a_trace_is_an_error_never_a_panic() {
        assert_eq!(read(&[][..], 10).expect_err("an error"), Error::NotATrace);
        // `am profile` on an app that can't be profiled writes a header-sized file of zeros.
        assert_eq!(read(&[0u8; 64][..], 10).expect_err("an error"), Error::NotATrace);
        assert_eq!(read(&b"SLOW"[..], 10).expect_err("an error"), Error::NotATrace);
        let mut old = sample().bytes;
        old[4] = 0x03;
        old[5] = 0;
        assert!(matches!(read(old.as_slice(), 10), Err(Error::Unsupported(e)) if e.contains("0x3")));
        let mut odd = sample().bytes;
        odd[16] = 12;
        assert!(matches!(read(odd.as_slice(), 10), Err(Error::Unsupported(e)) if e.contains("12 bytes")));
        // Garbage after a good header.
        let mut junk = Writer::new(14).bytes;
        junk.extend((0..200u32).map(|i| (i.wrapping_mul(97) % 251) as u8));
        let _ = read(junk.as_slice(), 1000);
        // A method line that claims more than the input holds.
        let mut huge = Writer::new(14).bytes;
        huge.extend([0, 0, 1, 0xff, 0xff]);
        assert_eq!(read(huge.as_slice(), 10).expect("read").end, End::Cut);
    }
}
