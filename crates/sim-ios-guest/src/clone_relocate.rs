//! An iOS clone's data directory made to refer to itself instead of its template (#3278).
//!
//! A booted simulator's data directory records absolute paths that contain its own UDID: the
//! LaunchServices store (`var/db/lsd/*.csstore`, every system app's data container), symlinks
//! (`Library/Logs`, MobileAsset locks, Photos), and preference and state databases. CoreSimulator's
//! clone (`simctl clone`) copies those bytes verbatim, so a booted clone of a booted-once template
//! runs Safari and other system apps against the template's directory: a page opened in a clone
//! lands in the template's Safari caches, and every clone shares them.
//!
//! [`relocate`] rewrites the template's UDID to the clone's in place, after the clone and before
//! any boot. Both are UDIDs, so every occurrence keeps its length and every file its layout. It
//! covers regular files and symlink targets, except the unified-log archives under
//! [`SKIP_DIRS`] (history only). A SQLite write-ahead log is checkpointed into its database
//! first (the caller's `checkpoint`), because WAL frames carry checksums over their bytes; the
//! database is then rewritten instead. Only the changed bytes are written, so an APFS clone
//! keeps sharing every other block with its template. AutoMobile's `SimulatorCloneRelocator`
//! (AutoMobile #15327) measured the same leak and fix.

use sim_core::hostfs::FileExt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Directories under the data root that are left alone: unified-log archives only describe
/// history, and rewriting them would buy nothing.
pub const SKIP_DIRS: &[&str] = &["var/db/diagnostics"];

const WAL_SUFFIX: &str = "-wal";
const CHUNK: usize = 1 << 20;
/// The most threads [`scan`] reads files on.
const SCAN_THREADS: usize = 8;

/// Whether `s` is a UDID: `8-4-4-4-12` hex digits, either case.
pub fn is_udid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The template's UDID and the clone's, in every spelling a data directory stores: ASCII and
/// UTF-16LE, upper and lower case. Each pair has one length, so a rewrite moves no byte.
#[derive(Debug)]
pub struct Relocation {
    template: String,
    clone: String,
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    finder: regex::bytes::Regex,
}

impl Relocation {
    /// Refuses anything but two different UDIDs.
    pub fn new(template: &str, clone: &str) -> Result<Relocation, String> {
        if !is_udid(template) || !is_udid(clone) {
            return Err(format!("can't relocate clone {clone} from template {template}: both must be simulator UDIDs"));
        }
        if template.eq_ignore_ascii_case(clone) {
            return Err(format!("can't relocate {clone} from itself"));
        }
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let (t, c) = (template.to_ascii_uppercase(), clone.to_ascii_uppercase());
        let (tl, cl) = (template.to_ascii_lowercase(), clone.to_ascii_lowercase());
        let pairs = vec![
            (t.clone().into_bytes(), c.clone().into_bytes()),
            (tl.clone().into_bytes(), cl.clone().into_bytes()),
            (utf16(&t), utf16(&c)),
            (utf16(&tl), utf16(&cl)),
        ];
        let alternation: Vec<String> = pairs.iter().map(|(from, _)| from.iter().map(|b| format!("\\x{b:02X}")).collect()).collect();
        let finder = regex::bytes::Regex::new(&format!("(?-u){}", alternation.join("|"))).map_err(|e| e.to_string())?;
        Ok(Relocation { template: t, clone: c, pairs, finder })
    }

    /// The template's UDID, upper case.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// The clone's UDID, upper case.
    pub fn clone_udid(&self) -> &str {
        &self.clone
    }

    /// The longest spelling, in bytes: how much of a chunk the next one must overlap.
    fn longest(&self) -> usize {
        self.pairs.iter().map(|(from, _)| from.len()).max().unwrap_or(0)
    }

