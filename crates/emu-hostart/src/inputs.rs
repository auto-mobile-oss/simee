//! The input files of a run, checked before a process starts: each is something ART can load, so
//! a jar of Java class files or a missing path is an error that says what to do, never a run that
//! finds no tests.

use std::io::Read;
use std::path::{Path, PathBuf};

use sim_core::host_art::classify_input;

use crate::{Error, Result};

/// Checks every path: it exists, is a file, and is a dex file or a jar or APK holding `classes.dex`.
pub fn check(paths: &[PathBuf]) -> Result<()> {
    for p in paths {
        check_one(p)?;
    }
    Ok(())
}

fn check_one(path: &Path) -> Result<()> {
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
    .map(drop)
    .map_err(Error::Setup)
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
        let classes = put("c.jar", &zip_of(&["a/B.class"]));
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
