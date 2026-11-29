//! The series on disk: `series/<device>/<tier>/<start>.seg`, one writer per device, rollups as
//! raw segments close, torn tails recovered on open, and pruning by age.
//!
//! A device's raw samples go to the hour's segment, named `<start>.open` while it is written. When a
//! sample of a later hour arrives (or a writer opens and finds an earlier hour's `.open`), the hour
//! is rolled up into the day's 10 s segment and the week's 1 min segment, then renamed `.seg`: a
//! `.seg` file never changes again, and a crash between the rollup and the rename rolls the hour
//! up twice, which a read drops (points are deduplicated by time).
//!
//! # Live reads
//!
//! The rollup tiers have no point for the hour being written until it closes, so a query they
//! answer rolls the open hour up on the fly (from the `.open` segment, plus the owner's memory):
//! a chart at a 10 s or 1 min step always reaches now. Within the process that owns the device's
//! [`Writer`], [`Store::query`] also reads the writer's in-memory samples (its last 15 minutes,
//! [`HEAD_MS`]), so nothing is missing. Another process reads the disk only ([`Store::query_disk`]),
//! so it lags by what the writer hasn't flushed: its samples go to the file in blocks of
//! [`BLOCK_SAMPLES`] or every [`FLUSH_MS`] of sample time (the next `push` after that), whichever
//! comes first, so **a reader in another process is at most `FLUSH_MS` (10 s) plus the sampling
//! interval behind**, and more only while the writer is idle (call [`Writer::tick`]).
//!
//! # One writer, and what keeps the store small
//!
//! One writer per device: `series/<device>/writer.lock`, held with an OS file lock for the
//! writer's life, so a second writer (another `simee serve`, the desktop's server) fails fast with
//! `WouldBlock`. Readers take no lock: a frame being written is not yet whole, and
//! [`codec::scan`] stops before it.
//!
//! The writer enforces the retention ([`tier::Retention`]), holding its device's lock: when it
//! opens, when an hour closes, and at most every [`PRUNE_MS`] of sample time on `push` and
//! [`Writer::tick`]. The pass deletes closed segments past each tier's age and the records past
//! the long tier's age or `records_gb`. [`Store::prune`] does the same for every device whose
//! lock it can take (a device with a live writer elsewhere prunes itself).
//!
//! # Crashes
//!
//! A process crash (SIGKILL) loses only the samples not yet written: at most [`FLUSH_MS`] of each
//! metric (the file's blocks are in the OS's cache and survive the process). A power loss or kernel
//! crash can also lose what the OS had not yet written back: blocks of the open hour since its
//! last close (the raw file is flushed to disk when an hour closes, and the rollups as they are
//! written). Closed segments, `retention.json` and the records index are flushed before the
//! rename that publishes them, and the directory after, so a torn rename can't empty them.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::codec::{self, BLOCK_SAMPLES, Block};
use super::record::Records;
use super::tier::{self, Agg, Retention, Tier};
use super::{private, valid_device, valid_metric};

/// How much of each metric a writer keeps in memory for live charts, in ms.
pub const HEAD_MS: i64 = 15 * 60_000;

/// How long, in sample time, a writer holds samples before they go to the file, in ms.
pub const FLUSH_MS: i64 = 10_000;

/// How often, in sample time, a writer prunes while it runs, in ms.
pub const PRUNE_MS: i64 = 10 * 60_000;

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

/// What a prune deleted.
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

/// The host's clock, Unix ms.
fn wall_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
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

/// What one segment file holds of each metric: its first time, last time and sample count.
type Summary = BTreeMap<String, (i64, i64, u64)>;

/// Summaries of segment files by path, valid while the file's length and modification time are
/// what they were: a closed segment never changes, so a repeated `metrics` reads each once.
#[allow(clippy::type_complexity)]
static SUMMARIES: Mutex<Option<HashMap<PathBuf, (u64, Option<SystemTime>, Summary)>>> = Mutex::new(None);

