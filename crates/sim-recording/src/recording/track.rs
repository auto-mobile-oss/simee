//! Track files and their seek index (#1036, design: docs/design/record-playback.md, section 1,
//! "Seek index").
//!
//! A track is a JSON-lines file (`events.jsonl`, `logs/<source>.jsonl`, `network/flows.jsonl`,
//! `perf/samples.jsonl`) and its index beside it (`events.idx`): fixed 16-byte little-endian
//! entries `(t_ns: i64, byte_offset: u64)`, one for the first line, then one every
//! [`ENTRY_LINES`] lines or [`ENTRY_NS`] of recording time, whichever comes first. An entry's
//! time is the largest `t` seen up to and including its line, so entries only move forward even
//! when lines don't, and every line before an entry has `t` at most the entry's.
//!
//! - [`TrackSink`] is what every tap writes against: [`DiskSink`] (a [`TrackWriter`] and its
//!   index) for a take, [`RingSink`] (a deque trimmed by time and bytes) for the always-on ring,
//!   which a save replays into disk sinks with [`RingSink::dump`].
//! - [`TrackWriter`] appends one line per `write` of whole lines, so a crash tears at most the
//!   last one; opening an existing track drops a torn last line and repairs the index.
//! - [`TrackReader`] pages rows by time with [`TrackReader::range`] (forward) and
//!   [`TrackReader::range_rev`] (backward), finds the row in force at a time with
//!   [`TrackReader::row_at`], skips a torn last line, and rebuilds a missing or short index in
//!   memory by one scan ([`rebuild_index`] rewrites it). Any number of readers can follow a
//!   writer: each call looks at what has been flushed so far.
//!
//! **Order.** A track is ordered by `t`, ties by position in the file. Paging and the index rely
//! on lines being written in `t` order; a track that is written at completion (flows) may be
//! slightly out of order: the index still moves forward and a page is sorted by `t`, but a row
//! written after a page already passed its `t` is not revisited.
//!
//! **Cursors** are [`Cursor`] `(t_ns, line)`: `line` is the row's position among the rows with
//! the same `t_ns` (0 for the first). A forward page continues strictly after its cursor, a
//! backward page strictly before it, and a cursor stays valid as the track grows.
//!
//! The index is also what a reader's cost rests on: a page costs one binary search plus a read
//! of at most one index span (256 lines or 1 s) beyond the rows asked for.

use std::collections::VecDeque;
#[cfg(not(target_family = "wasm"))]
use std::fs::{File, OpenOptions};
#[cfg(not(target_family = "wasm"))]
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::events::{Line, encode};
#[cfg(not(target_family = "wasm"))]
use sim_core::hostfs::{FileExt, OpenOptionsExt};

/// Lines between index entries.
pub const ENTRY_LINES: u64 = 256;
/// Recording time between index entries.
pub const ENTRY_NS: i64 = 1_000_000_000;
/// Buffered bytes that force a flush.
pub const FLUSH_BYTES: usize = 64 * 1024;
/// Recording time between flushes.
pub const FLUSH_NS: i64 = 1_000_000_000;

const ENTRY_LEN: usize = 16;
#[cfg(not(target_family = "wasm"))]
const READ_CHUNK: usize = 64 * 1024;

/// Where taps send a track's lines.
pub trait TrackSink {
    /// Append one line (a JSON object with `t` first, no newline) at `t_ns`.
    fn append(&mut self, t_ns: i64, line: &[u8]);
    /// Make what has been appended durable (to the file, or nothing for a ring).
    fn flush(&mut self);
    /// Note a boundary at `t_ns` (a keyframe, a marker): the next line gets an index entry.
    fn mark(&mut self, t_ns: i64);
    /// Recording time has reached `now_ns` with no new line: flush what has sat buffered for a
    /// second, so a quiet track's last lines reach the file. Callers tick from their loop.
    fn tick(&mut self, _now_ns: i64) {}
}

/// Append a typed line to a sink.
pub fn append_row<S: TrackSink + ?Sized, T: Line>(sink: &mut S, row: &T) -> serde_json::Result<()> {
    sink.append(row.t_ns(), &encode(row)?);
    Ok(())
}

/// A position in a track: the row at time `t_ns`, `line`th among the rows with that time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cursor {
    pub t_ns: i64,
    pub line: u64,
}

/// One row read back: its time, its cursor and its line (no newline).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub t_ns: i64,
    pub cursor: Cursor,
    pub line: Vec<u8>,
}

impl Row {
    /// The line as a typed row.
    pub fn parse<'a, T: Deserialize<'a>>(&'a self) -> serde_json::Result<T> {
        serde_json::from_slice(&self.line)
    }
}

/// A page of rows in ascending time order. `next` continues the walk in the direction asked for
/// (after the last row going forward, before the first going back); `None` when there is no more.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    pub rows: Vec<Row>,
    pub next: Option<Cursor>,
}

/// The index file next to a track file: `events.jsonl` has `events.idx`.
pub fn index_path(track: &Path) -> PathBuf {
    track.with_extension("idx")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    t: i64,
    off: u64,
}

#[cfg(not(target_family = "wasm"))]
impl Entry {
    fn bytes(self) -> [u8; ENTRY_LEN] {
        let mut b = [0; ENTRY_LEN];
        b[..8].copy_from_slice(&self.t.to_le_bytes());
        b[8..].copy_from_slice(&self.off.to_le_bytes());
        b
    }
}

/// When an index entry is due, as a pure function of the lines seen: the writer and a rebuild
/// make the same entries.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone)]
struct Builder {
    started: bool,
    runmax: i64,
    entry_t: i64,
    since: u64,
    force: bool,
}

#[cfg(not(target_family = "wasm"))]
impl Builder {
    fn new() -> Self {
        Builder { started: false, runmax: i64::MIN, entry_t: i64::MIN, since: 0, force: false }
    }

    /// The state just after `entry`'s own line.
    fn resume(entry: Entry) -> Self {
        Builder { started: true, runmax: entry.t, entry_t: entry.t, since: 1, force: false }
    }

    fn observe(&mut self, t: i64, off: u64) -> Option<Entry> {
        self.runmax = self.runmax.max(t);
        let due = !self.started || self.force || self.since >= ENTRY_LINES || self.runmax.saturating_sub(self.entry_t) >= ENTRY_NS;
        if due {
            self.started = true;
            self.force = false;
            self.since = 1;
            self.entry_t = self.runmax;
            Some(Entry { t: self.runmax, off })
        } else {
            self.since += 1;
            None
        }
    }
}

/// `t` of a line: a fast path for the `{"t":N,` prefix every writer here produces, else a parse.
fn line_t(line: &[u8]) -> Option<i64> {
    #[derive(Deserialize)]
    struct T {
        t: i64,
    }
    if let Some(rest) = line.strip_prefix(b"{\"t\":") {
        let neg = rest.first() == Some(&b'-');
        let digits = &rest[usize::from(neg)..];
        let n = digits.iter().take_while(|b| b.is_ascii_digit()).count();
        if n > 0 && n < 19 && matches!(digits.get(n), Some(b',' | b'}')) {
            let v = digits[..n].iter().fold(0i64, |a, d| a * 10 + i64::from(d - b'0'));
            return Some(if neg { -v } else { v });
        }
    }
    serde_json::from_slice::<T>(line).ok().map(|v| v.t)
}

