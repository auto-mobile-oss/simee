//! `perf-store`: `sim_core::perf::Store`'s series on disk (`crates/sim-core/src/perf/store.rs`)
//! across crashes and reopens, on an injected clock.
//!
//! One writer pushes one metric. `Write` pushes samples a second apart (on or after the clock), `Flush`
//! writes the waiting ones, `Roll` pushes the first sample of the next hour (which closes the hour
//! before: rollups, full blocks, prune), `Tick` moves the clock, `Prune` is `prune_series` at the
//! clock, `Reopen` drops the writer (which flushes) and opens another.
//!
//! `Crash { bytes }` is a kill: a writer's drop flushes, so a drop would test a clean shutdown. The
//! series directory is copied while the writer is live (what a SIGKILL leaves: the flushed
//! blocks and nothing in memory), the newest `.open` file of the copy loses its last `bytes`, and a
//! new `Store` on the copy opens a writer, which cuts the torn tail off.
//!
//! Invariants, checked after every step against the raw tier's blocks (`Store::blocks`):
//! - `no-garbage`: every sample on disk was pushed, with the value it was pushed with.
//! - `durable`: every sample flushed before a crash comes back after it, except those in a block the
//!   tear cut (a sample is expected when the file's length at a flush that held it is still whole);
//!   a clean reopen loses none. Samples waiting in memory (flushed by nothing yet) are not owed.
//! - `prune-bounds`: a prune deletes only closed segments whose whole span is older than the tier's
//!   retention at the clock (and all of them, when it is `Prune`); an `.open` file only goes by
//!   being closed into its `.seg`.
//!
//! `--plant-bug` (`torn-tail-read`) reads what the tear cut as a sample block too: the torn frame's
//! partial payload, zero-padded to its length, is decoded and its samples counted. This is on the
//! model's side (the real `scan` stops before a torn frame), so it proves the invariants can fail.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::perf::codec::{self, FRAME_HEADER};
use sim_core::perf::store::{Store, Writer};
use sim_core::perf::tier::Tier;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "torn-tail-read";
const DEVICE: &str = "emulator-5554";
const METRIC: &str = "cpu.pct";
/// On the hour (2025-11-24 16:00 UTC).
const T0: i64 = 1_764_000_000_000;
const HOUR: i64 = 3_600_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Write { n: u32 },
    Flush,
    Roll,
    Tick { ms: i64 },
    Prune,
    Reopen,
    Crash { bytes: u64 },
}

/// A scratch directory, removed when it drops.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Scratch, Failure> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("simee-tear-perf-{}-{tag}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        fs::create_dir_all(&dir).map_err(|e| Failure::assert("open", e.to_string()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What the raw tier held of the open file when a flush completed.
struct Checkpoint {
    start: i64,
    len: u64,
    /// Every sample then durable: those of closed hours and the flushed ones of the open hour.
    owed: BTreeSet<i64>,
}

pub struct Perf {
    scratch: Scratch,
    /// The store's directory in use: the first, then each crash's copy.
    root: PathBuf,
    generation: u32,
    clock: Arc<AtomicI64>,
    store: Store,
    writer: Option<Writer>,
    /// Every sample ever pushed, and its value.
    ever: BTreeMap<i64, f64>,
    /// The pushed samples still kept (not pruned, not lost to a tear).
    kept: BTreeSet<i64>,
    /// The samples every crash from here on must bring back.
    durable: BTreeSet<i64>,
    checkpoints: Vec<Checkpoint>,
    next_t: i64,
    planted: bool,
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn io<T>(r: std::io::Result<T>, what: &str) -> Result<T, Failure> {
    r.map_err(|e| fail("io", format!("{what}: {e}")))
}

fn value_of(t: i64) -> f64 {
    (t % 100_003) as f64 * 0.37 + 1.0
}

impl Perf {
    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn writer(&mut self) -> Result<&mut Writer, Failure> {
        self.writer.as_mut().ok_or_else(|| fail("io", "no writer"))
    }

    fn raw_dir(&self) -> PathBuf {
        self.root.join("series").join(DEVICE).join(Tier::Raw.dir())
    }

