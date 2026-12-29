//! The series on disk: `series/<device>/<tier>/<start>.seg`, one writer per device, rollups as
//! raw segments close, torn tails recovered on open, and pruning by age.
//!
//! A device's raw samples go to the hour's segment, named `<start>.open` while it is written. When a
//! sample of a later hour arrives (or a writer opens and finds an earlier hour's `.open`), the hour
//! is closed: rolled up into the day's 10 s segment and the week's 1 min segment, rewritten as full
//! blocks into `<start>.seg` (which never changes again), and its `.open` removed; then the store is
//! pruned to its retention. A crash part way through redoes the close on the next open: the
//! rollups are appended twice, which a read drops (points are deduplicated by time). A query
//! answered by a rolled-up tier rolls the hour not yet closed up from its raw samples, so the
//! newest hour is never missing from a chart.
//!
//! Samples wait in memory until a block of [`BLOCK_SAMPLES`] fills, [`FLUSH_MS`] passes or the
//! writer flushes; a reader in another process sees the blocks on disk, and the writer's own
//! process also has its 15-minute head ([`Writer::head`]).
//!
//! What a crash can lose: a SIGKILL loses each metric's samples still in memory (at most
//! [`FLUSH_MS`] of them); a power loss can also lose the open hour's blocks the OS hadn't written
//! yet (they aren't synced one by one). A closed hour, its rollups, the retention and the record
//! index are synced, and each file replaced by a rename is synced before it and its directory
//! after, so a power loss leaves the old file or the new one.
//!
//! One writer per device: `series/<device>/writer.lock`, held with an OS file lock for the
//! writer's life, so a second writer (another `simee serve`, the desktop's server) fails fast with
//! `WouldBlock` and asks the owner instead. A dropped writer unlocks before it closes the file, so
//! a child process that inherited the descriptor (forked and not yet exec'd) can't keep the lock.
//! Readers take no lock: a frame being written is not yet whole, and [`codec::scan`] stops before
//! it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::codec::{self, BLOCK_SAMPLES, Block};
use super::record::Records;
use super::tier::{self, Agg, Retention, Tier};
use super::{private_dir, private_file, replace_file, sync_dir, valid_device, valid_metric};

/// How much of each metric a writer keeps in memory for live charts, in ms.
pub const HEAD_MS: i64 = 15 * 60_000;

/// The longest a sample waits in memory before its (short) block is written, in ms of sample time:
/// checked for every metric on every push, so a metric pushed rarely is written once any later
/// sample is this much newer.
pub const FLUSH_MS: i64 = 10_000;

/// How far past the store's clock a sample may be, in ms: a sample further ahead (a µs time pushed
/// as ms, a device's clock) is refused, so it can't close the hour being written early.
pub const FUTURE_SLACK_MS: i64 = 60_000;

/// Unix ms by the host's clock.
pub fn wall_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// What a store reads the time from.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// One writer's in-memory head, shared with the store's queries in its process.
type Heads = Mutex<BTreeMap<String, VecDeque<(i64, f64)>>>;

/// The writers open in this process, by device directory: a query here merges its head, so the
/// process that owns a device's series sees every sample, flushed or not.
static LIVE: Mutex<Vec<(PathBuf, Weak<Heads>)>> = Mutex::new(Vec::new());

fn live_head(dir: &Path, metric: &str, from: i64, to: i64) -> Vec<(i64, f64)> {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(heads) = live.iter().find(|(d, _)| d == dir).and_then(|(_, w)| w.upgrade()) else { return Vec::new() };
    drop(live);
    let heads = heads.lock().unwrap_or_else(|e| e.into_inner());
    heads.get(metric).map(|h| h.iter().filter(|(t, _)| (from..=to).contains(t)).copied().collect()).unwrap_or_default()
}

/// What each segment file holds of each metric (count, first and last time), by device directory
/// and then path, kept while the file's length is unchanged: a closed raw hour never changes, and a
/// rollup file only grows. Per device so that forgetting a pruned file costs what that device has
/// (#727), never what the store has.
type Summary = Vec<(String, u64, i64, i64)>;
type SpanCache = HashMap<PathBuf, HashMap<PathBuf, (u64, Summary)>>;
static SPANS: Mutex<Option<SpanCache>> = Mutex::new(None);

/// Drops what the cache holds of `device_dir`'s files that aren't in `listed` (pruned since they
/// were summarized), and returns how many of the device's entries it looked at. It looks at that
/// device's entries and no other's, and asks the disk nothing: `listed` is the directory listing the
/// caller already made.
fn forget_unlisted(device_dir: &Path, listed: &HashSet<PathBuf>) -> usize {
    let mut cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(files) = cache.get_or_insert_default().get_mut(device_dir) else { return 0 };
    let seen = files.len();
    files.retain(|p, _| listed.contains(p));
    if files.is_empty() {
        cache.get_or_insert_default().remove(device_dir);
    }
    seen
}

/// Drops `path`'s cached summary (the file was deleted).
fn forget(device_dir: &Path, path: &Path) {
    let mut cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(files) = cache.get_or_insert_default().get_mut(device_dir) {
        files.remove(path);
    }
}

/// The variable that names the user's home: `HOME` on unix, `USERPROFILE` on Windows.
const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// [`Store::no_default_root`] for a Windows host or another (an argument, so every host tests both).
fn no_root_message(windows: bool) -> String {
    let missing = if windows { "LOCALAPPDATA or USERPROFILE" } else { "HOME" };
    format!("no performance store: set SIMEE_PERF_DIR (or SIMEE_STATE_DIR), or {missing}, to an absolute path")
}

/// [`Store::default_root`] for a Windows host or another (an argument, so every host tests both).
fn default_root_for(var: impl Fn(&str) -> Option<String>, windows: bool) -> Option<PathBuf> {
    let absolute = |key: &str| var(key).filter(|v| Path::new(v).is_absolute());
    let local = || windows.then(|| absolute("LOCALAPPDATA")).flatten().map(|d| Path::new(&d).join("simee").join("perf"));
    absolute("SIMEE_PERF_DIR")
        .map(PathBuf::from)
        .or_else(|| absolute("SIMEE_STATE_DIR").map(|s| Path::new(&s).join("perf")))
        .or_else(local)
        .or_else(|| absolute(HOME).map(|h| Path::new(&h).join(".simee").join("perf")))
}

/// The store's root: `series/`, `records/` and `retention.json`, and the clock its writers prune by.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    clock: Clock,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish_non_exhaustive()
    }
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

