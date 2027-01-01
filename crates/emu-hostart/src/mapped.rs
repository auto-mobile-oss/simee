//! Jars ART starts from without reading them whole (#4718): their dex files stored and aligned, so the
//! runtime maps them from the file instead of copying them into memory, and a [`sim_core::vdex`] beside
//! a jar this host just made, so it doesn't check every byte again at each start.

use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use sim_core::spans::span;
use sim_core::vdex::{self, Dex};

use crate::{Error, Result, lock};

/// ART maps a stored dex only where its header is aligned, else it copies it.
const DEX_ALIGNMENT: u16 = 4;

/// How an entry of a jar is written: stored, on an address ART can map a dex from.
pub(crate) fn stored() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).with_alignment(DEX_ALIGNMENT)
}

/// Whether every dex of a jar is written like that.
pub(crate) fn mappable<R: Read + Seek>(zip: &mut zip::ZipArchive<R>) -> bool {
    (0..zip.len()).all(|i| {
        zip.by_index(i).is_ok_and(|e| {
            let dex = e.name().is_ok_and(|n| n.ends_with(".dex"));
            let aligned = e.data_start().is_some_and(|at| at % u64::from(DEX_ALIGNMENT) == 0);
            !dex || (e.compression() == zip::CompressionMethod::Stored && aligned)
        })
    })
}

/// The `classes.dex`, `classes2.dex`, ... of a jar in the order ART reads them, up to the first one missing.
fn dexes<R: Read + Seek>(zip: &mut zip::ZipArchive<R>) -> std::io::Result<Option<Vec<Dex>>> {
    let mut found = Vec::new();
    loop {
        let name = if found.is_empty() { "classes.dex".to_owned() } else { format!("classes{}.dex", found.len() + 1) };
        let entry = match zip.by_name(&name) {
            Ok(e) => e,
            Err(zip::result::ZipError::FileNotFound) => return Ok(Some(found)),
            Err(e) => return Err(std::io::Error::other(e)),
        };
        let crc32 = entry.crc32();
        let mut head = Vec::new();
        entry.take(vdex::HEAD).read_to_end(&mut head)?;
        let Some(classes) = vdex::class_count(&head) else { return Ok(None) };
        found.push(Dex { crc32, classes });
    }
}

/// Writes the vdex of `jar`, a jar of dex this host just made, where ART looks for it: in `<name>.dm` beside
/// the jar. False, and no file, for a jar with no dex or with one this doesn't know, which ART then checks itself.
pub fn trust(jar: &Path) -> Result<bool> {
    let Some(vdex) = vdex_of(jar)? else { return Ok(false) };
    write_note(jar, &dm(&[(vdex::IN_DM, &vdex)]).map_err(Error::io(jar))?)?;
    Ok(true)
}

fn vdex_of(jar: &Path) -> Result<Option<Vec<u8>>> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", jar.display()));
    let file = std::fs::File::open(jar).map_err(Error::io(jar))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(bad)?;
    Ok(dexes(&mut zip).map_err(Error::io(jar))?.filter(|d| !d.is_empty()).map(|d| vdex::unverified(&d)))
}

/// The extension of what [`trust`] writes.
pub(crate) const NOTE: &str = "dm";

/// The bytes of a `.dm`: the same for the same entries.
fn dm(entries: &[(&str, &[u8])]) -> std::io::Result<Vec<u8>> {
    let mut dm = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        dm.start_file(*name, stored()).map_err(std::io::Error::other)?;
        dm.write_all(bytes)?;
    }
    Ok(dm.finish().map_err(std::io::Error::other)?.into_inner())
}

