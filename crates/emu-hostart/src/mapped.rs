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

/// `apk` when ART can map its dex files, else a copy whose dex files it can, under `dir` by the hash of the APK. The
/// other entries stay as they are, compressed ones too.
pub fn app(apk: &Path, dir: &Path, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", apk.display()));
    let bytes = span("copy.read", || std::fs::read(apk)).map_err(Error::io(apk))?;
    let mut from = zip::ZipArchive::new(Cursor::new(&bytes)).map_err(bad)?;
    if mappable(&mut from) {
        return Ok(apk.to_owned());
    }
    let sha: String = span("copy.hash", || Sha256::digest(&bytes)).iter().take(16).map(|b| format!("{b:02x}")).collect();
    let out = dir.join(format!("{sha}.apk"));
    if out.is_file() {
        return Ok(out);
    }
    let _lock = span("copy.lock", || lock::take(&dir.join(".lock"), COPY_WAIT, &|| {}, canceled))?;
    if out.is_file() {
        return Ok(out);
    }
    let part = dir.join(".part");
    span("copy.write", || write_app(apk, &mut from, &part))?;
    span("copy.rename", || std::fs::rename(&part, &out)).map_err(Error::io(&out))?;
    span("copy.forget", || forget(dir));
    Ok(out)
}

/// Writes the APK `from` to `part` with its dex files stored.
fn write_app(apk: &Path, from: &mut zip::ZipArchive<Cursor<&Vec<u8>>>, part: &Path) -> Result<()> {
    let bad = |e: zip::result::ZipError| Error::Setup(format!("{}: {e}", apk.display()));
    let mut to = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(part).map_err(Error::io(part))?));
    let mut left = APP_DEX;
    for i in 0..from.len() {
        let entry = from.by_index(i).map_err(bad)?;
        let name = entry.name().map_err(|e| Error::Setup(format!("{}: {e}", apk.display())))?.into_owned();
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
        .filter(|f| f.path().extension().is_some_and(|e| e == "apk"))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?.elapsed().unwrap_or_default(), f.path())))
        .collect();
    copies.sort();
    for (_, path) in copies.iter().skip(APPS).filter(|(age, _)| *age > APP_KEPT) {
        let _ = std::fs::remove_file(path);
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
}
