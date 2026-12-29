//! Moving an AVD to another directory, another volume included (#5613): `relocate`'s work.
//!
//! The AVD is copied under a hidden name, compared with the original, renamed into place and only
//! then taken out of the old directory. Every step leaves at least one whole AVD behind, so a
//! process killed anywhere loses nothing, and the same call again finishes the move
//! ([`Env::relocate`] says how it tells what is left to do).
//!
//! What a copy leaves out: lock files, sockets and frame rings, which belong to a
//! running emulator. What it changes: values in the AVD's own `.ini` files that name the old
//! directory. The stock emulator's overlays name their base image by file name alone, so they move
//! as they are.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use sim_core::hostfs::FileExt as _;

use crate::clone::{self, CloneKind};
use crate::{Env, Error, Result, Unlocking, read, running_blocker_with, state_dir, try_lock_settled, valid_avd_name};

/// The note in the copy's `simee/` that says which move made it, until that move has ended.
const NOTE: &str = "move.txt";
/// Room asked for beyond what the copy needs: file system metadata, and a device that still boots.
const MARGIN: u64 = 64 << 20;
/// How much of a file one comparison step reads.
const PIECE: u64 = 1 << 20;

/// What the target's file system can do, tried with a small file that is removed at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Abilities {
    /// The AVD's files can be cloned there: no data copied, no space taken.
    pub clones: bool,
    /// A sparse file stays sparse.
    pub holes: bool,
}

/// What a move would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub name: String,
    /// The AVD's directory now, and after the move.
    pub from: PathBuf,
    pub to: PathBuf,
    pub files: usize,
    /// What the AVD takes on disk now, and what the copy will take.
    pub bytes: u64,
    pub needs: u64,
    pub free: Option<u64>,
    pub abilities: Abilities,
    /// An earlier move of this AVD was interrupted, and this one finishes it.
    pub resumes: bool,
    /// Names the move that was reviewed: the AVD and both directories.
    pub token: String,
}

impl Plan {
    /// Why it can't run now, if it can't.
    pub fn blocker(&self) -> Option<String> {
        let free = self.free.filter(|f| !self.resumes && *f < self.needs)?;
        let whole = if self.abilities.holes { "" } else { " (its file system keeps no holes, so the disks take their full size)" };
        Some(format!("{} has {free} bytes free and the copy needs {}{whole}", self.to.parent().unwrap_or(&self.to).display(), self.needs))
    }
}

/// A finished move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub dir: PathBuf,
    /// How the files were copied; `None` when an earlier call had copied them.
    pub copied: Option<CloneKind>,
}

/// One file of an AVD as a move remembers it: its length and modification time.
type Seen = BTreeMap<PathBuf, (u64, i128)>;

/// Called with each step's name before it starts; `false` stops there as a kill would, with
/// nothing cleaned up. Tests stop at each in turn.
type Step<'a> = &'a dyn Fn(&str) -> bool;

fn io_at(p: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |e| Error::Io(p.to_path_buf(), e)
}

fn refuse<T>(why: String) -> Result<T> {
    Err(Error::Config(why))
}

/// Whether `rel` (inside the AVD) belongs to a running emulator and not to the device.
fn left_out(rel: &Path, kind: std::fs::FileType) -> bool {
    let name = rel.file_name().unwrap_or_default().to_string_lossy();
    let ring = name.starts_with("frames-") && (name.ends_with(".ring") || name.ends_with(".shm"));
    name.ends_with(".lock") || ring || !(kind.is_file() || kind.is_dir() || kind.is_symlink())
}