/// Under another name first: a run may be about to read the one that is there.
fn write_note(jar: &Path, bytes: &[u8]) -> Result<()> {
    static WRITTEN: AtomicU32 = AtomicU32::new(0);
    let n = WRITTEN.fetch_add(1, Ordering::Relaxed);
    let (part, out) = (jar.with_extension(format!("dm-{}-{n}", std::process::id())), jar.with_extension(NOTE));
    let written = std::fs::write(&part, bytes).map_err(Error::io(&part));
    let done = written.and_then(|()| std::fs::rename(&part, &out).map_err(Error::io(&out)));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// What a note beside a copy holds besides the vdex, which ART doesn't read: what the note is of.
#[cfg(unix)]
const CHECKED: &str = "simee.checked";

/// Whether [`app`] made this file.
fn is_copy(apk: &Path) -> bool {
    let name = apk.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let of_one = name.strip_suffix("-2.apk").is_some_and(|sha| sha.len() == 32 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
    of_one || apk.parent().and_then(Path::extension).is_some_and(|e| e == SET)
}

/// The note that says `runtime` has checked the dex files of a copy, byte for byte: the vdex, which holds their checksums,
/// and the copy's size, inode and times. None for a file that someone else could change, or that is no copy of ours.
#[cfg(unix)]
fn note(apk: &Path, runtime: &str) -> Result<Option<Vec<u8>>> {
    use std::os::unix::fs::MetadataExt;
    let of = std::fs::symlink_metadata(apk).map_err(Error::io(apk))?;
    let folder = apk.parent().unwrap_or(Path::new("/"));
    let around = std::fs::symlink_metadata(folder).map_err(Error::io(folder))?;
    let kept = of.is_file() && of.mode() & 0o7377 == 0 && around.is_dir() && around.mode() & 0o77 == 0 && of.uid() == around.uid();
    if !is_copy(apk) || !kept {
        return Ok(None);
    }
    let Some(vdex) = vdex_of(apk)? else { return Ok(None) };
    let what = format!(
        "runtime {runtime}\nsize {}\ninode {} {}\nmodified {}.{}\nchanged {}.{}\n",
        of.size(),
        of.dev(),
        of.ino(),
        of.mtime(),
        of.mtime_nsec(),
        of.ctime(),
        of.ctime_nsec()
    );
    dm(&[(vdex::IN_DM, &vdex), (CHECKED, what.as_bytes())]).map(Some).map_err(Error::io(apk))
}

/// No system without those runs host ART.
#[cfg(not(unix))]
fn note(_apk: &Path, _runtime: &str) -> Result<Option<Vec<u8>>> {
    Ok(None)
}

/// Before `runtime` opens `app` ([`app`]'s): removes each note that isn't exactly the one it would get now, so that everything
/// it is about is checked. Of an app that isn't a copy of ours nothing is touched. The answer has the copies without a note
/// and the one each would get, for [`checked`].
pub fn only_true_notes(app: &Path, runtime: &str) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut without = Vec::new();
    for apk in apks(app)?.into_iter().filter(|a| is_copy(a)) {
        let there = apk.with_extension(NOTE);
        let want = note(&apk, runtime).unwrap_or_default();
        let found = match std::fs::symlink_metadata(&there) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                without.extend(want.map(|w| (apk, w)));
                continue;
            }
            found => found.map_err(Error::io(&there))?,
        };
        let same =
            |want: &Vec<u8>| found.is_file() && found.len() == want.len() as u64 && std::fs::read(&there).is_ok_and(|is| is == *want);
        if !want.as_ref().is_some_and(same) {
            let gone = if found.is_dir() { std::fs::remove_dir_all(&there) } else { std::fs::remove_file(&there) };
            gone.map_err(Error::io(&there))?;
            without.extend(want.map(|w| (apk, w)));
        }
    }
    Ok(without)
}

/// Has `runtime` not check the dex files of an app again, which takes 0.14 s for 100 MB at each start: `opened` are the APKs whose
/// dex it has opened in a run of this app, and so checked, as a phone does once when it installs one. Each class is still
/// verified when it is first used. `copies` are what [`only_true_notes`] gave before that run: one that changed since gets no note.
pub fn checked(copies: &[(PathBuf, Vec<u8>)], opened: &str, runtime: &str) -> Result<()> {
    for (apk, before) in copies {
        if opened.lines().any(|o| Path::new(o) == apk) && note(apk, runtime)?.is_some_and(|now| now == *before) {
            write_note(apk, before)?;
        }
    }
    Ok(())
}