/// Offset just past the last newline in `file[..len]`: the length of the whole lines.
#[cfg(not(target_family = "wasm"))]
pub(super) fn whole_lines_len(file: &File, len: u64) -> io::Result<u64> {
    let mut end = len;
    let mut buf = vec![0; READ_CHUNK];
    while end > 0 {
        let start = end.saturating_sub(READ_CHUNK as u64);
        let chunk = &mut buf[..(end - start) as usize];
        file.read_exact_at(chunk, start)?;
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            return Ok(start + i as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// Call `f(offset, line)` for each whole line in `[start, end)`, until it returns false. `start`
/// is a line start; `end` is a line end (or the end of the whole lines).
#[cfg(not(target_family = "wasm"))]
fn scan(file: &File, start: u64, end: u64, mut f: impl FnMut(u64, &[u8]) -> bool) -> io::Result<()> {
    let mut pos = start;
    let mut line_off = start;
    let mut carry: Vec<u8> = Vec::new();
    let mut buf = vec![0; READ_CHUNK];
    while pos < end {
        let n = ((end - pos) as usize).min(READ_CHUNK);
        file.read_exact_at(&mut buf[..n], pos)?;
        pos += n as u64;
        let mut from = 0;
        while let Some(i) = buf[from..n].iter().position(|&b| b == b'\n') {
            let piece = &buf[from..from + i];
            let (cont, len) = if carry.is_empty() {
                (f(line_off, piece), piece.len())
            } else {
                carry.extend_from_slice(piece);
                let r = (f(line_off, &carry), carry.len());
                carry.clear();
                r
            };
            if !cont {
                return Ok(());
            }
            line_off += len as u64 + 1;
            from += i + 1;
        }
        carry.extend_from_slice(&buf[from..n]);
    }
    Ok(())
}

/// The entries a file's index holds that can be trusted for data of `data_len` whole-line bytes:
/// whole entries, increasing, inside the data, starting at offset 0.
fn parse_entries(idx: &[u8], data_len: u64) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(idx.len() / ENTRY_LEN);
    for c in idx.as_chunks::<ENTRY_LEN>().0 {
        let e = Entry {
            t: i64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]),
            off: u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]),
        };
        let ok = match out.last() {
            None => e.off == 0,
            Some(p) => e.off > p.off && e.t >= p.t,
        };
        if !ok || e.off >= data_len {
            break;
        }
        out.push(e);
    }
    out
}

/// Where to start reading for rows from `t` on: every row before it is earlier.
fn start_of(entries: &[Entry], t: i64) -> u64 {
    match entries.partition_point(|e| e.t < t) {
        0 => 0,
        n => entries[n - 1].off,
    }
}

/// A track's index for a reader that fetches bytes itself: which part of the track file has the
/// rows of a time range, and those rows out of the bytes. [`TrackReader`] is the one for files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackIndex {
    entries: Vec<Entry>,
    data_len: u64,
}

impl TrackIndex {
    /// The index file's bytes for a track file of `data_len` bytes. What can't be trusted of it is
    /// dropped, so with a damaged index, or none, a range is only larger.
    pub fn parse(idx: &[u8], data_len: u64) -> TrackIndex {
        TrackIndex { entries: parse_entries(idx, data_len), data_len }
    }

    /// The bytes of the track file that hold every row of `from_ns <= t < to_ns`.
    pub fn bytes_for(&self, from_ns: i64, to_ns: i64) -> std::ops::Range<u64> {
        let start = start_of(&self.entries, from_ns);
        let end = self.entries.get(self.entries.partition_point(|e| e.t < to_ns)).map_or(self.data_len, |e| e.off);
        start..end.max(start)
    }

    /// The rows of `from_ns <= t < to_ns` in `bytes`, which are [`TrackIndex::bytes_for`]'s: what
    /// [`TrackReader::range`] gives without a limit. A torn last line is skipped.
    pub fn rows(bytes: &[u8], from_ns: i64, to_ns: i64) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut run: Option<(i64, u64)> = None;
        for line in bytes.split_inclusive(|&b| b == b'\n').filter_map(|l| l.strip_suffix(b"\n")) {
            let Some(t) = line_t(line) else { continue };
            let nth = run.filter(|r| r.0 == t).map_or(0, |r| r.1 + 1);
            run = Some((t, nth));
            if t >= to_ns {
                break;
            }
            if t >= from_ns {
                rows.push(Row { t_ns: t, cursor: Cursor { t_ns: t, line: nth }, line: line.to_vec() });
            }
        }
        rows.sort_by_key(|r| r.t_ns);
        rows
    }
}

/// The most index bytes `data_len` bytes of lines can need.
#[cfg(not(target_family = "wasm"))]
fn index_cap(data_len: u64) -> u64 {
    (data_len / 8 + 1) * ENTRY_LEN as u64
}

/// The index file's bytes, at most what `data_len` bytes of lines can need: a line is at least
/// 8 bytes (`{"t":0}\n`) and an entry covers at least one line, so a longer file is damaged or
/// hostile and its tail is never read.
#[cfg(not(target_family = "wasm"))]
fn read_index(path: &Path, data_len: u64) -> Vec<u8> {
    let Ok(f) = File::open(path) else { return Vec::new() };
    let mut out = Vec::new();
    let _ = f.take(index_cap(data_len)).read_to_end(&mut out);
    out
}

/// Extend `entries` over the lines after the last one by scanning them, as the writer would have.
/// Returns the builder's state at the end of the data.
#[cfg(not(target_family = "wasm"))]
fn catch_up(data: &File, data_len: u64, entries: &mut Vec<Entry>) -> io::Result<Builder> {
    let (mut b, start) = match entries.last() {
        Some(&e) => (Builder::resume(e), e.off),
        None => (Builder::new(), 0),
    };
    let mut first = !entries.is_empty();
    scan(data, start, data_len, |off, line| {
        if let Some(t) = line_t(line) {
            if first {
                first = false;
                b.runmax = b.runmax.max(t);
            } else if let Some(e) = b.observe(t, off) {
                entries.push(e);
            }
        }
        true
    })?;
    Ok(b)
}

#[cfg(not(target_family = "wasm"))]
fn private_rw(path: &Path, create: bool) -> io::Result<File> {
    if create && let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().read(true).write(true).create(create).truncate(false).mode(0o600).open(path)
}

/// Appends lines to a track file and its index.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct TrackWriter {
    data: File,
    idx: File,
    /// Bytes of the data file written; `buf` follows.
    data_len: u64,
    idx_len: u64,
    buf: Vec<u8>,
    idx_buf: Vec<u8>,
    builder: Builder,
    lines_total: u64,
    flush_t: Option<i64>,
}

#[cfg(not(target_family = "wasm"))]
impl TrackWriter {
    /// Open `path` (and `<path minus extension>.idx`) for appending, creating both. A torn last
    /// line is dropped and the index is made to match the data: a torn or surplus tail entry is
    /// cut, missing entries are added.
    pub fn open(path: &Path) -> io::Result<Self> {
        let data = private_rw(path, true)?;
        let idx = private_rw(&index_path(path), true)?;
        let raw_len = data.metadata()?.len();
        let data_len = whole_lines_len(&data, raw_len)?;
        if data_len < raw_len {
            data.set_len(data_len)?;
        }
        let idx_raw_len = idx.metadata()?.len();
        let mut idx_bytes = Vec::new();
        (&idx).take(index_cap(data_len)).read_to_end(&mut idx_bytes)?;
        let mut entries = parse_entries(&idx_bytes, data_len);
        let kept = entries.len();
        let builder = catch_up(&data, data_len, &mut entries)?;
        let mut idx_len = (kept * ENTRY_LEN) as u64;
        if idx_len < idx_raw_len {
            idx.set_len(idx_len)?;
        }
        let tail: Vec<u8> = entries[kept..].iter().flat_map(|e| e.bytes()).collect();
        idx.write_all_at(&tail, idx_len)?;
        idx_len += tail.len() as u64;
        let mut lines_total = 0;
        scan(&data, 0, data_len, |_, _| {
            lines_total += 1;
            true
        })?;
        Ok(TrackWriter { data, idx, data_len, idx_len, buf: Vec::new(), idx_buf: Vec::new(), builder, lines_total, flush_t: None })
    }