    /// Every segment file of every tier, as `<tier>/<name>` with its length.
    fn files(&self) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for t in Tier::ALL {
            let dir = self.root.join("series").join(DEVICE).join(t.dir());
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".seg") || name.ends_with(".open") {
                    out.insert(format!("{}/{name}", t.dir()), entry.metadata().map_or(0, |m| m.len()));
                }
            }
        }
        out
    }

    /// The newest raw `.open` file: its start and path.
    fn newest_open(&self) -> Option<(i64, PathBuf)> {
        let mut open: Vec<(i64, PathBuf)> = fs::read_dir(self.raw_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                Some((name.strip_suffix(".open")?.parse().ok()?, e.path()))
            })
            .collect();
        open.sort();
        open.pop()
    }

    /// The raw samples on disk, by the real reader (and the planted one's torn-tail read).
    fn on_disk(&self) -> Result<BTreeMap<i64, f64>, Failure> {
        let blocks = io(self.store.blocks(DEVICE, Tier::Raw, Some(METRIC), 0, i64::MAX), "blocks")?;
        let mut out: BTreeMap<i64, f64> = blocks.iter().flat_map(|b| b.samples().map(|(t, v)| (t, v[0]))).collect();
        if self.planted
            && let Some((_, path)) = self.newest_open()
            && let Ok(bytes) = fs::read(&path)
        {
            let valid = codec::scan(&bytes).1;
            if let Some(tail) = bytes.get(valid..).filter(|t| t.len() > FRAME_HEADER && t[..4] == codec::MAGIC) {
                let len = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]) as usize;
                let mut payload = tail[FRAME_HEADER..].to_vec();
                payload.resize(len, 0);
                if let Ok(b) = codec::decode(&payload) {
                    out.extend(b.samples().map(|(t, v)| (t, v[0])));
                }
            }
        }
        Ok(out)
    }

    /// `no-garbage`, and that nothing owed is missing.
    fn check_disk(&self, owed: &BTreeSet<i64>, after: &str) -> Result<BTreeMap<i64, f64>, Failure> {
        let got = self.on_disk()?;
        for (t, v) in &got {
            if self.ever.get(t) != Some(v) {
                return Err(fail("no-garbage", format!("after {after}: the disk has {v} at {t}; pushed: {:?}", self.ever.get(t))));
            }
        }
        if let Some(t) = owed.iter().find(|t| !got.contains_key(t)) {
            return Err(fail(
                "durable",
                format!("after {after}: the sample at {t} was flushed and is gone ({} owed, {} on disk)", owed.len(), got.len()),
            ));
        }
        Ok(got)
    }

    /// The samples whose raw hour is no longer on disk were pruned: they are no longer owed.
    fn forget_pruned(&mut self, gone: &BTreeSet<i64>) {
        let hour_gone = |t: &i64| gone.contains(&(t.div_euclid(HOUR) * HOUR));
        self.kept.retain(|t| !hour_gone(t));
        self.durable.retain(|t| !hour_gone(t));
        for c in &mut self.checkpoints {
            c.owed.retain(|t| !hour_gone(t));
        }
    }

    /// Records what a flush or a roll made durable, with the open file's length.
    fn checkpoint(&mut self) {
        let open = self.newest_open();
        let start = open.as_ref().map_or(i64::MIN, |(s, _)| *s);
        // Everything before the open hour was written by a close: flushed first.
        self.durable.extend(self.kept.iter().copied().filter(|t| *t < start));
        let len = open.and_then(|(_, p)| fs::metadata(p).ok()).map_or(0, |m| m.len());
        self.checkpoints.push(Checkpoint { start, len, owed: self.durable.clone() });
    }

    /// A sample time at or after the clock and after the last one: the hour the sample is in, the
    /// store's clock allows (a sample may be 60 s past it).
    fn sample_time(&mut self, floor: i64) -> i64 {
        let t = self.next_t.max(floor);
        self.next_t = t + 1_000;
        let now = self.now();
        if t > now {
            self.clock.store(t, Ordering::SeqCst);
        }
        t
    }

    fn push(&mut self, t: i64) -> Result<(), Failure> {
        let v = value_of(t);
        io(self.writer()?.push(METRIC, t, v), &format!("push {t}"))?;
        self.ever.insert(t, v);
        self.kept.insert(t);
        Ok(())
    }

    fn reopen_writer(&mut self) -> Result<(), Failure> {
        self.writer = Some(io(self.store.writer(DEVICE), "open a writer")?);
        Ok(())
    }

    fn act_inner(&mut self, action: &Act) -> Result<Value, Failure> {
        let before = self.files();
        let mut exact_prune = false;
        match action {
            Act::Write { n } => {
                let first = self.now();
                for i in 0..*n {
                    let t = self.sample_time(if i == 0 { first } else { 0 });
                    self.push(t)?;
                }
            }
            Act::Flush => {
                io(self.writer()?.flush(), "flush")?;
                self.durable.extend(self.kept.iter().copied());
                self.checkpoint();
            }
            Act::Roll => {
                // The first sample of the next hour after the newest.
                let t = self.sample_time((self.next_t.div_euclid(HOUR) + 1) * HOUR);
                self.push(t)?;
            }
            Act::Tick { ms } => {
                self.clock.fetch_add(*ms, Ordering::SeqCst);
            }
            Act::Prune => {
                let now = self.now();
                io(self.store.prune_series(DEVICE, now), "prune")?;
                exact_prune = true;
            }
            Act::Reopen => {
                self.writer = None;
                self.reopen_writer()?;
                // A drop flushes: everything pushed is on disk.
                self.durable.extend(self.kept.iter().copied());
                self.checkpoint();
            }
            Act::Crash { bytes } => {
                self.crash(*bytes)?;
            }
        }
        let after = self.files();
        let now = self.now();
        self.check_prune(&before, &after, now, exact_prune)?;
        // An hour is gone when its raw file was deleted outright, or closed and then pruned.
        let gone: BTreeSet<i64> = before
            .keys()
            .filter(|f| !after.contains_key(*f) && (f.ends_with(".seg") || !after.contains_key(&f.replace(".open", ".seg"))))
            .filter_map(|f| f.strip_prefix("raw/")?.split_once('.')?.0.parse().ok())
            .collect();
        self.forget_pruned(&gone);
        // A roll closed hours: their samples are durable now.
        if let Some((start, _)) = self.newest_open() {
            self.durable.extend(self.kept.iter().copied().filter(|t| *t < start));
        }
        let got = self.check_disk(&self.durable.clone(), &format!("{action:?}"))?;
        Ok(json!({ "disk": got.len(), "kept": self.kept.len(), "durable": self.durable.len() }))
    }

    /// `prune-bounds`: what disappeared from the series was due to go.
    fn check_prune(&self, before: &BTreeMap<String, u64>, after: &BTreeMap<String, u64>, now: i64, exact: bool) -> Result<(), Failure> {
        let keep = |t: Tier| self.store.retention().keep_ms(t);
        let due = |file: &str| -> Option<bool> {
            let (dir, name) = file.split_once('/')?;
            let t = Tier::ALL.into_iter().find(|t| t.dir() == dir)?;
            let (start, ext) = name.split_once('.')?;
            let start: i64 = start.parse().ok()?;
            Some(ext == "seg" && start + t.segment_ms() <= now - keep(t))
        };
        for file in before.keys().filter(|f| !after.contains_key(*f)) {
            if file.ends_with(".open") {
                // Closing: the `.seg` of the hour takes its place, or the prune that follows a close
                // already took that (an hour a day old by the clock).
                let seg = file.replace(".open", ".seg");
                if !after.contains_key(&seg) && due(&seg) != Some(true) {
                    return Err(fail("prune-bounds", format!("{file} was deleted and its hour has no .seg")));
                }
            } else if due(file) != Some(true) {
                return Err(fail(
                    "prune-bounds",
                    format!("{file} was deleted though it isn't wholly older than its tier's retention at {now}"),
                ));
            }
        }
        if exact && let Some(file) = after.keys().find(|f| due(f) == Some(true)) {
            return Err(fail("prune-bounds", format!("a prune at {now} left {file}, wholly older than its retention")));
        }
        Ok(())
    }

    fn crash(&mut self, bytes: u64) -> Result<(), Failure> {
        let src = self.root.join("series").join(DEVICE);
        self.generation += 1;
        let root = self.scratch.0.join(format!("crash-{}", self.generation));
        let dst = root.join("series").join(DEVICE);
        copy_dir(&src, &dst).map_err(|e| fail("io", format!("copy the series: {e}")))?;
        // The newest `.open` of the copy loses its tail.
        let mut cut: Option<(i64, u64)> = None;
        let mut closed_before = self.kept.clone();
        if let Some((start, path)) = self.newest_open() {
            let file = dst.join(Tier::Raw.dir()).join(path.file_name().unwrap_or_default());
            let len = fs::metadata(&file).map_or(0, |m| m.len());
            let to = len.saturating_sub(bytes);
            if bytes > 0 && len > 0 {
                let f = io(fs::OpenOptions::new().write(true).open(&file), "open the tail")?;
                io(f.set_len(to), "tear")?;
            }
            cut = Some((start, to));
            closed_before.retain(|t| *t < start);
        }
        // What the tear can't have cut: closed hours, and the open file's last flush that fits.
        let mut owed: BTreeSet<i64> = self.durable.iter().copied().filter(|t| closed_before.contains(t)).collect();
        if let Some((start, to)) = cut
            && let Some(c) = self.checkpoints.iter().rev().find(|c| c.start == start && c.len <= to)
        {
            owed.extend(c.owed.iter().copied().filter(|t| *t >= start));
        }
        // The old writer's process is gone: its drop writes to the old directory only.
        self.writer = None;
        self.root = root;
        self.store = Store::with_clock(&self.root, {
            let c = self.clock.clone();
            Arc::new(move || c.load(Ordering::SeqCst))
        });
        // A reader that opens the torn file before any writer cuts it.
        self.check_disk(&BTreeSet::new(), "a crash, before a writer opens")?;
        self.reopen_writer()?;
        // Opening prunes, and closes an hour the crash left open: an hour with no raw file is gone.
        let files = self.files();
        owed.retain(|t| {
            let hour = t.div_euclid(HOUR) * HOUR;
            files.contains_key(&format!("raw/{hour}.seg")) || files.contains_key(&format!("raw/{hour}.open"))
        });
        let got = self.check_disk(&owed, "a crash")?;
        // What the disk has is what was kept; the file's length is a new baseline.
        self.kept = got.keys().copied().collect();
        self.durable = self.kept.clone();
        self.checkpoints.clear();
        self.checkpoint();
        Ok(())
    }
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

