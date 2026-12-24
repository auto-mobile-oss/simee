//! The input files of a run, checked before a process starts: each is something ART can load, so
//! a jar of Java class files or a missing path is an error that says what to do, never a run that
//! finds no tests. [`robolectric`] and [`rejected`] read what the files say about tests that can't
//! run: classes Robolectric runs, and classes D8 refused when the files were made.

use std::io::Read;
use std::path::{Path, PathBuf};

use sim_core::dex_classes;
use sim_core::host_art::{InputKind, classify_input};
use sim_core::host_test::{REJECTED_ENTRY, Rejected};

use crate::{Error, Result};

/// The most bytes read of one dex file, and of a rejected-class list.
const MAX_DEX: u64 = 512 << 20;
const MAX_REJECTED: u64 = 16 << 20;

/// Checks the test files: each exists, is a file, and is a dex file or a jar or APK holding `classes.dex`.
pub fn check(paths: &[PathBuf]) -> Result<()> {
    for p in paths {
        if kind(p)? == InputKind::Resources {
            return Err(Error::Setup(format!("{} is a zip with no classes.dex in it", p.display())));
        }
    }
    Ok(())
}

/// Checks what the tests need, as [`check`] does, where a jar may also hold resources alone.
pub fn check_classpath(paths: &[PathBuf]) -> Result<()> {
    paths.iter().try_for_each(|p| kind(p).map(drop))
}

fn kind(path: &Path) -> Result<InputKind> {
    let name = path.display().to_string();
    let meta = std::fs::metadata(path).map_err(|e| Error::Setup(format!("{name}: {e}")))?;
    if !meta.is_file() {
        return Err(Error::Setup(format!("{name} is not a file")));
    }
    let mut head = [0u8; 4];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).map_err(Error::io(path))?;
    classify_input(&name, &head[..n], || {
        std::fs::File::open(path)
            .ok()
            .and_then(|f| zip::ZipArchive::new(std::io::BufReader::new(f)).ok())
            .map(|z| z.file_names().flatten().map(|n| n.into_owned()).collect())
            .unwrap_or_default()
    })
    .map_err(Error::Setup)
}

fn bounded(from: impl Read, limit: u64, name: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    from.take(limit + 1).read_to_end(&mut data).map_err(|e| Error::Setup(format!("{name}: {e}")))?;
    if data.len() as u64 > limit { Err(Error::Setup(format!("{name}: more than {limit} bytes"))) } else { Ok(data) }
}

type Archive = zip::ZipArchive<std::io::BufReader<std::fs::File>>;

/// The file as a zip, or none for a raw dex.
fn archive(path: &Path) -> Result<Option<Archive>> {
    let mut head = [0u8; 4];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).map_err(Error::io(path))?;
    if head[..n].starts_with(b"dex\n") {
        return Ok(None);
    }
    let file = std::fs::File::open(path).map_err(Error::io(path))?;
    zip::ZipArchive::new(std::io::BufReader::new(file)).map(Some).map_err(|e| Error::Setup(format!("{}: {e}", path.display())))
}

/// The classes of the test files that run under Robolectric ([`sim_core::dex_classes::robolectric`]), by name.
pub fn robolectric(tests: &[PathBuf]) -> Result<Vec<String>> {
    let mut all = Vec::new();
    let mut read = |name: &str, bytes: &[u8]| -> Result<()> {
        all.extend(dex_classes::classes(bytes).map_err(|e| Error::Setup(format!("{name}: {e}")))?);
        Ok(())
    };
    for path in tests {
        let name = path.display().to_string();
        let Some(mut zip) = archive(path)? else {
            let file = std::fs::File::open(path).map_err(Error::io(path))?;
            read(&name, &bounded(file, MAX_DEX, &name)?)?;
            continue;
        };
        let dex: Vec<String> =
            zip.file_names().flatten().map(|n| n.into_owned()).filter(|n| !n.contains('/') && n.ends_with(".dex")).collect();
        for entry in dex {
            let at = format!("{name}: {entry}");
            let from = zip.by_name(&entry).map_err(|e| Error::Setup(format!("{at}: {e}")))?;
            read(&at, &bounded(from, MAX_DEX, &at)?)?;
        }
    }
    Ok(dex_classes::robolectric(&all))
}

