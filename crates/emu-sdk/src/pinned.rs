//! One file pinned by size and SHA-256 (a speech model's weights, #2952), fetched with the SDK's
//! resumable download and checked the way [`crate::tracing`]'s archives are: a file that differs
//! from its pin is deleted and never lands.
use std::path::{Path, PathBuf};

use crate::{Download, Error, Result, Revision, Sdk, io, tracing};

impl Sdk {
    /// Fetches `url` (resuming a partial download under [`Sdk::downloads`]), checks its size and
    /// SHA-256 against the pin and moves it to `dest`. A file already at `dest` with the pinned
    /// size is kept: only a verified file is ever put there.
    pub fn fetch_pinned(&self, url: &str, size: u64, sha256: &str, dest: &Path) -> Result<PathBuf> {
        if std::fs::metadata(dest).is_ok_and(|m| m.is_file() && m.len() == size) {
            return Ok(dest.to_path_buf());
        }
        let d = Download {
            path: url.to_owned(),
            revision: Revision::default(),
            api_level: None,
            tags: Vec::new(),
            channel: "stable".into(),
            url: url.to_owned(),
            size,
            sha1: String::new(),
        };
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        // The hash keeps two pins of the same file name (config.json) apart.
        let part = dl.join(format!("{}-{}.part", &sha256[..sha256.len().min(16)], d.file_name()));
        self.fetch_checked(&d, sha256, &part)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        if std::fs::rename(&part, dest).is_err() {
            // Another volume: copy, then drop the download.
            std::fs::copy(&part, dest).map_err(io(dest))?;
            let _ = std::fs::remove_file(&part);
        }
        Ok(dest.to_path_buf())
    }

    /// Fetches `d` to `part` and checks its size, then its SHA-256; a mismatch deletes `part`.
    pub(crate) fn fetch_checked(&self, d: &Download, sha256: &str, part: &Path) -> Result<()> {
        self.fetch_archive(d, part)?;
        let got = std::fs::metadata(part).map_err(io(part))?.len();
        if got != d.size {
            let _ = std::fs::remove_file(part);
            return Err(Error::Verify { path: part.to_path_buf(), what: "size", expected: d.size.to_string(), got: got.to_string() });
        }
        self.say(&format!("verifying {}", d.file_name()));
        let sha = tracing::sha256_file(part).map_err(io(part))?;
        if sha != sha256 {
            let _ = std::fs::remove_file(part);
            return Err(Error::Verify { path: part.to_path_buf(), what: "sha256", expected: sha256.to_owned(), got: sha });
        }
        Ok(())
    }
}
