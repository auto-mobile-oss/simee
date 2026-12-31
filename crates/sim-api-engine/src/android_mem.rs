//! The memory tools on Android devices, in iOS's result shapes where the platform has the same
//! thing (docs/research/android-memory-tools.md):
//!
//! - `mem_vmmap`: `/proc/<pid>/smaps` grouped by kind of mapping (needs root: `su 0` on a
//!   google_apis image), `mem_leaks`: libmemunreachable's scan (`dumpsys meminfo --unreachable`:
//!   debuggable or shell-profileable apps, at most 100 leaks), `mem_heap`: the class histogram of
//!   an `am dumpheap` hprof, with `retained` its retained sizes, dominators and leaks (#700).
//! - `mem_meminfo`: `dumpsys meminfo`'s categories and object counts, which iOS has no row for
//!   (any app, no root).
//! - A heap dump is a point-in-time capture the app pays for (it is frozen while ART writes it), so
//!   `mem_heap` keeps it as a record of the perf store (`sim_core::perf`, kind `hprof`) and answers
//!   with the record's id and path; `mem_heap {record}` reads one again. `perf_records` lists and
//!   deletes them; there is no listing or deleting method here. The store's retention (`records_gb`)
//!   and permissions (0700 directories, 0600 manifests) apply; the hprof is made 0600 here.
//! - `save: true` on the others keeps their report as a `mem_report` record (`crate::mem_artifacts`),
//!   which `mem_artifacts` lists with the dumps and `mem_artifact` fetches.
//! - `mem_alloc_sites`: where an app's live native memory is allocated from, by stack: malloc_debug's
//!   `backtrace` heap dump (`am dumpheap -n`; the app launched with `malloc_stack_logging`), folded by
//!   stack with its frames decoded to library and file offset. Android's answer to the question
//!   `mem_history` asks of one address, which it can't answer: see [`UNSUPPORTED_WHY`].
//! - On API 34 and older a `mem_leaks` scan of an app launched with malloc_debug can deadlock it in
//!   malloc_debug (#2972, `sim_android::mem_wedge`). After a scan or native dump that timed out there,
//!   simee reads the app's stacks and, when they show the deadlock, relaunches the app with
//!   malloc_stack_logging (or force-stops it) and says so. A deadlock it couldn't clear is remembered
//!   by pid, and `mem_leaks` and `mem_alloc_sites` on it fail at once until the app runs under a new pid.
//! - `mem_history` stays iOS-only: see [`UNSUPPORTED_WHY`].
//!
//! Parameters one platform doesn't read are accepted, not refused, so a client sends the same call
//! to both: `timeout_s` on `mem_leaks` is ignored (a warning says so) and `raw` on `mem_heap` is
//! the text `am dumpheap` printed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};
use sim_android::mem::{Scan, Target};
use sim_android::mem_wedge::{self, Recovery, WedgeLog};
use sim_android::{Android, Device};
use sim_core::perf::record::{Manifest, Records};
use sim_core::perf::store::{Store, wall_ms};
use sim_core::platform::Platform;
use sim_trace::androidmem::{meminfo, native_heap, smaps, unreachable};

use crate::params::{opt_bool, str_param};

/// The methods this module answers.
pub const METHODS: &[&str] = &["mem_vmmap", "mem_leaks", "mem_heap", "mem_meminfo", "mem_alloc_sites"];

/// iOS methods Android has no faithful counterpart for, and why (added to the dispatcher's
/// "isn't available on Android devices" error).
pub const UNSUPPORTED_WHY: &[(&str, &str)] = &[(
    "mem_history",
    "it asks who allocated one address, and Android records either stacks without addresses (malloc_debug's backtrace dump) or \
     addresses without stacks (record_allocs), never both; mem_leaks lists unreachable allocations with their addresses, and \
     mem_alloc_sites lists the allocation sites by stack from malloc_debug's backtrace dump",
)];