/// Every entry of `dir` a move takes, parents before what they hold.
fn entries(dir: &Path) -> Result<Vec<(PathBuf, std::fs::Metadata)>> {
    let mut out = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let at = dir.join(&rel);
        for e in std::fs::read_dir(&at).map_err(io_at(&at))? {
            let e = e.map_err(io_at(&at))?;
            let rel = rel.join(e.file_name());
            let meta = std::fs::symlink_metadata(e.path()).map_err(io_at(&e.path()))?;
            if left_out(&rel, meta.file_type()) || rel == Path::new(crate::STATE_DIR).join(NOTE) {
                continue;
            }
            if rel.to_string_lossy().contains('\n') {
                return refuse(format!("{} has a line break in its name", e.path().display()));
            }
            if meta.is_dir() {
                todo.push(rel.clone());
            }
            out.push((rel, meta));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn mtime(meta: &std::fs::Metadata) -> i128 {
    let at = meta.modified().unwrap_or(UNIX_EPOCH);
    at.duration_since(UNIX_EPOCH).map_or_else(|e| -(e.duration().as_nanos() as i128), |d| d.as_nanos() as i128)
}

fn seen(dir: &Path) -> Result<Seen> {
    Ok(entries(dir)?.into_iter().filter(|(_, m)| m.is_file()).map(|(rel, m)| (rel, (m.len(), mtime(&m)))).collect())
}

/// The note of a move under way, as lines: what moved, how far it got, and both sides' files.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Note {
    name: String,
    /// The AVD's own directory, and the path its home knew it by (a link to it, or the same).
    from: PathBuf,
    known_as: PathBuf,
    /// The old directory is being taken away: from here on the copy is the device.
    leaving: bool,
    source: Seen,
    copy: Seen,
}

impl Note {
    fn text(&self) -> String {
        let mut s = format!(
            "simee move 1\nname={}\nfrom={}\nknown_as={}\nleaving={}\n",
            self.name,
            self.from.display(),
            self.known_as.display(),
            self.leaving
        );
        for (side, files) in [("source", &self.source), ("copy", &self.copy)] {
            for (rel, (len, at)) in files {
                s.push_str(&format!("{side} {len} {at} {}\n", rel.display()));
            }
        }
        s
    }

    fn parse(text: &str) -> Option<Note> {
        let mut lines = text.lines();
        (lines.next()? == "simee move 1").then_some(())?;
        let mut value = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix('=').map(str::to_owned);
        let (name, from, known_as, leaving) = (value("name")?, value("from")?, value("known_as")?, value("leaving")? == "true");
        let (mut source, mut copy) = (Seen::new(), Seen::new());
        for line in lines {
            let mut parts = line.splitn(4, ' ');
            let side = match parts.next()? {
                "source" => &mut source,
                "copy" => &mut copy,
                _ => return None,
            };
            let (len, at) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            side.insert(parts.next()?.into(), (len, at));
        }
        Some(Note { name, from: from.into(), known_as: known_as.into(), leaving, source, copy })
    }

    fn at(dir: &Path) -> PathBuf {
        state_dir(dir).join(NOTE)
    }

    fn load(dir: &Path) -> Result<Option<Note>> {
        let at = Note::at(dir);
        if !at.exists() {
            return Ok(None);
        }
        match Note::parse(&read(&at)?) {
            Some(n) => Ok(Some(n)),
            None => refuse(format!("{} isn't a move's note; not touching {}", at.display(), dir.display())),
        }
    }

    fn save(&self, dir: &Path) -> Result<()> {
        replace(&Note::at(dir), &self.text())
    }
}

/// Writes `text` to `at` whole or not at all.
fn replace(at: &Path, text: &str) -> Result<()> {
    let mut tmp = at.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let done = std::fs::write(&tmp, text).and_then(|()| sync_file(&tmp)).and_then(|()| std::fs::rename(&tmp, at));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Io(at.to_path_buf(), e));
    }
    if let Some(dir) = at.parent() {
        sync_dir(dir);
    }
    Ok(())
}

/// Puts what was written to `at` on the disk.
#[cfg(not(windows))]
fn sync_file(at: &Path) -> io::Result<()> {
    File::open(at)?.sync_all()
}

/// Puts what was written to `at` on the disk. Windows does that only through a handle that may write, which a
/// read-only file gives nobody: it is writable for the moment.
#[cfg(windows)]
fn sync_file(at: &Path) -> io::Result<()> {
    let kept = std::fs::metadata(at)?.permissions();
    if kept.readonly() {
        let mut open = kept.clone();
        #[allow(clippy::permissions_set_readonly_false)] // Windows' attribute; it gives no other user access
        open.set_readonly(false);
        std::fs::set_permissions(at, open)?;
    }
    let done = File::options().write(true).open(at).and_then(|f| f.sync_all());
    if kept.readonly() {
        std::fs::set_permissions(at, kept)?;
    }
    done
}