    /// Each occurrence of the template's UDID in `buf`: its offset and the replacement for it.
    pub fn find<'a>(&'a self, buf: &'a [u8]) -> impl Iterator<Item = (usize, &'a [u8])> + 'a {
        self.finder.find_iter(buf).filter_map(|m| {
            let to = self.pairs.iter().find(|(from, _)| from.as_slice() == m.as_bytes()).map(|(_, to)| to.as_slice())?;
            Some((m.start(), to))
        })
    }

    /// Rewrites every occurrence in `buf`; how many there were.
    pub fn rewrite(&self, buf: &mut [u8]) -> usize {
        let found: Vec<(usize, Vec<u8>)> = self.find(buf).map(|(at, to)| (at, to.to_vec())).collect();
        for (at, to) in &found {
            buf[*at..*at + to.len()].copy_from_slice(to);
        }
        found.len()
    }

    /// A symlink target with the template's UDID replaced, or `None` when it has none. It works
    /// on the target's bytes, so a target that isn't UTF-8 keeps every other byte exactly.
    pub fn retarget(&self, target: &Path) -> Option<PathBuf> {
        let mut bytes = sim_core::hostfs::os_bytes(target.as_os_str()).into_owned();
        (self.rewrite(&mut bytes) > 0).then(|| PathBuf::from(sim_core::hostfs::os_from_bytes(bytes)))
    }
}

/// An I/O error with the step that met it and the path it was on: "opening x for writing:
/// Permission denied (os error 13)".
pub(crate) fn failed(step: impl std::fmt::Display, path: &Path) -> impl FnOnce(std::io::Error) -> String {
    let at = format!("{step} {}", path.display());
    move |e| format!("{at}: {e}")
}

/// Runs `write` on `path`, first giving it its owner's write permission when it lacks it (a
/// read-only file that holds the UDID, a read-only directory holding a link) and putting its
/// mode back afterwards, whether `write` succeeded or not.
pub(crate) fn writable<T>(path: &Path, write: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let restore = sim_core::hostfs::make_owner_writable(path).map_err(failed("making writable", path))?;
    let result = write();
    let Some(mode) = restore else { return result };
    match (result, std::fs::set_permissions(path, mode).map_err(failed("restoring the mode of", path))) {
        (Ok(v), Ok(())) => Ok(v),
        (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
        (Err(e), Err(r)) => Err(format!("{e}; {r}")),
    }
}

fn is_sqlite(path: &Path) -> bool {
    let mut head = [0u8; 16];
    File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"SQLite format 3\0"
}

/// What [`relocate`] changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Regular files rewritten.
    pub files: usize,
    /// Symlinks retargeted.
    pub links: usize,
    /// Databases whose write-ahead log was checkpointed before the rewrite.
    pub checkpointed: usize,
    /// Databases whose checkpoint failed, and why: their log was rewritten as it was, so SQLite
    /// drops its frames from the first rewritten one on (uncheckpointed rows lost, the database
    /// consistent, the clone still isolated).
    pub checkpoint_failed: Vec<String>,
    /// Rewritten SQLite databases that passed the caller's integrity check.
    pub verified: usize,
    /// Those whose check failed until their indexes were rebuilt (a rewritten key that changed
    /// its place in an index's order).
    pub reindexed: Vec<PathBuf>,
}

/// The SQLite work [`relocate`] asks of its caller (sim-core links no SQLite).
pub trait Databases {
    /// Folds `db`'s write-ahead log into it, before anything is rewritten.
    fn checkpoint(&mut self, db: &Path) -> Result<(), String>;
    /// Checks a rewritten database (`PRAGMA integrity_check`); when that fails, rebuilds its
    /// indexes (`REINDEX`) and checks again. `Ok(true)` when it had to reindex; an error when it
    /// still fails, saying what the check found.
    fn verify(&mut self, db: &Path) -> Result<bool, String>;
}