/// Makes a copy read-only, in a folder only this user can open: what a note needs ([`note`]). It counts as a change of the copy,
/// so it is done before the runtime opens it.
#[cfg(unix)]
fn close(apk: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let folder = apk.parent().unwrap_or(Path::new("/"));
    for (path, mode) in [(folder, 0o700), (apk, 0o400)] {
        if std::fs::metadata(path).map_err(Error::io(path))?.permissions().mode() & 0o7777 != mode {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(Error::io(path))?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn close(_apk: &Path) -> Result<()> {
    Ok(())
}

/// How long a call waits for another to finish a copy, which takes well under a second.
const COPY_WAIT: Duration = Duration::from_secs(60);

/// A copy of `jar` under `dir` with its entries stored and aligned, made once: `dir` is named for the
/// release the jar is of, whose files never change.
pub fn kept(jar: &Path, dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let out = dir.join(jar.file_name().unwrap_or_default());
    if out.is_file() {
        return Ok(out);
    }
    let _lock = lock::take(&dir.join(".lock"), COPY_WAIT, &|| {}, canceled)?;
    if out.is_file() {
        return Ok(out);
    }
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", jar.display()));
    let bytes = std::fs::read(jar).map_err(Error::io(jar))?;
    let mut from = zip::ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
    let mut to = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..from.len() {
        let mut entry = from.by_index(i).map_err(bad)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?.into_owned();
        to.start_file(name, stored()).map_err(bad)?;
        std::io::copy(&mut entry, &mut to).map_err(Error::io(jar))?;
    }
    // Under another name until it is whole; the lock makes one writer.
    let part = dir.join(".part");
    let mut file = std::fs::File::create(&part).map_err(Error::io(&part))?;
    file.write_all(to.finish().map_err(bad)?.get_ref()).map_err(Error::io(&part))?;
    drop(file);
    std::fs::rename(&part, &out).map_err(Error::io(&out))?;
    Ok(out)
}

/// How many copies [`app`] keeps, and for how long at least: a run may be about to start from one.
const APPS: usize = 4;
const APP_KEPT: Duration = Duration::from_secs(24 * 3600);
/// The most dex an APK may unpack to.
const APP_DEX: u64 = 1 << 30;
/// The extension of a directory [`app`] keeps a bundle's APKs in.
const SET: &str = "set";

/// An app as the runtime reads it: `apk` itself when that is one APK, or the APKs of a bundle (a directory of them, or a
/// ZIP file such as an `.apkm`, `.xapk` or `.apks`) that fit this host's screen, in a directory of their own.
pub fn app(from: &Path, dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let app = match parts(from)? {
        None => one(from, dir, SystemTime::now(), canceled),
        Some(parts) => bundle(from, &parts, dir, canceled),
    }?;
    for apk in apks(&app)?.iter().filter(|a| is_copy(a)) {
        close(apk)?;
    }
    Ok(app)
}

/// The APKs in a bundle; none of one APK.
fn parts(from: &Path) -> Result<Option<Vec<String>>> {
    let is_apk = |n: &str| n.to_ascii_lowercase().ends_with(".apk");
    let mut found: Vec<String> = if from.is_dir() {
        let files = std::fs::read_dir(from).map_err(Error::io(from))?;
        files.flatten().filter_map(|f| f.file_name().into_string().ok()).filter(|n| is_apk(n) && !n.starts_with('.')).collect()
    } else {
        let zip = open(from)?;
        let names: Vec<String> = zip.file_names().filter_map(|n| Some(n.ok()?.to_string())).collect();
        // An APK may carry others, among its assets.
        if names.iter().any(|n| n == "AndroidManifest.xml") || !names.iter().any(|n| is_apk(n)) {
            return Ok(None);
        }
        names.into_iter().filter(|n| is_apk(n)).collect()
    };
    if found.is_empty() {
        return Err(Error::Setup(format!("{}: no APK in this directory", from.display())));
    }
    found.sort();
    Ok(Some(found))
}

pub(crate) fn open(path: &Path) -> Result<zip::ZipArchive<std::io::BufReader<std::fs::File>>> {
    let file = std::fs::File::open(path).map_err(Error::io(path))?;
    zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| Error::Setup(format!("{}: not an APK: {e}", path.display())))
}

/// The most APKs a bundle may have, and the most they may unpack to.
const PARTS: usize = 1000;
const PARTS_SIZE: u64 = 4 << 30;

/// The copies of a bundle's parts, by where the bundle is, its size and its time: hashing hundreds of megabytes at each
/// start would take longer than the start.
fn bundle(from: &Path, parts: &[String], dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let bad = |what: String| Error::Setup(format!("{}: {what}", from.display()));
    if parts.len() > PARTS {
        return Err(bad(format!("{} APKs, more than {PARTS}", parts.len())));
    }
    let mut key = Sha256::new();
    key.update(b"2\0");
    let files = if from.is_dir() { parts.iter().map(|p| from.join(p)).collect() } else { vec![from.to_owned()] };
    for file in files {
        let meta = std::fs::metadata(&file).map_err(Error::io(&file))?;
        let at = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        let path = std::fs::canonicalize(&file).map_err(Error::io(&file))?;
        key.update(format!("{}\0{}\0{}\0", path.display(), meta.len(), at.as_nanos()));
    }
    let name: String = key.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect();
    let out = dir.join(format!("{name}.{SET}"));
    if out.is_dir() {
        return Ok(out);
    }
    let _lock = lock::take(&dir.join(".lock"), COPY_WAIT, &|| {}, canceled)?;
    if out.is_dir() {
        return Ok(out);
    }
    // A run that was stopped left its own; nobody else writes here while this holds the lock.
    let part = dir.join(".parts");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part).map_err(Error::io(&part))?;
    let made = pick(from, parts, &part, canceled).and_then(|()| std::fs::rename(&part, &out).map_err(Error::io(&out)));
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&part);
    }
    made?;
    forget(dir);
    Ok(out)
}

/// Unpacks a bundle into `to`, and leaves there the parts this host wants, as ART can map them.
fn pick(from: &Path, parts: &[String], to: &Path, canceled: &dyn Fn() -> bool) -> Result<()> {
    let bad = |what: String| Error::Setup(format!("{}: {what}", from.display()));
    let mut zip = if from.is_dir() { None } else { Some(open(from)?) };
    let mut left = PARTS_SIZE;
    let mut found: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut app: Option<(String, u64)> = None;
    for (i, name) in parts.iter().enumerate() {
        if canceled() {
            return Err(bad("canceled".into()));
        }
        // Never a name from the bundle: it may hold `..`.
        let path = to.join(format!("{i}.part"));
        let mut file = std::fs::File::create(&path).map_err(Error::io(&path))?;
        let from: Box<dyn Read> = match &mut zip {
            Some(zip) => Box::new(zip.by_name(name).map_err(|e| bad(format!("{name}: {e}")))?),
            None => Box::new(std::fs::File::open(from.join(name)).map_err(Error::io(&from.join(name)))?),
        };
        left -= std::io::copy(&mut from.take(left), &mut file).map_err(Error::io(&path))?;
        if left == 0 {
            return Err(bad(format!("over {} MB of APKs", PARTS_SIZE >> 20)));
        }
        let mut file = std::fs::File::open(&path).map_err(Error::io(&path))?;
        let size = file.metadata().map_err(Error::io(&path))?.len();
        let manifest =
            sim_core::apk_check::read(name, &mut file, size).and_then(|a| a.manifest).map_err(|e| bad(format!("{name}: {e}")))?;
        let id = (manifest.package, manifest.version_code);
        match &app {
            Some(first) if *first != id => {
                return Err(bad(format!("{name} is of {} {}, and another part of {} {}", id.0, id.1, first.0, first.1)));
            }
            _ => app = Some(id),
        }
        if let Some(split) = &manifest.split
            && !split.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(bad(format!("{name}: a split's name is letters, digits, `.`, `_` and `-`, not {split:?}")));
        }
        if found.iter().any(|(_, s)| *s == manifest.split) {
            return Err(bad(format!("two parts are {}", manifest.split.as_deref().unwrap_or("the base APK"))));
        }
        found.push((path, manifest.split));
    }
    if !found.iter().any(|(_, s)| s.is_none()) {
        return Err(bad("no base APK, only splits".into()));
    }
    let splits: Vec<&str> = found.iter().filter_map(|(_, s)| s.as_deref()).collect();
    let fit = sim_core::apk_splits::fitting(&splits, crate::app::ABI, "en", sim_core::host_app::DPI);
    for (path, split) in &found {
        if split.as_deref().is_none_or(|s| fit.contains(&s)) {
            let name = split.as_ref().map_or("base.apk".to_owned(), |s| format!("split_{s}.apk"));
            let out = to.join(&name);
            if mappable(&mut open(path)?) {
                std::fs::rename(path, &out).map_err(Error::io(&out))?;
                continue;
            }
            let bytes = std::fs::read(path).map_err(Error::io(path))?;
            rewrite(&from.join(name), &bytes, &out)?;
        }
        std::fs::remove_file(path).map_err(Error::io(path))?;
    }
    Ok(())
}