    /// Append one line (no newline; its `t` must be `t_ns`). Flushes when 64 KiB are buffered or
    /// a second of recording time has passed since the last flush.
    pub fn append(&mut self, t_ns: i64, line: &[u8]) -> io::Result<()> {
        if line.contains(&b'\n') || line_t(line) != Some(t_ns) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a track line is one JSON object with `t` equal to the time given, and no newline",
            ));
        }
        let off = self.data_len + self.buf.len() as u64;
        if let Some(e) = self.builder.observe(t_ns, off) {
            self.idx_buf.extend_from_slice(&e.bytes());
        }
        self.buf.extend_from_slice(line);
        self.buf.push(b'\n');
        self.lines_total += 1;
        let since = *self.flush_t.get_or_insert(t_ns);
        if self.buf.len() >= FLUSH_BYTES || t_ns.saturating_sub(since) >= FLUSH_NS {
            self.flush()?;
            self.flush_t = Some(t_ns);
        }
        Ok(())
    }

    /// Force an index entry at the next line.
    pub fn mark(&mut self) {
        self.builder.force = true;
    }

    /// Flush if lines are buffered and [`FLUSH_NS`] of recording time has passed since the last
    /// flush (or since the first line, before any), up to `now_ns`.
    pub fn flush_due(&mut self, now_ns: i64) -> io::Result<()> {
        if !self.buf.is_empty() && self.flush_t.is_some_and(|t| now_ns.saturating_sub(t) >= FLUSH_NS) {
            self.flush()?;
            self.flush_t = Some(now_ns);
        }
        Ok(())
    }

    /// Write the buffered lines, then their index entries (so an entry never points past the data).
    pub fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.data.write_all_at(&self.buf, self.data_len)?;
            self.data_len += self.buf.len() as u64;
            self.buf.clear();
        }
        if !self.idx_buf.is_empty() {
            self.idx.write_all_at(&self.idx_buf, self.idx_len)?;
            self.idx_len += self.idx_buf.len() as u64;
            self.idx_buf.clear();
        }
        Ok(())
    }

    /// Forgets what is buffered: nothing more is written, not by the drop either.
    fn discard(&mut self) {
        self.buf.clear();
        self.idx_buf.clear();
    }

    /// Lines in the track, buffered ones included.
    pub fn lines(&self) -> u64 {
        self.lines_total
    }

    /// Bytes in the track, buffered ones included.
    pub fn len(&self) -> u64 {
        self.data_len + self.buf.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for TrackWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// A [`TrackSink`] on disk. The sink trait has no errors to return, so the first write error is
/// kept ([`DiskSink::error`]) and later lines are dropped, with those still buffered: the file stays as
/// the error left it, whenever the sink goes.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct DiskSink {
    writer: TrackWriter,
    error: Option<io::Error>,
}