/// Best effort: not every file system syncs a directory.
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// What the file system of `path`, or of its nearest directory that exists, has free.
pub fn free_bytes(path: &Path) -> Option<u64> {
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

/// Tries a clone and a hole in the nearest directory of `home` that exists. `like` is a file of
/// the AVD: a clone works only within one volume.
pub fn abilities(home: &Path, like: &Path) -> Abilities {
    let Some(dir) = home.ancestors().find(|p| p.is_dir()) else { return Abilities::default() };
    static N: AtomicU64 = AtomicU64::new(0);
    let probe = dir.join(format!(".simee-probe-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let clones = clone::clone_file(like, &probe).is_ok_and(|k| k == CloneKind::Reflink);
    let _ = std::fs::remove_file(&probe);
    let holes = File::options().write(true).create_new(true).open(&probe).and_then(|f| {
        f.set_len(8 << 20)?;
        f.sync_all()?;
        Ok(sim_core::hostfs::allocated_bytes(&f.metadata()?) < 4 << 20)
    });
    let _ = std::fs::remove_file(&probe);
    Abilities { clones, holes: holes.unwrap_or(false) }
}

/// Fails unless both files hold the same bytes; several threads read them a piece at a time.
pub fn same_bytes(a: &Path, b: &Path) -> Result<()> {
    let (fa, fb) = (File::open(a).map_err(io_at(a))?, File::open(b).map_err(io_at(b))?);
    let len = fa.metadata().map_err(io_at(a))?.len();
    let mut same = len == fb.metadata().map_err(io_at(b))?.len();
    if same {
        let (next, differs) = (AtomicU64::new(0), AtomicBool::new(false));
        let work = || -> io::Result<()> {
            let (mut x, mut y) = (vec![0; PIECE as usize], vec![0; PIECE as usize]);
            loop {
                let at = next.fetch_add(PIECE, Ordering::Relaxed);
                if at >= len || differs.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let n = PIECE.min(len - at) as usize;
                fa.read_exact_at(&mut x[..n], at)?;
                fb.read_exact_at(&mut y[..n], at)?;
                if x[..n] != y[..n] {
                    differs.store(true, Ordering::Relaxed);
                }
            }
        };
        let threads = if len > 16 * PIECE { 4 } else { 1 };
        let results: Vec<io::Result<()>> = std::thread::scope(|s| {
            let running: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
            running.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(io::Error::other("a comparison thread panicked")))).collect()
        });
        results.into_iter().collect::<io::Result<()>>().map_err(io_at(b))?;
        same = !differs.load(Ordering::Relaxed);
    }
    if same { Ok(()) } else { refuse(format!("{} isn't the same as {} after the copy", b.display(), a.display())) }
}

/// `text`, an `.ini` file's, with each value that is `old` or a path below it moved to `new`.
fn ini_moved(text: &str, old: &[&Path], new: &Path) -> String {
    let moved = |v: &str| {
        let v = v.trim();
        old.iter().find_map(|o| {
            let rest = Path::new(v).strip_prefix(o).ok()?;
            Some(if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) }.display().to_string())
        })
    };
    text.split_inclusive('\n')
        .map(|line| {
            let body = line.trim_end_matches(['\r', '\n']);
            match body.split_once('=').and_then(|(k, v)| Some((k, v, moved(v)?))) {
                Some((k, v, m)) => {
                    let space = &v[..v.len() - v.trim_start().len()];
                    format!("{k}={space}{m}{}", &line[body.len()..])
                }
                None => line.to_owned(),
            }
        })
        .collect()
}