/// The APKs of an app [`app`] gave: the file, or those in the directory, the base first.
pub fn apks(app: &Path) -> Result<Vec<PathBuf>> {
    if !app.is_dir() {
        return Ok(vec![app.to_owned()]);
    }
    let mut all: Vec<PathBuf> = std::fs::read_dir(app).map_err(Error::io(app))?.flatten().map(|f| f.path()).collect();
    all.retain(|p| p.extension().is_some_and(|e| e == "apk"));
    all.sort();
    Ok(all)
}

/// `apk` when ART can map its dex files, else a copy whose dex files it can, under `dir` by the hash of the APK. The
/// other entries stay as they are, compressed ones too. Which copy is an APK's is kept in a note, so that one that didn't
/// change isn't read again.
fn one(apk: &Path, dir: &Path, now: SystemTime, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let known = source(apk, now).map(|id| dir.join(format!("{id}.{OF}")));
    if let Some(copy) = known.as_deref().and_then(|note| noted(note, dir)) {
        return Ok(copy);
    }
    if mappable(&mut open(apk)?) {
        return Ok(apk.to_owned());
    }
    let bytes = span("copy.read", || std::fs::read(apk)).map_err(Error::io(apk))?;
    let copy = hashed(apk, &bytes, dir, canceled)?;
    // Not of a file that changed while it was read. Without a note the next run reads it again.
    if let (Some(note), Some(name)) = (known, copy.file_name())
        && source(apk, now).is_some_and(|id| note.file_stem().is_some_and(|was| was == id.as_str()))
    {
        let part = dir.join(format!(".note-{}", std::process::id()));
        let _ = std::fs::write(&part, name.as_encoded_bytes()).and_then(|()| std::fs::rename(&part, &note));
    }
    Ok(copy)
}

/// The extension of the note that names the copy of an APK, itself named by [`source`].
const OF: &str = "of";

/// How old an APK's last change has to be: another one so soon after it could have the same time.
#[cfg(unix)]
const SETTLED: Duration = Duration::from_secs(2);

/// What an APK is told by without reading it. The time of its last change is the system's own: writing to a file sets it, and no
/// program can set it back, unlike the time of modification.
#[cfg(unix)]
fn source(apk: &Path, now: SystemTime) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let of = std::fs::metadata(apk).ok()?;
    let changed = Duration::new(of.ctime().try_into().ok()?, of.ctime_nsec().try_into().ok()?);
    if now.duration_since(SystemTime::UNIX_EPOCH).ok()?.checked_sub(changed)? < SETTLED {
        return None;
    }
    let what = format!("{} {} {} {}.{} {:?}", of.dev(), of.ino(), of.size(), of.mtime(), of.mtime_nsec(), changed);
    Some(Sha256::digest(what).iter().take(16).map(|b| format!("{b:02x}")).collect())
}

/// No system without those runs host ART.
#[cfg(not(unix))]
fn source(_apk: &Path, _now: SystemTime) -> Option<String> {
    None
}

/// The copy a note names, while it is there.
fn noted(note: &Path, dir: &Path) -> Option<PathBuf> {
    let name = std::fs::read_to_string(note).ok()?;
    let copy = dir.join(&name);
    (!name.contains('/') && is_copy(&copy) && copy.is_file()).then_some(copy)
}

/// The copy of `apk`, which holds `bytes`: the one that is there, or made now.
fn hashed(apk: &Path, bytes: &[u8], dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let sha: String = span("copy.hash", || Sha256::digest(bytes)).iter().take(16).map(|b| format!("{b:02x}")).collect();
    let out = dir.join(format!("{sha}-2.apk"));
    if out.is_file() {
        return Ok(out);
    }
    let _lock = lock::take(&dir.join(".lock"), COPY_WAIT, &|| {}, canceled)?;
    if out.is_file() {
        return Ok(out);
    }
    let part = dir.join(".part");
    rewrite(apk, bytes, &part)?;
    std::fs::rename(&part, &out).map_err(Error::io(&out))?;
    forget(dir);
    Ok(out)
}