/// Rewrites the template's UDID to the clone's under `root` (the clone's data directory, shut
/// down): files that contain it, symlinks that point through it, write-ahead logs first folded
/// into their databases by `db.checkpoint`, and every rewritten SQLite database then checked by
/// `db.verify`. An I/O error or a database that fails its check stops it, naming the step, the
/// path and the OS error; the caller discards the half-relocated clone. A read-only file (or a
/// link's read-only directory) is made writable for the rewrite and its mode put back.
pub fn relocate(root: &Path, r: &Relocation, db: &mut dyn Databases) -> Result<Report, String> {
    let (files, links) = scan(root, r)?;
    let mut report = Report::default();
    let mut rewrite: Vec<PathBuf> = files.clone();
    for wal in files.iter().filter(|f| f.to_string_lossy().ends_with(WAL_SUFFIX)) {
        let Some(base) = wal_database(wal) else { continue };
        if !base.is_file() {
            continue;
        }
        match db.checkpoint(&base) {
            Ok(()) => {
                report.checkpointed += 1;
                // Closing the last connection deletes a folded-in log: nothing left to rewrite.
                if !wal.exists() {
                    rewrite.retain(|f| f != wal);
                }
                if !rewrite.contains(&base) {
                    rewrite.push(base);
                }
            }
            Err(e) => report.checkpoint_failed.push(format!("checkpointing {}: {e}", base.display())),
        }
    }
    let mut databases = Vec::new();
    for file in &rewrite {
        if patch(file, r)? > 0 {
            report.files += 1;
            // A rewritten log's database is checked too: opening it replays the log.
            let base = wal_database(file).unwrap_or_else(|| file.clone());
            if is_sqlite(&base) && !databases.contains(&base) {
                databases.push(base);
            }
        }
    }
    for base in &databases {
        if db.verify(base).map_err(|e| format!("checking {}: {e}", base.display()))? {
            report.reindexed.push(base.clone());
        }
        report.verified += 1;
    }
    for link in &links {
        retarget_link(link, r)?;
        report.links += 1;
    }
    Ok(report)
}

/// The database a write-ahead log belongs to (`x.db-wal` → `x.db`).
fn wal_database(wal: &Path) -> Option<PathBuf> {
    let name = wal.file_name()?.to_str()?;
    Some(wal.with_file_name(name.strip_suffix(WAL_SUFFIX)?))
}

/// The regular files under `root` that contain the template's UDID and the symlinks whose target
/// does, in path order, without following links or entering [`SKIP_DIRS`].
fn scan(root: &Path, r: &Relocation) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let skipped: Vec<PathBuf> = SKIP_DIRS.iter().map(|d| root.join(d)).collect();
    let (mut files, mut links) = (Vec::new(), Vec::new());
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = std::fs::read_dir(&dir).map_err(failed("listing", &dir))?;
        let mut entries: Vec<_> = entries.collect::<Result<_, _>>().map_err(failed("listing", &dir))?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries.into_iter().rev() {
            let path = entry.path();
            let kind = entry.file_type().map_err(failed("reading the type of", &path))?;
            if kind.is_symlink() {
                let target = std::fs::read_link(&path).map_err(failed("reading the link", &path))?;
                if r.retarget(&target).is_some() {
                    links.push(path);
                }
            } else if kind.is_dir() {
                if !skipped.contains(&path) {
                    dirs.push(path);
                }
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    links.sort();
    Ok((holding(files, r)?, links))
}

/// The `files` that contain the template's UDID, in their order, read on a few threads (a used
/// device holds some 25,000 files and 4 GB, #4970). The error is the first file's that has one.
fn holding(files: Vec<PathBuf>, r: &Relocation) -> Result<Vec<PathBuf>, String> {
    let workers = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, SCAN_THREADS);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut buf = Vec::new();
        let mut found = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(path) = files.get(at) else { return Ok(found) };
            match offsets_with(path, r, &mut buf) {
                Ok(o) if o.is_empty() => {}
                Ok(_) => found.push(at),
                Err(e) => return Err((at, failed("reading", path)(e))),
            }
        }
    };
    let done: Vec<Result<Vec<usize>, (usize, String)>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..workers).map(|_| s.spawn(work)).collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
    });
    let mut keep = vec![false; files.len()];
    let mut error: Option<(usize, String)> = None;
    for part in done {
        match part {
            Ok(found) => found.into_iter().for_each(|at| keep[at] = true),
            Err(e) if error.as_ref().is_none_or(|first| e.0 < first.0) => error = Some(e),
            Err(_) => {}
        }
    }
    match error {
        Some((_, e)) => Err(e),
        None => Ok(files.into_iter().zip(keep).filter_map(|(f, k)| k.then_some(f)).collect()),
    }
}