/// How long a capture or a scan may run when `timeout_s` isn't given, as on iOS.
const DEFAULT_TIMEOUT_S: u64 = 120;
const MAX_TIMEOUT_S: u64 = 3600;
/// The classes `mem_heap` lists when `limit` isn't given: an app has thousands.
const DEFAULT_LIMIT: u64 = 500;
/// The dominators `mem_heap {retained}` lists when `top` isn't given.
const DEFAULT_TOP: u64 = 20;

/// What a call's optional parameters say.
#[derive(Debug, PartialEq)]
pub struct Options {
    pub raw: bool,
    pub timeout: Duration,
    /// `am dumpheap -g`: a GC before the dump, so it holds live objects only.
    pub gc: bool,
    /// `dumpsys meminfo -d`.
    pub details: bool,
    /// The most classes `mem_heap` lists.
    pub limit: usize,
    /// `mem_heap`: also the retained sizes, dominators and leaks (#700).
    pub retained: bool,
    /// The dominators `mem_heap {retained}` lists.
    pub top: usize,
    /// `mem_heap {retained}`: the shortest path from a GC root to this object id (#700).
    pub path_to: Option<u64>,
    /// Keep the report as a memory artifact (#686): `mem_artifacts` lists it. The hprof of `mem_heap`
    /// is kept whatever this says.
    pub save: bool,
    /// `mem_leaks` was given a `timeout_s`, which the scan's fixed 30 s makes meaningless.
    pub timeout_ignored: bool,
}

/// A count parameter: a whole number, at least `min`.
fn count(p: &Value, key: &str, min: u64, max: u64) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (min..=max).contains(&n) => Ok(Some(n)),
            _ => Err(format!("`{key}` must be a whole number from {min} to {max}, not {v}")),
        },
    }
}

/// An object id as the dump prints it: `0x1a2b` or decimal.
fn object_id(p: &Value, key: &str) -> Result<Option<u64>, String> {
    let bad = |v: &Value| format!("`{key}` must be an object id such as 0x12c0a4e8 (as `dominators` lists them), not {v}");
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v.as_str().ok_or_else(|| bad(v))?.trim();
            let n = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                Some(h) => u64::from_str_radix(h, 16),
                None => s.parse(),
            };
            n.ok().filter(|n| *n != 0).map(Some).ok_or_else(|| bad(v))
        }
    }
}

/// The optional parameters of `method`, checked before anything runs.
pub fn options(method: &str, p: &Value) -> Result<Options, String> {
    let timeout = count(p, "timeout_s", 1, MAX_TIMEOUT_S)?;
    let path_to = object_id(p, "path_to")?;
    if path_to.is_some() && !opt_bool(p, "retained")?.unwrap_or(false) {
        return Err("`path_to` needs `retained: true`: the path is found in the heap's object graph".into());
    }
    Ok(Options {
        raw: opt_bool(p, "raw")?.unwrap_or(false),
        timeout: Duration::from_secs(timeout.unwrap_or(DEFAULT_TIMEOUT_S)),
        gc: opt_bool(p, "gc_first")?.unwrap_or(true),
        details: opt_bool(p, "details")?.unwrap_or(true),
        limit: usize::try_from(count(p, "limit", 1, 1_000_000)?.unwrap_or(DEFAULT_LIMIT)).unwrap_or(usize::MAX),
        retained: opt_bool(p, "retained")?.unwrap_or(false),
        top: usize::try_from(count(p, "top", 1, 1000)?.unwrap_or(DEFAULT_TOP)).unwrap_or(usize::MAX),
        path_to,
        save: opt_bool(p, "save")?.unwrap_or(false),
        // The default is what an omitted one means, so only another value is worth a warning.
        timeout_ignored: method == "mem_leaks" && timeout.is_some_and(|t| t != DEFAULT_TIMEOUT_S),
    })
}

