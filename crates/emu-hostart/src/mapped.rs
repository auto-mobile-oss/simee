//! Jars ART starts from without reading them whole (#4718): their dex files stored and aligned, so the
//! runtime maps them from the file instead of copying them into memory, and a [`sim_core::vdex`] beside
//! a jar this host just made, so it doesn't check every byte again at each start.

use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", jar.display()));
    let mut zip = zip::ZipArchive::new(std::fs::File::open(jar).map_err(Error::io(jar))?).map_err(bad)?;
    let Some(dexes) = dexes(&mut zip).map_err(Error::io(jar))?.filter(|d| !d.is_empty()) else { return Ok(false) };
    let mut dm = zip::ZipWriter::new(Cursor::new(Vec::new()));
    dm.start_file(vdex::IN_DM, stored()).map_err(bad)?;
    dm.write_all(&vdex::unverified(&dexes)).map_err(Error::io(jar))?;
    let out = jar.with_extension("dm");
    // One cut short has no zip directory, so ART ignores it.
    std::fs::write(&out, dm.finish().map_err(bad)?.get_ref()).map_err(Error::io(&out))?;
    Ok(true)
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
    match parts(from)? {
        None => one(from, dir, canceled),
        Some(parts) => bundle(from, &parts, dir, canceled),
    }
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
    let fit = sim_core::apk_splits::fitting(&splits, "arm64-v8a", "en", sim_core::host_app::DPI);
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
    all.sort();
    Ok(all)
}

/// `apk` when ART can map its dex files, else a copy whose dex files it can, under `dir` by the hash of the APK. The
/// other entries stay as they are, compressed ones too.
fn one(apk: &Path, dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", apk.display()));
    let bytes = span("copy.read", || std::fs::read(apk)).map_err(Error::io(apk))?;
    let mut from = zip::ZipArchive::new(Cursor::new(&bytes)).map_err(bad)?;
    if mappable(&mut from) {
        return Ok(apk.to_owned());
    }
    let sha: String = span("copy.hash", || Sha256::digest(&bytes)).iter().take(16).map(|b| format!("{b:02x}")).collect();
    let out = dir.join(format!("{sha}-2.apk"));
    if out.is_file() {
        return Ok(out);
    }
    let _lock = lock::take(&dir.join(".lock"), COPY_WAIT, &|| {}, canceled)?;
    if out.is_file() {
        return Ok(out);
    }
    let part = dir.join(".part");
    rewrite(apk, &bytes, &part)?;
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

/// Removes the oldest copies in `dir` past the last [`APPS`], none younger than [`APP_KEPT`].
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
        let want = ["base.apk", "split_camera.apk", "split_config.arm64_v8a.apk"];
        assert_eq!(names(&out), want);
        assert!(apks(&out).expect("listed").iter().all(|p| is_mappable(p)));
        assert_eq!(app(&file, &kept, &|| panic!("it is there")).expect("kept"), out);

        let folder = dir.join("folder");
        std::fs::create_dir(&folder).expect("a directory");
        for (name, bytes) in [("base.apk", &base), ("split_config.arm64_v8a.apk", &arm)] {
            std::fs::write(folder.join(name), bytes).expect("written");
        }
        assert_eq!(names(&app(&folder, &kept, &|| false).expect("read")), ["base.apk", "split_config.arm64_v8a.apk"]);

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