/// Each occurrence in the file at `path` and its replacement.
fn offsets(path: &Path, r: &Relocation) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    offsets_with(path, r, &mut Vec::new())
}

/// [`offsets`], read a chunk at a time into `buf` with chunks overlapping by the longest spelling,
/// so a file of any size takes bounded memory. `buf` is the caller's to use again for the next
/// file: a new one each time cost more than the reading, most files being small (#4970).
fn offsets_with(path: &Path, r: &Relocation, buf: &mut Vec<u8>) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    let mut file = File::open(path)?;
    let keep = r.longest().saturating_sub(1);
    buf.resize(CHUNK + keep, 0);
    // The bytes at the start of `buf` carried over from the chunk before, and the file offset of the first.
    let mut carried = 0;
    let mut base = 0u64;
    let mut found = Vec::new();
    loop {
        let mut read = 0;
        while read < CHUNK {
            match file.read(&mut buf[carried + read..carried + CHUNK])? {
                0 => break,
                n => read += n,
            }
        }
        let filled = carried + read;
        // A match that ends inside the carried bytes was found in the previous chunk.
        found.extend(r.find(&buf[..filled]).filter(|(at, to)| at + to.len() > carried).map(|(at, to)| (base + at as u64, to.to_vec())));
        if read < CHUNK {
            return Ok(found);
        }
        let drop = filled - keep.min(filled);
        buf.copy_within(drop..filled, 0);
        carried = filled - drop;
        base += drop as u64;
    }
}

/// Writes each replacement at its occurrence's offset, leaving every other byte (and block)
/// untouched; how many it wrote. A read-only file is made writable for it and its mode put back.
fn patch(path: &Path, r: &Relocation) -> Result<usize, String> {
    let found = offsets(path, r).map_err(failed("reading", path))?;
    if found.is_empty() {
        return Ok(0);
    }
    writable(path, || {
        let file = std::fs::OpenOptions::new().write(true).open(path).map_err(failed("opening for writing", path))?;
        for (at, to) in &found {
            file.write_all_at(to, *at).map_err(failed(format_args!("writing {} bytes at offset {at} of", to.len()), path))?;
        }
        Ok(found.len())
    })
}

/// Points `link` at its target with the UDID replaced (remove, then link again), its directory
/// made writable for that when it isn't.
fn retarget_link(link: &Path, r: &Relocation) -> Result<(), String> {
    let target = std::fs::read_link(link).map_err(failed("reading the link", link))?;
    let Some(new) = r.retarget(&target) else { return Ok(()) };
    let dir = link.parent().unwrap_or(Path::new("."));
    writable(dir, || {
        std::fs::remove_file(link).map_err(failed("removing the link", link))?;
        sim_core::hostfs::symlink(&new, link).map_err(failed(format_args!("linking to {} at", new.display()), link))
    })
}