/// Copies the AVD at `from` to the new directory `to`, checks it, and points its `.ini` files and
/// links at `home`, where it will be. Returns how its largest file was copied.
fn copy(from: &Path, known_as: &Path, to: &Path, home: &Path, step: Step, stopped: &AtomicBool) -> Result<Option<CloneKind>> {
    let go = |name: &str| {
        let go = step(name);
        stopped.fetch_or(!go, Ordering::Relaxed);
        if go { Ok(()) } else { refuse(format!("stopped at {name}")) }
    };
    std::fs::create_dir_all(to.parent().unwrap_or(to)).map_err(io_at(to))?;
    std::fs::create_dir(to).map_err(io_at(to))?;
    let all = entries(from)?;
    let mut largest = (0, None);
    for (rel, meta) in &all {
        let (src, dst) = (from.join(rel), to.join(rel));
        if meta.is_dir() {
            std::fs::create_dir(&dst).map_err(io_at(&dst))?;
        } else if meta.is_symlink() {
            let target = std::fs::read_link(&src).map_err(io_at(&src))?;
            let inside = [from, known_as].iter().find_map(|o| target.strip_prefix(o).ok()).map(|r| home.join(r));
            sim_core::hostfs::symlink(&inside.unwrap_or(target), &dst).map_err(io_at(&dst))?;
        } else {
            go("copy a file")?;
            let kind = clone::clone_file(&src, &dst)?;
            if kind != CloneKind::Reflink {
                same_bytes(&src, &dst)?;
            }
            if meta.len() >= largest.0 {
                largest = (meta.len(), Some(kind));
            }
        }
    }
    go("point the files at the new directory")?;
    for (rel, meta) in all.iter().filter(|(_, m)| m.is_file()) {
        let dst = to.join(rel);
        if rel.extension().is_some_and(|x| x == "ini") {
            // An `.ini` that isn't text names nothing of ours.
            if let Ok(text) = std::fs::read_to_string(&dst) {
                let new = ini_moved(&text, &[from, known_as], home);
                if new != text {
                    std::fs::write(&dst, new).map_err(io_at(&dst))?;
                }
            }
        }
        // Writing needs a handle Windows lets set times; a read-only file keeps the time of the copy.
        if let (Ok(f), Ok(at)) = (File::options().write(true).open(&dst), meta.modified()) {
            let _ = f.set_modified(at);
        }
        sync_file(&dst).map_err(io_at(&dst))?;
    }
    // Last, and the deepest first: a directory without write permission would take no file.
    for (rel, meta) in all.iter().rev().filter(|(_, m)| m.is_dir()) {
        let dst = to.join(rel);
        std::fs::set_permissions(&dst, meta.permissions()).map_err(io_at(&dst))?;
        sync_dir(&dst);
    }
    let top = std::fs::metadata(from).map_err(io_at(from))?.permissions();
    std::fs::set_permissions(to, top).map_err(io_at(to))?;
    Ok(largest.1)
}

/// The hidden neighbor of `<dir>/<name>.avd` with `suffix`.
fn beside(dir: &Path, name: &str, suffix: &str) -> PathBuf {
    dir.with_file_name(format!(".{name}.avd.{suffix}"))
}

fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::Io(dir.to_path_buf(), e)),
        _ => Ok(()),
    }
}

/// What a move found: the directories, and the note of an interrupted one.
struct Found {
    /// The AVD's own directory and the path its home knows it by.
    from: PathBuf,
    known_as: PathBuf,
    to: PathBuf,
    home: PathBuf,
    note: Option<Note>,
}

impl Env {
    fn find_move(&self, name: &str, home: &Path) -> Result<Found> {
        if !valid_avd_name(name) {
            return refuse(format!("invalid AVD name '{name}' (letters, digits, . _ -)"));
        }
        if !home.is_absolute() {
            return refuse(format!("{} isn't an absolute path", home.display()));
        }
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        if real(home) == real(&self.avd_home) {
            return refuse(format!("{name} is in {} already", home.display()));
        }
        let to = home.join(format!("{name}.avd"));
        let note = Note::load(&to)?.filter(|n| n.name == name);
        let (from, known_as) = match (&note, self.content_dir(name)) {
            (Some(n), here) => {
                if here.as_ref().is_ok_and(|h| h.is_dir() && real(h) != n.from) {
                    return refuse(format!(
                        "{} is the copy of another device ({}), whose move didn't finish",
                        to.display(),
                        n.from.display()
                    ));
                }
                (n.from.clone(), n.known_as.clone())
            }
            (None, Ok(d)) => (real(&d), d),
            (None, Err(e)) => return Err(e),
        };
        if real(home).starts_with(&from) {
            return refuse(format!("{} is inside {name} itself", home.display()));
        }
        if note.is_none() {
            if !from.join("config.ini").is_file() {
                return refuse(format!("{} has no config.ini; not moving a directory that isn't an AVD", from.display()));
            }
            // A pointer left over a copy that was set aside names a directory that isn't there.
            let pointer = home.join(format!("{name}.ini"));
            let taken = to.symlink_metadata().is_ok() || (pointer.exists() && self.with_home(home).content_dir(name)? != to);
            if taken {
                return refuse(format!("{} has a device named {name} already", home.display()));
            }
        }
        Ok(Found { from, known_as, to, home: home.to_path_buf(), note })
    }

    fn with_home(&self, home: &Path) -> Env {
        Env { avd_home: home.to_path_buf(), ..self.clone() }
    }