/// The perf store dumps are kept in. Tests use a directory of their own.
fn store() -> Result<Store, String> {
    #[cfg(any(test, feature = "testing"))]
    {
        // A fresh private directory per process (never a name a reused pid would find again); a static
        // is never dropped, so the next process's `private_state_dir` reaps it (#2833).
        static ROOT: std::sync::OnceLock<crate::PrivateStateDir> = std::sync::OnceLock::new();
        Ok(Store::new(
            ROOT.get_or_init(|| crate::private_state_dir("sa-mem-perf").expect("a private dir for the test")).path().join("perf"),
        ))
    }
    #[cfg(not(any(test, feature = "testing")))]
    Store::default_root(|k| std::env::var(k).ok()).map(Store::new).ok_or_else(Store::no_default_root)
}

/// Free space to leave on the host's disk after a dump is pulled (tests ask for none, so a full CI
/// disk isn't one).
const HEADROOM: u64 = if cfg!(any(test, feature = "testing")) { 0 } else { 1 << 30 };

/// Bytes available to a user on the volume holding `path` (or its nearest parent that exists),
/// `None` where that isn't known.
fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        path.ancestors().find_map(|p| rustix::fs::statvfs(p).ok()).map(|s| s.f_bavail.saturating_mul(s.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Fails a dump of `incoming` bytes that the store would delete as it is added (a record over
/// `budget`, the store's `records_gb`), or unless the host's disk, where the store keeps records,
/// would keep `headroom` free after it.
fn room(root: &Path, incoming: u64, budget: u64, headroom: u64) -> Result<(), String> {
    if incoming > budget {
        return Err(format!(
            "the dump is {incoming} bytes, more than the {budget} the performance store keeps for records together (`records_gb`): it \
             would be deleted as it is added. Raise it with `perf_retention`, or dump an app with a smaller heap"
        ));
    }
    match free_bytes(root).filter(|free| *free < incoming.saturating_add(headroom)) {
        Some(free) => Err(format!(
            "the dump is {incoming} bytes and the host has {free} free where simee keeps records ({}): it needs that and {headroom} more; \
             free some space or set SIMEE_PERF_DIR to a bigger disk",
            root.display()
        )),
        None => Ok(()),
    }
}

/// A record as `mem_heap` answers it: the manifest, with `path` the artifact's full path on this host
/// and `file` its name in the record's directory.
fn record_json(m: &Manifest, artifact: &Path) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
    v["file"] = m.path.clone().into();
    v["path"] = artifact.display().to_string().into();
    v
}

/// Takes a dump of `target` into a new record of `d`.
fn capture(android: &Android, d: &Device, target: &Target, opts: &Options, store: &Store) -> Result<(Manifest, PathBuf, String), String> {
    let device = d.info.udid.clone();
    let adb = d.adb(android)?;
    let records = store.records();
    let t0 = wall_ms();
    let id = Records::new_id("hprof", t0);
    let dir = records.create_dir(&device, &id).map_err(|e| format!("can't make a record for the dump: {e}"))?;
    let file = format!("{id}.hprof");
    let to = dir.join(&file);
    let dumped = match adb
        .dump_heap(target.pid, opts.gc, &to, opts.timeout, &|bytes| room(store.root(), bytes, store.retention().records_bytes(), HEADROOM))
    {
        Ok(dumped) => dumped,
        Err(e) => {
            // Nothing was committed, so the store doesn't list this directory: it goes.
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    let manifest = Manifest {
        id: id.clone(),
        kind: "hprof".into(),
        device,
        platform: Platform::Android,
        app: target.package.clone(),
        t0,
        t1: wall_ms().max(t0),
        tool: "am dumpheap".into(),
        tool_version: None,
        format: "hprof".into(),
        bytes: 0,
        path: file,
        open_with: Some("android-studio".into()),
        summary: json!({"pid": target.pid, "process": target.process, "gc_first": opts.gc,
            "hprof_version": dumped.header.version, "id_size": dumped.header.id_size}),
    };
    match store.commit_record(manifest) {
        Ok(m) => {
            crate::record::auto_attach(store.root(), &m);
            Ok((m, to, dumped.said))
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(format!("can't keep the dump: {e}"))
        }
    }
}

/// `bundle_id` or `pid`, as the iOS tools take them.
fn target(android: &Android, d: &Device, p: &Value) -> Result<Target, String> {
    let pid = match p.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or("pid must be an integer")?),
    };
    d.adb(android)?.mem_target(str_param(p, "bundle_id"), pid)
}

/// The header every answer starts with: `pid`, `process` and the app's `package`.
fn header(t: &Target) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("pid".into(), t.pid.into());
    m.insert("process".into(), t.process.clone().into());
    m.insert("package".into(), json!(t.package));
    m
}

/// With `save`, keeps `text` (what `tool` printed about `t`) as a memory artifact of `d` and answers
/// it as `artifact`.
fn keep(m: &mut Map<String, Value>, d: &Device, t: &Target, opts: &Options, tool: &str, text: &str) -> Result<(), String> {
    if !opts.save {
        return Ok(());
    }
    let report = crate::mem_artifacts::Report {
        device: &d.info.udid,
        platform: Platform::Android,
        app: t.package.as_deref(),
        tool,
        pid: i64::from(t.pid),
        text,
    };
    m.insert("artifact".into(), crate::mem_artifacts::keep_report(&store()?, &report)?);
    Ok(())
}

fn finish(mut m: Map<String, Value>, raw: Option<String>) -> Value {
    if let Some(raw) = raw {
        m.insert("raw".into(), raw.into());
    }
    Value::Object(m)
}

/// Answers one of [`METHODS`] for the device `d`. Parameters are read before adb runs.
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let opts = options(method, p)?;
    match method {
        "mem_vmmap" => {
            let t = target(android, d, p)?;
            let (text, rollup) = d.adb(android)?.smaps(t.pid, t.package.as_deref(), opts.timeout)?;
            let maps = smaps::parse(&text).map_err(|e| format!("mem_vmmap on pid {}: {e}", t.pid))?;
            let (regions, total) = smaps::vmmap(&maps);
            let mut m = header(&t);
            m.insert("regions".into(), json!(regions));
            m.insert("total".into(), json!(total));
            if let Some(rollup) = rollup {
                m.insert("rollup".into(), json!(smaps::rollup(&rollup)));
            }
            keep(&mut m, d, &t, &opts, "smaps", &text)?;
            Ok(finish(m, opts.raw.then_some(text)))
        }
        "mem_meminfo" => {
            let t = target(android, d, p)?;
            let text = d.adb(android)?.meminfo(t.pid, opts.details, opts.timeout)?;
            let info = meminfo::parse(&text).map_err(|e| format!("mem_meminfo on pid {}: {e}", t.pid))?;
            let mut m = header(&t);
            m.insert("total_pss_bytes".into(), info.total.pss_bytes.into());
            m.insert("total".into(), json!(info.total));
            m.insert("categories".into(), json!(info.categories));
            if let Some(details) = info.dalvik_details {
                m.insert("dalvik_details".into(), json!(details));
            }
            m.insert("objects".into(), Value::Object(info.objects.into_iter().map(|(k, v)| (k, v.into())).collect()));
            keep(&mut m, d, &t, &opts, "dumpsys meminfo", &text)?;
            Ok(finish(m, opts.raw.then_some(text)))
        }
        "mem_leaks" => {
            let t = target(android, d, p)?;
            refuse_wedged(d, "mem_leaks", &t)?;
            let adb = d.adb(android)?;
            let text = match adb.unreachable(t.pid)? {
                Scan::Report(text) => text,
                Scan::TimedOut { said, by_host } if wedges(android, d) => {
                    // API 34: the scan may have deadlocked the app; stop what it left and clear the deadlock.
                    adb.stop_scan(&t);
                    let said = if by_host { said } else { "the activity manager's 30 s ran out: Got IoException!".into() };
                    return Err(after_timeout(d, &adb, "mem_leaks", &t, &format!("the leak scan timed out ({})", said.trim())));
                }
                Scan::TimedOut { said, by_host: true } => return Err(said),
                Scan::TimedOut { said, by_host: false } => said,
            };
            let report = unreachable::parse(&text).map_err(|e| format!("mem_leaks on pid {}: {e}", t.pid))?;
            let mut m = leaks(&t, &report);
            if opts.timeout_ignored {
                m.insert(
                    "warnings".into(),
                    json!(["`timeout_s` is ignored on Android: the activity manager waits 30 s for the scan whatever is asked"]),
                );
            }
            keep(&mut m, d, &t, &opts, "dumpsys meminfo --unreachable", &text)?;
            Ok(finish(m, opts.raw.then_some(text)))
        }
        "mem_alloc_sites" => {
            let t = target(android, d, p)?;
            refuse_wedged(d, "mem_alloc_sites", &t)?;
            let adb = d.adb(android)?;
            let text = match adb.native_heap(t.pid, opts.timeout) {
                Err(e) if sim_android::mem::timed_out(&e) && wedges(android, d) => {
                    // A dump that doesn't finish on API 34: the app may be deadlocked (a scan another
                    // client ran, #2972); stop the dump and clear the deadlock.
                    adb.stop_native_dump(t.pid);
                    return Err(after_timeout(
                        d,
                        &adb,
                        "mem_alloc_sites",
                        &t,
                        &format!("the native heap dump timed out ({e}); stopped it"),
                    ));
                }
                ran => ran?,
            };
            let dump = native_heap::parse(&text).map_err(|e| format!("mem_alloc_sites on pid {}: {e}{}", t.pid, NO_STACKS_HINT))?;
            let mut m = alloc_sites(&t, &dump, opts.limit);
            keep(&mut m, d, &t, &opts, "am dumpheap -n", &text)?;
            Ok(finish(m, opts.raw.then_some(text)))
        }
        _ => heap(android, d, p, &opts, &store()?),
    }
}