/// Runs `relocate` on a device `made` by a clone and returns it with the report; when relocation
/// fails, the half-relocated device is `discard`ed (deleted) and the error says so, so a caller
/// never gets a clone that still runs against its template.
pub fn relocate_or_discard<T, R>(
    made: T,
    relocate: impl FnOnce(&T) -> Result<R, String>,
    discard: impl FnOnce(T) -> Result<(), String>,
) -> Result<(T, R), String> {
    match relocate(&made) {
        Ok(report) => Ok((made, report)),
        Err(e) => match discard(made) {
            Ok(()) => Err(format!("{e}; the clone was deleted")),
            Err(d) => Err(format!("{e}; deleting the clone failed too: {d}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::scratch::Scratch;

    const T: &str = "1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
    const C: &str = "B578DF4D-9D4C-418A-AC07-3959D3C67EC4";

    fn reloc() -> Relocation {
        Relocation::new(T, C).expect("two UDIDs")
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
        path
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    /// The caller's SQLite work as two closures: checkpoint, then verify.
    struct Hooks<C, V>(C, V);

    impl<C: FnMut(&Path) -> Result<(), String>, V: FnMut(&Path) -> Result<bool, String>> Databases for Hooks<C, V> {
        fn checkpoint(&mut self, db: &Path) -> Result<(), String> {
            (self.0)(db)
        }

        fn verify(&mut self, db: &Path) -> Result<bool, String> {
            (self.1)(db)
        }
    }

    /// No log to fold in, and every database passes.
    fn none() -> impl Databases {
        Hooks(|_: &Path| Ok(()), |_: &Path| Ok(false))
    }

    #[test]
    fn udids_are_validated_and_must_differ() {
        assert!(is_udid(T) && is_udid(&T.to_lowercase()));
        assert!(!is_udid("1020C43E-2BEA-4A56-A238-49C26ACA1F4") && !is_udid("1020C43E2BEA4A56A23849C26ACA1F4A0000"));
        assert!(!is_udid("1020C43E-2BEA-4A56-A238-49C26ACA1F4G"));
        assert!(Relocation::new(T, "golden").is_err());
        assert!(Relocation::new(T, &T.to_lowercase()).expect_err("same device").contains("from itself"));
    }

    #[test]
    fn every_spelling_keeps_its_length() {
        let r = reloc();
        let mut buf = Vec::new();
        buf.extend_from_slice(b"/Devices/");
        buf.extend_from_slice(T.as_bytes());
        buf.extend_from_slice(b"/data\0");
        buf.extend_from_slice(T.to_lowercase().as_bytes());
        buf.extend_from_slice(&utf16(T));
        buf.extend_from_slice(&utf16(&T.to_lowercase()));
        let len = buf.len();
        assert_eq!(r.rewrite(&mut buf), 4);
        assert_eq!(buf.len(), len);
        let mut want = Vec::new();
        want.extend_from_slice(b"/Devices/");
        want.extend_from_slice(C.as_bytes());
        want.extend_from_slice(b"/data\0");
        want.extend_from_slice(C.to_lowercase().as_bytes());
        want.extend_from_slice(&utf16(C));
        want.extend_from_slice(&utf16(&C.to_lowercase()));
        assert_eq!(buf, want);
        assert_eq!(r.rewrite(&mut buf), 0, "nothing left to rewrite");
    }

    #[test]
    fn link_targets_are_retargeted() {
        let r = reloc();
        assert_eq!(
            r.retarget(Path::new(&format!("/Users/me/Library/Logs/CoreSimulator/{T}"))),
            Some(PathBuf::from(format!("/Users/me/Library/Logs/CoreSimulator/{C}")))
        );
        assert_eq!(r.retarget(Path::new("IMG_0006.HEIC/5005.JPG")), None);
    }

    #[test]
    fn a_match_across_a_chunk_boundary_is_found_once() {
        let s = Scratch::new("clone-relocate-chunk");
        let mut bytes = vec![b'x'; CHUNK - 10];
        bytes.extend_from_slice(T.as_bytes());
        bytes.extend(vec![b'y'; CHUNK]);
        // And one wholly inside the bytes the third chunk carries over from the second, which must
        // not be counted twice.
        let tail_at = 2 * CHUNK - 50;
        bytes[tail_at..tail_at + 36].copy_from_slice(T.as_bytes());
        let path = write(&s, "big.db", &bytes);
        let found = offsets(&path, &reloc()).expect("scan");
        assert_eq!(found.iter().map(|(at, _)| *at).collect::<Vec<_>>(), vec![(CHUNK - 10) as u64, tail_at as u64]);
        assert_eq!(patch(&path, &reloc()).expect("patch"), 2);
        let after = std::fs::read(&path).expect("read");
        assert_eq!(after.len(), bytes.len());
        assert_eq!(&after[CHUNK - 10..CHUNK + 26], C.as_bytes());
        assert!(offsets(&path, &reloc()).expect("rescan").is_empty());
    }

    /// More files than threads, the buffer used again after a longer file: each file's own bytes
    /// are what is searched, and the order is the paths' (#4970).
    #[test]
    fn many_files_are_scanned_in_path_order_with_no_bytes_left_from_another() {
        let dir = Scratch::new("relocate-many");
        let mut expected = Vec::new();
        for i in 0..200 {
            let name = format!("{i:03}");
            if i % 3 == 0 {
                expected.push(write(dir.path(), &name, format!("{}{T}", "x".repeat(i * 40)).as_bytes()));
            } else {
                write(dir.path(), &name, b"short");
            }
        }
        assert_eq!(scan(dir.path(), &reloc()).expect("scan"), (expected, Vec::new()));
    }

    #[test]
    fn the_walk_rewrites_files_and_links_and_skips_diagnostics() {
        let s = Scratch::new("clone-relocate-walk");
        let root = s.path();
        let store = write(root, "var/db/lsd/com.apple.LaunchServices-v2.csstore", format!("\0\0/Devices/{T}/data/Containers\0").as_bytes());
        let plain = write(root, "Library/Preferences/com.apple.other.plist", b"no udid here");
        let diag = write(root, "var/db/diagnostics/Persist/1.tracev3", T.as_bytes());
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("Library")).expect("mkdir");
            sim_core::hostfs::symlink(Path::new(&format!("/Logs/CoreSimulator/{T}")), &root.join("Library/Logs")).expect("link");
            sim_core::hostfs::symlink(Path::new("unrelated"), &root.join("Library/Other")).expect("link");
        }
        let plain_before = std::fs::metadata(&plain).expect("stat").modified().expect("mtime");
        let mut checkpoints = Vec::new();
        let report = relocate(
            root,
            &reloc(),
            &mut Hooks(
                |db: &Path| {
                    checkpoints.push(db.to_path_buf());
                    Ok(())
                },
                |_: &Path| Ok(false),
            ),
        )
        .expect("relocate");
        assert_eq!(report.files, 1);
        assert!(checkpoints.is_empty(), "no WAL, no checkpoint");
        assert_eq!(std::fs::read(&store).expect("read"), format!("\0\0/Devices/{C}/data/Containers\0").into_bytes());
        assert_eq!(std::fs::read(&diag).expect("read"), T.as_bytes(), "diagnostics are left alone");
        assert_eq!(std::fs::metadata(&plain).expect("stat").modified().expect("mtime"), plain_before, "untouched");
        #[cfg(unix)]
        {
            assert_eq!(report.links, 1);
            assert_eq!(std::fs::read_link(root.join("Library/Logs")).expect("link"), PathBuf::from(format!("/Logs/CoreSimulator/{C}")));
            assert_eq!(std::fs::read_link(root.join("Library/Other")).expect("link"), PathBuf::from("unrelated"));
        }
    }

    #[test]
    fn a_wal_is_checkpointed_before_its_database_is_rewritten() {
        let s = Scratch::new("clone-relocate-wal");
        let root = s.path();
        let db = write(root, "Library/FrontBoard/applicationState.db", b"SQLite format 3\0 no udid yet");
        let wal = write(root, "Library/FrontBoard/applicationState.db-wal", format!("frame {T}").as_bytes());
        // A WAL with no database beside it is only rewritten.
        let orphan = write(root, "Library/orphan.db-wal", format!("frame {T}").as_bytes());
        let mut order = Vec::new();
        let report = relocate(
            root,
            &reloc(),
            &mut Hooks(
                |at: &Path| {
                    // The checkpoint folds the log into the database: the database now holds the UDID,
                    // and the log is empty. Nothing was rewritten yet.
                    assert_eq!(
                        std::fs::read(&wal).expect("wal"),
                        format!("frame {T}").into_bytes(),
                        "the WAL is untouched when its checkpoint runs"
                    );
                    std::fs::write(at, format!("SQLite format 3\0 {T}")).expect("fold");
                    std::fs::write(&wal, b"").expect("truncate");
                    order.push(at.to_path_buf());
                    Ok(())
                },
                |_: &Path| Ok(false),
            ),
        )
        .expect("relocate");
        assert_eq!(order, vec![db.clone()]);
        assert_eq!(report.checkpointed, 1);
        assert_eq!(std::fs::read(&db).expect("db"), format!("SQLite format 3\0 {C}").into_bytes(), "the folded rows are rewritten");
        assert_eq!(std::fs::read(&orphan).expect("orphan"), format!("frame {C}").into_bytes());
        assert_eq!(report.files, 2, "the database and the orphan log; the truncated log has nothing left");
    }

    #[test]
    fn a_log_the_checkpoint_deleted_is_not_an_error() {
        let s = Scratch::new("clone-relocate-wal-gone");
        let root = s.path();
        let db = write(root, "a.db", b"db");
        let wal = write(root, "a.db-wal", format!("frame {T}").as_bytes());
        let report = relocate(
            root,
            &reloc(),
            &mut Hooks(
                |at: &Path| {
                    std::fs::write(at, format!("db {T}")).expect("fold");
                    std::fs::remove_file(&wal).expect("last close deletes the log");
                    Ok(())
                },
                |_: &Path| Ok(false),
            ),
        )
        .expect("relocate");
        assert_eq!((report.checkpointed, report.files), (1, 1));
        assert_eq!(std::fs::read(&db).expect("db"), format!("db {C}").into_bytes());
    }

    #[test]
    fn a_failed_checkpoint_still_rewrites_the_log() {
        let s = Scratch::new("clone-relocate-wal-fail");
        let root = s.path();
        write(root, "a.db", b"db");
        let wal = write(root, "a.db-wal", format!("frame {T}").as_bytes());
        let report =
            relocate(root, &reloc(), &mut Hooks(|_: &Path| Err("database is locked".into()), |_: &Path| Ok(false))).expect("relocate");
        assert_eq!(report.checkpointed, 0);
        assert_eq!(report.checkpoint_failed.len(), 1);
        assert!(report.checkpoint_failed[0].ends_with("a.db: database is locked"));
        assert_eq!(std::fs::read(&wal).expect("wal"), format!("frame {C}").into_bytes());
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let s = Scratch::new("clone-relocate-missing");
        let err = relocate(&s.join("nope"), &reloc(), &mut none()).expect_err("no root");
        assert!(err.contains("nope"), "{err}");
    }

    #[test]
    fn a_failed_relocation_discards_the_clone() {
        let mut discarded = None;
        let err = relocate_or_discard(
            "clone",
            |_| Err::<(), _>("rewriting x: denied".to_string()),
            |d| {
                discarded = Some(d);
                Ok(())
            },
        )
        .expect_err("failed");
        assert_eq!(err, "rewriting x: denied; the clone was deleted");
        assert_eq!(discarded, Some("clone"));

        let err = relocate_or_discard("clone", |_| Err::<(), _>("boom".to_string()), |_| Err("busy".into())).expect_err("failed");
        assert_eq!(err, "boom; deleting the clone failed too: busy");

        let (made, report) = relocate_or_discard("clone", |_| Ok(3), |_| panic!("kept")).expect("relocated");
        assert_eq!((made, report), ("clone", 3));
    }

    #[test]
    fn rewritten_databases_are_verified_and_a_failed_check_stops_it() {
        let s = Scratch::new("clone-relocate-verify");
        let root = s.path();
        let db = write(root, "Library/a.db", format!("SQLite format 3\0 {T}").as_bytes());
        // A database whose only copy of the UDID was in its log: the log is rewritten (its
        // checkpoint failed), so the database it replays into is checked.
        let logged = write(root, "Library/b.db", b"SQLite format 3\0 clean");
        write(root, "Library/b.db-wal", format!("frame {T}").as_bytes());
        write(root, "Library/plain.plist", T.as_bytes());
        write(root, "Library/clean.db", b"SQLite format 3\0 no udid");
        let mut checked = Vec::new();
        let report = relocate(
            root,
            &reloc(),
            &mut Hooks(
                |_: &Path| Err("locked".into()),
                |at: &Path| {
                    checked.push(at.to_path_buf());
                    Ok(at == db)
                },
            ),
        )
        .expect("relocate");
        assert_eq!(checked, vec![db.clone(), logged.clone()], "rewritten SQLite files only, each once");
        assert_eq!((report.verified, report.reindexed.clone()), (2, vec![db.clone()]));

        let s = Scratch::new("clone-relocate-verify-fail");
        let bad = write(s.path(), "x.db", format!("SQLite format 3\0 {T}").as_bytes());
        let err = relocate(s.path(), &reloc(), &mut Hooks(|_: &Path| Ok(()), |_: &Path| Err("row 2 missing from index i".into())))
            .expect_err("still corrupt");
        assert_eq!(err, format!("checking {}: row 2 missing from index i", bad.display()));
    }

    #[cfg(unix)]
    #[test]
    fn read_only_files_and_link_directories_are_rewritten_and_keep_their_modes() {
        use sim_core::hostfs::PermissionsExt;
        let s = Scratch::new("clone-relocate-readonly");
        let root = s.path();
        let file = write(root, "Library/Spotlight/0.indexDirectory", format!("/Devices/{T}/data").as_bytes());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).expect("chmod");
        let dir = root.join("Library/Locked");
        std::fs::create_dir_all(&dir).expect("mkdir");
        sim_core::hostfs::symlink(Path::new(&format!("/Devices/{T}/data/x")), &dir.join("link")).expect("link");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let report = relocate(root, &reloc(), &mut none());
        // Put the directory back first, so the scratch directory can be removed whatever happened.
        let dir_mode = std::fs::metadata(&dir).expect("stat").permissions().mode() & 0o777;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let report = report.expect("relocate");
        assert_eq!((report.files, report.links), (1, 1));
        assert_eq!(std::fs::read(&file).expect("read"), format!("/Devices/{C}/data").into_bytes());
        assert_eq!(std::fs::metadata(&file).expect("stat").permissions().mode() & 0o777, 0o400, "the file's mode is put back");
        assert_eq!(dir_mode, 0o555, "the directory's mode is put back");
        assert_eq!(std::fs::read_link(dir.join("link")).expect("link"), PathBuf::from(format!("/Devices/{C}/data/x")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_target_that_is_not_utf8_is_rewritten_as_bytes() {
        let r = reloc();
        let mut target = b"/Devices/".to_vec();
        target.extend_from_slice(T.as_bytes());
        target.extend_from_slice(b"/name\xe9");
        let mut want = b"/Devices/".to_vec();
        want.extend_from_slice(C.as_bytes());
        want.extend_from_slice(b"/name\xe9");
        let path = PathBuf::from(sim_core::hostfs::os_from_bytes(target));
        let got = r.retarget(&path).expect("retargeted");
        assert_eq!(sim_core::hostfs::os_bytes(got.as_os_str()).into_owned(), want, "every other byte kept exactly");
        let s = Scratch::new("clone-relocate-bytes-link");
        let link = s.join("link");
        sim_core::hostfs::symlink(&path, &link).expect("link");
        let report = relocate(s.path(), &r, &mut none()).expect("relocate");
        assert_eq!(report.links, 1);
        assert_eq!(sim_core::hostfs::os_bytes(std::fs::read_link(&link).expect("link").as_os_str()).into_owned(), want);
    }

    #[cfg(unix)]
    #[test]
    fn an_error_names_the_step_the_path_and_the_os_error() {
        use sim_core::hostfs::PermissionsExt;
        let s = Scratch::new("clone-relocate-error");
        let file = write(s.path(), "secret.db", T.as_bytes());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let result = relocate(s.path(), &reloc(), &mut none());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        // Root reads a mode-0 file anyway; there is no error to name then.
        if let Err(e) = result {
            assert_eq!(e, format!("reading {}: Permission denied (os error 13)", file.display()));
        }
        let e =
            failed(format_args!("writing {} bytes at offset {} of", 36, 4096), Path::new("/d/x.db"))(std::io::Error::from_raw_os_error(28));
        assert!(e.starts_with("writing 36 bytes at offset 4096 of /d/x.db: "), "{e}");
        assert!(e.ends_with("(os error 28)"), "{e}");
    }
}