    /// What moving AVD `name` to the AVD home `home` would do. Changes nothing (it tries the
    /// file system with a small file that it removes).
    pub fn plan_relocate(&self, name: &str, home: &Path) -> Result<Plan> {
        let f = self.find_move(name, home)?;
        let size = |dir: &Path| -> Result<(usize, u64, u64)> {
            let files: Vec<_> = entries(dir)?.into_iter().filter(|(_, m)| m.is_file()).map(|(_, m)| m).collect();
            Ok((files.len(), files.iter().map(sim_core::hostfs::allocated_bytes).sum(), files.iter().map(|m| m.len()).sum()))
        };
        let there = if f.from.is_dir() { &f.from } else { &f.to };
        let (files, bytes, whole) = size(there)?;
        let abilities = abilities(home, &there.join("config.ini"));
        let copied = match (abilities.clones, abilities.holes) {
            (true, _) => 0,
            (_, true) => bytes,
            _ => whole,
        };
        Ok(Plan {
            name: name.to_owned(),
            token: token(name, &f.from, &f.to),
            files,
            bytes,
            needs: if f.note.is_some() { 0 } else { copied + MARGIN },
            free: free_bytes(home),
            abilities,
            resumes: f.note.is_some(),
            from: f.from,
            to: f.to,
        })
    }

    /// Moves AVD `name` to the AVD home `home`. Refused while any emulator runs it, when `home`
    /// has a device of that name, or without the space for a copy.
    ///
    /// Called again after a kill, it carries on: a copy that was never finished is made again;
    /// a finished one (it holds a note of both sides' files) takes the original's place. If the
    /// device was used in the old directory in between, the untouched copy is dropped and made
    /// again; if both were used, it refuses, since one of them would be lost.
    pub fn relocate(&self, name: &str, home: &Path, running: Option<&Path>, args: &dyn Fn(i32) -> Option<String>) -> Result<Moved> {
        self.relocate_with(name, home, running, args, &|_| true)
    }

    fn relocate_with(
        &self,
        name: &str,
        home: &Path,
        running: Option<&Path>,
        args: &dyn Fn(i32) -> Option<String>,
        step: Step,
    ) -> Result<Moved> {
        let f = self.find_move(name, home)?;
        for dir in [&f.from, &f.to] {
            if let Some(busy) = running_blocker_with(name, dir, running, args).filter(|_| dir.is_dir()) {
                return refuse(format!("{name} {busy}; stop it before moving it"));
            }
        }
        // Held until the original is out of sight, so simee's emulator can't start it meanwhile. The stock emulator
        // doesn't look at it: what it would change is seen below, before the original goes.
        let mut held = None;
        if state_dir(&f.from).is_dir() {
            let at = state_dir(&f.from).join("instance.lock");
            let lock = File::create(&at).map(Unlocking).map_err(io_at(&at))?;
            if !try_lock_settled(&lock) {
                return refuse(format!("{name} is running; stop it before moving it"));
            }
            held = Some(lock);
        }
        let go = |name: &str| if step(name) { Ok(()) } else { refuse(format!("stopped at {name}")) };
        let pointer = home.join(format!("{name}.ini"));
        let mut copied = None;
        let mut note = f.note.clone();
        if let Some(n) = &note
            && f.from.is_dir()
            && seen(&f.from)? != n.source
        {
            if n.leaving || seen(&f.to)? != n.copy {
                return refuse(format!(
                    "{name} was used both in {} and in {} since its move was interrupted: remove the one you don't want, then move it again",
                    f.from.display(),
                    f.to.display()
                ));
            }
            // The copy is out of date and nobody used it. Out of sight first: a kill while it is
            // being removed must not leave half a device under the name.
            go("drop an old copy")?;
            let _ = std::fs::remove_file(&pointer);
            let partial = beside(&f.to, name, "moving");
            remove_dir(&partial)?;
            std::fs::rename(&f.to, &partial).map_err(io_at(&f.to))?;
            note = None;
        }
        let mut note = match note {
            Some(n) => n,
            None => {
                let (n, kind) = self.copy_into_place(name, &f, step)?;
                copied = kind;
                n
            }
        };
        go("write the new pointer")?;
        self.write_pointer(name, &f, &pointer)?;
        // From here on the copy is the device: a later call never replaces it.
        if !note.leaving {
            go("mark the old one as leaving")?;
            note.leaving = true;
            note.save(&f.to)?;
        }
        let gone = beside(&f.from, name, "moved");
        if f.from.is_dir() {
            go("set the old directory aside")?;
            remove_dir(&gone)?;
            // Windows doesn't rename a directory that holds an open file, the lock's included. Nor does it for an
            // emulator that starts right now: that one's lock file is open, and this fails.
            #[cfg(windows)]
            drop(held.take());
            std::fs::rename(&f.from, &gone).map_err(io_at(&f.from))?;
        }
        go("remove the old pointer")?;
        if f.known_as != f.from && f.known_as.is_symlink() {
            std::fs::remove_file(&f.known_as).map_err(io_at(&f.known_as))?;
        }
        let old = self.avd_home.join(format!("{name}.ini"));
        if old.exists() {
            std::fs::remove_file(&old).map_err(io_at(&old))?;
        }
        sync_dir(&self.avd_home);
        go("remove the old directory")?;
        // NFS keeps a removed file that is still open, under another name, and with it the directory.
        drop(held.take());
        remove_dir(&gone)?;
        go("remove the note")?;
        let at = Note::at(&f.to);
        std::fs::remove_file(&at).map_err(io_at(&at))?;
        Ok(Moved { dir: f.to, copied })
    }

