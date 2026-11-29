//! The series on disk: `series/<device>/<tier>/<start>.seg`, one writer per device, rollups as
//! raw segments close, torn tails recovered on open, and pruning by age.
//!
//! A device's raw samples go to the hour's segment, named `<start>.open` while it is written. When a
//! sample of a later hour arrives (or a writer opens and finds an earlier hour's `.open`), the hour
//! is rolled up into the day's 10 s segment and the week's 1 min segment, then renamed `.seg`: a
//! `.seg` file never changes again, and a crash between the rollup and the rename rolls the hour
//! up twice, which a read drops (points are deduplicated by time). Samples wait in memory until a
//! block of [`BLOCK_SAMPLES`] fills or the writer flushes; a reader in another process sees the
//! blocks on disk, and the writer's own process also has its 15-minute head ([`Writer::head`]).
//!
//! One writer per device: `series/<device>/writer.lock`, held with an OS file lock for the
//! writer's life, so a second writer (another `simee serve`, the desktop's server) fails fast with
//! `WouldBlock` and asks the owner instead. Readers take no lock: a frame being written is not yet
//! whole, and [`codec::scan`] stops before it.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::codec::{self, BLOCK_SAMPLES, Block};
use super::record::Records;
use super::tier::{self, Agg, Retention, Tier};
use super::{valid_device, valid_metric};

/// How much of each metric a writer keeps in memory for live charts, in ms.
pub const HEAD_MS: i64 = 15 * 60_000;

/// The variable that names the user's home: `HOME` on unix, `USERPROFILE` on Windows.
const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The store's root: `series/`, `records/` and `retention.json`.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

/// What a query covers: `[from, to]` (Unix ms) at about `step_ms` a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: i64,
    pub to: i64,
    pub step_ms: i64,
}

/// One metric's points from one query.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Series {
    pub metric: String,
    /// The tier the points came from.
    pub tier: Tier,
    /// The width of each point, in ms.
    pub step_ms: i64,
    /// Whether each point is one raw sample (its min, max, mean and p95 are that sample).
    pub raw: bool,
    pub points: Vec<Agg>,
}

/// What a device has of one metric in one tier.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Span {
    pub tier: Tier,
    /// The first and last point, Unix ms.
    pub from: i64,
    pub to: i64,
    pub points: u64,
}

/// What [`Store::prune`] deleted.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Pruned {
    pub segments: u64,
    pub segment_bytes: u64,
    pub records: u64,
    pub record_bytes: u64,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn check_device(device: &str) -> io::Result<()> {
    if valid_device(device) {
        Ok(())
    } else {
        Err(invalid(format!("`{device}` isn't a device id the store keeps (letters, digits, `.`, `_` and `-`)")))
    }
}

/// A segment file's start and whether it is still open, from its name.
fn segment_name(path: &Path) -> Option<(i64, bool)> {
    let name = path.file_name()?.to_str()?;
    let (start, ext) = name.split_once('.')?;
    let open = match ext {
        "seg" => false,
        "open" => true,
        _ => return None,
    };
    Some((start.parse().ok()?, open))
}

/// A tier directory's segments, by start.
fn segments(dir: &Path) -> io::Result<Vec<(i64, bool, PathBuf)>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        if let Some((start, open)) = segment_name(&path) {
            out.push((start, open, path));
        }
    }
    out.sort_by_key(|(start, open, _)| (*start, *open));
    Ok(out)
}

/// The decoded blocks of a segment file (of `metric`, or all), up to its first torn or corrupt frame.
fn read_blocks(path: &Path, metric: Option<&str>) -> io::Result<Vec<Block>> {
    let bytes = fs::read(path)?;
    let wanted = |p: &&[u8]| metric.is_none_or(|m| codec::metric_of(p) == Some(m));
    Ok(codec::scan(&bytes).0.into_iter().filter(wanted).filter_map(|p| codec::decode(p).ok()).collect())
}

/// Opens `path` for appending after its last whole frame, cutting off a torn tail first.
fn open_for_append(path: &Path) -> io::Result<File> {
    let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let valid = codec::scan(&bytes).1;
    if valid < bytes.len() {
        f.set_len(valid as u64)?;
    }
    f.seek(SeekFrom::Start(valid as u64))?;
    Ok(f)
}