/// Refuses an app whose native libraries are all for other processors: it would stop later, at the first it asks for,
/// with nothing that says why.
pub fn for_arm64(app: &Path) -> Result<()> {
    let mut kinds = std::collections::BTreeSet::new();
    for apk in apks(app)? {
        let zip = open(&apk)?;
        for name in zip.file_names().filter_map(std::result::Result::ok) {
            if let Some((kind, file)) = name.strip_prefix("lib/").and_then(|n| n.split_once('/'))
                && file.ends_with(".so")
            {
                kinds.insert(kind.to_owned());
            }
        }
    }
    if kinds.is_empty() || kinds.contains("arm64-v8a") {
        return Ok(());
    }
    let kinds = Vec::from_iter(kinds).join(", ");
    Err(Error::Setup(format!(
        "the app's native libraries are for {kinds} only, and host ART runs arm64-v8a ones: use the app's arm64-v8a APK"
    )))
}

/// Where a copy keeps the signing block of its APK: at its own place it would be of other bytes than the copy's.
const SIGNING: &str = "META-INF/simee.signing";

/// The certificates the APK that [`app`] gave as `app` is signed with, as DER. They are read, not checked: an app asks
/// who signed it, and nothing here is trusted for the answer.
pub fn signers(app: &Path) -> Result<Vec<Vec<u8>>> {
    let base = apks(app)?.into_iter().next().ok_or_else(|| Error::Setup(format!("{}: no APK in it", app.display())))?;
    if let Ok(entry) = open(&base)?.by_name(SIGNING) {
        let mut block = Vec::new();
        entry.take(sim_core::apk_sign::MAX_BLOCK).read_to_end(&mut block).map_err(Error::io(&base))?;
        return Ok(certificates(&block));
    }
    signers_in(&base)
}

/// The same of an APK as it was signed, from its signing block alone.
pub fn signers_in(apk: &Path) -> Result<Vec<Vec<u8>>> {
    let mut file = std::fs::File::open(apk).map_err(Error::io(apk))?;
    let size = file.metadata().map_err(Error::io(apk))?.len();
    Ok(sim_core::apk_splits::signing_block(&mut file, size).map(|b| certificates(&b)).unwrap_or_default())
}

fn certificates(block: &[u8]) -> Vec<Vec<u8>> {
    let found = sim_core::apk_sign::signer_certificates(block);
    found.map(|(_, all)| all.into_iter().map(<[u8]>::to_vec).collect()).unwrap_or_default()
}

/// Writes the APK in `bytes` to `part` with its dex files as ART maps them; `apk` names it in errors.
fn rewrite(apk: &Path, bytes: &[u8], part: &Path) -> Result<()> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", apk.display()));
    let mut from = zip::ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
    let mut to = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(part).map_err(Error::io(part))?));
    if let Some(block) = sim_core::apk_splits::signing_block(&mut Cursor::new(bytes), bytes.len() as u64) {
        to.start_file(SIGNING, stored()).map_err(bad)?;
        to.write_all(&block).map_err(Error::io(part))?;
    }
    let mut left = APP_DEX;
    for i in 0..from.len() {
        let entry = from.by_index(i).map_err(bad)?;
        let name = entry.name().map_err(|e| Error::Setup(format!("{}: {e}", apk.display())))?.into_owned();
        if name == SIGNING {
            continue;
        }
        if !name.ends_with(".dex") {
            to.raw_copy_file(entry).map_err(bad)?;
            continue;
        }
        to.start_file(name, stored()).map_err(bad)?;
        left -= std::io::copy(&mut entry.take(left), &mut to).map_err(Error::io(apk))?;
        if left == 0 {
            return Err(Error::Setup(format!("{}: over {} MB of dex", apk.display(), APP_DEX >> 20)));
        }
    }
    to.finish().map_err(bad)?.flush().map_err(Error::io(part))
}