/// Whether `d`'s image is one where a timed-out leak scan wedges the app (#2972): API 34 and older.
fn wedges(android: &Android, d: &Device) -> bool {
    mem_wedge::wedges(d.api_level(android))
}

/// `method`'s error after what it ran on `t` timed out (`said`) on an image whose scans can deadlock
/// the app (#2972): a deadlocked app is relaunched (`Adb::recover`), and one simee couldn't clear is
/// recorded so later calls on its pid fail at once.
fn after_timeout(d: &Device, adb: &sim_android::apps::Adb, method: &str, t: &Target, said: &str) -> String {
    let recovery = adb.recover(t);
    // A `mem_alloc_sites` dump whose stacks couldn't be read is not known to be deadlocked: it
    // records nothing, so a retry with a larger `timeout_s` runs (as it did before #2972).
    let records = match recovery {
        Recovery::Wedged { .. } => true,
        Recovery::Unreadable { .. } => method == "mem_leaks",
        _ => false,
    };
    if records && let Some(dir) = d.state_dir() {
        // Best effort: a log that can't be written must not hide the deadlock from the caller.
        let _ = WedgeLog::at(&dir).record(t);
    }
    mem_wedge::timed_out(method, t, said, &recovery)
}

/// `method`'s error, at once, when an earlier scan of `t` timed out and left it wedged; a record of
/// the app under an older pid is dropped on the way (it was relaunched).
fn refuse_wedged(d: &Device, method: &str, t: &Target) -> Result<(), String> {
    match d.state_dir().and_then(|dir| WedgeLog::at(&dir).check(t)) {
        Some(_) => Err(mem_wedge::refused(method, t)),
        None => Ok(()),
    }
}

