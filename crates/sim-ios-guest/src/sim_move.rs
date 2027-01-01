//! A simulator moved to another device set, another volume included (#5613): what is pure about it.
//!
//! CoreSimulator reads a set's directory once, when it first opens the set, so a device folder
//! copied into a set it already knows stays unseen until its service restarts. Its own clone into
//! another set works at any time, and gives the copy a UDID of its own. A move is therefore that
//! clone, made to refer to itself, and then the original's deletion.
//!
//! - [`Repath`] points a copy's data at where it is now. The UDID is rewritten first
//!   ([`crate::clone_relocate`], same length); the set's directory has another length, so property
//!   lists and text are written anew and links made again. A copy that still names the old place has
//!   its apps read and write there.
//! - [`run`] orders the steps, so that a kill at any point leaves a whole device and the same call
//!   again finishes the move.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::clone_relocate::{SKIP_DIRS, failed, writable};
use sim_core::plist::binary::{self, Plist};

/// The old device directory and the new one, in each spelling a data directory stores: as a path,
/// percent-encoded (file URLs), and either with JSON's escaped slashes.
#[derive(Debug)]
pub struct Repath {
    pairs: Vec<(String, String)>,
    finder: regex::bytes::Regex,
}

/// What [`Repath::apply`] changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub files: usize,
    pub links: usize,
    /// Files removed because the device makes them again on its next boot.
    pub dropped: usize,
    /// Files that still name the old place, relative to the data directory: databases and indexes,
    /// whose layout depends on the length of what they hold.
    pub left: Vec<String>,
}

const CHUNK: usize = 1 << 20;