pub struct PerfHost;

impl Host for PerfHost {
    type App = Perf;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Perf, Failure> {
        let scratch = Scratch::new("store")?;
        let clock = Arc::new(AtomicI64::new(T0 + 1_000));
        let root = scratch.0.join("root");
        let store = Store::with_clock(&root, {
            let c = clock.clone();
            Arc::new(move || c.load(Ordering::SeqCst))
        });
        let mut perf = Perf {
            scratch,
            root,
            generation: 0,
            clock,
            store,
            writer: None,
            ever: BTreeMap::new(),
            kept: BTreeSet::new(),
            durable: BTreeSet::new(),
            checkpoints: Vec::new(),
            next_t: T0 + 1_000,
            planted: ctx.bug.as_deref() == Some(BUG),
        };
        perf.reopen_writer()?;
        Ok(perf)
    }

    fn act(&self, p: &mut Perf, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        p.act_inner(&action)
    }

    fn observe(&self, p: &Perf, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "files": p.files(), "clock": p.now(), "kept": p.kept.len() }))
    }
}

pub struct PerfStoreTest;

impl Test for PerfStoreTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "perf-store".into(),
            description: Some("the perf store's segments across crashes, torn tails, reopens and prunes".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            hosts: vec!["perf".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("perf", PerfHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for n in [1, 5, 130] {
            c.push(Choice::exact(Act::Write { n }));
        }
        c.push(Choice::exact(Act::Flush));
        c.push(Choice::exact(Act::Roll));
        for ms in [1_000, 5 * 60_000, 25 * HOUR] {
            c.push(Choice::exact(Act::Tick { ms }));
        }
        c.push(Choice::exact(Act::Prune));
        c.push(Choice::exact(Act::Reopen));
        for bytes in [1, 9, 40, 200] {
            c.push(Choice::exact(Act::Crash { bytes }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("perf", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