/// Blocks of `points` (time-ordered), at most [`BLOCK_SAMPLES`] each, framed.
fn frames(metric: &str, columns: usize, points: &[(i64, Vec<f64>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in points.chunks(BLOCK_SAMPLES) {
        let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
        let values: Vec<f64> = chunk.iter().flat_map(|(_, v)| v.iter().copied()).collect();
        if let Ok(payload) = codec::encode(metric, columns, &times, &values) {
            out.extend(codec::frame(&payload));
        }
    }
    out
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    /// `$SIMEE_PERF_DIR`, else `~/.simee/perf` (`%USERPROFILE%\.simee\perf` on Windows); `None` when
    /// neither names an absolute path.
    /// `var` reads the environment.
    pub fn default_root(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
        let absolute = |key: &str| var(key).filter(|v| Path::new(v).is_absolute());
        absolute("SIMEE_PERF_DIR").map(PathBuf::from).or_else(|| absolute(HOME).map(|h| Path::new(&h).join(".simee").join("perf")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The records beside the series.
    pub fn records(&self) -> Records {
        Records::new(self.root.join("records"))
    }

    fn device_dir(&self, device: &str) -> PathBuf {
        self.root.join("series").join(device)
    }

    /// Every device with a series or a record.
    pub fn devices(&self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        for dir in [self.root.join("series"), self.root.join("records")] {
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && valid_device(name)
                {
                    out.push(name.to_owned());
                }
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// The retention in `retention.json`, or the default when there is none (or it can't be read).
    pub fn retention(&self) -> Retention {
        fs::read(self.root.join("retention.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Saves `r` as the retention (written whole, then renamed into place).
    pub fn set_retention(&self, r: &Retention) -> io::Result<()> {
        if r.raw_h == 0 || r.mid_d == 0 || r.long_d == 0 || r.records_gb.is_nan() || r.records_gb < 0.0 {
            return Err(invalid("each tier keeps at least 1 hour or day, and records_gb is 0 or more".into()));
        }
        fs::create_dir_all(&self.root)?;
        let tmp = self.root.join("retention.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(r).map_err(io::Error::other)?)?;
        fs::rename(tmp, self.root.join("retention.json"))
    }

    /// The writer for `device`'s series: fails with `WouldBlock` while another holds it.
    pub fn writer(&self, device: &str) -> io::Result<Writer> {
        Writer::open(self.device_dir(device), device)
    }

    /// Blocks of `tier` overlapping `[from, to]` (Unix ms), of `metric` or every metric.
    pub fn blocks(&self, device: &str, tier: Tier, metric: Option<&str>, from: i64, to: i64) -> io::Result<Vec<Block>> {
        check_device(device)?;
        let dir = self.device_dir(device).join(tier.dir());
        let mut out = Vec::new();
        for (start, open, path) in segments(&dir)? {
            if start + tier.segment_ms() <= from || start > to {
                continue;
            }
            let blocks = match read_blocks(&path, metric) {
                // The writer closed it between the listing and the read: it is `.seg` now.
                Err(e) if e.kind() == io::ErrorKind::NotFound && open => {
                    read_blocks(&path.with_extension("seg"), metric).unwrap_or_default()
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                r => r?,
            };
            out.extend(blocks);
        }
        Ok(out)
    }

    /// `metric`'s points in the window, from the tier [`tier::select`] picks at `now`, plus `head`
    /// (the owner's in-memory raw samples, when this process is it). Raw samples wider than the step are rolled up; rollups coarser than their
    /// tier are merged.
    pub fn query(&self, device: &str, metric: &str, w: Window, now: i64, head: &[(i64, f64)]) -> io::Result<Series> {
        let Window { from, to, step_ms } = w;
        let step_ms = step_ms.max(1);
        let t = tier::select(step_ms, from, now, &self.retention());
        let blocks = self.blocks(device, t, Some(metric), from, to)?;
        let in_window = |at: i64| (from..=to).contains(&at);
        let (raw, points) = if t == Tier::Raw {
            let mut samples: Vec<(i64, f64)> = blocks
                .iter()
                .flat_map(|b| b.samples().map(|(at, v)| (at, v[0])))
                .chain(head.iter().copied())
                .filter(|(at, _)| in_window(*at))
                .collect();
            samples.sort_by_key(|(at, _)| *at);
            samples.dedup_by_key(|(at, _)| *at);
            if step_ms <= t.step_ms() {
                (true, samples.into_iter().map(|(at, v)| Agg::sample(at, v)).collect())
            } else {
                (false, tier::rollup(&samples, step_ms))
            }
        } else {
            let mut aggs: Vec<Agg> =
                blocks.iter().flat_map(|b| b.samples().map(|(at, c)| Agg::from_columns(at, c))).filter(|a| in_window(a.t)).collect();
            aggs.sort_by_key(|a| a.t);
            aggs.dedup_by_key(|a| a.t);
            (false, if step_ms > t.step_ms() { tier::merge(&aggs, step_ms) } else { aggs })
        };
        Ok(Series { metric: metric.to_owned(), tier: t, step_ms: if raw { t.step_ms() } else { step_ms.max(t.step_ms()) }, raw, points })
    }

    /// Each metric `device` has, with what each tier holds of it.
    pub fn metrics(&self, device: &str) -> io::Result<BTreeMap<String, Vec<Span>>> {
        let mut out: BTreeMap<String, Vec<Span>> = BTreeMap::new();
        for t in Tier::ALL {
            let mut spans: BTreeMap<String, Span> = BTreeMap::new();
            for b in self.blocks(device, t, None, i64::MIN, i64::MAX)? {
                let (Some(&first), Some(&last)) = (b.times.first(), b.times.last()) else { continue };
                let s = spans.entry(b.metric.clone()).or_insert(Span { tier: t, from: first, to: last, points: 0 });
                s.from = s.from.min(first);
                s.to = s.to.max(last);
                s.points += b.times.len() as u64;
            }
            for (m, s) in spans {
                out.entry(m).or_default().push(s);
            }
        }
        Ok(out)
    }

    /// Deletes closed segments older than the retention keeps, and records older than the long
    /// tier or past `records_gb` (oldest first).
    pub fn prune(&self, now: i64) -> io::Result<Pruned> {
        let r = self.retention();
        let mut pruned = Pruned::default();
        let devices = match fs::read_dir(self.root.join("series")) {
            Ok(entries) => entries.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        for dir in devices {
            for t in Tier::ALL {
                for (start, open, path) in segments(&dir.join(t.dir()))? {
                    if !open && start + t.segment_ms() <= now - r.keep_ms(t) {
                        let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        if fs::remove_file(&path).is_ok() {
                            pruned.segments += 1;
                            pruned.segment_bytes += bytes;
                        }
                    }
                }
            }
        }
        let (records, bytes) = self.records().prune(now - r.keep_ms(Tier::Long), r.records_bytes())?;
        pruned.records = records;
        pruned.record_bytes = bytes;
        Ok(pruned)
    }
}

/// The one writer of a device's series.
pub struct Writer {
    dir: PathBuf,
    device: String,
    _lock: File,
    /// The raw segment being written: its start and an append handle.
    open: Option<(i64, File)>,
    pending: BTreeMap<String, Vec<(i64, f64)>>,
    head: BTreeMap<String, VecDeque<(i64, f64)>>,
}

impl Writer {
    fn open(dir: PathBuf, device: &str) -> io::Result<Writer> {
        check_device(device)?;
        for t in Tier::ALL {
            fs::create_dir_all(dir.join(t.dir()))?;
        }
        let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("writer.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another process writes {device}'s performance series (it holds {})", dir.join("writer.lock").display()),
            ),
            fs::TryLockError::Error(e) => e,
        })?;
        let mut w = Writer { dir, device: device.to_owned(), _lock: lock, open: None, pending: BTreeMap::new(), head: BTreeMap::new() };
        // Every `.open` raw segment but the newest is an hour a crashed writer didn't close.
        let open: Vec<(i64, PathBuf)> =
            segments(&w.dir.join(Tier::Raw.dir()))?.into_iter().filter(|s| s.1).map(|(s, _, p)| (s, p)).collect();
        if let Some(((newest, path), older)) = open.split_last() {
            for (start, _) in older {
                w.close(*start)?;
            }
            w.open = Some((*newest, open_for_append(path)?));
        }
        Ok(w)
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    fn raw_path(&self, start: i64, open: bool) -> PathBuf {
        self.dir.join(Tier::Raw.dir()).join(format!("{start}.{}", if open { "open" } else { "seg" }))
    }

    /// Records `v` for `metric` at `t` (Unix ms). Times must increase per metric, and a sample
    /// can't go to an hour before the one being written.
    pub fn push(&mut self, metric: &str, t: i64, v: f64) -> io::Result<()> {
        if !valid_metric(metric) {
            return Err(invalid(format!("`{metric}` isn't a metric name (lowercase letters, digits, `.` and `_`)")));
        }
        let last = self.head.get(metric).and_then(|h| h.back()).map(|(at, _)| *at);
        if last.is_some_and(|l| t <= l) {
            return Err(invalid(format!("{metric} at {t} isn't after its last sample")));
        }
        let seg = Tier::Raw.segment_of(t);
        match self.open.as_ref().map(|(s, _)| *s) {
            Some(s) if seg < s => return Err(invalid(format!("{metric} at {t} is before the hour being written"))),
            Some(s) if seg > s => {
                self.flush()?;
                self.open = None;
                self.close(s)?;
            }
            _ => {}
        }
        if self.open.is_none() {
            self.open = Some((seg, open_for_append(&self.raw_path(seg, true))?));
        }
        let head = self.head.entry(metric.to_owned()).or_default();
        head.push_back((t, v));
        while head.front().is_some_and(|(at, _)| *at <= t - HEAD_MS) {
            head.pop_front();
        }
        let pending = self.pending.entry(metric.to_owned()).or_default();
        pending.push((t, v));
        if pending.len() >= BLOCK_SAMPLES {
            let full = std::mem::take(pending);
            self.write_raw(metric, &full)?;
        }
        Ok(())
    }

    fn write_raw(&mut self, metric: &str, samples: &[(i64, f64)]) -> io::Result<()> {
        let Some((_, f)) = self.open.as_mut() else { return Ok(()) };
        let points: Vec<(i64, Vec<f64>)> = samples.iter().map(|(t, v)| (*t, vec![*v])).collect();
        f.write_all(&frames(metric, 1, &points))
    }

    /// Writes every metric's waiting samples as (short) blocks.
    pub fn flush(&mut self) -> io::Result<()> {
        for (metric, samples) in std::mem::take(&mut self.pending) {
            if !samples.is_empty() {
                self.write_raw(&metric, &samples)?;
            }
        }
        Ok(())
    }

    /// `metric`'s samples in memory since `since` (Unix ms): the last [`HEAD_MS`] at most.
    pub fn head(&self, metric: &str, since: i64) -> Vec<(i64, f64)> {
        self.head.get(metric).map(|h| h.iter().filter(|(t, _)| *t >= since).copied().collect()).unwrap_or_default()
    }

    /// Rolls up the raw hour starting at `start` into the 10 s and 1 min tiers and renames it `.seg`.
    fn close(&mut self, start: i64) -> io::Result<()> {
        let path = self.raw_path(start, true);
        let mut by_metric: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
        for b in read_blocks(&path, None)? {
            by_metric.entry(b.metric.clone()).or_default().extend(b.samples().map(|(t, v)| (t, v[0])));
        }
        for t in [Tier::Mid, Tier::Long] {
            let mut out = Vec::new();
            for (metric, samples) in &mut by_metric {
                samples.sort_by_key(|(at, _)| *at);
                samples.dedup_by_key(|(at, _)| *at);
                let points: Vec<(i64, Vec<f64>)> = tier::rollup(samples, t.step_ms()).iter().map(|a| (a.t, a.columns().to_vec())).collect();
                out.extend(frames(metric, t.columns(), &points));
            }
            if !out.is_empty() {
                let target = self.dir.join(t.dir()).join(format!("{}.seg", t.segment_of(start)));
                let mut f = open_for_append(&target)?;
                f.write_all(&out)?;
                f.sync_data()?;
            }
        }
        // Cut a torn tail before the file is frozen.
        drop(open_for_append(&path)?);
        fs::rename(&path, self.raw_path(start, false))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the hour (2025-11-24 16:00 UTC).
    const T0: i64 = 1_764_000_000_000;

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-perf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    #[test]
    fn samples_round_trip_through_every_tier() {
        let s = temp("tiers");
        let mut w = s.writer("pixel").expect("writer");
        // Two hours and a bit of 1 Hz CPU, so the first two hours close and roll up.
        let n = 2 * 3600 + 30;
        for i in 0..n {
            w.push("cpu.pct", T0 + i * 1000, (i % 100) as f64).expect("push");
        }
        w.flush().expect("flush");
        let now = T0 + n * 1000;
        let raw = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 1000 }, now, &[]).expect("raw");
        assert_eq!((raw.tier, raw.raw, raw.points.len()), (Tier::Raw, true, n as usize));
        assert_eq!(raw.points[150], Agg::sample(T0 + 150_000, 50.0));
        let mid = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 10_000 }, now, &[]).expect("mid");
        // Only closed hours are rolled up.
        assert_eq!((mid.tier, mid.points.len()), (Tier::Mid, 720));
        assert_eq!(mid.points[0], Agg { t: T0, min: 0.0, max: 9.0, mean: 4.5, p95: 9.0, count: 10 });
        let long = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 60_000 }, now, &[]).expect("long");
        assert_eq!((long.tier, long.points.len()), (Tier::Long, 120));
        assert_eq!((long.points[0].min, long.points[0].max, long.points[0].count), (0.0, 59.0, 60));
        // A 5 min step merges the 1 min tier's points.
        let wide = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 300_000 }, now, &[]).expect("wide");
        assert_eq!((wide.tier, wide.step_ms, wide.points.len(), wide.points[0].count), (Tier::Long, 300_000, 24, 300));
        // A 5 s step rolls raw samples up.
        let five = s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + 59_999, step_ms: 5_000 }, now, &[]).expect("five");
        assert_eq!((five.tier, five.raw, five.points.len()), (Tier::Raw, false, 12));
        let m = s.metrics("pixel").expect("metrics");
        let spans: Vec<(Tier, u64)> = m["cpu.pct"].iter().map(|s| (s.tier, s.points)).collect();
        assert_eq!(spans, [(Tier::Raw, n as u64), (Tier::Mid, 720), (Tier::Long, 120)]);
        assert_eq!(s.devices().expect("devices"), ["pixel"]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn the_head_serves_what_is_not_yet_on_disk() {
        let s = temp("head");
        let mut w = s.writer("ios-1").expect("writer");
        for i in 0..30 {
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        assert!(
            s.query("ios-1", "frames.fps", Window { from: T0, to: T0 + 60_000, step_ms: 1000 }, T0, &[]).expect("disk").points.is_empty()
        );
        let head = w.head("frames.fps", T0);
        assert_eq!(head.len(), 30);
        assert_eq!(
            s.query("ios-1", "frames.fps", Window { from: T0, to: T0 + 60_000, step_ms: 1000 }, T0, &head).expect("with head").points.len(),
            30
        );
        // The head keeps 15 minutes.
        for i in 30..2000 {
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        assert_eq!(w.head("frames.fps", 0).len(), (HEAD_MS / 1000) as usize);
        // Out of order, a bad name, an earlier hour: refused.
        assert!(w.push("frames.fps", T0, 1.0).is_err());
        assert!(w.push("Bad Name", T0 + 3_000_000, 1.0).is_err());
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_torn_last_block_is_recovered_on_open() {
        let s = temp("torn");
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..240 {
            w.push("cpu.pct", T0 + i * 1000, i as f64).expect("push");
        }
        drop(w);
        let path = s.device_dir("pixel").join("raw").join(format!("{T0}.open"));
        let len = fs::metadata(&path).expect("segment").len();
        // A crash mid-write: half a frame after the two whole ones.
        let mut f = OpenOptions::new().append(true).open(&path).expect("open");
        f.write_all(&codec::MAGIC).expect("torn");
        f.write_all(&[200, 0, 0, 0, 1, 2]).expect("torn");
        drop(f);
        // Readers stop before it.
        assert_eq!(
            s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + 600_000, step_ms: 1000 }, T0, &[]).expect("read").points.len(),
            240
        );
        // A writer cuts it and appends after the whole frames.
        let mut w = s.writer("pixel").expect("reopen");
        assert_eq!(fs::metadata(&path).expect("segment").len(), len);
        for i in 240..360 {
            w.push("cpu.pct", T0 + i * 1000, i as f64).expect("push");
        }
        assert_eq!(
            s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + 600_000, step_ms: 1000 }, T0, &[]).expect("read").points.len(),
            360
        );
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_crashed_writers_hour_is_rolled_up_when_the_next_opens() {
        let s = temp("crashed");
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..120 {
            w.push("mem.footprint", T0 + i * 1000, 1e9).expect("push");
        }
        // The writer goes without closing its hour (a crash, or a server stopped mid-hour), and a
        // later one's next hour is on disk too.
        drop(w);
        let next = T0 + 3_600_000;
        let path = s.device_dir("pixel").join("raw").join(format!("{next}.open"));
        let payload = codec::encode("mem.footprint", 1, &[next], &[2e9]).expect("encode");
        fs::write(&path, codec::frame(&payload)).expect("next hour");
        let w = s.writer("pixel").expect("new writer");
        assert!(s.device_dir("pixel").join("raw").join(format!("{T0}.seg")).exists(), "the old hour closed");
        let mid = s.query("pixel", "mem.footprint", Window { from: T0, to: next, step_ms: 10_000 }, next, &[]).expect("mid");
        assert_eq!(mid.points.len(), 12);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn one_writer_per_device_and_a_reader_during_a_write() {
        let s = temp("lock");
        let mut w = s.writer("pixel").expect("writer");
        let err = s.writer("pixel").err().expect("a second writer");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains("another process writes pixel"), "{err}");
        // Another device has its own lock.
        let other = s.writer("ipad").expect("another device");
        // A reader while a frame is half on disk sees the whole blocks only.
        for i in 0..120 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        let path = s.device_dir("pixel").join("raw").join(format!("{T0}.open"));
        let frame = codec::frame(&codec::encode("cpu.pct", 1, &[T0 + 200_000], &[2.0]).expect("encode"));
        let mut f = OpenOptions::new().append(true).open(&path).expect("open");
        f.write_all(&frame[..frame.len() / 2]).expect("half");
        assert_eq!(
            s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + 600_000, step_ms: 1000 }, T0, &[]).expect("read").points.len(),
            120
        );
        f.write_all(&frame[frame.len() / 2..]).expect("rest");
        assert_eq!(
            s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + 600_000, step_ms: 1000 }, T0, &[]).expect("read").points.len(),
            121
        );
        drop((w, other));
        // Released when the writer goes.
        let _again = s.writer("pixel").expect("the lock was released");
        assert!(s.writer("../etc").is_err());
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn retention_prunes_closed_segments_by_age() {
        let s = temp("prune");
        assert_eq!(s.retention(), Retention::default());
        let mut w = s.writer("pixel").expect("writer");
        for h in 0..3 {
            w.push("cpu.pct", T0 + h * 3_600_000, 1.0).expect("push");
        }
        w.flush().expect("flush");
        s.set_retention(&Retention { raw_h: 1, ..Retention::default() }).expect("retention");
        assert_eq!(s.retention().raw_h, 1);
        assert!(s.set_retention(&Retention { raw_h: 0, ..Retention::default() }).is_err());
        // Two hours after the third hour began, the first hour's raw segment is past 1 h; the open one stays.
        let now = T0 + 3 * 3_600_000;
        let p = s.prune(now).expect("prune");
        assert_eq!(p.segments, 2, "{p:?}");
        let raw: Vec<(i64, bool)> =
            segments(&s.device_dir("pixel").join("raw")).expect("raw").into_iter().map(|(t, o, _)| (t, o)).collect();
        assert_eq!(raw, [(T0 + 2 * 3_600_000, true)]);
        // The rollups are still there.
        assert_eq!(s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 60_000 }, now, &[]).expect("long").points.len(), 2);
        let p = s.prune(now + 400 * 86_400_000).expect("prune all");
        assert_eq!(p.segments, 2, "the 10 s day and the 1 min week: {p:?}");
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn the_default_root() {
        // Absolute on every host (`/home/a` isn't on Windows).
        let home = std::env::temp_dir().join("home-a");
        let perf = std::env::temp_dir().join("p");
        let (h, p) = (home.display().to_string(), perf.display().to_string());
        let env = |pairs: Vec<(&'static str, String)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(Store::default_root(env(vec![(HOME, h.clone())])), Some(home.join(".simee").join("perf")));
        assert_eq!(Store::default_root(env(vec![(HOME, h.clone()), ("SIMEE_PERF_DIR", p)])), Some(perf));
        assert_eq!(Store::default_root(env(vec![(HOME, "relative".into())])), None);
        assert_eq!(Store::default_root(env(vec![])), None);
    }
}