fn percent_encoded(path: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b);
    path.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Repath {
    /// From the device directory `old` to `new`, both absolute.
    pub fn new(old: &str, new: &str) -> Result<Repath, String> {
        if !old.starts_with('/') || !new.starts_with('/') || old == new {
            return Err(format!("can't point {old} at {new}: two different absolute paths are needed"));
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        // macOS names /tmp, /var and /etc with and without the /private they are links into.
        for old in [Some(old), old.strip_prefix("/private").filter(|o| o.starts_with('/'))].into_iter().flatten() {
            for spell in [str::to_owned, percent_encoded] {
                for escaped in [false, true] {
                    let as_stored = |p: &str| if escaped { spell(p).replace('/', "\\/") } else { spell(p) };
                    let pair = (as_stored(old), as_stored(new));
                    if !pairs.iter().any(|(o, _)| *o == pair.0) {
                        pairs.push(pair);
                    }
                }
            }
        }
        // At one place in a text the first alternative that fits wins: the longer first.
        pairs.sort_by_key(|(o, _)| std::cmp::Reverse(o.len()));
        let any: Vec<String> = pairs.iter().map(|(o, _)| regex::escape(o)).collect();
        let finder = regex::bytes::Regex::new(&any.join("|")).map_err(|e| e.to_string())?;
        Ok(Repath { pairs, finder })
    }

    /// `text` with every old path replaced; `None` when it has none.
    pub fn text(&self, text: &str) -> Option<String> {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for m in self.finder.find_iter(text.as_bytes()) {
            // The patterns are whole strings, so a match starts and ends on character boundaries.
            let new = self.pairs.iter().find(|(o, _)| o.as_bytes() == m.as_bytes()).map(|(_, n)| n)?;
            out.push_str(&text[at..m.start()]);
            out.push_str(new);
            at = m.end();
        }
        (at > 0).then(|| out + &text[at..])
    }

    /// The property list with every old path in its strings, keys and nested property lists
    /// replaced; how many values changed.
    fn plist(&self, value: &mut Plist) -> usize {
        match value {
            Plist::String(s) => self.text(s).map_or(0, |new| {
                *s = new;
                1
            }),
            Plist::Data(d) => self.binary(d).map_or(0, |new| {
                *d = new;
                1
            }),
            Plist::Array(a) => a.iter_mut().map(|v| self.plist(v)).sum(),
            Plist::Dict(d) => d
                .iter_mut()
                .map(|(k, v)| {
                    let key = self.text(k).map_or(0, |new| {
                        *k = new;
                        1
                    });
                    key + self.plist(v)
                })
                .sum(),
            _ => 0,
        }
    }

    /// A binary property list's bytes written anew, if it is one that names the old place.
    fn binary(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut value = binary::read(bytes).ok()?;
        (self.plist(&mut value) > 0).then(|| binary::write(&value).ok()).flatten()
    }

    /// A file's contents written anew, or `None` when its format can't be.
    fn contents(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.starts_with(b"bplist00") {
            return self.binary(bytes);
        }
        let text = std::str::from_utf8(bytes).ok().filter(|t| !t.contains('\0'))?;
        self.text(text).map(String::into_bytes)
    }

    fn held_by(&self, path: &Path, buf: &mut Vec<u8>) -> std::io::Result<bool> {
        let mut file = std::fs::File::open(path)?;
        let keep = self.pairs.first().map_or(0, |(o, _)| o.len());
        buf.resize(CHUNK + keep, 0);
        let mut carried = 0;
        loop {
            let read = file.read(&mut buf[carried..])?;
            let filled = carried + read;
            if self.finder.is_match(&buf[..filled]) {
                return Ok(true);
            }
            if read == 0 {
                return Ok(false);
            }
            let from = filled.saturating_sub(keep);
            buf.copy_within(from..filled, 0);
            carried = filled - from;
        }
    }

    /// Points everything under `root` (a copy's data directory, shut down) at the new place.
    /// `rebuilt` says which files (relative to `root`) to remove, for the device to make again.
    pub fn apply(&self, root: &Path, rebuilt: &dyn Fn(&str) -> bool) -> Result<Report, String> {
        let mut report = Report::default();
        let mut buf = Vec::new();
        for (rel, kind) in walk(root)? {
            let path = root.join(&rel);
            if holds_attributes(root, &rel) {
                continue;
            }
            let shown = rel.to_string_lossy();
            match kind {
                Kind::Link(target) => {
                    let Some(new) = target.to_str().and_then(|t| self.text(t)) else { continue };
                    writable(path.parent().unwrap_or(root), || {
                        std::fs::remove_file(&path).map_err(failed("removing the link", &path))?;
                        sim_core::hostfs::symlink(Path::new(&new), &path).map_err(failed("linking at", &path))
                    })?;
                    report.links += 1;
                }
                Kind::File(_) if rebuilt(&shown) => {
                    std::fs::remove_file(&path).map_err(failed("removing", &path))?;
                    report.dropped += 1;
                }
                Kind::File(_) if SKIP_DIRS.iter().any(|d| rel.starts_with(d)) => {}
                Kind::File(_) if self.held_by(&path, &mut buf).map_err(failed("reading", &path))? => {
                    let bytes = std::fs::read(&path).map_err(failed("reading", &path))?;
                    match self.contents(&bytes) {
                        Some(new) => {
                            // In place: the file keeps its mode and extended attributes.
                            writable(&path, || std::fs::write(&path, new).map_err(failed("writing", &path)))?;
                            report.files += 1;
                        }
                        None => report.left.push(shown.into_owned()),
                    }
                }
                Kind::File(_) | Kind::Dir => {}
            }
        }
        Ok(report)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Dir,
    File(u64),
    Link(PathBuf),
}

/// Whether `name`, in a data directory itself, is something the service is still deleting: `Deleting-<UUID>`.
fn being_deleted(name: &str) -> bool {
    name.strip_prefix("Deleting-").is_some_and(crate::clone_relocate::is_udid)
}

/// Everything under `root` in path order, without following links. Left out: sockets and pipes, which
/// only a running device has a use for, and what the service is deleting.
fn walk(root: &Path) -> Result<Vec<(PathBuf, Kind)>, String> {
    let mut out = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        let at = root.join(&dir);
        for entry in std::fs::read_dir(&at).map_err(failed("listing", &at))? {
            let entry = entry.map_err(failed("listing", &at))?;
            let (path, rel) = (entry.path(), dir.join(entry.file_name()));
            if dir.as_os_str().is_empty() && entry.file_name().to_str().is_some_and(being_deleted) {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).map_err(failed("reading", &path))?;
            let kind = if meta.is_symlink() {
                Kind::Link(std::fs::read_link(&path).map_err(failed("reading the link", &path))?)
            } else if meta.is_dir() {
                dirs.push(rel.clone());
                Kind::Dir
            } else if meta.is_file() {
                Kind::File(meta.len())
            } else {
                continue;
            };
            out.push((rel, kind));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The files under `dir` and what they take on disk.
pub fn size(dir: &Path) -> Result<(usize, u64), String> {
    let (mut files, mut bytes) = (0, 0);
    for (rel, kind) in walk(dir)? {
        if matches!(kind, Kind::File(_)) {
            let path = dir.join(rel);
            files += 1;
            bytes += sim_core::hostfs::allocated_bytes(&std::fs::symlink_metadata(&path).map_err(failed("reading", &path))?);
        }
    }
    Ok((files, bytes))
}

/// Whether `rel` is the file macOS keeps `x`'s extended attributes in on a file system without them
/// (exFAT): `._x` beside `x`. On another file system the same attributes are part of `x`.
fn holds_attributes(root: &Path, rel: &Path) -> bool {
    let of = rel.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("._"));
    of.is_some_and(|of| root.join(rel.with_file_name(of)).symlink_metadata().is_ok())
}

/// Fails unless `copy` holds what `original` does: the same directories, links and files, each
/// file's contents compared by `same`.
pub fn same_tree(original: &Path, copy: &Path, same: &(dyn Fn(&Path, &Path) -> Result<(), String> + Sync)) -> Result<(), String> {
    let entries = |dir: &Path| walk(dir).map(|all| all.into_iter().filter(|(rel, _)| !holds_attributes(dir, rel)).collect::<Vec<_>>());
    let (a, b) = (entries(original)?, entries(copy)?);
    if a != b {
        let first = a.iter().find(|e| !b.contains(e)).or_else(|| b.iter().find(|e| !a.contains(e)));
        let rel = first.map(|(rel, _)| rel.display().to_string()).unwrap_or_default();
        return Err(format!("the copy in {} differs from the original at {rel}", copy.display()));
    }
    let files: Vec<&PathBuf> = a.iter().filter(|(_, k)| matches!(k, Kind::File(_))).map(|(rel, _)| rel).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || -> Result<(), String> {
        while let Some(rel) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            same(&original.join(rel), &copy.join(rel))?;
        }
        Ok(())
    };
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..4).map(|_| s.spawn(work)).collect();
        threads.into_iter().try_for_each(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
    })
}