    /// The copy, checked and under its own name, with the note of the move in it.
    fn copy_into_place(&self, name: &str, f: &Found, step: Step) -> Result<(Note, Option<CloneKind>)> {
        let partial = beside(&f.to, name, "moving");
        remove_dir(&partial)?;
        let blocked = self.plan_relocate_space(f)?;
        if let Some(why) = blocked {
            return refuse(why);
        }
        let stopped = AtomicBool::new(false);
        let made = (|| {
            let source = seen(&f.from)?;
            let kind = copy(&f.from, &f.known_as, &partial, &f.to, step, &stopped)?;
            if seen(&f.from)? != source {
                return refuse(format!("{name} changed while it was copied: something is using it"));
            }
            let note = Note {
                name: name.to_owned(),
                from: f.from.clone(),
                known_as: f.known_as.clone(),
                leaving: false,
                source,
                copy: seen(&partial)?,
            };
            crate::private::private_dir(&state_dir(&partial)).map_err(io_at(&partial))?;
            note.save(&partial)?;
            if !step("put the copy in place") {
                stopped.store(true, Ordering::Relaxed);
                return refuse("stopped".into());
            }
            // rename(2) replaces an empty directory: look again right before it.
            if f.to.symlink_metadata().is_ok() {
                return refuse(format!("{} has a device named {name} already", f.home.display()));
            }
            std::fs::rename(&partial, &f.to).map_err(io_at(&f.to))?;
            sync_dir(&f.home);
            Ok((note, kind))
        })();
        if made.is_err() && !stopped.load(Ordering::Relaxed) {
            let _ = remove_dir(&partial);
        }
        made
    }

    /// Why the copy doesn't fit, if it doesn't.
    fn plan_relocate_space(&self, f: &Found) -> Result<Option<String>> {
        let name = f.to.file_stem().unwrap_or_default().to_string_lossy();
        Ok(self.plan_relocate(&name, &f.home)?.blocker())
    }

    /// The new home's pointer: the old one's lines with the new path.
    fn write_pointer(&self, name: &str, f: &Found, pointer: &Path) -> Result<()> {
        if pointer.exists() && self.with_home(&f.home).content_dir(name)? == f.to {
            return Ok(());
        }
        let old = read(&self.avd_home.join(format!("{name}.ini"))).unwrap_or_else(|_| "avd.ini.encoding=UTF-8\n".into());
        let mut body: String = old
            .lines()
            .filter(|l| !matches!(l.split_once('=').map(|(k, _)| k.trim()), Some("path" | "path.rel")))
            .map(|l| format!("{l}\n"))
            .collect();
        body.push_str(&format!("path={}\n", f.to.display()));
        // Relative to the directory that holds an `avd` directory, as the stock tools read it.
        if f.home.file_name().is_some_and(|n| n == "avd") {
            body.push_str(&format!("path.rel=avd/{name}.avd\n"));
        }
        replace(pointer, &body)
    }
}

/// A name for the move of `name` from `from` to `to`: FNV-1a, enough to tell plans apart.
pub fn token(name: &str, from: &Path, to: &Path) -> String {
    let text = format!("{name}\n{}\n{}", from.display(), to.display());
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

#[cfg(test)]
#[path = "relocate_tests.rs"]
mod tests;