#[cfg(not(target_family = "wasm"))]
impl DiskSink {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(DiskSink { writer: TrackWriter::open(path)?, error: None })
    }

    /// The first error a write hit, if any.
    pub fn error(&self) -> Option<&io::Error> {
        self.error.as_ref()
    }

    pub fn lines(&self) -> u64 {
        self.writer.lines()
    }

    fn keep(&mut self, r: io::Result<()>) {
        if let Err(e) = r
            && self.error.is_none()
        {
            self.error = Some(e);
            self.writer.discard();
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl TrackSink for DiskSink {
    fn append(&mut self, t_ns: i64, line: &[u8]) {
        if self.error.is_none() {
            let r = self.writer.append(t_ns, line);
            self.keep(r);
        }
    }

    fn flush(&mut self) {
        if self.error.is_none() {
            let r = self.writer.flush();
            self.keep(r);
        }
    }

    fn mark(&mut self, _t_ns: i64) {
        self.writer.mark();
    }

    fn tick(&mut self, now_ns: i64) {
        if self.error.is_none() {
            let r = self.writer.flush_due(now_ns);
            self.keep(r);
        }
    }
}

enum Item {
    Line(i64, Vec<u8>),
    Mark(i64),
}

impl Item {
    fn t(&self) -> i64 {
        match self {
            Item::Line(t, _) | Item::Mark(t) => *t,
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Item::Line(_, l) => l.len() + 1,
            Item::Mark(_) => 0,
        }
    }
}

/// The ring: the last `max_age` of lines, and at most `max_bytes` of them, in memory.
pub struct RingSink {
    items: VecDeque<Item>,
    bytes: usize,
    newest: Option<i64>,
    max_age: i64,
    max_bytes: usize,
}

impl RingSink {
    pub fn new(max_age: Duration, max_bytes: usize) -> Self {
        RingSink {
            items: VecDeque::new(),
            bytes: 0,
            newest: None,
            max_age: i64::try_from(max_age.as_nanos()).unwrap_or(i64::MAX),
            max_bytes,
        }
    }

    /// Lines held.
    pub fn lines(&self) -> usize {
        self.items.iter().filter(|i| matches!(i, Item::Line(..))).count()
    }

    /// Bytes held (each line and its newline).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The held lines in order, as `(t_ns, line)`.
    pub fn iter(&self) -> impl Iterator<Item = (i64, &[u8])> {
        self.items.iter().filter_map(|i| match i {
            Item::Line(t, l) => Some((*t, l.as_slice())),
            Item::Mark(_) => None,
        })
    }

    /// Recording time has reached `now_ns`: lines older than the ring's age go even when no new
    /// line comes (a quiet track).
    pub fn advance(&mut self, now_ns: i64) {
        self.newest = Some(self.newest.map_or(now_ns, |n| n.max(now_ns)));
        self.trim();
    }

    /// Changes the age and byte limits, trimming to them now.
    pub fn resize(&mut self, max_age: Duration, max_bytes: usize) {
        self.max_age = i64::try_from(max_age.as_nanos()).unwrap_or(i64::MAX);
        self.max_bytes = max_bytes;
        self.trim();
    }

    /// Replay the held lines and marks, in order, into another sink (a ring save).
    pub fn dump(&self, sink: &mut dyn TrackSink) {
        for i in &self.items {
            match i {
                Item::Line(t, l) => sink.append(*t, l),
                Item::Mark(t) => sink.mark(*t),
            }
        }
        sink.flush();
    }

    fn push(&mut self, item: Item) {
        let t = item.t();
        self.newest = Some(self.newest.map_or(t, |n| n.max(t)));
        self.bytes += item.bytes();
        self.items.push_back(item);
        self.trim();
    }

    fn trim(&mut self) {
        let newest = self.newest.unwrap_or(0);
        while let Some(front) = self.items.front() {
            if self.bytes > self.max_bytes || newest.saturating_sub(front.t()) > self.max_age {
                self.bytes -= front.bytes();
                self.items.pop_front();
            } else {
                break;
            }
        }
    }
}

impl TrackSink for RingSink {
    fn append(&mut self, t_ns: i64, line: &[u8]) {
        self.push(Item::Line(t_ns, line.to_vec()));
    }

    fn flush(&mut self) {}

    fn mark(&mut self, t_ns: i64) {
        self.push(Item::Mark(t_ns));
    }
}

/// Read access to one track, following a writer if there is one.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct TrackReader {
    data: File,
    idx_path: PathBuf,
    entries: Vec<Entry>,
    /// Bytes of whole lines.
    len: u64,
    seen: Option<(u64, u64)>,
}

#[cfg(not(target_family = "wasm"))]
impl TrackReader {
    /// Open a track file. A missing index reads as empty and is rebuilt in memory by one scan.
    pub fn open(path: &Path) -> io::Result<Self> {
        let data = OpenOptions::new().read(true).open(path)?;
        let mut r = TrackReader { data, idx_path: index_path(path), entries: Vec::new(), len: 0, seen: None };
        r.sync()?;
        Ok(r)
    }

    /// Take in what the writer has flushed since the last call: nothing when neither file's size
    /// changed, else the index is read again and extended over lines it doesn't cover yet.
    fn sync(&mut self) -> io::Result<()> {
        let raw_len = self.data.metadata()?.len();
        let idx_len = std::fs::metadata(&self.idx_path).map_or(0, |m| m.len());
        if self.seen == Some((raw_len, idx_len)) {
            return Ok(());
        }
        self.len = whole_lines_len(&self.data, raw_len)?;
        let idx = read_index(&self.idx_path, self.len);
        self.entries = parse_entries(&idx, self.len);
        catch_up(&self.data, self.len, &mut self.entries)?;
        self.seen = Some((raw_len, idx_len));
        Ok(())
    }

    /// The rows with `from_ns <= t < to_ns` strictly after `cursor` (from the start when `None`),
    /// at most `limit`, oldest first.
    pub fn range(&mut self, from_ns: i64, to_ns: i64, limit: usize, cursor: Option<Cursor>) -> io::Result<Page> {
        self.sync()?;
        let lower = cursor.map_or(from_ns, |c| from_ns.max(c.t_ns));
        let start = start_of(&self.entries, lower);
        let mut rows: Vec<Row> = Vec::new();
        let mut more = false;
        let mut run: Option<(i64, u64)> = None;
        scan(&self.data, start, self.len, |_, line| {
            let Some(t) = line_t(line) else { return true };
            let line_no = match run {
                Some((rt, n)) if rt == t => n + 1,
                _ => 0,
            };
            run = Some((t, line_no));
            if t >= to_ns {
                return false;
            }
            let c = Cursor { t_ns: t, line: line_no };
            if t < from_ns || cursor.is_some_and(|k| c <= k) {
                return true;
            }
            if rows.len() == limit {
                more = true;
                return false;
            }
            rows.push(Row { t_ns: t, cursor: c, line: line.to_vec() });
            true
        })?;
        let next = if more { rows.last().map(|r| r.cursor) } else { None };
        rows.sort_by_key(|r| r.t_ns);
        Ok(Page { rows, next })
    }

    /// The rows with `from_ns <= t < to_ns` strictly before `cursor` (from the end when `None`):
    /// the last `limit` of them, oldest first. `next` is before the first row returned.
    pub fn range_rev(&mut self, from_ns: i64, to_ns: i64, limit: usize, cursor: Option<Cursor>) -> io::Result<Page> {
        self.sync()?;
        let bound = cursor.map_or(to_ns.saturating_sub(1), |c| c.t_ns.min(to_ns.saturating_sub(1)));
        let hi = self.entries.partition_point(|e| e.t <= bound);
        let end = self.entries.get(hi).map_or(self.len, |e| e.off);
        let mut j = hi.saturating_sub(1);
        let mut step = 1;
        loop {
            let (start, start_t) = self.entries.get(j).map_or((0, i64::MIN), |e| (e.off, e.t));
            let mut rows: Vec<Row> = Vec::new();
            let mut run: Option<(i64, u64)> = None;
            scan(&self.data, start, end, |_, line| {
                let Some(t) = line_t(line) else { return true };
                let line_no = match run {
                    Some((rt, n)) if rt == t => n + 1,
                    _ => 0,
                };
                run = Some((t, line_no));
                let c = Cursor { t_ns: t, line: line_no };
                if t >= from_ns && t < to_ns && cursor.is_none_or(|k| c < k) {
                    rows.push(Row { t_ns: t, cursor: c, line: line.to_vec() });
                    // Only the last `limit + 1` can matter.
                    if rows.len() > limit.saturating_add(1).saturating_mul(2) {
                        rows.drain(..rows.len() - limit.saturating_add(1));
                    }
                }
                true
            })?;
            let need = limit.saturating_add(1);
            let exact = j == 0 || start_t < from_ns || (rows.len() >= need && rows[rows.len() - need].t_ns > start_t);
            if exact {
                let more = rows.len() > limit;
                let mut rows = rows.split_off(rows.len().saturating_sub(limit));
                let next = if more { rows.first().map(|r| r.cursor) } else { None };
                rows.sort_by_key(|r| r.t_ns);
                return Ok(Page { rows, next });
            }
            j = j.saturating_sub(step);
            step *= 2;
        }
    }

    /// The last row at or before `t_ns`.
    pub fn row_at(&mut self, t_ns: i64) -> io::Result<Option<Row>> {
        Ok(self.range_rev(i64::MIN, t_ns.saturating_add(1), 1, None)?.rows.pop())
    }

    /// Lines in the track so far (one scan).
    pub fn count(&mut self) -> io::Result<u64> {
        self.sync()?;
        let mut n = 0;
        scan(&self.data, 0, self.len, |_, line| {
            n += u64::from(line_t(line).is_some());
            true
        })?;
        Ok(n)
    }
}

/// Rows that aren't a track file of their own (an attached capture's), read as a [`TrackReader`] reads one.
#[derive(Debug, Default)]
pub struct MemoryTrack {
    rows: Vec<Row>,
}

impl MemoryTrack {
    /// The rows in time order; those of one time keep the order they came in.
    pub fn new(rows: impl IntoIterator<Item = (i64, Vec<u8>)>) -> MemoryTrack {
        let mut rows: Vec<Row> = rows.into_iter().map(|(t_ns, line)| Row { t_ns, cursor: Cursor { t_ns, line: 0 }, line }).collect();
        rows.sort_by_key(|r| r.t_ns);
        for i in 1..rows.len() {
            if rows[i].t_ns == rows[i - 1].t_ns {
                rows[i].cursor.line = rows[i - 1].cursor.line + 1;
            }
        }
        MemoryTrack { rows }
    }

    /// The rows of `from_ns <= t < to_ns`.
    fn within(&self, from_ns: i64, to_ns: i64) -> &[Row] {
        let from = self.rows.partition_point(|r| r.t_ns < from_ns);
        let to = self.rows.partition_point(|r| r.t_ns < to_ns);
        &self.rows[from.min(to)..to]
    }

    /// As [`TrackReader::range`].
    pub fn range(&self, from_ns: i64, to_ns: i64, limit: usize, cursor: Option<Cursor>) -> Page {
        let rows = self.within(from_ns, to_ns);
        let rows = &rows[cursor.map_or(0, |c| rows.partition_point(|r| r.cursor <= c))..];
        let page = &rows[..rows.len().min(limit)];
        let next = (rows.len() > limit).then(|| page.last().map(|r| r.cursor)).flatten();
        Page { rows: page.to_vec(), next }
    }

    /// As [`TrackReader::range_rev`].
    pub fn range_rev(&self, from_ns: i64, to_ns: i64, limit: usize, cursor: Option<Cursor>) -> Page {
        let rows = self.within(from_ns, to_ns);
        let rows = &rows[..cursor.map_or(rows.len(), |c| rows.partition_point(|r| r.cursor < c))];
        let page = &rows[rows.len().saturating_sub(limit)..];
        let next = (rows.len() > limit).then(|| page.first().map(|r| r.cursor)).flatten();
        Page { rows: page.to_vec(), next }
    }
}

/// Rewrite a track's index from its data by one scan (atomically). Marks are not recoverable:
/// the index a scan makes is the one the writer makes without them. Don't run this on a track a
/// writer has open.
#[cfg(not(target_family = "wasm"))]
pub fn rebuild_index(path: &Path) -> io::Result<()> {
    let data = OpenOptions::new().read(true).open(path)?;
    let len = whole_lines_len(&data, data.metadata()?.len())?;
    let mut entries = Vec::new();
    catch_up(&data, len, &mut entries)?;
    let bytes: Vec<u8> = entries.iter().flat_map(|e| e.bytes()).collect();
    sim_core::perf::replace_file(&index_path(path), &bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread;

    use super::*;
    use crate::recording::events::{LogLine, Sample};

    /// `SIMEE_TEST_FULL_DISK`: a directory on a small file system of its own, which this fills (#5615).
    #[test]
    #[ignore = "fills the file system it is given: scripts/check-volumes.sh"]
    fn a_really_full_disk_ends_a_track_at_a_whole_line() {
        let full = std::path::PathBuf::from(std::env::var_os("SIMEE_TEST_FULL_DISK").unwrap());
        let path = full.join("events.jsonl");
        let line = |i: i64| format!("{{\"t\":{i},\"text\":\"{}\"}}", "x".repeat(1000)).into_bytes();
        let mut sink = DiskSink::open(&path).unwrap();
        for i in 0..100 {
            sink.append(i, &line(i));
        }
        sink.flush();
        assert!(sink.error().is_none());
        let ballast = sim_core::scratch::Ballast::fill(&full, 1 << 20);
        let mut tried = 100;
        while sink.error().is_none() && tried < 100_000 {
            sink.append(tried, &line(tried));
            sink.flush();
            tried += 1;
        }
        assert_eq!(sink.error().map(io::Error::kind), Some(io::ErrorKind::StorageFull));
        drop(sink);

        // Read as it is on the full disk, and again once there is space.
        let whole = |rows: &[Row]| rows.iter().zip(0..).all(|(r, i)| r.t_ns == i && r.line == line(i));
        let read = || {
            let page = TrackReader::open(&path).unwrap().range(0, i64::MAX, 100_000, None).unwrap();
            assert!(page.next.is_none(), "one page has them all");
            page.rows
        };
        let rows = read();
        assert!(rows.len() >= 100 && whole(&rows), "{} rows", rows.len());
        drop(ballast);
        let mut again = TrackWriter::open(&path).unwrap();
        let next = again.lines() as i64;
        again.append(next, &line(next)).unwrap();
        again.flush().unwrap();
        let rows = read();
        assert!(rows.len() as i64 == next + 1 && whole(&rows), "{} rows, {next} before", rows.len());
        for f in [&path, &index_path(&path)] {
            std::fs::remove_file(f).unwrap();
        }
    }

    /// The bytes the index names hold a range's rows, for a reader that fetches them: the same rows as from the
    /// file, whatever is wrong with the index.
    #[test]
    fn rows_from_fetched_bytes_are_those_of_the_file() {
        let tmp = Tmp::new("bytes");
        let path = tmp.track();
        // Three to a timestamp, 5 ms apart, and now and then one that comes late.
        let t = |i: usize| (i / 3) as i64 * 5_000_000 - if i % 97 == 5 { 3_000_000 } else { 0 };
        write(&path, &(0..3_000).map(|i| (t(i).max(0), line(t(i).max(0), i))).collect::<Vec<_>>());
        let (data, idx) = (std::fs::read(&path).unwrap(), std::fs::read(index_path(&path)).unwrap());
        let mut file = TrackReader::open(&path).unwrap();
        let mut backwards = idx.clone();
        backwards[16..24].copy_from_slice(&(-1i64).to_le_bytes());
        for (what, idx) in [("whole", &idx[..]), ("cut", &idx[..37]), ("damaged", &backwards), ("none", &[])] {
            let index = TrackIndex::parse(idx, data.len() as u64);
            for (from, to) in [(0, i64::MAX), (0, 1), (2_000_000_000, 2_100_000_000), (4_990_000_000, i64::MAX), (7, 3), (i64::MIN, 0)] {
                let part = index.bytes_for(from, to);
                let rows = TrackIndex::rows(&data[part.start as usize..part.end as usize], from, to);
                assert_eq!(rows, file.range(from, to, usize::MAX, None).unwrap().rows, "{what} {from}..{to}");
            }
        }
        let part = TrackIndex::parse(&idx, data.len() as u64).bytes_for(2_000_000_000, 2_100_000_000);
        assert!(part.end - part.start < data.len() as u64 / 2, "{part:?} of {}", data.len());
        assert_eq!(TrackIndex::rows(b"{\"t\":1}\n{\"t\":2", 0, 9).len(), 1, "a torn last line");
    }

    /// The two readers page the same rows alike, both ways, from any cursor and range.
    #[test]
    fn rows_in_memory_page_as_a_file_does() {
        let tmp = Tmp::new("memory");
        let times = [5i64, 5, 5, 7, 9, 9, 12, 30, 30, 31];
        let line = |i: usize, t: i64| format!("{{\"t\":{t},\"n\":{i}}}").into_bytes();
        let path = tmp.0.join("a.jsonl");
        let mut w = TrackWriter::open(&path).unwrap();
        for (i, &t) in times.iter().enumerate() {
            w.append(t, &line(i, t)).unwrap();
        }
        w.flush().unwrap();
        let mut file = TrackReader::open(&path).unwrap();
        let memory = MemoryTrack::new(times.iter().enumerate().map(|(i, &t)| (t, line(i, t))));
        let cursors = [None, Some((5, 0)), Some((5, 2)), Some((8, 0)), Some((9, 1)), Some((31, 0)), Some((99, 0))];
        for (from, to) in [(0, i64::MAX), (5, 30), (6, 31), (9, 9), (40, 3)] {
            for limit in [1, 3, 20] {
                for at in cursors.map(|c| c.map(|(t_ns, line)| Cursor { t_ns, line })) {
                    let (a, b) = (file.range(from, to, limit, at).unwrap(), memory.range(from, to, limit, at));
                    assert_eq!((a.rows, a.next), (b.rows, b.next), "{from}..{to} {limit} {at:?}");
                    let (a, b) = (file.range_rev(from, to, limit, at).unwrap(), memory.range_rev(from, to, limit, at));
                    assert_eq!((a.rows, a.next), (b.rows, b.next), "back {from}..{to} {limit} {at:?}");
                }
            }
        }
    }

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("simee-track-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }

        fn track(&self) -> PathBuf {
            self.0.join("t.jsonl")
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn line(t: i64, i: usize) -> Vec<u8> {
        format!("{{\"t\":{t},\"i\":{i}}}").into_bytes()
    }

    /// `n` lines, three to a timestamp, 1 ms apart.
    fn model(n: usize) -> Vec<(i64, Vec<u8>)> {
        (0..n).map(|i| ((i / 3) as i64 * 1_000_000, line((i / 3) as i64 * 1_000_000, i))).collect()
    }

    fn write(path: &Path, rows: &[(i64, Vec<u8>)]) {
        let mut w = TrackWriter::open(path).unwrap();
        for (t, l) in rows {
            w.append(*t, l).unwrap();
        }
        w.flush().unwrap();
    }

    fn all(r: &mut TrackReader, from: i64, to: i64, limit: usize) -> Vec<Row> {
        let mut out = Vec::new();
        let mut cursor = None;
        loop {
            let page = r.range(from, to, limit, cursor).unwrap();
            out.extend(page.rows);
            match page.next {
                Some(c) => cursor = Some(c),
                None => return out,
            }
        }
    }

    fn lcg(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state >> 33
    }

    #[test]
    fn a_hundred_thousand_lines_read_back_at_random_seeks() {
        let tmp = Tmp::new("big");
        let rows = model(100_000);
        write(&tmp.track(), &rows);
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let mut seed = 7;
        let max = rows.last().unwrap().0;
        for _ in 0..200 {
            let from = (lcg(&mut seed) as i64) % (max + 1);
            let to = from + (lcg(&mut seed) as i64) % 50_000_000;
            let want: Vec<&Vec<u8>> = rows.iter().filter(|(t, _)| *t >= from && *t < to).map(|(_, l)| l).collect();
            let got = all(&mut r, from, to, 1 + (lcg(&mut seed) as usize) % 300);
            assert_eq!(got.iter().map(|r| &r.line).collect::<Vec<_>>(), want, "range {from}..{to}");
            let t = (lcg(&mut seed) as i64) % (max + 10);
            let at = r.row_at(t).unwrap();
            let want = rows.iter().rev().find(|(rt, _)| *rt <= t).map(|(_, l)| l);
            assert_eq!(at.as_ref().map(|r| &r.line), want, "row_at {t}");
        }
        assert_eq!(r.count().unwrap(), 100_000);
    }

    #[test]
    fn range_boundaries_include_from_and_exclude_to() {
        let tmp = Tmp::new("bounds");
        let rows: Vec<_> = [10, 20, 20, 30, 40].iter().enumerate().map(|(i, &t)| (t, line(t, i))).collect();
        write(&tmp.track(), &rows);
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let mut ts = |from, to| all(&mut r, from, to, 100).iter().map(|r| r.t_ns).collect::<Vec<_>>();
        assert_eq!(ts(20, 40), [20, 20, 30]);
        assert_eq!(ts(10, 11), [10]);
        assert_eq!(ts(11, 20), Vec::<i64>::new());
        assert_eq!(ts(0, 100), [10, 20, 20, 30, 40]);
        assert_eq!(r.row_at(9).unwrap(), None);
        assert_eq!(r.row_at(10).unwrap().unwrap().t_ns, 10);
        assert_eq!(r.row_at(29).unwrap().unwrap().cursor, Cursor { t_ns: 20, line: 1 });
        assert_eq!(r.row_at(i64::MAX).unwrap().unwrap().t_ns, 40);
        // The backward walk has the same bounds.
        let back = r.range_rev(20, 40, 100, None).unwrap();
        assert_eq!(back.rows.iter().map(|r| r.t_ns).collect::<Vec<_>>(), [20, 20, 30]);
    }

    #[test]
    fn paging_both_ways_returns_each_row_once() {
        // The small limits prove each row once and cursors that meet, which a few
        // hundred rows show; the large ones need rows past a 256-row page.
        for (n, limits) in [(600, &[1, 2, 7][..]), (5_000, &[256, 257, 10_000][..])] {
            let tmp = Tmp::new("paging");
            let rows = model(n);
            write(&tmp.track(), &rows);
            let mut r = TrackReader::open(&tmp.track()).unwrap();
            let want: Vec<Vec<u8>> = rows.iter().map(|(_, l)| l.clone()).collect();
            for &limit in limits {
                let fwd: Vec<Vec<u8>> = all(&mut r, 0, i64::MAX, limit).into_iter().map(|r| r.line).collect();
                assert_eq!(fwd, want, "forward, limit {limit}");
                let mut back: Vec<Vec<Vec<u8>>> = Vec::new();
                let mut cursor = None;
                loop {
                    let page = r.range_rev(0, i64::MAX, limit, cursor).unwrap();
                    assert!(page.rows.len() <= limit);
                    back.push(page.rows.into_iter().map(|r| r.line).collect());
                    match page.next {
                        Some(c) => cursor = Some(c),
                        None => break,
                    }
                }
                let joined: Vec<Vec<u8>> = back.into_iter().rev().flatten().collect();
                assert_eq!(joined, want, "backward, limit {limit}");
            }
            // From a cursor in the middle: the rows before and after meet at it.
            let at = n / 5;
            let mid = r.range(0, i64::MAX, at, None).unwrap().next.unwrap();
            let before = r.range_rev(0, i64::MAX, 5, Some(mid)).unwrap();
            let after = r.range(0, i64::MAX, 5, Some(mid)).unwrap();
            assert!(before.rows.iter().all(|x| x.cursor < mid) && after.rows.iter().all(|x| x.cursor > mid));
            assert_eq!(before.rows.last().unwrap().line, want[at - 2]);
            assert_eq!(after.rows.first().unwrap().line, want[at]);
        }
    }

    #[test]
    fn a_torn_last_line_is_skipped_and_dropped_on_reopen() {
        let tmp = Tmp::new("torn");
        let rows = model(300);
        write(&tmp.track(), &rows);
        let clean_idx = std::fs::read(index_path(&tmp.track())).unwrap();
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(tmp.track()).unwrap();
            f.write_all(br#"{"t":99999999999,"i":1"#).unwrap();
        }
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(all(&mut r, 0, i64::MAX, 64).len(), 300);
        assert_eq!(r.row_at(i64::MAX).unwrap().unwrap().line, rows[299].1);
        let mut w = TrackWriter::open(&tmp.track()).unwrap();
        assert_eq!(w.lines(), 300);
        w.append(200_000_000, &line(200_000_000, 300)).unwrap();
        w.flush().unwrap();
        assert_eq!(all(&mut r, 0, i64::MAX, 64).len(), 301);
        assert!(std::fs::read(index_path(&tmp.track())).unwrap().starts_with(&clean_idx));
    }

    #[test]
    fn a_torn_index_entry_is_ignored_and_cut_by_the_writer() {
        let tmp = Tmp::new("tornidx");
        write(&tmp.track(), &model(2_000));
        let idx = index_path(&tmp.track());
        let clean = std::fs::read(&idx).unwrap();
        assert_eq!(clean.len() % ENTRY_LEN, 0);
        let mut torn = clean.clone();
        torn.extend_from_slice(&[1, 2, 3, 4, 5]);
        std::fs::write(&idx, &torn).unwrap();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(all(&mut r, 0, i64::MAX, 100).len(), 2_000);
        drop(TrackWriter::open(&tmp.track()).unwrap());
        assert_eq!(std::fs::read(&idx).unwrap(), clean);
    }

    #[test]
    fn the_index_rebuilt_equals_the_one_written() {
        let tmp = Tmp::new("rebuild");
        // Dense lines (entries by count) then a sparse stretch (entries by time).
        let mut rows = model(3_000);
        let t0 = rows.last().unwrap().0;
        for k in 0..10 {
            let t = t0 + (k + 1) * 400_000_000;
            rows.push((t, line(t, 3_000 + k as usize)));
        }
        write(&tmp.track(), &rows);
        let idx = index_path(&tmp.track());
        let written = std::fs::read(&idx).unwrap();
        assert!(written.len() > 3 * ENTRY_LEN);
        // Missing: the reader scans and never writes; rebuild_index writes the same bytes.
        std::fs::remove_file(&idx).unwrap();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(all(&mut r, 0, i64::MAX, 500).len(), rows.len());
        assert!(!idx.exists());
        rebuild_index(&tmp.track()).unwrap();
        assert_eq!(std::fs::read(&idx).unwrap(), written);
        // Short: the writer completes it.
        std::fs::write(&idx, &written[..written.len() / 2 / ENTRY_LEN * ENTRY_LEN]).unwrap();
        drop(TrackWriter::open(&tmp.track()).unwrap());
        assert_eq!(std::fs::read(&idx).unwrap(), written);
        // Ahead of the data (the data lost its tail): entries past the data are cut.
        let mut bytes = std::fs::read(tmp.track()).unwrap();
        bytes.truncate(bytes.len() / 2);
        std::fs::write(tmp.track(), &bytes).unwrap();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let n = r.count().unwrap();
        assert!(n > 0 && n < rows.len() as u64);
        drop(TrackWriter::open(&tmp.track()).unwrap());
        let cut = std::fs::read(&idx).unwrap();
        rebuild_index(&tmp.track()).unwrap();
        assert_eq!(std::fs::read(&idx).unwrap(), cut);
    }

    #[test]
    fn entries_come_every_256_lines_or_a_second() {
        let tmp = Tmp::new("policy");
        let mut w = TrackWriter::open(&tmp.track()).unwrap();
        for i in 0..600 {
            w.append(i, &line(i, i as usize)).unwrap();
        }
        w.append(1_500_000_000, &line(1_500_000_000, 600)).unwrap();
        w.append(1_500_000_001, &line(1_500_000_001, 601)).unwrap();
        w.flush().unwrap();
        let idx = std::fs::read(index_path(&tmp.track())).unwrap();
        let t: Vec<i64> = idx.chunks(ENTRY_LEN).map(|c| i64::from_le_bytes(c[..8].try_into().unwrap())).collect();
        // Lines 0, 256 and 512, then the late line (a second after the entry at 512).
        assert_eq!(t, [0, 256, 512, 1_500_000_000]);
    }

    #[test]
    fn a_mark_forces_an_entry_and_bad_lines_are_refused() {
        let tmp = Tmp::new("mark");
        let mut w = TrackWriter::open(&tmp.track()).unwrap();
        w.append(1, &line(1, 0)).unwrap();
        w.append(2, &line(2, 1)).unwrap();
        w.mark();
        w.append(3, &line(3, 2)).unwrap();
        assert!(w.append(4, b"{\"t\":4}\n").is_err());
        assert!(w.append(4, &line(5, 0)).is_err());
        assert!(w.append(4, b"no json").is_err());
        w.flush().unwrap();
        assert_eq!(std::fs::read(index_path(&tmp.track())).unwrap().len(), 2 * ENTRY_LEN);
    }

    #[test]
    fn out_of_order_lines_keep_the_index_forward_and_pages_sorted() {
        let tmp = Tmp::new("ooo");
        let ts = [10, 30, 20, 40, 35, 50];
        let rows: Vec<_> = ts.iter().enumerate().map(|(i, &t)| (t, line(t, i))).collect();
        write(&tmp.track(), &rows);
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let got: Vec<i64> = r.range(0, 100, 100, None).unwrap().rows.iter().map(|r| r.t_ns).collect();
        assert_eq!(got, [10, 20, 30, 35, 40, 50]);
        let got: Vec<i64> = r.range_rev(0, 100, 100, None).unwrap().rows.iter().map(|r| r.t_ns).collect();
        assert_eq!(got, [10, 20, 30, 35, 40, 50]);
    }

    #[test]
    fn readers_follow_a_writer_that_appends() {
        let tmp = Tmp::new("follow");
        let path = tmp.track();
        let mut w = TrackWriter::open(&path).unwrap();
        w.append(0, &line(0, 0)).unwrap();
        w.flush().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        const N: usize = 30_000;
        let readers: Vec<_> = (0..2)
            .map(|k| {
                let (path, done) = (path.clone(), done.clone());
                thread::spawn(move || {
                    let mut r = TrackReader::open(&path).unwrap();
                    let mut cursor: Option<Cursor> = None;
                    let mut seen = 0usize;
                    let mut rounds = 0;
                    loop {
                        let finished = done.load(Ordering::SeqCst);
                        let page = r.range(0, i64::MAX, 97 + k, cursor).unwrap();
                        for row in &page.rows {
                            assert_eq!(row.line, line((seen / 3) as i64 * 1_000, seen), "row {seen}");
                            seen += 1;
                        }
                        cursor = page.rows.last().map(|r| r.cursor).or(cursor);
                        rounds += 1;
                        if finished && page.rows.is_empty() {
                            break;
                        }
                    }
                    assert!(rounds > 1);
                    seen
                })
            })
            .collect();
        for i in 1..N {
            let t = (i / 3) as i64 * 1_000;
            w.append(t, &line(t, i)).unwrap();
            if i % 500 == 0 {
                w.flush().unwrap();
            }
        }
        w.flush().unwrap();
        done.store(true, Ordering::SeqCst);
        for h in readers {
            assert_eq!(h.join().unwrap(), N);
        }
    }

    fn feed(sink: &mut dyn TrackSink, rows: &[(i64, Vec<u8>)]) {
        for (i, (t, l)) in rows.iter().enumerate() {
            if i % 700 == 0 {
                sink.mark(*t);
            }
            sink.append(*t, l);
        }
        sink.flush();
    }

    #[test]
    fn a_ring_dumped_to_disk_reads_back_like_a_disk_sink() {
        let tmp = Tmp::new("sinks");
        let rows = model(4_000);
        let direct = tmp.0.join("direct.jsonl");
        let saved = tmp.0.join("saved.jsonl");
        let mut disk = DiskSink::open(&direct).unwrap();
        feed(&mut disk, &rows);
        assert!(disk.error().is_none());
        let mut ring = RingSink::new(Duration::from_secs(3600), usize::MAX);
        feed(&mut ring, &rows);
        assert_eq!(ring.lines(), 4_000);
        let mut out = DiskSink::open(&saved).unwrap();
        ring.dump(&mut out);
        assert!(out.error().is_none());
        drop((disk, out));
        assert_eq!(std::fs::read(&direct).unwrap(), std::fs::read(&saved).unwrap());
        assert_eq!(std::fs::read(index_path(&direct)).unwrap(), std::fs::read(index_path(&saved)).unwrap());
        let (mut a, mut b) = (TrackReader::open(&direct).unwrap(), TrackReader::open(&saved).unwrap());
        assert_eq!(all(&mut a, 0, i64::MAX, 100), all(&mut b, 0, i64::MAX, 100));
        assert_eq!(a.row_at(1_234_567_890).unwrap(), b.row_at(1_234_567_890).unwrap());
    }

    #[test]
    fn a_ring_trims_by_time_and_by_bytes() {
        let mut ring = RingSink::new(Duration::from_nanos(100), usize::MAX);
        for t in 0..=300 {
            ring.append(t, &line(t, 0));
        }
        let ts: Vec<i64> = ring.iter().map(|(t, _)| t).collect();
        assert_eq!(ts.first(), Some(&200));
        assert_eq!(ts.last(), Some(&300));
        ring.mark(1_000);
        assert_eq!(ring.lines(), 0, "a mark far ahead ages every line out");

        let one = line(100, 0).len() + 1;
        let mut ring = RingSink::new(Duration::from_secs(3600), one * 10);
        for t in 100..125 {
            ring.append(t, &line(t, 0));
        }
        assert_eq!(ring.lines(), 10);
        assert_eq!(ring.bytes(), one * 10);
        assert_eq!(ring.iter().next().unwrap().0, 115);
        // A line longer than the whole budget leaves the ring empty rather than over budget.
        ring.append(99, &vec![b'x'; one * 20]);
        assert_eq!(ring.bytes(), 0);
    }

    #[test]
    fn typed_rows_go_through_append_row_and_parse() {
        let tmp = Tmp::new("typed");
        let mut sink = DiskSink::open(&tmp.track()).unwrap();
        for t in 0..10 {
            append_row(&mut sink, &Sample { t, m: "cpu.pct".into(), v: t as f64 }).unwrap();
        }
        sink.flush();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let got: Vec<Sample> = r.range(3, 5, 10, None).unwrap().rows.iter().map(|r| r.parse().unwrap()).collect();
        assert_eq!(got.iter().map(|s| s.v).collect::<Vec<_>>(), [3.0, 4.0]);

        let log = LogLine { t: 11, src_t: Some(3), lvl: "E".into(), tag: "x".into(), pid: 1, msg: "boom".into() };
        let mut ring = RingSink::new(Duration::from_secs(1), 1 << 20);
        append_row(&mut ring, &log).unwrap();
        assert_eq!(serde_json::from_slice::<LogLine>(ring.iter().next().unwrap().1).unwrap(), log);
    }

    #[cfg(unix)]
    #[test]
    fn track_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = Tmp::new("perm");
        write(&tmp.track(), &model(3));
        for p in [tmp.track(), index_path(&tmp.track())] {
            assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    /// `cargo test -p simee-core --release -- --ignored --nocapture one_million_lines`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn one_million_lines() {
        use std::time::Instant;
        let tmp = Tmp::new("million");
        let rows = model(1_000_000);
        let t = Instant::now();
        write(&tmp.track(), &rows);
        let write_s = t.elapsed().as_secs_f64();
        let bytes = std::fs::metadata(tmp.track()).unwrap().len();
        println!("append: {:.0} lines/s, {:.0} MB/s ({} MB)", 1e6 / write_s, bytes as f64 / 1e6 / write_s, bytes / 1_000_000);
        let t = Instant::now();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        println!("open: {:?}", t.elapsed());
        let max = rows.last().unwrap().0;
        let mut seed = 3;
        let mut times = Vec::new();
        for _ in 0..2_000 {
            let from = (lcg(&mut seed) as i64) % max;
            let t = Instant::now();
            let page = r.range(from, i64::MAX, 100, None).unwrap();
            times.push(t.elapsed());
            assert_eq!(page.rows.len(), 100);
        }
        times.sort();
        println!("seek + 100 rows: median {:?}, p99 {:?}", times[1_000], times[1_980]);
        let t = Instant::now();
        std::fs::remove_file(index_path(&tmp.track())).unwrap();
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        r.count().unwrap();
        println!("index rebuilt by one scan: {:?}", t.elapsed());
    }

    #[test]
    fn an_empty_or_missing_track() {
        let tmp = Tmp::new("empty");
        assert!(TrackReader::open(&tmp.track()).is_err());
        drop(TrackWriter::open(&tmp.track()).unwrap());
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(r.range(0, 10, 10, None).unwrap(), Page::default());
        assert_eq!(r.range_rev(0, 10, 10, None).unwrap(), Page::default());
        assert_eq!(r.row_at(5).unwrap(), None);
    }

    #[test]
    fn range_rev_takes_a_limit_of_usize_max() {
        let tmp = Tmp::new("maxlimit");
        let rows = model(1_000);
        write(&tmp.track(), &rows);
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        let page = r.range_rev(0, i64::MAX, usize::MAX, None).unwrap();
        assert_eq!(page.rows.len(), 1_000);
        assert_eq!(page.next, None);
        assert_eq!(r.range(0, i64::MAX, usize::MAX, None).unwrap().rows.len(), 1_000);
    }

    #[test]
    fn the_index_read_is_bounded_by_the_data() {
        let tmp = Tmp::new("idxcap");
        write(&tmp.track(), &model(1_000));
        let idx = index_path(&tmp.track());
        let clean = std::fs::read(&idx).unwrap();
        let data_len = std::fs::metadata(tmp.track()).unwrap().len();
        let mut padded = clean.clone();
        padded.resize(clean.len() + 4 * 1024 * 1024, 0xAB);
        std::fs::write(&idx, &padded).unwrap();
        let got = read_index(&idx, data_len);
        assert!(got.len() as u64 <= (data_len / 8 + 1) * ENTRY_LEN as u64);
        assert!(got.len() < padded.len());
        assert!(got.starts_with(&clean));
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(all(&mut r, 0, i64::MAX, 100).len(), 1_000);
    }

    #[test]
    fn the_writer_reads_a_bounded_index_and_cuts_the_surplus() {
        let tmp = Tmp::new("idxcapw");
        write(&tmp.track(), &model(1_000));
        let idx = index_path(&tmp.track());
        let clean = std::fs::read(&idx).unwrap();
        let data_len = std::fs::metadata(tmp.track()).unwrap().len();
        let mut padded = clean.clone();
        padded.resize(clean.len() + 4 * 1024 * 1024, 0xAB);
        std::fs::write(&idx, &padded).unwrap();
        drop(TrackWriter::open(&tmp.track()).unwrap());
        assert_eq!(std::fs::read(&idx).unwrap(), clean, "the surplus tail is cut");
        assert!(clean.len() as u64 <= index_cap(data_len));
    }

    /// A full disk that has room again when the sink is dropped: the file may be sealed by then.
    #[test]
    fn a_sink_that_failed_writes_nothing_more() {
        let tmp = Tmp::new("failed");
        let mut sink = DiskSink::open(&tmp.track()).unwrap();
        sink.append(0, &line(0, 0));
        sink.flush();
        let whole = std::fs::read(tmp.track()).unwrap();
        // A file that takes no writes, until the drop.
        let good = std::mem::replace(&mut sink.writer.data, File::open(tmp.track()).unwrap());
        sink.append(1, &line(1, 1));
        sink.flush();
        assert!(sink.error().is_some());
        sink.writer.data = good;
        sink.append(2, &line(2, 2));
        sink.flush();
        drop(sink);
        assert_eq!(std::fs::read(tmp.track()).unwrap(), whole);
    }

    #[test]
    fn a_quiet_track_flushes_on_a_tick() {
        let tmp = Tmp::new("tick");
        let mut sink = DiskSink::open(&tmp.track()).unwrap();
        sink.append(0, &line(0, 0));
        sink.append(10, &line(10, 1));
        let mut r = TrackReader::open(&tmp.track()).unwrap();
        assert_eq!(r.count().unwrap(), 0, "buffered, not yet written");
        sink.tick(FLUSH_NS / 2);
        assert_eq!(r.count().unwrap(), 0, "not a second yet");
        sink.tick(FLUSH_NS);
        assert!(sink.error().is_none());
        assert_eq!(r.count().unwrap(), 2);
        assert_eq!(r.row_at(10).unwrap().unwrap().t_ns, 10);
    }
}