/// The device a move takes, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Original {
    pub udid: String,
    pub name: String,
    /// Its device set's directory.
    pub set: PathBuf,
}

/// The note of a move under way, a file in the target set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub original: Original,
    /// When the original was last used, as the move found it.
    pub used: String,
    /// The finished copy: from here on it is the device, and the original is being taken away.
    pub copy: Option<String>,
}

const NOTE_PREFIX: &str = ".simee-move-";

impl Note {
    fn at(to: &Path, udid: &str) -> PathBuf {
        to.join(format!("{NOTE_PREFIX}{udid}.txt"))
    }

    fn text(&self) -> String {
        let o = &self.original;
        let copy = self.copy.as_deref().unwrap_or_default();
        format!("simee simulator move 1\nudid={}\nname={}\nset={}\nused={}\ncopy={copy}\n", o.udid, o.name, o.set.display(), self.used)
    }

    fn parse(text: &str) -> Option<Note> {
        let mut lines = text.lines();
        (lines.next()? == "simee simulator move 1").then_some(())?;
        let mut value = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix('=').map(str::to_owned);
        let original = Original { udid: value("udid")?, name: value("name")?, set: value("set")?.into() };
        let (used, copy) = (value("used")?, value("copy")?);
        Some(Note { original, used, copy: (!copy.is_empty()).then_some(copy) })
    }

    fn save(&self, to: &Path) -> Result<(), String> {
        let at = Note::at(to, &self.original.udid);
        let tmp = at.with_extension("tmp");
        let write = || {
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, self.text().as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &at)
        };
        write().map_err(failed("writing", &at))
    }

    /// The note of an unfinished move into `to` of the device `query` names (its UDID or name).
    pub fn find(to: &Path, query: &str) -> Result<Option<Note>, String> {
        let Ok(entries) = std::fs::read_dir(to) else { return Ok(None) };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with(NOTE_PREFIX) || entry.path().extension().is_none_or(|x| x != "txt") {
                continue;
            }
            let text = std::fs::read_to_string(entry.path()).map_err(failed("reading", &entry.path()))?;
            let Some(note) = Note::parse(&text) else {
                return Err(format!("{} isn't a move's note; not touching this set", entry.path().display()));
            };
            if note.original.udid.eq_ignore_ascii_case(query) || note.original.name == query {
                found.push(note);
            }
        }
        match found.len() {
            0 | 1 => Ok(found.pop()),
            n => Err(format!("{n} unfinished moves into {} are of a device named {query}: name it by its UDID", to.display())),
        }
    }
}

