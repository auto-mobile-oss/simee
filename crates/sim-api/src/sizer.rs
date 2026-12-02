//! Allocated bytes under many paths at once (#1546): what `tooling_inventory` and `storage` report
//! as an item's `bytes`, the same number [`crate::tooling::allocated`] gives one path, measured by a
//! few worker threads sharing one queue of directories. Reading a directory and `lstat`ing its
//! entries waits on the filesystem far more than it computes, so several walks in flight finish
//! sooner than one, and a queue of directories (not of items) keeps every worker busy inside one
//! huge tree (an Xcode, a system image) instead of leaving it to a single thread.
//!
//! Each directory is read once per call: a path given twice is one walk, and a path inside another
//! (both named) is counted on the way through the outer one. Nothing is cached between calls.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use sim_core::hostfs::allocated_bytes;

/// The most worker threads a call starts.
const MAX_WORKERS: usize = 16;

/// How often the calling thread looks at its cancel flag while the workers walk.
const WATCH: Duration = Duration::from_millis(50);

/// How many workers to start on this host: twice its cores (the walk waits on the disk more than
/// it computes), from 2 to [`MAX_WORKERS`].
pub(crate) fn workers() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_mul(2).clamp(2, MAX_WORKERS)
}

/// The allocated bytes under each of `paths`, in their order, as [`crate::tooling::allocated`]
/// counts them (blocks; symlinks as themselves, never followed; hard links once per name; what
/// can't be read counts nothing). `workers` threads walk (1: none but this one's helper);
/// `on_done(done, total, path)` is called on this thread as each distinct path finishes, and
/// `canceled` is asked every 50 ms: `None` once it says yes (the workers stop at their next
/// directory); asked first, so a call canceled already walks nothing).
pub(crate) fn sizes(
    paths: &[PathBuf],
    workers: usize,
    on_done: &mut dyn FnMut(usize, usize, &Path),
    canceled: &dyn Fn() -> bool,
) -> Option<Vec<u64>> {
    let mut keys: Vec<PathBuf> = Vec::new();
    let mut root_of: Vec<usize> = Vec::with_capacity(paths.len());
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for p in paths {
        let k = key(p);
        let r = *index.entry(k.clone()).or_insert_with(|| {
            keys.push(k);
            keys.len() - 1
        });
        root_of.push(r);
    }
    let bytes: Vec<AtomicU64> = keys.iter().map(|_| AtomicU64::new(0)).collect();
    let total = keys.len();
    let mut done = 0;
    let mut todo: Vec<usize> = (0..keys.len()).collect();
    // A path nested in another is counted on the way through it; one the outer walk never reaches
    // (a symlink or an unreadable directory between them) is walked on its own in the next round.
    while !todo.is_empty() {
        if canceled() {
            return None;
        }
        let mut report = |r: usize| {
            done += 1;
            on_done(done, total, &keys[r]);
        };
        todo = round(&keys, &todo, &bytes, workers.max(1), &mut report, canceled)?;
    }
    Some(root_of.iter().map(|&r| bytes[r].load(Ordering::Relaxed)).collect())
}

/// `p` made absolute, its parent's symlinks resolved and its last component kept as it is (a
/// symlink is counted as itself), so two names for one path are one walk.
fn key(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    match (abs.parent(), abs.file_name()) {
        (Some(parent), Some(name)) => parent.canonicalize().map_or_else(|_| abs.clone(), |real| real.join(name)),
        _ => abs,
    }
}

/// A directory to read, whose entries count toward `owners` (the roots it is under).
struct Task {
    dir: PathBuf,
    owners: Vec<usize>,
    /// Whether a root may be among its entries (it is an ancestor of one), so they are looked up.
    look: bool,
}

#[derive(Default)]
struct Queue {
    tasks: Vec<Task>,
    /// Workers reading a directory now.
    busy: usize,
    stop: bool,
}

/// What one round's workers share.
struct Walk<'a> {
    bytes: &'a [AtomicU64],
    /// Per root, the directories under it still to read or being read: 0 when it is measured.
    pending: Vec<AtomicUsize>,
    reached: Vec<AtomicBool>,
    /// The roots nested in another root of this round, by key.
    nested: HashMap<PathBuf, usize>,
    /// Every directory that holds a nested root somewhere below it.
    via: HashSet<PathBuf>,
    queue: Mutex<Queue>,
    wake: Condvar,
}