/// Removes the oldest copies in `dir` past the last [`APPS`], none younger than [`APP_KEPT`], and the notes of copies that are gone.
fn forget(dir: &Path) {
    let Ok(files) = std::fs::read_dir(dir) else { return };
    let mut copies: Vec<(Duration, PathBuf)> = files
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "apk" || e == SET))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?.elapsed().unwrap_or_default(), f.path())))
        .collect();
    copies.sort();
    for (_, path) in copies.iter().skip(APPS).filter(|(age, _)| *age > APP_KEPT) {
        let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        let _ = std::fs::remove_file(path.with_extension(NOTE));
    }
    for note in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()) {
        if note.extension().is_some_and(|e| e == OF) && noted(&note, dir).is_none() {
            let _ = std::fs::remove_file(note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dex file's header, with `classes` classes, and `len` bytes in all.
    fn dex(classes: u32, len: usize) -> Vec<u8> {
        let mut d = b"dex\n039\0".to_vec();
        d.resize(len.max(112), 1);
        d[96..100].copy_from_slice(&classes.to_le_bytes());
        d
    }

    fn jar(path: &Path, entries: &[(&str, &[u8])], how: zip::write::SimpleFileOptions) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).expect("jar"));
        for (name, data) in entries {
            z.start_file(*name, how).expect("entry");
            z.write_all(data).expect("data");
        }
        z.finish().expect("done");
    }

    fn is_mappable(jar: &Path) -> bool {
        mappable(&mut zip::ZipArchive::new(std::fs::File::open(jar).expect("jar")).expect("zip"))
    }

    #[test]
    fn a_vdex_goes_where_the_runtime_looks_with_the_jars_checksums() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-vdex");
        let (one, two) = (dex(2, 300), dex(1, 113));
        let path = dir.join("tests.jar");
        jar(&path, &[("a.txt", b"x"), ("classes2.dex", &two), ("classes.dex", &one), ("classes4.dex", &two)], stored());
        assert!(trust(&path).expect("written"));
        let mut dm = zip::ZipArchive::new(std::fs::File::open(dir.join("tests.dm")).expect("dm")).expect("zip");
        let mut got = Vec::new();
        dm.by_name("primary.vdex").expect("the vdex").read_to_end(&mut got).expect("read");
        let mut z = zip::ZipArchive::new(std::fs::File::open(&path).expect("jar")).expect("zip");
        let mut crc = |n: &str| z.by_name(n).expect("entry").crc32();
        // ART stops at the first number that is missing.
        let want = [Dex { crc32: crc("classes.dex"), classes: 2 }, Dex { crc32: crc("classes2.dex"), classes: 1 }];
        assert_eq!(got, vdex::unverified(&want));

        let none = dir.join("resources.jar");
        jar(&none, &[("a.txt", b"x")], stored());
        assert!(!trust(&none).expect("read"));
        let odd = dir.join("odd.jar");
        for bytes in [&[0; 200][..], b"dex\n"] {
            jar(&odd, &[("classes.dex", bytes)], stored());
            assert!(!trust(&odd).expect("read"), "left for ART to refuse");
        }
        assert!(!dir.join("resources.dm").exists() && !dir.join("odd.dm").exists());
    }

    #[cfg(unix)]
    #[test]
    fn code_that_was_opened_is_checked_once_until_anything_about_it_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = sim_core::scratch::Scratch::new("emu-hostart-checked");
        let kept = dir.join("apks");
        std::fs::create_dir(&kept).expect("dir");
        let copy_of = |name: &str, classes: u32| {
            let packed = dir.join(name);
            jar(&packed, &[("classes.dex", &dex(classes, 301))], zip::write::SimpleFileOptions::default());
            app(&packed, &kept, &|| false).expect("read")
        };
        let (copy, other) = (copy_of("one.apk", 2), copy_of("two.apk", 3));
        let there = copy.with_extension("dm");
        // Another file was opened, or none: ART gave up on this one.
        for opened in ["", "/elsewhere/classes.apk"] {
            checked(&only_true_notes(&copy, "r1").expect("ok"), opened, "r1").expect("ok");
            assert!(!there.exists(), "{opened}");
        }
        let opened = format!("/a/b.apk\n{}\n{}", copy.display(), other.display());
        let stays = |runtime: &str| {
            only_true_notes(&copy, runtime).expect("ok");
            there.exists()
        };
        let run = |app: &Path| checked(&only_true_notes(app, "r1").expect("ok"), &opened, "r1").expect("ok");
        let again = || {
            run(&copy);
            assert!(stays("r1"), "it stays for the next start");
        };
        again();
        assert_eq!(apks(&copy).expect("ok"), [copy.as_path()]);
        assert_eq!(copy_of("one.apk", 2), copy);
        assert!(stays("r1"), "getting the copy again changes nothing");
        assert!(!stays("r2"), "another runtime");
        again();

        // Changed with its old time given back.
        let writable = |to: u32| std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(to)).expect("mode");
        let was = std::fs::metadata(&copy).expect("file").modified().expect("time");
        let bytes = std::fs::read(&copy).expect("file");
        std::fs::remove_file(&there).expect("note");
        let before = only_true_notes(&copy, "r1").expect("ok");
        assert_eq!(before.len(), 1);
        again();
        // The kernel's clock for files moves in steps.
        std::thread::sleep(Duration::from_millis(20));
        writable(0o600);
        std::fs::write(&copy, bytes).expect("write");
        std::fs::File::options().write(true).open(&copy).expect("file").set_modified(was).expect("time");
        writable(0o400);
        assert!(!stays("r1"), "a changed copy");
        checked(&before, &opened, "r1").expect("ok");
        assert!(!there.exists(), "it changed during the run");
        again();

        // A changed note, a cut one, another app's, and what is no file.
        let good = std::fs::read(&there).expect("note");
        let mut odd = good.clone();
        odd[60] ^= 1;
        run(&other);
        for bytes in [odd, good[..good.len() - 1].to_vec(), Vec::new(), std::fs::read(other.with_extension("dm")).expect("note")] {
            std::fs::write(&there, bytes).expect("write");
            assert!(!stays("r1"));
        }
        std::os::unix::fs::symlink(other.with_extension("dm"), &there).expect("link");
        assert!(!stays("r1"));
        std::fs::create_dir(&there).expect("dir");
        assert!(!stays("r1"));
        again();

        // Anyone else could change it, or put another in its place.
        writable(0o600);
        assert!(!stays("r1"));
        run(&copy);
        assert!(!there.exists(), "and it gets none");
        assert_eq!(copy_of("one.apk", 2), copy);
        again();
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o755)).expect("mode");
        assert!(!stays("r1"));

        // A user's own APK, wherever it is, gets no file beside it and loses none.
        let own = dir.join("own.apk");
        jar(&own, &[("classes.dex", &dex(1, 113))], stored());
        let mode = std::fs::metadata(&own).expect("file").permissions();
        assert_eq!(app(&own, &kept, &|| false).expect("read"), own);
        assert!(only_true_notes(&own, "r1").expect("ok").is_empty());
        assert!(!own.with_extension("dm").exists());
        std::fs::write(own.with_extension("dm"), "theirs").expect("write");
        only_true_notes(&own, "r1").expect("ok");
        assert!(own.with_extension("dm").exists() && std::fs::metadata(&own).expect("file").permissions() == mode);
    }

    #[cfg(unix)]
    #[test]
    fn an_apk_that_did_not_change_is_not_read_again() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-known");
        let copies = dir.join("apks");
        std::fs::create_dir(&copies).expect("folder");
        let apk = dir.join("a.apk");
        let packed = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        jar(&apk, &[("classes.dex", &dex(1, 300))], packed);
        let later = |s| SystemTime::now() + Duration::from_secs(s);
        let notes = || {
            let all = std::fs::read_dir(&copies).expect("copies").flatten().map(|f| f.path());
            all.filter(|p| p.extension().is_some_and(|e| e == OF)).collect::<Vec<_>>()
        };

        let first = one(&apk, &copies, SystemTime::now(), &|| false).expect("copy");
        assert!(notes().is_empty(), "it changed a moment ago, and may again within the clock's step");
        assert_eq!(one(&apk, &copies, later(10), &|| false).expect("copy"), first);
        let [note] = notes().try_into().expect("one note");

        // Told by the note alone: one that names another copy gets that one.
        let other = copies.join(format!("{}-2.apk", "0".repeat(32)));
        std::fs::write(&other, "another").expect("file");
        std::fs::write(&note, other.file_name().expect("name").as_encoded_bytes()).expect("note");
        assert_eq!(one(&apk, &copies, later(10), &|| false).expect("copy"), other);
        // A copy that is gone, or a name that is none, is no answer.
        std::fs::remove_file(&other).expect("removed");
        assert_eq!(one(&apk, &copies, later(10), &|| false).expect("copy"), first);
        std::fs::write(&note, "../a.apk").expect("note");
        assert_eq!(one(&apk, &copies, later(10), &|| false).expect("copy"), first);

        // Changed in place, to the same size, and given its old time back.
        let was = std::fs::metadata(&apk).expect("apk");
        std::thread::sleep(Duration::from_millis(30));
        let mut bytes = std::fs::read(&apk).expect("apk");
        let at = bytes.windows(11).rposition(|w| w == b"classes.dex").expect("the name") - 46 + 12;
        bytes[at] ^= 1; // The date the archive says the entry has.
        let mut file = std::fs::OpenOptions::new().write(true).open(&apk).expect("apk");
        file.write_all(&bytes).expect("written");
        file.set_modified(was.modified().expect("time")).expect("set back");
        drop(file);
        let now = std::fs::metadata(&apk).expect("apk");
        assert_eq!((now.len(), now.modified().ok()), (was.len(), was.modified().ok()));
        assert_ne!(one(&apk, &copies, later(10), &|| false).expect("copy"), first);

        // Notes go with their copies.
        assert_eq!(notes().len(), 2);
        std::fs::remove_file(&first).expect("removed");
        forget(&copies);
        assert_eq!(notes().len(), 1);
    }

    #[test]
    fn an_apk_is_copied_only_when_its_code_cannot_be_mapped() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-apk");
        let (one, two) = (dex(2, 301), dex(1, 115));
        let entries: [(&str, &[u8]); 3] = [("odd", b"123"), ("classes.dex", &one), ("classes2.dex", &two)];
        let (good, packed, kept) = (dir.join("good.apk"), dir.join("packed.apk"), dir.join("apks"));
        jar(&good, &entries, stored());
        assert_eq!(app(&good, &kept, &|| false).expect("read"), good);
        assert!(!kept.exists());
        jar(&packed, &entries, zip::write::SimpleFileOptions::default());
        let out = app(&packed, &kept, &|| false).expect("copied");
        assert!(out.starts_with(&kept) && is_mappable(&out));
        let mut z = zip::ZipArchive::new(std::fs::File::open(&out).expect("copy")).expect("zip");
        for (name, want) in entries {
            let mut data = Vec::new();
            z.by_name(name).expect("entry").read_to_end(&mut data).expect("read");
            assert_eq!(data, want, "{name}");
        }
        let made = std::fs::metadata(&out).and_then(|m| m.modified()).expect("a time");
        assert_eq!(app(&packed, &kept, &|| false).expect("there"), out);
        assert_eq!(std::fs::metadata(&out).and_then(|m| m.modified()).expect("a time"), made, "made once");
        std::fs::write(&packed, "no zip").expect("write");
        assert!(app(&packed, &kept, &|| false).is_err());
    }

    /// A part of `com.example.app`, version 7.
    fn part(split: Option<&str>, files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use sim_core::axml::testing::Value::{Int, Text};
        let mut attrs = vec![("package", Text("com.example.app")), ("android:versionCode", Int(7))];
        attrs.extend(split.map(|s| ("split", Text(s))));
        sim_core::apk_check::testing::apk(&[("manifest", &attrs), ("application", &[])], files, None)
    }

    #[test]
    fn a_bundle_becomes_a_directory_of_the_parts_that_fit() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-bundle");
        let code = dex(2, 4000);
        let lib: (&str, &[u8], bool) = ("lib/arm64-v8a/libx.so", b"x", false);
        let base = part(None, &[("classes.dex", &code, true)]);
        let (arm, x86) = (part(Some("config.arm64_v8a"), &[lib]), part(Some("config.x86_64"), &[]));
        let feature = part(Some("camera"), &[("classes.dex", &code, true)]);
        // The names say nothing, one of them would leave the directory, and what else a bundle holds is passed over.
        let entries: [(&str, &[u8]); 5] =
            [("com.example.app.apk", &base), ("../a.apk", &arm), ("b.apk", &x86), ("c.APK", &feature), ("info.json", b"{}")];
        let (file, kept) = (dir.join("app.apkm"), dir.join("apks"));
        jar(&file, &entries, stored());
        let out = app(&file, &kept, &|| false).expect("unpacked");
        let names = |d: &Path| apks(d).expect("listed").iter().map(|p| p.file_name().expect("a name").to_owned()).collect::<Vec<_>>();
        // The libraries' split is the one for this host's CPU.
        let ours = if cfg!(target_os = "macos") { "split_config.arm64_v8a.apk" } else { "split_config.x86_64.apk" };
        let want = ["base.apk", "split_camera.apk", ours];
        assert_eq!(names(&out), want);
        assert!(apks(&out).expect("listed").iter().all(|p| is_mappable(p)));
        assert_eq!(app(&file, &kept, &|| panic!("it is there")).expect("kept"), out);

        let folder = dir.join("folder");
        std::fs::create_dir(&folder).expect("a directory");
        for (name, bytes) in [("base.apk", &base), ("split_config.arm64_v8a.apk", &arm), ("split_config.x86_64.apk", &x86)] {
            std::fs::write(folder.join(name), bytes).expect("written");
        }
        assert_eq!(names(&app(&folder, &kept, &|| false).expect("read")), ["base.apk", ours]);

        // One made only in part is never taken for a whole one.
        std::fs::create_dir_all(kept.join(".parts/x")).expect("left over");
        let refused = |entries: &[(&str, &[u8])], why: &str| {
            let bad = dir.join("bad.apkm");
            jar(&bad, entries, stored());
            let e = app(&bad, &kept, &|| false).expect_err("refused").to_string();
            assert!(e.contains(why), "{e}");
            assert!(!kept.join(".parts").exists());
        };
        refused(&[("a.apk", &arm)], "no base APK");
        refused(&[("a.apk", &base), ("b.apk", &base)], "two parts are the base APK");
        refused(&[("a.apk", &base), ("b.apk", b"no zip")], "b.apk");
        refused(&[("a.apk", &base), ("b.apk", &part(Some("../x"), &[]))], "a split's name");
        let other = sim_core::install_identity::testing::apk("com.other", "1");
        refused(&[("a.apk", &base), ("b.apk", &other)], "com.other");
        std::fs::create_dir(dir.join("none")).expect("a directory");
        assert!(app(&dir.join("none"), &kept, &|| false).expect_err("empty").to_string().contains("no APK"));
    }

    #[test]
    fn a_kept_jar_has_the_same_entries_mappable_and_is_made_once() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-mapped");
        let (one, two) = (dex(2, 301), dex(1, 115));
        let from = dir.join("core.jar");
        jar(&from, &[("odd", b"123"), ("classes.dex", &one), ("classes2.dex", &two)], zip::write::SimpleFileOptions::default());
        assert!(!is_mappable(&from));
        let out = kept(&from, &dir.join("boot/rel"), &|| false).expect("made");
        assert!(is_mappable(&out));
        let mut z = zip::ZipArchive::new(std::fs::File::open(&out).expect("jar")).expect("zip");
        for (name, want) in [("odd", &b"123"[..]), ("classes.dex", &one), ("classes2.dex", &two)] {
            let mut data = Vec::new();
            z.by_name(name).expect("entry").read_to_end(&mut data).expect("read");
            assert_eq!(data, want, "{name}");
        }
        std::fs::write(&from, "gone").expect("write");
        assert_eq!(kept(&from, &dir.join("boot/rel"), &|| false).expect("there"), out);
    }

    #[test]
    fn a_copy_says_who_signed_its_apk() {
        let dir = sim_core::scratch::Scratch::new("hostart-mapped-signers");
        let cert = sim_core::apk_sign::testing::fake_cert(7, "someone");
        let plain = sim_core::apk_sign::testing::zip(&[("AndroidManifest.xml", b"m", false), ("classes.dex", &dex(1, 4096), true)]);
        let from = dir.join("a.apk");
        std::fs::write(&from, sim_core::apk_sign::testing::signed(&plain, 0x7109_871a, &cert)).expect("written");
        let copy = app(&from, &dir.join("copies"), &|| false).expect("a copy");
        assert_ne!(copy, from);
        assert_eq!((signers(&copy).expect("read"), signers(&from).expect("read")), (vec![cert.clone()], vec![cert]));
        std::fs::write(&from, plain).expect("written");
        assert!(signers(&from).expect("read").is_empty());
    }

    #[test]
    fn an_app_for_other_processors_is_refused() {
        let dir = sim_core::scratch::Scratch::new("hostart-mapped-arm64");
        let apk = dir.join("a.apk");
        let of = |libraries: &[&str]| {
            let files: Vec<(&str, &[u8], bool)> = libraries.iter().map(|n| (*n, &b"x"[..], false)).collect();
            std::fs::write(&apk, sim_core::apk_sign::testing::zip(&files)).expect("written");
            for_arm64(&apk).map_err(|e| e.to_string())
        };
        assert_eq!(of(&["AndroidManifest.xml"]), Ok(()));
        assert_eq!(of(&["lib/armeabi-v7a/liba.so", "lib/arm64-v8a/liba.so"]), Ok(()));
        let why = of(&["lib/x86/liba.so", "lib/armeabi-v7a/liba.so"]).expect_err("refused");
        assert!(why.contains("for armeabi-v7a, x86 only"), "{why}");
    }
}