/// A segment's summary, from the cache or the file. Only each frame's header is read, and the
/// last frame of each metric is decoded for its last time (after a crash's second roll-up of an
/// hour, that last frame can be an earlier hour's: `to` is then early by up to an hour).
fn summarize(path: &Path) -> io::Result<Summary> {
    let meta = fs::metadata(path)?;
    let key = (meta.len(), meta.modified().ok());
    let mut cache = SUMMARIES.lock().unwrap_or_else(|e| e.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some((len, modified, summary)) = map.get(path)
        && (*len, *modified) == key
    {
        return Ok(summary.clone());
    }
    let bytes = fs::read(path)?;
    let mut last: HashMap<&str, &[u8]> = HashMap::new();
    let mut out = Summary::new();
    for payload in codec::scan(&bytes).0 {
        let Some((metric, n, first)) = codec::header(payload) else { continue };
        let e = out.entry(metric.to_owned()).or_insert((first, first, 0));
        e.0 = e.0.min(first);
        e.2 += n as u64;
        last.insert(metric, payload);
    }
    for (metric, payload) in last {
        if let (Some(e), Ok(block)) = (out.get_mut(metric), codec::decode(payload))
            && let Some(&t) = block.times.last()
        {
            e.1 = e.1.max(t);
        }
    }
    if map.len() > 4096 {
        map.clear();
    }
    map.insert(path.to_owned(), (key.0, key.1, out.clone()));
    Ok(out)
}

/// Opens `path` for appending after its last whole frame, cutting off a torn tail first.
fn open_for_append(path: &Path) -> io::Result<File> {
    let mut f = private::open(path)?;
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

/// A writer's in-memory samples by metric.
type HeadMap = BTreeMap<String, VecDeque<(i64, f64)>>;
type Heads = Arc<Mutex<HeadMap>>;

/// The live writers of this process, by device directory: what [`Store::query`] reads besides the disk.
static LIVE: Mutex<Vec<(PathBuf, Weak<Mutex<HeadMap>>)>> = Mutex::new(Vec::new());

fn live_head(dir: &Path, metric: &str) -> Vec<(i64, f64)> {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let heads: Option<Heads> = live.iter().find(|(d, _)| d == dir).and_then(|(_, w)| w.upgrade());
    drop(live);
    heads
        .map(|h| h.lock().unwrap_or_else(|e| e.into_inner()).get(metric).map(|q| q.iter().copied().collect()).unwrap_or_default())
        .unwrap_or_default()
}

/// Deletes the closed segments of the device directory `dir` that `r` no longer keeps at `now`.
fn prune_dir(dir: &Path, r: &Retention, now: i64, out: &mut Pruned) -> io::Result<()> {
    for t in Tier::ALL {
        for (start, open, path) in segments(&dir.join(t.dir()))? {
            if !open && start + t.segment_ms() <= now - r.keep_ms(t) {
                let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                if fs::remove_file(&path).is_ok() {
                    out.segments += 1;
                    out.segment_bytes += bytes;
                }
            }
        }
    }
    Ok(())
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
        Records::under(&self.root)
    }

    /// Creates the root and `series/` private (0700), repairing a root that is looser.
    fn ensure_root(&self) -> io::Result<()> {
        private::dir(&self.root)?;
        private::dir(&self.root.join("series"))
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

    /// Saves `r` as the retention (written whole and flushed, then renamed into place).
    pub fn set_retention(&self, r: &Retention) -> io::Result<()> {
        if r.raw_h == 0 || r.mid_d == 0 || r.long_d == 0 || r.records_gb.is_nan() || r.records_gb < 0.0 {
            return Err(invalid("each tier keeps at least 1 hour or day, and records_gb is 0 or more".into()));
        }
        self.ensure_root()?;
        let tmp = self.root.join("retention.json.tmp");
        private::write_synced(&tmp, &serde_json::to_vec_pretty(r).map_err(io::Error::other)?)?;
        private::replace(&tmp, &self.root.join("retention.json"))
    }

    /// The writer for `device`'s series, at the host's clock: fails with `WouldBlock` while another
    /// holds it. It prunes as it opens.
    pub fn writer(&self, device: &str) -> io::Result<Writer> {
        self.writer_at(device, wall_ms())
    }

    /// [`Store::writer`] with the clock at `now` (Unix ms): what it prunes against until a sample
    /// says later. Tests and replays use it; a sampler pushing the host's time needs no more.
    pub fn writer_at(&self, device: &str, now: i64) -> io::Result<Writer> {
        check_device(device)?;
        self.ensure_root()?;
        Writer::open(self.clone(), device, now)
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

    /// `metric`'s raw samples in the hours not yet closed (`.open` segments) overlapping `[from, to]`.
    fn open_hours(&self, device: &str, metric: &str, from: i64, to: i64) -> io::Result<Vec<(i64, f64)>> {
        let dir = self.device_dir(device).join(Tier::Raw.dir());
        let mut out = Vec::new();
        for (start, open, path) in segments(&dir)? {
            if !open || start + Tier::Raw.segment_ms() <= from || start > to {
                continue;
            }
            match read_blocks(&path, Some(metric)) {
                Ok(blocks) => out.extend(blocks.iter().flat_map(|b| b.samples().map(|(at, v)| (at, v[0])))),
                // Closed since the listing: its rollups are on disk now.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// `metric`'s points in the window, from the tier [`tier::select`] picks at `now`. In the
    /// process that owns the device's [`Writer`] this includes the writer's samples still in
    /// memory; a rollup tier includes the open hour, rolled up on the fly.
    pub fn query(&self, device: &str, metric: &str, w: Window, now: i64) -> io::Result<Series> {
        check_device(device)?;
        let head = live_head(&self.device_dir(device), metric);
        self.query_with(device, metric, w, now, &head)
    }

    /// [`Store::query`] from the disk alone: what another process sees, up to [`FLUSH_MS`] behind
    /// the writer.
    pub fn query_disk(&self, device: &str, metric: &str, w: Window, now: i64) -> io::Result<Series> {
        self.query_with(device, metric, w, now, &[])
    }

    /// [`Store::query`] with `head` as the writer's in-memory samples. Raw samples wider than the
    /// step are rolled up; rollups coarser than their tier are merged.
    pub fn query_with(&self, device: &str, metric: &str, w: Window, now: i64, head: &[(i64, f64)]) -> io::Result<Series> {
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
            let mut aggs: Vec<Agg> = blocks.iter().flat_map(|b| b.samples().map(|(at, c)| Agg::from_columns(at, c))).collect();
            // The hour being written has no rollup yet: roll its samples up here. A bucket the
            // disk has too (an hour closing as we read) keeps the disk's point.
            let mut live = self.open_hours(device, metric, from, to)?;
            live.extend_from_slice(head);
            live.sort_by_key(|(at, _)| *at);
            live.dedup_by_key(|(at, _)| *at);
            aggs.extend(tier::rollup(&live, t.step_ms()));
            aggs.retain(|a| in_window(a.t));
            aggs.sort_by_key(|a| a.t);
            aggs.dedup_by_key(|a| a.t);
            (false, if step_ms > t.step_ms() { tier::merge(&aggs, step_ms) } else { aggs })
        };
        Ok(Series { metric: metric.to_owned(), tier: t, step_ms: if raw { t.step_ms() } else { step_ms.max(t.step_ms()) }, raw, points })
    }

    /// Each metric `device` has, with what each tier holds of it. A segment's summary comes from
    /// its frame headers (and one decoded block a metric), and is kept while the file is as it was,
    /// so a repeated call reads only what changed.
    pub fn metrics(&self, device: &str) -> io::Result<BTreeMap<String, Vec<Span>>> {
        check_device(device)?;
        let mut out: BTreeMap<String, Vec<Span>> = BTreeMap::new();
        for t in Tier::ALL {
            let mut spans: BTreeMap<String, Span> = BTreeMap::new();
            for (_, _, path) in segments(&self.device_dir(device).join(t.dir()))? {
                let summary = match summarize(&path) {
                    Ok(s) => s,
                    // Closed or pruned since the listing.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                for (metric, (first, last, points)) in summary {
                    let s = spans.entry(metric).or_insert(Span { tier: t, from: first, to: last, points: 0 });
                    s.from = s.from.min(first);
                    s.to = s.to.max(last);
                    s.points += points;
                }
            }
            for (m, s) in spans {
                out.entry(m).or_default().push(s);
            }
        }
        Ok(out)
    }

    /// Deletes what the retention no longer keeps at `now`: closed segments older than their tier
    /// keeps, then records older than the long tier or past `records_gb` (oldest first).
    ///
    /// A device's segments are pruned under its writer lock, so a device whose writer is alive
    /// (here or in another process) is skipped: that writer prunes it itself.
    pub fn prune(&self, now: i64) -> io::Result<Pruned> {
        let r = self.retention();
        let mut pruned = Pruned::default();
        let devices: Vec<PathBuf> = match fs::read_dir(self.root.join("series")) {
            Ok(entries) => entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        for dir in devices {
            let lock_path = dir.join("writer.lock");
            let lock = if lock_path.exists() { Some(private::open(&lock_path)?) } else { None };
            if let Some(lock) = &lock {
                match lock.try_lock() {
                    Ok(()) => {}
                    Err(fs::TryLockError::WouldBlock) => continue,
                    Err(fs::TryLockError::Error(e)) => return Err(e),
                }
            }
            prune_dir(&dir, &r, now, &mut pruned)?;
        }
        self.prune_records(&r, now, &mut pruned)?;
        Ok(pruned)
    }

    fn prune_records(&self, r: &Retention, now: i64, out: &mut Pruned) -> io::Result<()> {
        let (records, bytes) = self.records().prune(now - r.keep_ms(Tier::Long), r.records_bytes())?;
        out.records = records;
        out.record_bytes = bytes;
        Ok(())
    }
}

/// The one writer of a device's series.
pub struct Writer {
    store: Store,
    dir: PathBuf,
    device: String,
    _lock: File,
    /// The raw segment being written: its start and an append handle.
    open: Option<(i64, File)>,
    pending: BTreeMap<String, Vec<(i64, f64)>>,
    head: Heads,
    /// The latest time this writer has seen (a sample's, or the clock it opened at), Unix ms.
    clock: i64,
    flushed_at: i64,
    pruned_at: i64,
}

impl Writer {
    fn open(store: Store, device: &str, now: i64) -> io::Result<Writer> {
        let dir = store.device_dir(device);
        private::dir(&dir)?;
        for t in Tier::ALL {
            private::dir(&dir.join(t.dir()))?;
        }
        let lock = private::open(&dir.join("writer.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another process writes {device}'s performance series (it holds {})", dir.join("writer.lock").display()),
            ),
            fs::TryLockError::Error(e) => e,
        })?;
        let head: Heads = Arc::default();
        {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|(_, w)| w.strong_count() > 0);
            live.push((dir.clone(), Arc::downgrade(&head)));
        }
        let mut w = Writer {
            store,
            dir,
            device: device.to_owned(),
            _lock: lock,
            open: None,
            pending: BTreeMap::new(),
            head,
            clock: now,
            flushed_at: now,
            pruned_at: now,
        };
        // Every `.open` raw segment but the newest is an hour a crashed writer didn't close.
        let open: Vec<(i64, PathBuf)> =
            segments(&w.dir.join(Tier::Raw.dir()))?.into_iter().filter(|s| s.1).map(|(s, _, p)| (s, p)).collect();
        if let Some(((newest, path), older)) = open.split_last() {
            for (start, _) in older {
                w.roll_up(*start)?;
            }
            w.open = Some((*newest, open_for_append(path)?));
        }
        // What the retention no longer keeps goes now, before anything is written.
        w.maintain();
        Ok(w)
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    fn raw_path(&self, start: i64, open: bool) -> PathBuf {
        self.dir.join(Tier::Raw.dir()).join(format!("{start}.{}", if open { "open" } else { "seg" }))
    }

    /// Records `v` for `metric` at `t` (Unix ms), and does the writer's housekeeping that is due
    /// (see [`Writer::tick`]).
    ///
    /// Times must increase per metric. A sample can't go to an hour before the one being written
    /// (it is refused), so a sampler that pushes several metrics must push them in time order
    /// across the hour boundary: a `cpu.pct` sample at hh:59:59.9 pushed after a `frames.fps`
    /// sample at (hh+1):00:00.1 is refused. A host clock that steps back is refused the same way
    /// (per metric, and across the hour) until it catches up.
    pub fn push(&mut self, metric: &str, t: i64, v: f64) -> io::Result<()> {
        if !valid_metric(metric) {
            return Err(invalid(format!("`{metric}` isn't a metric name (lowercase letters, digits, `.` and `_`)")));
        }
        let last = self.heads().get(metric).and_then(|h| h.back()).map(|(at, _)| *at);
        if last.is_some_and(|l| t <= l) {
            return Err(invalid(format!("{metric} at {t} isn't after its last sample")));
        }
        let seg = Tier::Raw.segment_of(t);
        match self.open.as_ref().map(|(s, _)| *s) {
            Some(s) if seg < s => return Err(invalid(format!("{metric} at {t} is before the hour being written"))),
            Some(s) if seg > s => {
                self.flush()?;
                self.open = None;
                self.clock = self.clock.max(t);
                self.close(s)?;
            }
            _ => {}
        }
        if self.open.is_none() {
            self.open = Some((seg, open_for_append(&self.raw_path(seg, true))?));
        }
        {
            let mut heads = self.heads();
            let head = heads.entry(metric.to_owned()).or_default();
            head.push_back((t, v));
            while head.front().is_some_and(|(at, _)| *at <= t - HEAD_MS) {
                head.pop_front();
            }
        }
        let pending = self.pending.entry(metric.to_owned()).or_default();
        pending.push((t, v));
        if pending.len() >= BLOCK_SAMPLES {
            let full = std::mem::take(pending);
            self.write_raw(metric, &full)?;
        }
        self.tick(t)
    }

    fn heads(&self) -> std::sync::MutexGuard<'_, HeadMap> {
        self.head.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write_raw(&mut self, metric: &str, samples: &[(i64, f64)]) -> io::Result<()> {
        let Some((_, f)) = self.open.as_mut() else { return Ok(()) };
        let points: Vec<(i64, Vec<f64>)> = samples.iter().map(|(t, v)| (*t, vec![*v])).collect();
        f.write_all(&frames(metric, 1, &points))
    }

    /// Writes every metric's waiting samples as (short) blocks, in one write.
    pub fn flush(&mut self) -> io::Result<()> {
        let mut out = Vec::new();
        for (metric, samples) in &mut self.pending {
            if !samples.is_empty() {
                let points: Vec<(i64, Vec<f64>)> = samples.drain(..).map(|(t, v)| (t, vec![v])).collect();
                out.extend(frames(metric, 1, &points));
            }
        }
        self.flushed_at = self.clock;
        match self.open.as_mut() {
            Some((_, f)) if !out.is_empty() => f.write_all(&out),
            _ => Ok(()),
        }
    }

    /// The writer's housekeeping at `now` (Unix ms): flushes samples held for [`FLUSH_MS`], so a
    /// reader in another process is never further behind, and prunes every [`PRUNE_MS`] (the
    /// retention). `push` calls it with each sample's time; an idle owner (nothing sampled for a
    /// while) calls it from a timer. A failing prune is retried at the next interval.
    pub fn tick(&mut self, now: i64) -> io::Result<()> {
        self.clock = self.clock.max(now);
        if self.clock - self.flushed_at >= FLUSH_MS {
            self.flush()?;
        }
        if self.clock - self.pruned_at >= PRUNE_MS {
            self.maintain();
        }
        Ok(())
    }

    /// A prune that never fails the caller: the next interval retries it.
    fn maintain(&mut self) {
        self.pruned_at = self.clock;
        let _ = self.prune(self.clock);
    }

    /// Prunes at `now`: this device's closed segments (its lock is held), then every other
    /// device's whose lock is free, and the records.
    pub fn prune(&mut self, now: i64) -> io::Result<Pruned> {
        let r = self.store.retention();
        let mut pruned = Pruned::default();
        prune_dir(&self.dir, &r, now, &mut pruned)?;
        let rest = self.store.prune(now)?;
        pruned.segments += rest.segments;
        pruned.segment_bytes += rest.segment_bytes;
        pruned.records = rest.records;
        pruned.record_bytes = rest.record_bytes;
        Ok(pruned)
    }

    /// `metric`'s samples in memory since `since` (Unix ms): the last [`HEAD_MS`] at most.
    pub fn head(&self, metric: &str, since: i64) -> Vec<(i64, f64)> {
        self.heads().get(metric).map(|h| h.iter().filter(|(t, _)| *t >= since).copied().collect()).unwrap_or_default()
    }

    /// Rolls up the raw hour starting at `start` into the 10 s and 1 min tiers and renames it `.seg`.
    fn roll_up(&mut self, start: i64) -> io::Result<()> {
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
        // Cut a torn tail and flush the hour before it is frozen.
        open_for_append(&path)?.sync_data()?;
        private::replace(&path, &self.raw_path(start, false))
    }

    /// Closes the raw hour at `start`: rolls it up, then prunes (an hour closing is when the oldest
    /// hour of the raw tier ages out).
    fn close(&mut self, start: i64) -> io::Result<()> {
        self.roll_up(start)?;
        self.maintain();
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.flush();
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let me = Arc::downgrade(&self.head);
        live.retain(|(_, w)| w.strong_count() > 0 && !w.ptr_eq(&me));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::record::Manifest;
    use crate::platform::Platform;

    /// On the hour (2025-11-24 16:00 UTC).
    const T0: i64 = 1_764_000_000_000;
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 86_400_000;

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-perf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    fn win(from: i64, to: i64, step_ms: i64) -> Window {
        Window { from, to, step_ms }
    }

    fn raw_segments(s: &Store, device: &str) -> Vec<(i64, bool)> {
        segments(&s.device_dir(device).join("raw")).expect("raw").into_iter().map(|(t, o, _)| (t, o)).collect()
    }

    /// A record of `size` bytes of artifact.
    fn record(s: &Store, device: &str, t0: i64, t1: i64, size: usize) -> Manifest {
        let r = s.records();
        let id = Records::new_id("trace", t0);
        let dir = r.create_dir(device, &id).expect("dir");
        fs::write(dir.join("t.bin"), vec![0u8; size]).expect("artifact");
        r.commit(Manifest {
            id,
            kind: "trace".into(),
            device: device.into(),
            platform: Platform::Android,
            app: None,
            t0,
            t1,
            tool: "perfetto".into(),
            tool_version: None,
            format: "perfetto-trace".into(),
            bytes: 0,
            path: "t.bin".into(),
            open_with: None,
            summary: serde_json::json!({}),
        })
        .expect("commit")
    }

    #[test]
    fn samples_round_trip_through_every_tier() {
        let s = temp("tiers");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        // Two hours and a bit of 1 Hz CPU, so the first two hours close and roll up.
        let n = 2 * 3600 + 30;
        for i in 0..n {
            w.push("cpu.pct", T0 + i * 1000, (i % 100) as f64).expect("push");
        }
        w.flush().expect("flush");
        let now = T0 + n * 1000;
        let raw = s.query("pixel", "cpu.pct", win(T0, now, 1000), now).expect("raw");
        assert_eq!((raw.tier, raw.raw, raw.points.len()), (Tier::Raw, true, n as usize));
        assert_eq!(raw.points[150], Agg::sample(T0 + 150_000, 50.0));
        // The rollup tiers also have the open third hour, rolled up on the read.
        let mid = s.query("pixel", "cpu.pct", win(T0, now, 10_000), now).expect("mid");
        assert_eq!((mid.tier, mid.points.len()), (Tier::Mid, 723));
        assert_eq!(mid.points[0], Agg { t: T0, min: 0.0, max: 9.0, mean: 4.5, p95: 9.0, count: 10 });
        assert_eq!(mid.points[722].count, 10);
        let long = s.query("pixel", "cpu.pct", win(T0, now, 60_000), now).expect("long");
        assert_eq!((long.tier, long.points.len()), (Tier::Long, 121));
        assert_eq!((long.points[0].min, long.points[0].max, long.points[0].count), (0.0, 59.0, 60));
        assert_eq!(long.points[120].count, 30);
        // A 5 min step merges the 1 min tier's points.
        let wide = s.query("pixel", "cpu.pct", win(T0, now, 300_000), now).expect("wide");
        assert_eq!((wide.tier, wide.step_ms, wide.points.len(), wide.points[0].count), (Tier::Long, 300_000, 25, 300));
        // A 5 s step rolls raw samples up.
        let five = s.query("pixel", "cpu.pct", win(T0, T0 + 59_999, 5_000), now).expect("five");
        assert_eq!((five.tier, five.raw, five.points.len()), (Tier::Raw, false, 12));
        // What each tier holds on disk: closed hours only.
        let m = s.metrics("pixel").expect("metrics");
        let spans: Vec<(Tier, u64)> = m["cpu.pct"].iter().map(|s| (s.tier, s.points)).collect();
        assert_eq!(spans, [(Tier::Raw, n as u64), (Tier::Mid, 720), (Tier::Long, 120)]);
        let (raw_span, mid_span) = (&m["cpu.pct"][0], &m["cpu.pct"][1]);
        assert_eq!((raw_span.from, raw_span.to), (T0, T0 + (n - 1) * 1000));
        assert_eq!((mid_span.from, mid_span.to), (T0, T0 + 2 * HOUR - 10_000));
        assert_eq!(s.devices().expect("devices"), ["pixel"]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn the_head_serves_what_is_not_yet_on_disk() {
        let s = temp("head");
        let mut w = s.writer_at("ios-1", T0).expect("writer");
        for i in 0..8 {
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        let q = win(T0, T0 + 60_000, 1000);
        // Another process, reading the disk, sees none of the 8 yet; the owner process sees all.
        assert!(s.query_disk("ios-1", "frames.fps", q, T0).expect("disk").points.is_empty());
        assert_eq!(s.query("ios-1", "frames.fps", q, T0).expect("live").points.len(), 8);
        let head = w.head("frames.fps", T0);
        assert_eq!(head.len(), 8);
        assert_eq!(s.query_with("ios-1", "frames.fps", q, T0, &head).expect("with head").points.len(), 8);
        // The head keeps 15 minutes.
        for i in 8..2000 {
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        assert_eq!(w.head("frames.fps", 0).len(), (HEAD_MS / 1000) as usize);
        // Out of order, a bad name, an earlier hour: refused.
        assert!(w.push("frames.fps", T0, 1.0).is_err());
        assert!(w.push("Bad Name", T0 + 3_000_000, 1.0).is_err());
        // Once the writer is gone the process has no live samples either.
        drop(w);
        assert!(
            s.query("ios-1", "frames.fps", win(T0 + 1_990_000, T0 + 2_100_000, 1000), T0 + 2_000_000).expect("gone").points.len() <= 10
        );
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn the_rollup_tiers_reach_now_and_another_process_lags_by_at_most_the_flush_interval() {
        let s = temp("live");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        // 95 s into the first hour, at 1 Hz: nothing is closed.
        for i in 0..95 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        let now = T0 + 94_000;
        // The 24 h chart's default step (144 s) and the last hour at 10 s both have the open hour.
        let day = s.query("pixel", "cpu.pct", win(now - DAY, now, 144_000), now).expect("day");
        assert_eq!((day.tier, day.points.iter().map(|p| u64::from(p.count)).sum::<u64>()), (Tier::Long, 95));
        let hour = s.query("pixel", "cpu.pct", win(now - HOUR, now, 10_000), now).expect("hour");
        assert_eq!((hour.tier, hour.points.len(), hour.points[9].count), (Tier::Mid, 10, 5));
        // Another process reads the disk: the 10 s flushes (at t = 10, 20, ... s) have reached it, so
        // it is behind by under FLUSH_MS of samples.
        let disk = s.query_disk("pixel", "cpu.pct", win(T0, now, 1000), now).expect("disk");
        let lag = now - disk.points.last().map_or(T0, |p| p.t);
        assert!(lag < FLUSH_MS, "the disk is {lag} ms behind");
        assert!(disk.points.len() >= 85, "{}", disk.points.len());
        // And its rollup tiers still reach the flushed samples.
        let disk_mid = s.query_disk("pixel", "cpu.pct", win(now - HOUR, now, 10_000), now).expect("disk mid");
        assert_eq!((disk_mid.tier, disk_mid.points.len()), (Tier::Mid, 10));
        // An idle owner's tick flushes what the next push would have.
        w.tick(now + FLUSH_MS).expect("tick");
        let after = s.query_disk("pixel", "cpu.pct", win(T0, now, 1000), now).expect("after");
        assert_eq!(after.points.len(), 95);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_torn_last_block_is_recovered_on_open() {
        let s = temp("torn");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for i in 0..240 {
            w.push("cpu.pct", T0 + i * 1000, i as f64).expect("push");
        }
        drop(w);
        let path = s.device_dir("pixel").join("raw").join(format!("{T0}.open"));
        let len = fs::metadata(&path).expect("segment").len();
        // A crash mid-write: half a frame after the two whole ones.
        let mut f = private::append(&path).expect("open");
        f.write_all(&codec::MAGIC).expect("torn");
        f.write_all(&[200, 0, 0, 0, 1, 2]).expect("torn");
        drop(f);
        // Readers stop before it.
        assert_eq!(s.query_disk("pixel", "cpu.pct", win(T0, T0 + 600_000, 1000), T0).expect("read").points.len(), 240);
        // A writer cuts it and appends after the whole frames.
        let mut w = s.writer_at("pixel", T0 + 240_000).expect("reopen");
        assert_eq!(fs::metadata(&path).expect("segment").len(), len);
        for i in 240..360 {
            w.push("cpu.pct", T0 + i * 1000, i as f64).expect("push");
        }
        assert_eq!(s.query("pixel", "cpu.pct", win(T0, T0 + 600_000, 1000), T0).expect("read").points.len(), 360);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_crashed_writers_hour_is_rolled_up_when_the_next_opens() {
        let s = temp("crashed");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for i in 0..120 {
            w.push("mem.footprint", T0 + i * 1000, 1e9).expect("push");
        }
        // The writer goes without closing its hour (a crash, or a server stopped mid-hour), and a
        // later one's next hour is on disk too.
        drop(w);
        let next = T0 + HOUR;
        let path = s.device_dir("pixel").join("raw").join(format!("{next}.open"));
        let payload = codec::encode("mem.footprint", 1, &[next], &[2e9]).expect("encode");
        fs::write(&path, codec::frame(&payload)).expect("next hour");
        let w = s.writer_at("pixel", next).expect("new writer");
        assert!(s.device_dir("pixel").join("raw").join(format!("{T0}.seg")).exists(), "the old hour closed");
        let mid = s.query_disk("pixel", "mem.footprint", win(T0, next - 1, 10_000), next).expect("mid");
        assert_eq!(mid.points.len(), 12);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn one_writer_per_device_and_a_reader_during_a_write() {
        let s = temp("lock");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        let err = s.writer_at("pixel", T0).err().expect("a second writer");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains("another process writes pixel"), "{err}");
        // Another device has its own lock.
        let other = s.writer_at("ipad", T0).expect("another device");
        // A reader while a frame is half on disk sees the whole blocks only.
        // 120 samples 50 ms apart: a full block, before the time-based flush is due.
        for i in 0..120 {
            w.push("cpu.pct", T0 + i * 50, 1.0).expect("push");
        }
        let path = s.device_dir("pixel").join("raw").join(format!("{T0}.open"));
        let frame = codec::frame(&codec::encode("cpu.pct", 1, &[T0 + 200_000], &[2.0]).expect("encode"));
        let mut f = private::append(&path).expect("open");
        f.write_all(&frame[..frame.len() / 2]).expect("half");
        let q = win(T0, T0 + 600_000, 1000);
        assert_eq!(s.query_disk("pixel", "cpu.pct", q, T0).expect("read").points.len(), 120);
        f.write_all(&frame[frame.len() / 2..]).expect("rest");
        assert_eq!(s.query_disk("pixel", "cpu.pct", q, T0).expect("read").points.len(), 121);
        drop((w, other));
        // Released when the writer goes.
        let _again = s.writer_at("pixel", T0).expect("the lock was released");
        assert!(s.writer("../etc").is_err());
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_writer_prunes_as_hours_close_and_old_tiers_go() {
        let s = temp("prune");
        assert_eq!(s.retention(), Retention::default());
        s.set_retention(&Retention { raw_h: 1, ..Retention::default() }).expect("retention");
        assert_eq!(s.retention().raw_h, 1);
        assert!(s.set_retention(&Retention { raw_h: 0, ..Retention::default() }).is_err());
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for h in 0..3 {
            w.push("cpu.pct", T0 + h * HOUR, 1.0).expect("push");
        }
        // The third hour's first sample closed the second hour and pruned: the first hour's raw
        // segment is past 1 h and gone, with no one asking.
        assert_eq!(raw_segments(&s, "pixel"), [(T0 + HOUR, false), (T0 + 2 * HOUR, true)]);
        // Three hours on, the second goes; the open one stays.
        let now = T0 + 3 * HOUR;
        let p = w.prune(now).expect("prune");
        assert_eq!(p.segments, 1, "{p:?}");
        assert_eq!(raw_segments(&s, "pixel"), [(T0 + 2 * HOUR, true)]);
        // The rollups are still there.
        assert_eq!(s.query_disk("pixel", "cpu.pct", win(T0, now, 60_000), now).expect("long").points.len(), 3);
        // A year on, the 10 s day and the 1 min week are past their ages.
        let p = w.prune(now + 400 * DAY).expect("prune all");
        assert_eq!(p.segments, 2, "the 10 s day and the 1 min week: {p:?}");
        assert!(segments(&s.device_dir("pixel").join("10s")).expect("10s").is_empty());
        assert!(segments(&s.device_dir("pixel").join("1m")).expect("1m").is_empty());
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn opening_a_writer_and_the_tick_prune_and_the_budget_removes_records() {
        let s = temp("budget");
        // Old tiers on disk from an earlier run, and two records of about 2 KB each.
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for h in 0..3 {
            w.push("cpu.pct", T0 + h * HOUR, 1.0).expect("push");
        }
        drop(w);
        let old = record(&s, "pixel", T0, T0 + 10, 2000);
        let kept = record(&s, "pixel", T0 + 400 * DAY, T0 + 400 * DAY + 10, 2000);
        let newest = record(&s, "pixel", T0 + 401 * DAY, T0 + 401 * DAY + 10, 2000);
        // Opening a writer 400 days later prunes: raw hours past 24 h, the 10 s and 1 min tiers
        // past their ages, and the record that ended before the 1 min tier's 90 days.
        let later = T0 + 401 * DAY + 20;
        let mut w = s.writer_at("pixel", later).expect("reopen");
        assert_eq!(raw_segments(&s, "pixel"), [(T0 + 2 * HOUR, true)], "the open hour stays");
        assert!(segments(&s.device_dir("pixel").join("10s")).expect("10s").is_empty());
        assert!(segments(&s.device_dir("pixel").join("1m")).expect("1m").is_empty());
        let ids = |s: &Store| s.records().all().expect("all").into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(&s), [kept.id.clone(), newest.id.clone()], "{}", old.id);
        assert!(!s.records().dir("pixel", &old.id).expect("dir").exists());
        // Over budget (room for one): the tick prunes the oldest, once PRUNE_MS has passed.
        s.set_retention(&Retention { records_gb: (newest.bytes + 100) as f64 / 1e9, ..Retention::default() }).expect("budget");
        w.tick(later + PRUNE_MS - 1).expect("tick");
        assert_eq!(ids(&s).len(), 2, "not yet due");
        w.tick(later + PRUNE_MS).expect("tick");
        assert_eq!(ids(&s), std::slice::from_ref(&newest.id));
        assert!(!s.records().dir("pixel", &kept.id).expect("dir").exists());
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_stores_prune_skips_a_device_whose_writer_is_alive() {
        let s = temp("skip");
        let mut w = s.writer_at("live", T0).expect("writer");
        w.push("cpu.pct", T0, 1.0).expect("push");
        w.push("cpu.pct", T0 + HOUR, 1.0).expect("push");
        let mut idle = s.writer_at("gone", T0).expect("writer");
        idle.push("cpu.pct", T0, 1.0).expect("push");
        idle.push("cpu.pct", T0 + HOUR, 1.0).expect("push");
        drop(idle);
        s.set_retention(&Retention { raw_h: 1, ..Retention::default() }).expect("retention");
        let p = s.prune(T0 + 5 * HOUR).expect("prune");
        assert_eq!(p.segments, 1, "only the device with no writer: {p:?}");
        assert_eq!(raw_segments(&s, "live").len(), 2);
        assert_eq!(raw_segments(&s, "gone"), [(T0 + HOUR, true)]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn two_days_at_1_hz_stay_within_the_retention() {
        let s = temp("steady");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for i in 0..(2 * 86_400) {
            w.push("cpu.pct", T0 + i * 1000, (i % 7) as f64).expect("push");
        }
        // 24 closed hours and the open one: the raw tier doesn't grow with time.
        let raw = raw_segments(&s, "pixel");
        assert!(raw.len() <= 25, "{} raw segments", raw.len());
        assert!(raw.last().is_some_and(|(_, open)| *open));
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_private() {
        use crate::hostfs::PermissionsExt;
        let s = temp("perm");
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for i in 0..200 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        s.set_retention(&Retention::default()).expect("retention");
        let rec = record(&s, "pixel", T0, T0 + 5, 10);
        for dir in [
            s.root().to_owned(),
            s.root().join("series"),
            s.device_dir("pixel"),
            s.device_dir("pixel").join("raw"),
            s.root().join("records"),
        ] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
        assert_eq!(mode(&s.records().dir("pixel", &rec.id).expect("dir")), 0o700);
        for file in [
            s.device_dir("pixel").join("writer.lock"),
            s.device_dir("pixel").join("raw").join(format!("{T0}.open")),
            s.root().join("retention.json"),
            s.root().join("records").join("index.jsonl"),
            s.root().join("records").join("index.lock"),
            s.records().dir("pixel", &rec.id).expect("dir").join("manifest.json"),
        ] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        drop(w);
        // A root that is looser is repaired when a writer opens.
        crate::hostfs::set_mode(s.root(), 0o755).expect("loosen");
        let _w = s.writer_at("pixel", T0).expect("repair");
        assert_eq!(mode(s.root()), 0o700);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn metrics_read_each_segment_once() {
        let s = temp("spans");
        let mut w = s.writer_at("pixel", T0).expect("writer");
        for i in 0..3700 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
            w.push("frames.fps", T0 + i * 1000 + 500, 60.0).expect("push");
        }
        w.flush().expect("flush");
        let m = s.metrics("pixel").expect("metrics");
        let fps = &m["frames.fps"][0];
        assert_eq!((fps.tier, fps.from, fps.to, fps.points), (Tier::Raw, T0 + 500, T0 + 3_699_500, 3700));
        // A second call answers from the summaries; more samples change the open file's.
        assert_eq!(s.metrics("pixel").expect("again"), m);
        w.push("cpu.pct", T0 + 3_700_000, 1.0).expect("push");
        w.flush().expect("flush");
        assert_eq!(s.metrics("pixel").expect("grown")["cpu.pct"][0].points, 3701);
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