fn lock(m: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Measures the roots `todo`: those with no ancestor among them from the top, the rest on the way.
/// Returns the nested roots no walk reached, or `None` when canceled.
fn round(
    keys: &[PathBuf],
    todo: &[usize],
    bytes: &[AtomicU64],
    workers: usize,
    report: &mut dyn FnMut(usize),
    canceled: &dyn Fn() -> bool,
) -> Option<Vec<usize>> {
    let here: HashSet<&Path> = todo.iter().map(|&r| keys[r].as_path()).collect();
    let (nested, top): (Vec<usize>, Vec<usize>) = todo.iter().partition(|&&r| keys[r].ancestors().skip(1).any(|a| here.contains(a)));
    let walk = Walk {
        bytes,
        pending: keys.iter().map(|_| AtomicUsize::new(0)).collect(),
        reached: keys.iter().map(|_| AtomicBool::new(false)).collect(),
        via: nested.iter().flat_map(|&r| keys[r].ancestors().skip(1).map(Path::to_path_buf)).collect(),
        nested: nested.iter().map(|&r| (keys[r].clone(), r)).collect(),
        queue: Mutex::new(Queue::default()),
        wake: Condvar::new(),
    };
    let (tx, rx) = channel::<usize>();
    for &r in &top {
        let Ok(meta) = std::fs::symlink_metadata(&keys[r]) else {
            report(r);
            continue;
        };
        bytes[r].fetch_add(allocated_bytes(&meta), Ordering::Relaxed);
        if meta.is_dir() {
            walk.pending[r].store(1, Ordering::Relaxed);
            let look = walk.via.contains(&keys[r]);
            lock(&walk.queue).tasks.push(Task { dir: keys[r].clone(), owners: vec![r], look });
        } else {
            report(r);
        }
    }
    let stopped = std::thread::scope(|scope| {
        for _ in 0..workers {
            let (walk, tx) = (&walk, tx.clone());
            scope.spawn(move || work(walk, &tx));
        }
        drop(tx);
        loop {
            match rx.recv_timeout(WATCH) {
                Ok(r) => report(r),
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) if canceled() => {
                    lock(&walk.queue).stop = true;
                    walk.wake.notify_all();
                    return true;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });
    if stopped {
        return None;
    }
    Some(nested.into_iter().filter(|&r| !walk.reached[r].load(Ordering::Relaxed)).collect())
}

/// One worker: reads directories off the queue until none is left and none is being read.
fn work(walk: &Walk, done: &Sender<usize>) {
    loop {
        let task = {
            let mut q = lock(&walk.queue);
            loop {
                if q.stop {
                    return;
                }
                if let Some(t) = q.tasks.pop() {
                    q.busy += 1;
                    break t;
                }
                if q.busy == 0 {
                    walk.wake.notify_all();
                    return;
                }
                q = walk.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let children = read(walk, &task, done);
        for o in &task.owners {
            if walk.pending[*o].fetch_sub(1, Ordering::AcqRel) == 1 {
                let _ = done.send(*o);
            }
        }
        let mut q = lock(&walk.queue);
        q.busy -= 1;
        let more = !children.is_empty();
        q.tasks.extend(children);
        let idle = q.tasks.is_empty() && q.busy == 0;
        drop(q);
        if more || idle {
            walk.wake.notify_all();
        }
    }
}

/// Counts `task`'s entries toward its owners and returns its subdirectories, each already counted
/// as pending for the roots it is under (so no root reads as done before them).
fn read(walk: &Walk, task: &Task, done: &Sender<usize>) -> Vec<Task> {
    let mut children = Vec::new();
    let Ok(entries) = std::fs::read_dir(&task.dir) else { return children };
    let mut sum = 0u64;
    for entry in entries.flatten() {
        // `DirEntry::metadata` doesn't follow a symlink, as `symlink_metadata` doesn't.
        let Ok(meta) = entry.metadata() else { continue };
        let own = allocated_bytes(&meta);
        sum += own;
        let path = task.look.then(|| entry.path());
        let root = path.as_ref().and_then(|p| walk.nested.get(p)).copied();
        if let Some(r) = root {
            walk.reached[r].store(true, Ordering::Relaxed);
            walk.bytes[r].fetch_add(own, Ordering::Relaxed);
        }
        if meta.is_dir() {
            let dir = path.unwrap_or_else(|| entry.path());
            let mut owners = task.owners.clone();
            owners.extend(root);
            for o in &owners {
                walk.pending[*o].fetch_add(1, Ordering::AcqRel);
            }
            let look = task.look && walk.via.contains(&dir);
            children.push(Task { dir, owners, look });
        } else if let Some(r) = root {
            let _ = done.send(r);
        }
    }
    for o in &task.owners {
        walk.bytes[*o].fetch_add(sum, Ordering::Relaxed);
    }
    children
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tooling::allocated;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-sizer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    /// A tree of `dirs` directories `depth` deep with files of varied sizes, a sparse file, an
    /// empty directory and (on unix) symlinks to a file, a directory and nothing.
    fn tree(root: &Path, dirs: usize, depth: usize) {
        for i in 0..dirs {
            let mut d = root.join(format!("d{i}"));
            for level in 0..depth {
                std::fs::create_dir_all(&d).expect("dir");
                for f in 0..3 {
                    std::fs::write(d.join(format!("f{f}")), vec![b'x'; (i * 7919 + level * 131 + f * 4099) % 20_000]).expect("file");
                }
                d = d.join(format!("l{level}"));
            }
        }
        std::fs::create_dir_all(root.join("empty")).expect("empty");
        let sparse = std::fs::File::create(root.join("sparse.img")).expect("sparse");
        sparse.set_len(64 << 20).expect("len");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("d0"), root.join("to-dir")).expect("link");
            std::os::unix::fs::symlink(root.join("sparse.img"), root.join("to-file")).expect("link");
            std::os::unix::fs::symlink(root.join("missing"), root.join("dangling")).expect("link");
        }
    }

    fn no_cancel() -> bool {
        false
    }

    fn measure(paths: &[PathBuf], workers: usize) -> Vec<u64> {
        sizes(paths, workers, &mut |_, _, _| {}, &no_cancel).expect("not canceled")
    }

    #[test]
    fn parallel_sizes_equal_the_sequential_walk_and_each_other() {
        let root = tmp("equal");
        tree(&root.join("a"), 12, 4);
        tree(&root.join("b"), 3, 9);
        std::fs::write(root.join("file"), vec![1u8; 12_345]).expect("file");
        let named = ["a", "b", "a/d3", "a/d3/l0/l1", "a/../a/d5", "file", "missing", "a"];
        // Symlinks (unix): to a directory, and to nothing.
        let links: &[&str] = if cfg!(unix) { &["a/to-dir", "a/dangling"] } else { &[] };
        let paths: Vec<PathBuf> = named.iter().chain(links).map(|p| root.join(p)).collect();
        let reference: Vec<u64> = paths.iter().map(|p| allocated(p)).collect();
        assert!(reference[0] > 0 && reference[2] > 0 && reference[6] == 0, "{reference:?}");
        for workers in [1, 2, 3, 8, 16] {
            assert_eq!(measure(&paths, workers), reference, "{workers} workers");
        }
        #[cfg(unix)]
        assert!(reference[8] < 4096 * 4, "a symlink to a directory counts as itself: {}", reference[8]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_distinct_path_is_reported_once_and_nested_ones_ride_the_outer_walk() {
        let root = tmp("report");
        tree(&root.join("a"), 4, 3);
        let paths = [root.join("a"), root.join("a/d1"), root.join("a/d1"), root.join("a/d2/f0"), root.join("nope")];
        let mut seen: Vec<(usize, usize, PathBuf)> = Vec::new();
        sizes(&paths, 4, &mut |done, total, p| seen.push((done, total, p.to_path_buf())), &no_cancel).expect("sizes");
        assert_eq!(seen.iter().map(|s| s.0).collect::<Vec<_>>(), [1, 2, 3, 4], "{seen:?}");
        assert!(seen.iter().all(|s| s.1 == 4), "{seen:?}");
        let mut names: Vec<PathBuf> = seen.into_iter().map(|s| s.2).collect();
        names.sort();
        let mut want: Vec<PathBuf> = [&paths[0], &paths[1], &paths[3], &paths[4]].into_iter().map(|p| key(p)).collect();
        want.sort();
        assert_eq!(names, want);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_through_a_symlink_is_measured_where_it_leads() {
        let root = tmp("behind");
        tree(&root.join("real"), 3, 3);
        std::fs::create_dir_all(root.join("outer")).expect("outer");
        std::os::unix::fs::symlink(root.join("real"), root.join("outer/link")).expect("link");
        // `outer/link/d1` resolves its parent to `real/d1`'s, so it isn't under `outer` once keyed;
        // `outer/link` itself is (and counts as the link).
        let paths = [root.join("outer"), root.join("outer/link"), root.join("outer/link/d1")];
        let reference: Vec<u64> = paths.iter().map(|p| allocated(p)).collect();
        assert!(reference[2] > 10_000, "{reference:?}");
        assert_eq!(measure(&paths, 4), reference);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn canceling_stops_the_walk() {
        let root = tmp("cancel");
        tree(&root, 20, 6);
        let mut told = 0;
        assert_eq!(sizes(std::slice::from_ref(&root), 2, &mut |_, _, _| told += 1, &|| true), None);
        assert_eq!(told, 0, "a call canceled already measures nothing");
        // Canceled while walking: the workers stop and nothing is returned.
        let looks = std::cell::Cell::new(0);
        let later = || {
            looks.set(looks.get() + 1);
            looks.get() > 1
        };
        let r = sizes(std::slice::from_ref(&root), 1, &mut |_, _, _| {}, &later);
        assert!(r.is_none() || looks.get() == 1, "either the walk ended inside 50 ms or it was stopped: {r:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `n` files of up to 8 kB in directories of 50 under `dir`, three levels deep.
    fn files(dir: &Path, n: usize) {
        for i in 0..n {
            let d = dir.join(format!("a{}/b{}", i / 2500, i / 50 % 50));
            if i % 50 == 0 {
                std::fs::create_dir_all(&d).expect("dir");
            }
            std::fs::write(d.join(format!("f{i}")), vec![b'x'; i * 7919 % 8192]).expect("file");
        }
    }

    /// Before and after #1546 on a generated tree: `SIMEE_SIZER_BENCH_DIR=<empty dir> cargo test
    /// -p simee-api --release --lib sizer::tests::bench -- --ignored --nocapture` (as root, each
    /// round also runs with the page cache dropped). The `storage` tree is shaped like a lane host's
    /// Android half (47 AVDs, 12 system images, 2 goldens, renderer revisions, and the SDK's
    /// `emulator` and `platform-tools`, which `storage` used to walk and doesn't list); `runtime` is
    /// one tree of 200,000 files, the shape of an Xcode or a simulator runtime.
    #[test]
    #[ignore = "a benchmark: needs SIMEE_SIZER_BENCH_DIR and a few minutes"]
    fn bench() {
        let Some(root) = std::env::var_os("SIMEE_SIZER_BENCH_DIR").map(PathBuf::from) else { return };
        let (mut listed, mut unlisted) = (Vec::new(), Vec::new());
        let mut add = |rel: String, n: usize, listed_by_storage: bool| {
            let dir = root.join("storage").join(rel);
            if !dir.exists() {
                files(&dir, n);
            }
            if listed_by_storage { listed.push(dir) } else { unlisted.push(dir) }
        };
        for i in 0..47 {
            add(format!("avd/dev{i}.avd"), 60, true);
        }
        for i in 0..12 {
            add(format!("sdk/system-images/android-{}/google_apis/arm64-v8a", 24 + i), 40, true);
        }
        for i in 0..2 {
            add(format!("avd/simee-goldens/g{i}"), 60, true);
        }
        for i in 0..3 {
            add(format!("sdk/simee/renderer/{i}"), 400, true);
        }
        add("sdk/emulator".into(), 3_000, false);
        add("sdk/platform-tools".into(), 40, false);
        let runtime = root.join("runtime");
        if !runtime.exists() {
            files(&runtime, 200_000);
        }
        let cold = || {
            let _ = std::process::Command::new("sync").status();
            std::fs::write("/proc/sys/vm/drop_caches", "3").is_ok()
        };
        let time = |f: &dyn Fn() -> Vec<u64>| {
            let t = std::time::Instant::now();
            let r = f();
            (t.elapsed().as_secs_f64(), r)
        };
        let everything: Vec<PathBuf> = listed.iter().chain(&unlisted).cloned().collect();
        let n = workers();
        println!("host: {} cores, {n} workers", std::thread::available_parallelism().map_or(0, |n| n.get()));
        for round in 0..3 {
            for cache in ["cold", "warm"] {
                if cache == "cold" && !cold() {
                    continue;
                }
                let (old, a) = time(&|| everything.iter().map(|p| allocated(p)).collect());
                if cache == "cold" {
                    cold();
                }
                let (new, b) = time(&|| measure(&listed, n));
                assert_eq!(a[..listed.len()], b[..]);
                println!(
                    "round {round} storage {cache}: before {old:.3} s (sequential, {} paths), after {new:.3} s ({} paths)",
                    everything.len(),
                    listed.len()
                );
                if cache == "cold" {
                    cold();
                }
                let (old, a) = time(&|| vec![allocated(&runtime)]);
                if cache == "cold" {
                    cold();
                }
                let (new, b) = time(&|| measure(std::slice::from_ref(&runtime), n));
                assert_eq!(a, b);
                println!("round {round} runtime {cache}: before {old:.3} s, after {new:.3} s");
            }
        }
    }

    #[test]
    fn no_paths_no_work() {
        assert_eq!(measure(&[], 4), Vec::<u64>::new());
        assert!((2..=MAX_WORKERS).contains(&workers()));
    }
}