/// What a move asks of the simulator service.
pub trait Sims {
    /// When the original was last used, or `None` once it is gone. An error while it isn't shut down.
    fn original(&mut self) -> Result<Option<String>, String>;
    /// The target set's devices of that name.
    fn copies(&mut self, name: &str) -> Result<Vec<String>, String>;
    /// Whether the target set has the device.
    fn has_copy(&mut self, udid: &str) -> Result<bool, String>;
    /// Clones the original into the target set under `name`: the copy's UDID.
    fn clone_as(&mut self, name: &str) -> Result<String, String>;
    /// Compares the copy with the original, then makes it refer to itself.
    fn adopt(&mut self, copy: &str) -> Result<(), String>;
    fn rename(&mut self, copy: &str, name: &str) -> Result<(), String>;
    fn delete_copy(&mut self, copy: &str) -> Result<(), String>;
    fn delete_original(&mut self) -> Result<(), String>;
}

/// The name a copy has until it is the device.
pub fn unfinished_name(udid: &str) -> String {
    format!("simee move of {udid}")
}

/// Deletes the copies of `original` that no move finished.
fn drop_unfinished(original: &Original, sims: &mut dyn Sims) -> Result<(), String> {
    sims.copies(&unfinished_name(&original.udid))?.iter().try_for_each(|old| sims.delete_copy(old))
}

/// Moves `original` into the set at `to`, or finishes the move `note` tells of: the device's new
/// UDID. `step` is called with each step's name before it runs; `false` stops there as a kill would,
/// with nothing cleaned up (tests stop at each in turn).
pub fn run(original: &Original, to: &Path, note: Option<Note>, sims: &mut dyn Sims, step: &dyn Fn(&str) -> bool) -> Result<String, String> {
    let go = |name: &str| if step(name) { Ok(()) } else { Err(format!("stopped at: {name}")) };
    let used = sims.original()?;
    let name = &original.name;
    // A finished copy that is still there.
    let mut finished = None;
    if let Some(n) = &note
        && let Some(copy) = &n.copy
        && sims.has_copy(copy)?
    {
        if used.as_ref().is_some_and(|u| *u != n.used) {
            return Err(format!(
                "{name} was used in {} after its copy in {} was finished: delete the one you don't want ({} or {copy}), then move it again",
                original.set.display(),
                to.display(),
                original.udid
            ));
        }
        finished = Some(copy.clone());
    }
    let copy = match finished {
        Some(copy) => copy,
        None => {
            let Some(used) = used else {
                return Err(format!("{name} ({}) is neither in {} nor in {}", original.udid, original.set.display(), to.display()));
            };
            go("drop unfinished copies")?;
            drop_unfinished(original, sims)?;
            if !sims.copies(name)?.is_empty() {
                return Err(format!("{} has a device named {name} already", to.display()));
            }
            go("write the note")?;
            let mut note = Note { original: original.clone(), used, copy: None };
            note.save(to)?;
            go("clone")?;
            let copy = sims.clone_as(&unfinished_name(&original.udid))?;
            go("check the copy and point it at itself")?;
            let checked = sims.adopt(&copy).and_then(|()| match sims.original()? {
                Some(u) if u == note.used => Ok(()),
                _ => Err(format!("{name} was used while it was copied")),
            });
            if let Err(e) = checked {
                let kept = sims.delete_copy(&copy).err().map(|d| format!("; the copy {copy} couldn't be deleted: {d}"));
                let _ = drop_unfinished(original, sims);
                let _ = std::fs::remove_file(Note::at(to, &original.udid));
                return Err(format!("{e}{}", kept.unwrap_or_default()));
            }
            go("mark the original as leaving")?;
            note.copy = Some(copy.clone());
            note.save(to)?;
            copy
        }
    };
    go("name the copy")?;
    sims.rename(&copy, name)?;
    if sims.original()?.is_some() {
        go("remove the original")?;
        sims.delete_original()?;
    }
    // Again: the service finishes a clone whose caller was killed, and lists it only then.
    drop_unfinished(original, sims)?;
    go("remove the note")?;
    let at = Note::at(to, &original.udid);
    std::fs::remove_file(&at).map_err(failed("removing", &at))?;
    Ok(copy)
}

#[cfg(test)]
#[path = "sim_move_tests.rs"]
mod tests;