/// What to do when the process wrote no native heap dump.
const NO_STACKS_HINT: &str = ". Android records allocation stacks only for an app started with malloc_debug backtraces on: launch it with `malloc_stack_logging` \
     (needs a userdebug image) and run `mem_alloc_sites` again";

/// `mem_alloc_sites`' answer: the dump's totals and `limit` stacks (`sites`), most bytes first, each
/// with its live `count` and `bytes`, how many were made before the zygote forked, its `sizes` and its
/// frames as `address`, `image` and the `offset` in that image's file (what `addr2line` takes).
fn alloc_sites(t: &Target, dump: &native_heap::Dump, limit: usize) -> Map<String, Value> {
    let stacks = dump.stacks();
    let sites: Vec<Value> = stacks
        .iter()
        .take(limit)
        .map(|s| {
            json!({
                "count": s.count,
                "bytes": s.bytes,
                "zygote_count": s.zygote_count,
                "sizes": s.sizes.iter().map(|&(size, count)| json!({"size": size, "count": count})).collect::<Vec<_>>(),
                "stack": s.frames.iter().map(|f| {
                    let mut frame = json!({"address": format!("0x{:x}", f.pc)});
                    if let Some(image) = &f.image {
                        frame["image"] = image.clone().into();
                    }
                    if let Some(offset) = f.offset {
                        frame["offset"] = format!("0x{offset:x}").into();
                    }
                    frame
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut m = header(t);
    m.insert("total_bytes".into(), dump.total_bytes.into());
    m.insert("live_bytes".into(), dump.live_bytes().into());
    m.insert("record_count".into(), dump.record_count.into());
    m.insert("site_count".into(), stacks.len().into());
    m.insert("truncated".into(), (stacks.len() > limit).into());
    m.insert("sites".into(), sites.into());
    let mut notes = vec![
        "sites are live allocations folded by stack; the dump has no pointers, so no site names an address (use `mem_leaks` for the \
         addresses of unreachable blocks); frames are not symbolized: `offset` into `image` is what `addr2line` or \
         `llvm-symbolizer` takes"
            .to_owned(),
    ];
    if stacks.len() > limit {
        notes.push(format!("{limit} of {} stacks listed (`limit`); the totals cover all of them", stacks.len()));
    }
    m.insert("note".into(), notes.join("; ").into());
    m
}

/// `mem_leaks`' answer from a report: iOS's `leak_count`, `leaks` (each `count`, `bytes`,
/// `instances` and `stack`, as many instances as the count), `stacks` and `note`, plus the report's
/// own `truncated` and, for a leak the report folded others into, `similar_count` and `similar_bytes`.
fn leaks(t: &Target, report: &unreachable::Report) -> Map<String, Value> {
    let mut m = header(t);
    let listed: u64 = report.leaks.iter().map(|l| 1 + l.similar_count).sum();
    let groups: Vec<Value> = unreachable::group_by_stack(report)
        .into_iter()
        .map(|g| {
            let sum = |f: fn(&unreachable::Leak) -> u64| g.leaks.iter().map(|l| f(l)).sum::<u64>();
            let mut v = json!({
                "count": g.leaks.len(),
                "bytes": g.bytes(),
                "instances": g.leaks.iter().map(|l| json!({"address": format!("0x{}", l.address), "size": l.size})).collect::<Vec<_>>(),
                "stack": g.stack.iter().map(|f| {
                    let mut frame = json!({"address": f.address, "symbol": f.symbol});
                    if let Some(image) = &f.image {
                        frame["image"] = image.clone().into();
                    }
                    frame
                }).collect::<Vec<_>>(),
            });
            if sum(|l| l.similar_count) > 0 {
                v["similar_count"] = sum(|l| l.similar_count).into();
                v["similar_bytes"] = sum(|l| l.similar_bytes).into();
            }
            if sum(|l| l.referenced_count) > 0 {
                v["referenced_bytes"] = sum(|l| l.referenced_bytes).into();
            }
            v
        })
        .collect();
    let truncated = report.leak_count > listed;
    m.insert("leak_count".into(), report.leak_count.into());
    m.insert("leaked_bytes".into(), report.leak_bytes.into());
    m.insert("listed_count".into(), listed.into());
    m.insert("truncated".into(), truncated.into());
    m.insert("stacks".into(), report.has_backtraces.into());
    m.insert("leaks".into(), groups.into());
    if let Some(abi) = &report.abi {
        m.insert("abi".into(), abi.clone().into());
    }
    let mut notes = Vec::new();
    if truncated {
        notes.push(format!(
            "the report lists {listed} of the {} leaks: Android caps it at the largest 100 (the cap is AOSP's, not simee's)",
            report.leak_count
        ));
    }
    if report.has_backtraces {
        notes.push(
            "leaks are grouped by allocation stack; a frame's `symbol` is empty where the report names no function, and its \
             address and `image` still say where it is"
                .to_owned(),
        );
    } else if report.leak_count > 0 {
        notes.push(
            "no allocation stacks: Android records them only for an app started with malloc_debug backtraces on: launch the app with \
             `malloc_stack_logging` (needs a userdebug image) and run `mem_leaks` again"
                .to_owned(),
        );
    }
    if !notes.is_empty() {
        m.insert("note".into(), notes.join("; ").into());
    }
    m
}

/// `mem_heap`: a fresh dump of the app (kept as a record), or with `record` a kept one.
fn heap(android: &Android, d: &Device, p: &Value, opts: &Options, store: &Store) -> Result<Value, String> {
    let mut kept = None;
    let (mut m, manifest, artifact, raw) = match str_param(p, "record") {
        Some(id) => {
            if str_param(p, "bundle_id").is_some() || p.get("pid").is_some_and(|v| !v.is_null()) {
                return Err("give `record` (a kept heap dump) or `bundle_id` / `pid` (a new one), not both".into());
            }
            let records = store.records();
            let manifest = records
                .get(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("no record `{id}` (a heap dump's id is in `mem_heap`'s answer, or `perf_records`)"))?;
            let artifact = records.artifact(&manifest).map_err(|e| e.to_string())?;
            if manifest.kind != "hprof" || manifest.platform != Platform::Android {
                return Err(format!("record `{id}` is a {} {:?} record, not an Android hprof", manifest.kind, manifest.platform));
            }
            if !artifact.is_file() {
                return Err(format!("record `{id}`'s file {} is gone", artifact.display()));
            }
            let s = &manifest.summary;
            let t = Target {
                pid: s["pid"].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or_default(),
                process: s["process"].as_str().unwrap_or_default().to_owned(),
                package: manifest.app.clone(),
            };
            let raw = serde_json::to_string_pretty(&manifest).unwrap_or_default();
            (header(&t), manifest, artifact, raw)
        }
        None => {
            let t = target(android, d, p)?;
            let (manifest, artifact, said) = capture(android, d, &t, opts, store)?;
            // Listed as a memory artifact, and the oldest ones go if it takes the total over the budget.
            kept = Some(crate::mem_artifacts::finish(store, &manifest));
            (header(&t), manifest, artifact, said)
        }
    };
    let file = std::fs::File::open(&artifact).map_err(|e| format!("{}: {e}", artifact.display()))?;
    // Read once from front to back, so a buffer over the default 8 KB saves time (#5159). The analysis
    // below seeks, and each seek throws its buffer away.
    let h = sim_trace::hprof::histogram(std::io::BufReader::with_capacity(64 << 10, file))
        .map_err(|e| format!("heap dump `{}` was kept at {} but can't be read: {e}", manifest.id, artifact.display()))?;
    let class_count = h.classes.len();
    let classes: Vec<Value> = h
        .classes
        .iter()
        .take(opts.limit)
        .map(|c| json!({"class": c.class, "count": c.count, "bytes": c.bytes, "avg_bytes": (c.bytes as f64 / c.count.max(1) as f64 * 10.0).round() / 10.0}))
        .collect();
    m.insert("classes".into(), classes.into());
    m.insert("class_count".into(), class_count.into());
    m.insert("zones".into(), h.heaps.len().into());
    m.insert("nodes".into(), h.nodes.into());
    m.insert("bytes".into(), h.bytes.into());
    m.insert(
        "heaps".into(),
        json!(h.heaps.iter().map(|r| json!({"heap": r.heap, "nodes": r.nodes, "bytes": r.bytes})).collect::<Vec<_>>()),
    );
    m.insert("record".into(), record_json(&manifest, &artifact));
    match kept {
        Some(Ok(v)) => {
            m.insert("artifact".into(), v);
        }
        Some(Err(e)) => {
            m.insert("artifact_error".into(), format!("the dump is kept but not budgeted: {e}").into());
        }
        None => {}
    }
    if opts.retained {
        let analysis = std::fs::File::open(&artifact).map_err(|e| e.to_string()).and_then(|f| {
            sim_trace::hprof::analyze(
                std::io::BufReader::new(f),
                &sim_trace::hprof::Options { top: opts.top, path_to: opts.path_to, ..Default::default() },
            )
        });
        match analysis {
            Ok(r) => {
                m.insert("retained".into(), retained_json(&r, opts.limit));
            }
            Err(e) => {
                m.insert("retained_error".into(), format!("retained sizes of `{}`: {e}", manifest.id).into());
            }
        }
    }
    if class_count > opts.limit {
        m.insert("note".into(), format!("{} of {class_count} classes listed (`limit`); the totals cover all of them", opts.limit).into());
    }
    Ok(finish(m, opts.raw.then_some(raw)))
}

/// `mem_heap`'s `retained`: the graph's totals, `limit` classes, the biggest dominators and the leaks.
fn retained_json(r: &sim_trace::hprof::Retained, limit: usize) -> Value {
    let percent = |bytes: u64| (bytes as f64 / r.reachable_bytes.max(1) as f64 * 1000.0).round() / 10.0;
    let mut v = json!({
        "reachable": r.reachable,
        "reachable_bytes": r.reachable_bytes,
        "unreachable": r.unreachable,
        "unreachable_bytes": r.unreachable_bytes,
        "references": r.edges,
        "peak_bytes": r.peak_bytes,
        "classes": r.classes.iter().take(limit).map(|c| json!({"class": c.class, "count": c.count,
            "shallow_bytes": c.shallow_bytes, "retained_bytes": c.retained_bytes})).collect::<Vec<_>>(),
        "dominators": r.dominators.iter().map(|d| json!({"id": format!("0x{:x}", d.id), "class": d.class, "heap": d.heap,
            "shallow_bytes": d.shallow_bytes, "retained_bytes": d.retained_bytes, "dominated": d.dominated,
            "percent": percent(d.retained_bytes)})).collect::<Vec<_>>(),
    });
    if let Some(p) = &r.path {
        v["path"] = path_json(p);
    }
    v["leak_count"] = r.leak_count.into();
    v["leaks"] = r
        .leaks
        .iter()
        .map(|l| {
            json!({"kind": l.kind.name(), "id": format!("0x{:x}", l.id), "class": l.class, "reason": l.reason,
                "retained_bytes": l.retained_bytes, "percent": percent(l.retained_bytes), "holds": l.holds, "path": path_json(&l.path)})
        })
        .collect();
    v
}

/// A path from a GC root as `retained.path` and each of `retained.leaks` answer it.
fn path_json(p: &sim_trace::hprof::LeakPath) -> Value {
    json!({"target": format!("0x{:x}", p.target), "found": p.found, "reachable": p.reachable, "root": p.root,
        "hops": p.hops, "elided": p.elided, "steps": p.steps.iter().map(|s| json!({"id": format!("0x{:x}", s.id), "class": s.class, "heap": s.heap,
            "shallow_bytes": s.shallow_bytes, "reference": s.reference})).collect::<Vec<_>>()})
}

#[cfg(all(test, unix))]
mod tests;