/// The classes D8 refused when the test files were made: the lists `test-dex.py` and Bazel's `HostArtDexer.kt` leave in them.
pub fn rejected(tests: &[PathBuf]) -> Result<Vec<Rejected>> {
    let mut all = Vec::new();
    for path in tests {
        let Some(mut zip) = archive(path)? else { continue };
        if zip.index_for_name(REJECTED_ENTRY).is_none() {
            continue;
        }
        let at = format!("{}: {REJECTED_ENTRY}", path.display());
        let from = zip.by_name(REJECTED_ENTRY).map_err(|e| Error::Setup(format!("{at}: {e}")))?;
        let list: Vec<Rejected> =
            serde_json::from_slice(&bounded(from, MAX_REJECTED, &at)?).map_err(|e| Error::Setup(format!("{at}: {e}")))?;
        all.extend(list);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_of(names: &[&str]) -> Vec<u8> {
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, b"x".as_slice())).collect();
        zip_bytes(&entries)
    }

    /// A stored zip, enough for an entry listing.
    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (n, d) in entries {
            w.start_file(*n, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).expect("start");
            std::io::Write::write_all(&mut w, d).expect("write");
        }
        w.finish().expect("finish").into_inner()
    }

    #[test]
    fn a_test_jar_says_what_d8_refused_and_what_robolectric_runs() {
        const DEX: &[u8] = sim_core::dex_classes::FIXTURE;
        let dir = sim_core::scratch::Scratch::new("emu-hostart-lists");
        let put = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).expect("write");
            p
        };
        let list = br#"[{"class": "a.B", "reason": "a name", "test": true}]"#;
        let jar = put("t.jar", &zip_bytes(&[("classes.dex", DEX), (REJECTED_ENTRY, list)]));
        let raw = put("raw.dex", DEX);
        assert_eq!(
            rejected(&[jar.clone(), raw.clone()]).expect("reads"),
            [Rejected { class: "a.B".into(), reason: "a name".into(), test: true }]
        );
        for f in [jar, raw] {
            assert!(robolectric(&[f]).expect("reads").contains(&"t.DirectTest".to_owned()));
        }
        let torn = put("torn.jar", &zip_bytes(&[("classes.dex", &DEX[..200]), (REJECTED_ENTRY, b"{")]));
        assert!(rejected(std::slice::from_ref(&torn)).expect_err("not a list").to_string().contains("torn.jar"));
        assert!(robolectric(&[torn]).expect_err("not a dex").to_string().contains("classes.dex"));
    }

    #[test]
    fn dex_and_jars_with_dex_pass_and_the_rest_say_what_to_do() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-inputs");
        let put = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).expect("write");
            p
        };
        let dex = put("a.dex", b"dex\n039\0rest");
        let jar = put("b.jar", &zip_of(&["classes.dex", "META-INF/services/x"]));
        assert!(check(&[dex, jar]).is_ok());
        let resources = put("r.jar", &zip_of(&["hello.txt"]));
        assert!(check_classpath(std::slice::from_ref(&resources)).is_ok());
        assert!(check(&[resources]).expect_err("no tests in it").to_string().contains("no classes.dex"));
        let classes = put("c.jar", &zip_of(&["a/B.class"]));
        assert!(check_classpath(std::slice::from_ref(&classes)).is_err());
        let e = check(&[classes]).expect_err("classes").to_string();
        assert!(e.contains("c.jar") && e.contains("D8"), "{e}");
        let e = check(&[dir.join("missing.jar")]).expect_err("missing").to_string();
        assert!(e.contains("missing.jar"), "{e}");
        assert!(check(&[dir.to_path_buf()]).expect_err("directory").to_string().contains("not a file"));
        assert!(check(&[put("t.txt", b"hello")]).expect_err("text").to_string().contains("neither a dex"));
        assert!(check(&[put("tiny", b"d")]).is_err(), "a file shorter than its magic");
        assert!(check(&[]).is_ok());
    }
}