/// Each metric in a segment file: (metric, points, first time, last time), from the cache while the
/// file's length is what it was. A file gone since the listing has none.
fn segment_summary(device_dir: &Path, path: &Path) -> io::Result<Summary> {
    let len = match fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if let Some((l, summary)) =
        SPANS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().get(device_dir).and_then(|files| files.get(path))
        && *l == len
    {
        return Ok(summary.clone());
    }
    let bytes = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let mut by_metric: BTreeMap<&str, (u64, i64, &[u8])> = BTreeMap::new();
    for payload in codec::scan(&bytes).0 {
        let Some((metric, n, first)) = codec::header(payload) else { continue };
        let e = by_metric.entry(metric).or_insert((0, first, payload));
        e.0 += n as u64;
        e.1 = e.1.min(first);
        e.2 = payload;
    }
    let summary: Summary = by_metric
        .into_iter()
        .map(|(m, (n, first, last))| {
            let to = codec::decode(last).ok().and_then(|b| b.times.last().copied()).unwrap_or(first);
            (m.to_owned(), n, first, to)
        })
        .collect();
    let mut cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_default().entry(device_dir.to_owned()).or_default().insert(path.to_owned(), (bytes.len() as u64, summary.clone()));
    Ok(summary)
}

/// Opens `path` for appending after its last whole frame, cutting off a torn tail first.
fn open_for_append(path: &Path) -> io::Result<File> {
    let mut f = private_file().read(true).write(true).create(true).truncate(false).open(path)?;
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
    /// The store at `root`, on the host's clock.
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store::with_clock(root, Arc::new(wall_ms))
    }

    /// The store at `root` on `clock` (Unix ms): what its writers prune by and refuse samples past.
    pub fn with_clock(root: impl Into<PathBuf>, clock: Clock) -> Store {
        Store { root: root.into(), clock }
    }

    /// Now, by the store's clock.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// `$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf` (so one variable keeps the store and the
    /// recordings under it out of the home directory; #1874), else `~/.simee/perf`; `None` when
    /// none names an absolute path. On Windows the last is `%LOCALAPPDATA%\simee\perf`, beside the
    /// state directory (#2014: the store and its recordings are large and the machine's, so local,
    /// not roaming), and `%USERPROFILE%\.simee\perf` only without `LOCALAPPDATA`.
    /// `var` reads the environment.
    pub fn default_root(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
        default_root_for(var, cfg!(windows))
    }

    /// The error when [`Store::default_root`] is `None`: names what is missing on this host.
    pub fn no_default_root() -> String {
        no_root_message(cfg!(windows))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The records beside the series.
    pub fn records(&self) -> Records {
        Records::new(self.root.join("records"))
    }

    /// The saved baselines checks compare with (#670).
    pub fn baselines(&self) -> super::baseline::Baselines {
        super::baseline::Baselines::new(self.root.join("baselines"))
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
        private_dir(&self.root)?;
        replace_file(&self.root.join("retention.json"), &serde_json::to_vec_pretty(r).map_err(io::Error::other)?)
    }

    /// The writer for `device`'s series: fails with `WouldBlock` while another holds it.
    pub fn writer(&self, device: &str) -> io::Result<Writer> {
        check_device(device)?;
        for dir in [self.root.clone(), self.root.join("series")] {
            private_dir(&dir)?;
        }
        Writer::open(self.clone(), self.device_dir(device), device)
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
    /// (the owner's in-memory raw samples, when this process is it). Raw samples wider than the
    /// step are rolled up; rollups coarser than their tier are merged. A rolled-up tier has nothing
    /// yet of the hours not closed (`.open` raw segments): those points are rolled up from the raw
    /// samples and the head.
    pub fn query(&self, device: &str, metric: &str, w: Window, now: i64, head: &[(i64, f64)]) -> io::Result<Series> {
        let Window { from, to, step_ms } = w;
        let step_ms = step_ms.max(1);
        check_device(device)?;
        let live = live_head(&self.device_dir(device), metric, from, to);
        let head: Vec<(i64, f64)> = head.iter().copied().chain(live).collect();
        let head = head.as_slice();
        let t = tier::select(step_ms, from, now, &self.retention());
        let in_window = |at: i64| (from..=to).contains(&at);
        let raw_samples = |blocks: &[Block], since: i64| -> Vec<(i64, f64)> {
            let mut samples: Vec<(i64, f64)> = blocks
                .iter()
                .flat_map(|b| b.samples().map(|(at, v)| (at, v[0])))
                .chain(head.iter().copied())
                .filter(|(at, _)| in_window(*at) && *at >= since)
                .collect();
            samples.sort_by_key(|(at, _)| *at);
            samples.dedup_by_key(|(at, _)| *at);
            samples
        };
        let (raw, points) = if t == Tier::Raw {
            let samples = raw_samples(&self.blocks(device, t, Some(metric), from, to)?, i64::MIN);
            if step_ms <= t.step_ms() {
                (true, samples.into_iter().map(|(at, v)| Agg::sample(at, v)).collect())
            } else {
                (false, tier::rollup(&samples, step_ms))
            }
        } else {
            check_device(device)?;
            // The first hour not yet rolled up: the oldest `.open` raw segment, else the head's.
            let open = segments(&self.device_dir(device).join(Tier::Raw.dir()))?.into_iter().filter(|s| s.1).map(|s| s.0).min();
            let cut = open.or_else(|| head.first().map(|(at, _)| Tier::Raw.segment_of(*at))).unwrap_or(i64::MAX);
            // Newest block first: a point written twice (an hour closed again) is its later copy.
            let mut aggs: Vec<Agg> = self
                .blocks(device, t, Some(metric), from, to)?
                .iter()
                .rev()
                .flat_map(|b| b.samples().map(|(at, c)| Agg::from_columns(at, c)))
                .filter(|a| in_window(a.t) && a.t < cut)
                .collect();
            aggs.sort_by_key(|a| a.t);
            aggs.dedup_by_key(|a| a.t);
            if cut <= to {
                let recent = raw_samples(&self.blocks(device, Tier::Raw, Some(metric), cut.max(from), to)?, cut);
                aggs.extend(tier::rollup(&recent, t.step_ms()));
            }
            (false, if step_ms > t.step_ms() { tier::merge(&aggs, step_ms) } else { aggs })
        };
        Ok(Series { metric: metric.to_owned(), tier: t, step_ms: if raw { t.step_ms() } else { step_ms.max(t.step_ms()) }, raw, points })
    }

    /// Each metric `device` has, with what each tier holds of it. Each segment file's summary is
    /// read from its blocks' headers (only each metric's last block is decoded, for its last time)
    /// and kept in memory while the file's length is unchanged.
    pub fn metrics(&self, device: &str) -> io::Result<BTreeMap<String, Vec<Span>>> {
        check_device(device)?;
        let dir = self.device_dir(device);
        let mut out: BTreeMap<String, Vec<Span>> = BTreeMap::new();
        let mut listed = HashSet::new();
        for t in Tier::ALL {
            let mut spans: BTreeMap<String, Span> = BTreeMap::new();
            for (_, _, path) in segments(&dir.join(t.dir()))? {
                let summary = segment_summary(&dir, &path)?;
                listed.insert(path);
                for (metric, n, first, last) in summary {
                    let s = spans.entry(metric).or_insert(Span { tier: t, from: first, to: last, points: 0 });
                    s.from = s.from.min(first);
                    s.to = s.to.max(last);
                    s.points += n;
                }
            }
            for (m, s) in spans {
                out.entry(m).or_default().push(s);
            }
        }
        forget_unlisted(&dir, &listed);
        Ok(out)
    }

    /// Deletes every device's closed segments older than the retention keeps at `now`, and the
    /// records [`Store::prune_records`] deletes.
    pub fn prune(&self, now: i64) -> io::Result<Pruned> {
        let mut pruned = Pruned::default();
        let devices: Vec<String> = match fs::read_dir(self.root.join("series")) {
            Ok(entries) => entries.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str().map(str::to_owned)).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        for d in devices.iter().filter(|d| valid_device(d)) {
            let (n, bytes) = self.prune_series(d, now)?;
            pruned.segments += n;
            pruned.segment_bytes += bytes;
        }
        (pruned.records, pruned.record_bytes) = self.prune_records(now)?;
        Ok(pruned)
    }

    /// Deletes `device`'s closed segments older than the retention keeps at `now` (never an open
    /// hour). Returns how many went and their bytes.
    pub fn prune_series(&self, device: &str, now: i64) -> io::Result<(u64, u64)> {
        check_device(device)?;
        let r = self.retention();
        let (mut n, mut bytes) = (0, 0);
        for t in Tier::ALL {
            for (start, open, path) in segments(&self.device_dir(device).join(t.dir()))? {
                if !open && start + t.segment_ms() <= now - r.keep_ms(t) {
                    let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    if fs::remove_file(&path).is_ok() {
                        forget(&self.device_dir(device), &path);
                        n += 1;
                        bytes += len;
                    }
                }
            }
        }
        Ok((n, bytes))
    }

    /// Deletes records that ended longer ago at `now` than the long tier keeps, then the oldest
    /// past `records_gb`.
    pub fn prune_records(&self, now: i64) -> io::Result<(u64, u64)> {
        let r = self.retention();
        self.records().prune(now - r.keep_ms(Tier::Long), r.records_bytes())
    }

    /// Adds a record ([`Records::commit_within`]), then prunes the records to the retention by the
    /// store's clock (a failed prune is logged, never the commit's error). A record bigger than
    /// `records_gb` is refused up front, before anything is recorded: the prune would delete it as
    /// soon as it was added. Its artifact stays in [`Records::dir`] for the caller to keep or delete.
    pub fn commit_record(&self, m: super::record::Manifest) -> io::Result<super::record::Manifest> {
        let m = self.records().commit_within(m, self.retention().records_bytes())?;
        if let Err(e) = self.prune_records(self.now()) {
            crate::serve_log::warn("sim_core", &format!("simee: perf: pruning the records after adding {}: {e}", m.id));
        }
        Ok(m)
    }

    /// Adds a record whose artifact is `bytes`: writes them (0600) as `m.path` in the record's new
    /// directory, then [`Store::commit_record`]s it. When either fails the directory is removed, so
    /// nothing the index doesn't list is left behind. For a measurement whose result is the
    /// artifact (a `ui_updates` window's JSON).
    pub fn commit_artifact(&self, m: super::record::Manifest, bytes: &[u8]) -> io::Result<super::record::Manifest> {
        if !super::record::valid_path(&m.path) {
            return Err(invalid(format!("a record's path is one file name in its directory, not `{}`", m.path)));
        }
        let dir = self.records().create_dir(&m.device, &m.id)?;
        let written = (|| {
            let mut f = private_file().write(true).create(true).truncate(true).open(dir.join(&m.path))?;
            f.write_all(bytes)?;
            f.sync_all()
        })();
        let committed = written.and_then(|()| self.commit_record(m));
        if committed.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        committed
    }
}

/// The one writer of a device's series.
pub struct Writer {
    store: Store,
    dir: PathBuf,
    device: String,
    /// `writer.lock`, held with an OS file lock (flock on unix) until the writer drops.
    lock: File,
    /// The raw segment being written: its start and an append handle.
    open: Option<(i64, File)>,
    pending: BTreeMap<String, Vec<(i64, f64)>>,
    /// The oldest sample in `pending` (i64::MAX when none): which push has blocks due.
    oldest: i64,
    head: Arc<Heads>,
    /// The newest sample time accepted (i64::MIN when none): what a clock stepped back is told by.
    latest: i64,
}

impl Writer {
    fn open(store: Store, dir: PathBuf, device: &str) -> io::Result<Writer> {
        private_dir(&dir)?;
        for t in Tier::ALL {
            private_dir(&dir.join(t.dir()))?;
        }
        let lock = private_file().write(true).create(true).truncate(false).open(dir.join("writer.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another process writes {device}'s performance series (it holds {})", dir.join("writer.lock").display()),
            ),
            fs::TryLockError::Error(e) => e,
        })?;
        let head: Arc<Heads> = Arc::default();
        {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|(d, w)| d != &dir && w.strong_count() > 0);
            live.push((dir.clone(), Arc::downgrade(&head)));
        }
        let mut w = Writer {
            store,
            dir,
            device: device.to_owned(),
            lock,
            open: None,
            pending: BTreeMap::new(),
            oldest: i64::MAX,
            head,
            latest: i64::MIN,
        };
        // An hour that starts after the clock (no sample of it passes `push`'s check) was written
        // while the clock was ahead of where it is now: closed, so this writer starts on the hour it is.
        let horizon = w.store.now() + FUTURE_SLACK_MS;
        let mut open = Vec::new();
        for (start, is_open, path) in segments(&w.dir.join(Tier::Raw.dir()))? {
            if !is_open {
                continue;
            }
            if start > horizon {
                w.close(start)?;
            } else {
                open.push((start, path));
            }
        }
        // Every `.open` raw segment but the newest is an hour a writer didn't close.
        if let Some(((newest, path), older)) = open.split_last() {
            for (start, _) in older {
                w.close(*start)?;
            }
            w.open = Some((*newest, open_for_append(path)?));
        }
        w.prune();
        Ok(w)
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    /// Prunes this device's series and the records by the store's clock. A failure is logged:
    /// recording goes on.
    fn prune(&self) {
        let now = self.store.now();
        if let Err(e) = self.store.prune_series(&self.device, now).and_then(|_| self.store.prune_records(now)) {
            crate::serve_log::warn("sim_core", &format!("simee: perf: pruning {}'s series: {e}", self.device));
        }
    }

    fn raw_path(&self, start: i64, open: bool) -> PathBuf {
        self.dir.join(Tier::Raw.dir()).join(format!("{start}.{}", if open { "open" } else { "seg" }))
    }

    /// Records `v` for `metric` at `t` (Unix ms).
    ///
    /// The writer moves forward in time: each metric's samples must increase, and the first sample
    /// of a later hour closes the hour before, after which nothing can be added to it. So a
    /// sampler pushes every metric of one reading before the next reading's (a late `cpu.pct` at
    /// hh:59:59.9 after `frames.fps` at hh+1:00:00.1 is refused), and a host clock stepped back
    /// has its samples refused until it passes the last one again, unless it was stepped back by
    /// more than [`FUTURE_SLACK_MS`]: a writer whose newest sample is that far ahead of the clock
    /// was moved there by a clock that was wrong, so the next sample the clock allows closes that
    /// hour (its samples stay, at the times they were taken) and starts over from the clock. A
    /// sample more than [`FUTURE_SLACK_MS`] past the store's clock is refused. A push that fails
    /// records nothing: the same sample can be pushed again.
    pub fn push(&mut self, metric: &str, t: i64, v: f64) -> io::Result<()> {
        if !valid_metric(metric) {
            return Err(invalid(format!("`{metric}` isn't a metric name (lowercase letters, digits, `.` and `_`)")));
        }
        let now = self.store.now();
        if t > now + FUTURE_SLACK_MS {
            return Err(invalid(format!("{metric} at {t} is {} s past the host's clock ({now}): times are Unix ms", (t - now) / 1000)));
        }
        self.start_over_if_clock_stepped_back(now)?;
        let last = self.head.lock().unwrap_or_else(|e| e.into_inner()).get(metric).and_then(|h| h.back()).map(|(at, _)| *at);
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
                self.prune();
            }
            _ => {}
        }
        // The hour's file opens before the sample is taken in anywhere: a failed open leaves the
        // store as it was, so the sample isn't shown by queries without ever being written, and
        // pushing it again isn't refused as out of order.
        if self.open.is_none() {
            self.open = Some((seg, open_for_append(&self.raw_path(seg, true))?));
        }
        {
            let mut heads = self.head.lock().unwrap_or_else(|e| e.into_inner());
            let head = heads.entry(metric.to_owned()).or_default();
            head.push_back((t, v));
            while head.front().is_some_and(|(at, _)| *at <= t - HEAD_MS) {
                head.pop_front();
            }
        }
        let latest_before = self.latest;
        self.latest = latest_before.max(t);
        let pending = self.pending.entry(metric.to_owned()).or_default();
        pending.push((t, v));
        self.oldest = self.oldest.min(t);
        if pending.len() < BLOCK_SAMPLES && t - self.oldest < FLUSH_MS {
            return Ok(());
        }
        // This metric's block when full; any metric's whose oldest sample is FLUSH_MS old.
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(m, p)| (m.as_str() == metric && p.len() >= BLOCK_SAMPLES) || p.first().is_some_and(|(at, _)| t - at >= FLUSH_MS))
            .map(|(m, _)| m.clone())
            .collect();
        for m in due {
            let samples = self.pending.remove(&m).unwrap_or_default();
            if let Err(e) = self.write_raw(&m, &samples) {
                // Still waiting for the next flush, as they were; this sample is the push's to refuse.
                self.pending.insert(m, samples);
                self.take_back(metric, t);
                self.latest = latest_before;
                return Err(e);
            }
        }
        self.oldest = self.pending.values().filter_map(|p| p.first().map(|(at, _)| *at)).min().unwrap_or(i64::MAX);
        Ok(())
    }

    /// Undoes the push of `metric` at `t`: out of the head and the waiting samples.
    fn take_back(&mut self, metric: &str, t: i64) {
        if let Some(head) = self.head.lock().unwrap_or_else(|e| e.into_inner()).get_mut(metric)
            && head.back().is_some_and(|(at, _)| *at == t)
        {
            head.pop_back();
        }
        if let Some(pending) = self.pending.get_mut(metric)
            && pending.last().is_some_and(|(at, _)| *at == t)
        {
            pending.pop();
        }
        self.oldest = self.pending.values().filter_map(|p| p.first().map(|(at, _)| *at)).min().unwrap_or(i64::MAX);
    }

    /// When the newest sample is more than [`FUTURE_SLACK_MS`] past `now`, the clock that placed it
    /// there has been corrected: closes that hour and forgets the head, so the writer follows the
    /// clock again instead of refusing everything until the clock catches up with a wrong time.
    fn start_over_if_clock_stepped_back(&mut self, now: i64) -> io::Result<()> {
        if self.latest <= now + FUTURE_SLACK_MS {
            return Ok(());
        }
        self.flush()?;
        if let Some((start, _)) = self.open.take() {
            self.close(start)?;
        }
        self.head.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.latest = i64::MIN;
        Ok(())
    }

    /// Writes `samples` as blocks at the end of the open hour; a write that fails part way is cut
    /// off again, so the next block follows the last whole one.
    fn write_raw(&mut self, metric: &str, samples: &[(i64, f64)]) -> io::Result<()> {
        let Some((_, f)) = self.open.as_mut() else { return Ok(()) };
        let points: Vec<(i64, Vec<f64>)> = samples.iter().map(|(t, v)| (*t, vec![*v])).collect();
        let at = f.stream_position()?;
        f.write_all(&frames(metric, 1, &points)).inspect_err(|_| {
            let _ = f.set_len(at).and_then(|()| f.seek(SeekFrom::Start(at)).map(drop));
        })
    }

    /// Writes every metric's waiting samples as (short) blocks.
    pub fn flush(&mut self) -> io::Result<()> {
        self.oldest = i64::MAX;
        for (metric, samples) in std::mem::take(&mut self.pending) {
            if !samples.is_empty() {
                self.write_raw(&metric, &samples)?;
            }
        }
        Ok(())
    }

    /// `metric`'s samples in memory since `since` (Unix ms): the last [`HEAD_MS`] at most.
    pub fn head(&self, metric: &str, since: i64) -> Vec<(i64, f64)> {
        let heads = self.head.lock().unwrap_or_else(|e| e.into_inner());
        heads.get(metric).map(|h| h.iter().filter(|(t, _)| *t >= since).copied().collect()).unwrap_or_default()
    }

    /// Closes the raw hour starting at `start`: rolls it up into the 10 s and 1 min tiers, writes it
    /// again as full blocks into `<start>.seg` and removes its `.open`, each step synced.
    fn close(&mut self, start: i64) -> io::Result<()> {
        let path = self.raw_path(start, true);
        let mut by_metric: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
        // The hour's `.seg` when it was closed before: a crash at the last step left its `.open`,
        // or a clock stepped back into the hour and a writer opened it again.
        let before = match read_blocks(&self.raw_path(start, false), None) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            r => r?,
        };
        for b in before.into_iter().chain(read_blocks(&path, None)?) {
            by_metric.entry(b.metric.clone()).or_default().extend(b.samples().map(|(t, v)| (t, v[0])));
        }
        for samples in by_metric.values_mut() {
            samples.sort_by_key(|(at, _)| *at);
            samples.dedup_by_key(|(at, _)| *at);
        }
        for t in [Tier::Mid, Tier::Long] {
            let mut out = Vec::new();
            for (metric, samples) in &by_metric {
                let points: Vec<(i64, Vec<f64>)> = tier::rollup(samples, t.step_ms()).iter().map(|a| (a.t, a.columns().to_vec())).collect();
                out.extend(frames(metric, t.columns(), &points));
            }
            if !out.is_empty() {
                let target = self.dir.join(t.dir()).join(format!("{}.seg", t.segment_of(start)));
                let new = !target.exists();
                let mut f = open_for_append(&target)?;
                f.write_all(&out)?;
                f.sync_data()?;
                if new {
                    sync_dir(&self.dir.join(t.dir()));
                }
            }
        }
        // The open hour's blocks are as short as FLUSH_MS made them: closed, it is full blocks.
        let mut compact = Vec::new();
        for (metric, samples) in &by_metric {
            let points: Vec<(i64, Vec<f64>)> = samples.iter().map(|(t, v)| (*t, vec![*v])).collect();
            compact.extend(frames(metric, 1, &points));
        }
        replace_file(&self.raw_path(start, false), &compact)?;
        fs::remove_file(&path)?;
        sync_dir(&self.dir.join(Tier::Raw.dir()));
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.flush();
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(d, w)| d != &self.dir && w.strong_count() > 0);
        // Unlock before the descriptor closes: closing releases the lock only once every copy of
        // the open file description is closed, and a child another thread forked while this writer
        // was open holds a copy until it execs or exits, refusing the next writer with
        // `WouldBlock` (#749). An explicit unlock releases it for every copy (flock(2)).
        let _ = self.lock.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    /// On the hour (2025-11-24 16:00 UTC).
    const T0: i64 = 1_764_000_000_000;

    /// A store whose clock reads `T0 + 6 h`: after every sample the tests push.
    fn temp(name: &str) -> Store {
        temp_at(name, T0 + 6 * 3_600_000)
    }

    fn temp_at(name: &str, now: i64) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-perf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::with_clock(dir, Arc::new(move || now))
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
        // Two closed hours from the 10 s tier, and the open hour's 30 s rolled up from its raw samples.
        assert_eq!((mid.tier, mid.points.len()), (Tier::Mid, 723));
        assert_eq!(mid.points[722], Agg { t: T0 + 7_220_000, min: 20.0, max: 29.0, mean: 24.5, p95: 29.0, count: 10 });
        assert_eq!(mid.points[0], Agg { t: T0, min: 0.0, max: 9.0, mean: 4.5, p95: 9.0, count: 10 });
        let long = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 60_000 }, now, &[]).expect("long");
        assert_eq!((long.tier, long.points.len()), (Tier::Long, 121));
        assert_eq!((long.points[0].min, long.points[0].max, long.points[0].count), (0.0, 59.0, 60));
        // A 5 min step merges the 1 min tier's points.
        let wide = s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 300_000 }, now, &[]).expect("wide");
        assert_eq!((wide.tier, wide.step_ms, wide.points.len(), wide.points[0].count), (Tier::Long, 300_000, 25, 300));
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
        let on_disk = |s: &Store| -> usize {
            s.blocks("ios-1", Tier::Raw, Some("frames.fps"), T0, T0 + 60_000).expect("blocks").iter().map(|b| b.times.len()).sum()
        };
        // 9 s: under FLUSH_MS, so all in memory.
        for i in 0..10 {
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        assert_eq!(on_disk(&s), 0);
        let head = w.head("frames.fps", T0);
        assert_eq!(head.len(), 10);
        let window = Window { from: T0, to: T0 + 60_000, step_ms: 1000 };
        assert_eq!(s.query("ios-1", "frames.fps", window, T0, &head).expect("with head").points.len(), 10);
        // The 11th second's sample is FLUSH_MS after the first: another process sees all 11.
        w.push("frames.fps", T0 + 10_000, 60.0).expect("push");
        assert_eq!(on_disk(&s), 11);
        // So does a 10 s chart, rolled up from the open hour's raw samples.
        let mid = s.query("ios-1", "frames.fps", Window { step_ms: 10_000, ..window }, T0, &[]).expect("10 s");
        assert_eq!((mid.tier, mid.points.iter().map(|a| a.count).collect::<Vec<_>>()), (Tier::Mid, vec![10, 1]));
        // The head keeps 15 minutes.
        for i in 11..2000 {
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
        w.flush().expect("flush");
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
        // The closed hour's 12 points, and the open hour's one sample rolled up from raw.
        assert_eq!(mid.points.len(), 13);
        assert_eq!(mid.points[12], Agg::sample(next, 2e9));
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
        w.flush().expect("flush");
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

    /// A child process that inherited the lock's descriptor (another thread forked while the
    /// writer was open, and the child hasn't exec'd yet) doesn't keep the dropped writer's lock,
    /// while a second live writer is still refused (#749).
    #[cfg(unix)]
    #[test]
    fn a_dropped_writer_unlocks_while_a_child_holds_its_descriptor() {
        let s = temp("inherited");
        let w = s.writer("pixel").expect("writer");
        // The child's copy shares the writer's open file description, as a fork's does.
        let shared = w.lock.try_clone().expect("dup");
        let mut child = std::process::Command::new("sleep").arg("30").stdin(shared).spawn().expect("child");
        assert_eq!(s.writer("pixel").err().expect("a second writer").kind(), io::ErrorKind::WouldBlock);
        drop(w);
        let reopened = s.writer("pixel");
        let _ = child.kill();
        let _ = child.wait();
        let again = reopened.expect("the dropped writer's lock was released");
        assert_eq!(s.writer("pixel").err().expect("a second live writer").kind(), io::ErrorKind::WouldBlock);
        drop(again);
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
        // The rollups are still there, and the open hour's sample is rolled up from raw.
        assert_eq!(s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 60_000 }, now, &[]).expect("long").points.len(), 3);
        let p = s.prune(now + 400 * 86_400_000).expect("prune all");
        assert_eq!(p.segments, 2, "the 10 s day and the 1 min week: {p:?}");
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_writer_prunes_as_hours_close() {
        // The clock at the last sample's time.
        let s = temp_at("autoprune", T0 + 29 * 600_000);
        s.set_retention(&Retention { raw_h: 2, ..Retention::default() }).expect("retention");
        let mut w = s.writer("pixel").expect("writer");
        // A sample every 10 min for 5 hours: each new hour closes the last and prunes.
        for i in 0..30 {
            w.push("cpu.pct", T0 + i * 600_000, 1.0).expect("push");
        }
        let raw: Vec<(i64, bool)> =
            segments(&s.device_dir("pixel").join("raw")).expect("raw").into_iter().map(|(t, o, _)| (t, o)).collect();
        // The last sample is at T0 + 4h50m, and the raw tier keeps 2 h: the hours from T0 + 2h (it
        // ends at 3h, after 2h50m) stay, the two before go.
        let h = 3_600_000;
        assert_eq!(raw, [(T0 + 2 * h, false), (T0 + 3 * h, false), (T0 + 4 * h, true)]);
        // The rollups of the pruned hours stay.
        let now = T0 + 5 * h;
        assert_eq!(s.query("pixel", "cpu.pct", Window { from: T0, to: now, step_ms: 60_000 }, now, &[]).expect("long").points.len(), 30);
        // A closed raw hour is full blocks again, however short the open hour's were.
        let blocks = read_blocks(&s.device_dir("pixel").join("raw").join(format!("{}.seg", T0 + 2 * h)), None).expect("closed");
        assert_eq!(blocks.iter().map(|b| b.times.len()).collect::<Vec<_>>(), [6]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_sample_from_the_future_is_refused_and_prunes_nothing() {
        let s = temp_at("future", T0 + 3_600_000);
        let mut w = s.writer("pixel").expect("writer");
        let mut other = s.writer("ipad").expect("another device");
        w.push("cpu.pct", T0, 1.0).expect("now-ish");
        other.push("cpu.pct", T0, 1.0).expect("now-ish");
        other.push("cpu.pct", T0 + 1_000, 1.0).expect("now-ish");
        // A µs time pushed as ms, a day ahead: refused, and the hour being written stays open.
        let err = w.push("cpu.pct", (T0 + 1_000) * 1000, 1.0).expect_err("µs");
        assert!(err.to_string().contains("past the host's clock"), "{err}");
        assert!(w.push("cpu.pct", T0 + 86_400_000, 1.0).is_err(), "a day ahead");
        // Within the slack is fine, and the writer goes on taking real samples.
        w.push("cpu.pct", T0 + 3_600_000 + FUTURE_SLACK_MS, 1.0).expect("within the slack");
        // Closing pixel's hour pruned by the clock, and only pixel's series: ipad's hour is open still.
        assert!(s.device_dir("ipad").join("raw").join(format!("{T0}.open")).exists());
        drop((w, other));
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn the_owner_sees_samples_not_yet_flushed_and_sparse_metrics_are_flushed() {
        let s = temp("owner");
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..5 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        // Nothing is on disk, but this process owns the writer: a query sees its head.
        let window = Window { from: T0, to: T0 + 60_000, step_ms: 1000 };
        assert_eq!(s.query("pixel", "cpu.pct", window, T0, &[]).expect("owner").points.len(), 5);
        // A metric pushed once is written when any later sample is FLUSH_MS newer.
        w.push("frames.long", T0 + 4_500, 3.0).expect("sparse");
        w.push("cpu.pct", T0 + 4_500 + FLUSH_MS, 1.0).expect("push");
        let on_disk = s.blocks("pixel", Tier::Raw, Some("frames.long"), T0, T0 + 60_000).expect("blocks");
        assert_eq!(on_disk.iter().map(|b| b.times.len()).sum::<usize>(), 1);
        // perf_metrics' summary follows the file as it grows.
        let points = |s: &Store| s.metrics("pixel").expect("metrics")["cpu.pct"][0].points;
        assert_eq!(points(&s), 6);
        for i in 20..40 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        assert_eq!(points(&s), 6 + 11, "20 s to 30 s, written when the 30 s sample came");
        drop(w);
        // The writer gone, its head is too.
        assert_eq!(s.query("pixel", "cpu.pct", window, T0, &[]).expect("closed").points.len(), 26);
        let _ = fs::remove_dir_all(s.root());
    }

    /// A store on a clock the test moves.
    fn temp_on(name: &str, now: i64) -> (Store, Arc<std::sync::atomic::AtomicI64>) {
        use std::sync::atomic::{AtomicI64, Ordering};
        let clock = Arc::new(AtomicI64::new(now));
        let c = clock.clone();
        let s = temp_at(name, 0);
        (Store::with_clock(s.root().to_owned(), Arc::new(move || c.load(Ordering::SeqCst))), clock)
    }

    fn cpu(s: &Store, from: i64, to: i64) -> Vec<i64> {
        let w = Window { from, to, step_ms: 1000 };
        s.query("pixel", "cpu.pct", w, to, &[]).expect("query").points.iter().map(|p| p.t).collect()
    }

    #[test]
    fn a_sample_is_not_taken_in_before_its_hour_file_opens() {
        let s = temp("open-first");
        let mut w = s.writer("pixel").expect("writer");
        // The hour's file can't be opened: its name is a directory.
        let blocked = s.device_dir("pixel").join("raw").join(format!("{T0}.open"));
        fs::create_dir_all(&blocked).expect("blocker");
        assert!(w.push("cpu.pct", T0 + 1000, 1.0).is_err());
        assert!(w.head("cpu.pct", 0).is_empty(), "not in the head, which queries in this process merge");
        // Once the file can open, the same sample is accepted, not refused as out of order.
        fs::remove_dir(&blocked).expect("unblock");
        w.push("cpu.pct", T0 + 1000, 1.0).expect("retry");
        w.push("cpu.pct", T0 + 2000, 1.0).expect("next");
        assert_eq!(cpu(&s, T0, T0 + 60_000), [T0 + 1000, T0 + 2000]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn a_clock_stepped_back_does_not_wedge_the_writer() {
        use std::sync::atomic::Ordering::SeqCst;
        let h = 3_600_000;
        let (s, clock) = temp_on("stepped-back", T0 + 30_000);
        let mut w = s.writer("pixel").expect("writer");
        for i in 1..=20 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
        }
        // The clock jumps 5 hours ahead (a VM resumed with a bad time): the writer follows it.
        clock.store(T0 + 5 * h, SeqCst);
        w.push("cpu.pct", T0 + 5 * h + 1000, 2.0).expect("on the jumped clock");
        // A step of under the slack is still refused, as documented: the clock has to catch up.
        clock.store(T0 + 5 * h - 30_000, SeqCst);
        assert!(w.push("cpu.pct", T0 + 5 * h - 30_000, 3.0).is_err(), "within the slack");
        // The clock is corrected, hours back: the next sample is taken, not refused for hours.
        clock.store(T0 + 40_000, SeqCst);
        w.push("cpu.pct", T0 + 40_000, 4.0).expect("after the correction");
        w.push("cpu.pct", T0 + 41_000, 4.0).expect("and the next");
        assert_eq!(w.head("cpu.pct", 0), [(T0 + 40_000, 4.0), (T0 + 41_000, 4.0)], "the head follows the clock again");
        // Nothing taken is lost: the first hour's samples, the jumped hour's, and the new ones.
        let all = cpu(&s, T0, T0 + 6 * h);
        let expect: Vec<i64> = (1..=20).map(|i| T0 + i * 1000).chain([T0 + 40_000, T0 + 41_000, T0 + 5 * h + 1000]).collect();
        assert_eq!(all, {
            let mut e = expect.clone();
            e.sort();
            e
        });
        drop(w);
        // The hour written twice closes into one file with all of its samples, and a 1 min chart
        // has the later rollup of it.
        let mut w = s.writer("pixel").expect("reopen");
        clock.store(T0 + 2 * h, SeqCst);
        w.push("cpu.pct", T0 + h + 1000, 5.0).expect("next hour");
        let long = s.query("pixel", "cpu.pct", Window { from: T0, to: T0 + h, step_ms: 60_000 }, T0 + 2 * h, &[]).expect("long");
        assert_eq!(long.points.iter().map(|p| p.count).collect::<Vec<_>>(), [20 + 2]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn an_hour_from_a_wrong_clock_is_closed_when_a_writer_opens() {
        use std::sync::atomic::Ordering::SeqCst;
        let h = 3_600_000;
        let (s, clock) = temp_on("future-hour", T0 + 5 * h);
        let mut w = s.writer("pixel").expect("writer");
        w.push("cpu.pct", T0 + 5 * h, 1.0).expect("on the wrong clock");
        drop(w);
        let raw = |s: &Store| -> Vec<(i64, bool)> {
            segments(&s.device_dir("pixel").join("raw")).expect("raw").into_iter().map(|(t, o, _)| (t, o)).collect()
        };
        assert_eq!(raw(&s), [(T0 + 5 * h, true)]);
        // The clock is right again, hours earlier: the new writer isn't stuck in the hour ahead.
        clock.store(T0 + 60_000, SeqCst);
        let mut w = s.writer("pixel").expect("new writer");
        assert_eq!(raw(&s), [(T0 + 5 * h, false)], "closed, with its sample");
        w.push("cpu.pct", T0 + 1000, 2.0).expect("the right hour");
        assert_eq!(cpu(&s, T0, T0 + 6 * h), [T0 + 1000, T0 + 5 * h]);
        drop(w);
        let _ = fs::remove_dir_all(s.root());
    }

    /// A record of `size` bytes added through the store.
    fn add_record(s: &Store, t0: i64, size: usize) -> io::Result<super::super::record::Manifest> {
        use super::super::record::{Manifest, Records};
        let id = Records::new_id("hprof", t0);
        let dir = s.records().create_dir("pixel", &id)?;
        fs::write(dir.join("heap.hprof"), vec![0u8; size])?;
        s.commit_record(Manifest {
            id,
            kind: "hprof".into(),
            device: "pixel".into(),
            platform: crate::platform::Platform::Android,
            app: None,
            t0,
            t1: t0 + 1,
            tool: "simee".into(),
            tool_version: None,
            format: "hprof".into(),
            bytes: 0,
            path: "heap.hprof".into(),
            open_with: None,
            summary: serde_json::json!({}),
        })
    }

    #[test]
    fn a_record_over_the_budget_is_refused_not_added_and_deleted() {
        let s = temp("oversized");
        s.set_retention(&Retention { records_gb: 0.00005, ..Retention::default() }).expect("50 kB");
        // 100 kB against 50 kB: refused up front, naming the setting, and the index has nothing.
        let err = add_record(&s, T0, 100_000).expect_err("over the budget");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("records_gb"), "{err}");
        assert!(s.records().all().expect("all").is_empty());
        // One that fits is added, and a second that fits only by deleting the first still is.
        let a = add_record(&s, T0, 30_000).expect("fits");
        let b = add_record(&s, T0 + 10, 30_000).expect("fits, the oldest goes");
        assert_eq!(s.records().all().expect("all"), [b]);
        assert!(!s.records().dir("pixel", &a.id).expect("dir").exists());
        // No budget at all refuses every record: that is what `records_gb: 0` says.
        s.set_retention(&Retention { records_gb: 0.0, ..Retention::default() }).expect("0");
        assert!(add_record(&s, T0 + 20, 1).is_err());
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn an_artifact_is_written_and_committed_or_nothing_is_left() {
        use super::super::record::{Manifest, Records};
        let s = temp("artifact");
        let manifest = |t0: i64| Manifest {
            id: Records::new_id("ui_updates", t0),
            kind: "ui_updates".into(),
            device: "pixel".into(),
            platform: crate::platform::Platform::Android,
            app: Some("com.example.app".into()),
            t0,
            t1: t0 + 5_000,
            tool: "simee".into(),
            tool_version: None,
            format: "json".into(),
            bytes: 0,
            path: "ui_updates.json".into(),
            open_with: None,
            summary: serde_json::json!({}),
        };
        let m = s.commit_artifact(manifest(T0), b"{\"updates\": 6}").expect("committed");
        assert_eq!(fs::read(s.records().artifact(&m).expect("artifact")).expect("read"), b"{\"updates\": 6}");
        assert_eq!(s.records().all().expect("all"), std::slice::from_ref(&m));
        #[cfg(unix)]
        {
            use crate::hostfs::PermissionsExt;
            let mode = fs::metadata(s.records().artifact(&m).expect("artifact")).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Refused by the budget: no directory stays behind.
        s.set_retention(&Retention { records_gb: 0.0, ..Retention::default() }).expect("0");
        let refused = manifest(T0 + 10);
        let dir = s.records().dir("pixel", &refused.id).expect("dir");
        assert!(s.commit_artifact(refused, b"{}").is_err());
        assert!(!dir.exists());
        let mut bad = manifest(T0 + 20);
        bad.path = "../x".into();
        assert!(s.commit_artifact(bad, b"{}").is_err());
        let _ = fs::remove_dir_all(s.root());
    }

    #[test]
    fn forgetting_pruned_files_costs_the_devices_own_files() {
        // 300 other devices with 50 cached files each (none on disk).
        let s = temp("cache-cost");
        let others: Vec<PathBuf> = (0..300).map(|d| s.device_dir(&format!("other-{d}"))).collect();
        {
            let mut cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
            let cache = cache.get_or_insert_default();
            for dir in &others {
                for i in 0..50 {
                    cache.entry(dir.clone()).or_default().insert(dir.join(format!("{i}.seg")), (1, Vec::new()));
                }
            }
        }
        farm_device(&s, "mine", 5);
        s.metrics("mine").expect("metrics");
        let mine = s.device_dir("mine");
        let listed: HashSet<PathBuf> = segments(&mine.join(Tier::Long.dir())).expect("segments").into_iter().map(|s| s.2).collect();
        // It looks at its own five and no other device's, whatever else the cache holds.
        assert_eq!(forget_unlisted(&mine, &listed), 5);
        assert_eq!(forget_unlisted(&mine, &HashSet::new()), 5, "and drops what's no longer listed");
        assert_eq!(forget_unlisted(&mine, &HashSet::new()), 0);
        let cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(others.iter().all(|d| cache.as_ref().and_then(|c| c.get(d)).is_some_and(|f| f.len() == 50)), "others' untouched");
        drop(cache);
        // A pruned file leaves the cache with it.
        farm_device(&s, "mine", 5);
        s.metrics("mine").expect("again");
        let (n, _) = s.prune_series("mine", T0 + 400 * 86_400_000).expect("prune");
        assert_eq!(n, 5);
        assert_eq!(forget_unlisted(&mine, &HashSet::new()), 0, "prune_series forgot them");
        let mut cache = SPANS.lock().unwrap_or_else(|e| e.into_inner());
        for d in &others {
            cache.get_or_insert_default().remove(d);
        }
        drop(cache);
        let _ = fs::remove_dir_all(s.root());
    }

    /// A device with `files` closed 1 min segments of one sample each, written straight to disk.
    fn farm_device(s: &Store, device: &str, files: i64) {
        let dir = s.device_dir(device).join(Tier::Long.dir());
        fs::create_dir_all(&dir).expect("dir");
        for i in 0..files {
            let t = T0 + i * Tier::Long.segment_ms();
            let payload = codec::encode("cpu.pct", Tier::Long.columns(), &[t], &[1.0; 5][..Tier::Long.columns()]).expect("encode");
            fs::write(dir.join(format!("{t}.seg")), codec::frame(&payload)).expect("segment");
        }
    }

    /// What `perf_metrics` costs a device as the store holds more devices (#727): the time of one
    /// call for each of 10 and 100 devices, cold (every segment read and cached) and warm (cached),
    /// from `cargo nextest run -p simee-core --run-ignored only farm_scale`.
    #[test]
    #[ignore = "a benchmark: prints what perf_metrics costs at 10 and 100 devices"]
    fn farm_scale_metrics_cost() {
        for devices in [10, 100] {
            let s = temp(&format!("farm-{devices}"));
            for d in 0..devices {
                farm_device(&s, &format!("device-{d}"), 100);
            }
            let time = |s: &Store| {
                let start = std::time::Instant::now();
                for d in 0..devices {
                    s.metrics(&format!("device-{d}")).expect("metrics");
                }
                start.elapsed() / devices as u32
            };
            let (cold, warm) = (time(&s), time(&s));
            println!("farm: {devices} devices x 100 segments: {cold:?} cold, {warm:?} warm per perf_metrics call");
            let _ = fs::remove_dir_all(s.root());
        }
    }

    #[test]
    fn the_default_root() {
        // Absolute on every host (`/home/a` isn't on Windows).
        let home = std::env::temp_dir().join("home-a");
        let perf = std::env::temp_dir().join("p");
        let (h, p) = (home.display().to_string(), perf.display().to_string());
        let env = |pairs: Vec<(&'static str, String)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(Store::default_root(env(vec![(HOME, h.clone())])), Some(home.join(".simee").join("perf")));
        assert_eq!(Store::default_root(env(vec![(HOME, h.clone()), ("SIMEE_PERF_DIR", p)])), Some(perf.clone()));
        let state = std::env::temp_dir().join("state-s");
        let s = state.display().to_string();
        assert_eq!(
            Store::default_root(env(vec![(HOME, h.clone()), ("SIMEE_STATE_DIR", s.clone())])),
            Some(state.join("perf")),
            "the state dir moves it"
        );
        let both = vec![(HOME, h.clone()), ("SIMEE_STATE_DIR", s.clone()), ("SIMEE_PERF_DIR", perf.display().to_string())];
        assert_eq!(Store::default_root(env(both)), Some(perf.clone()), "the perf dir wins");
        assert_eq!(Store::default_root(env(vec![("SIMEE_STATE_DIR", s)])), Some(state.join("perf")), "no HOME needed");
        let rel = vec![(HOME, h), ("SIMEE_STATE_DIR", "relative".into())];
        assert_eq!(Store::default_root(env(rel)), Some(home.join(".simee").join("perf")), "a relative state dir is skipped");
        assert_eq!(Store::default_root(env(vec![(HOME, "relative".into())])), None);
        assert_eq!(Store::default_root(env(vec![])), None);
    }

    #[test]
    fn the_missing_root_message_names_the_hosts_variables() {
        assert!(no_root_message(true).contains("LOCALAPPDATA or USERPROFILE"));
        assert!(no_root_message(false).contains("HOME") && !no_root_message(false).contains("USERPROFILE"));
    }

    /// #2014: on Windows the store sits beside the state directory, under `%LOCALAPPDATA%`; the
    /// two variables still move it, and the home directory is the last resort.
    #[test]
    fn the_default_root_on_windows() {
        let local = std::env::temp_dir().join("local-l");
        let home = std::env::temp_dir().join("home-w");
        let state = std::env::temp_dir().join("state-w");
        let perf = std::env::temp_dir().join("perf-w");
        let [l, h, s, p] = [&local, &home, &state, &perf].map(|d| d.display().to_string());
        let env = |pairs: Vec<(&'static str, String)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let win = |pairs| default_root_for(env(pairs), true);
        assert_eq!(win(vec![("LOCALAPPDATA", l.clone()), (HOME, h.clone())]), Some(local.join("simee").join("perf")));
        assert_eq!(
            win(vec![("LOCALAPPDATA", l.clone()), ("SIMEE_STATE_DIR", s.clone())]),
            Some(state.join("perf")),
            "the state dir moves it"
        );
        assert_eq!(win(vec![("LOCALAPPDATA", l.clone()), ("SIMEE_STATE_DIR", s), ("SIMEE_PERF_DIR", p)]), Some(perf), "the perf dir wins");
        assert_eq!(win(vec![(HOME, h.clone())]), Some(home.join(".simee").join("perf")), "no LOCALAPPDATA: the home");
        assert_eq!(win(vec![("LOCALAPPDATA", "relative".into()), (HOME, h.clone())]), Some(home.join(".simee").join("perf")));
        assert_eq!(win(vec![]), None);
        // Elsewhere LOCALAPPDATA means nothing.
        assert_eq!(default_root_for(env(vec![("LOCALAPPDATA", l), (HOME, h)]), false), Some(home.join(".simee").join("perf")));
    }
}
