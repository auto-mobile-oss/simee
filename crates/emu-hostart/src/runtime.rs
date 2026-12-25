//! An installed runtime directory: what `emu-sdk` unpacked (`Sdk::install_host_art`), checked
//! against the files a run of its build loads ([`sim_core::host_art::Build`]).

use std::path::{Path, PathBuf};

use sim_core::host_art::Build;

use crate::{Error, Result};

/// A runtime that is whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    root: PathBuf,
    build: &'static Build,
}

impl Runtime {
    /// The `build` installed under `root`; the files it lacks, if any, are named in the error.
    pub fn at(root: impl Into<PathBuf>, build: &'static Build) -> Result<Runtime> {
        let root = root.into();
        let missing = missing(&root, build);
        if missing.is_empty() {
            Ok(Runtime { root, build })
        } else {
            let shown: Vec<&str> = missing.iter().map(String::as_str).take(5).collect();
            Err(Error::Setup(format!(
                "the host ART runtime at {} lacks {} file(s) ({}{}): delete the directory and run again with `install: true` to fetch it whole",
                root.display(),
                missing.len(),
                shown.join(", "),
                if missing.len() > shown.len() { ", ..." } else { "" }
            )))
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn build(&self) -> &'static Build {
        self.build
    }
}

/// The relative paths a run of `build` loads that `root` doesn't have.
pub fn missing(root: &Path, build: &Build) -> Vec<String> {
    let files = build.files.iter().filter(|f| !root.join(f).is_file()).map(|f| (*f).to_owned());
    let dirs = build.dirs.iter().filter(|d| !root.join(d).is_dir()).map(|d| format!("{d}/"));
    files.chain(dirs).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use sim_core::host_art::{LINUX_X86_64, MACOS_ARM64};

    use super::*;

    pub(crate) fn fake_runtime(dir: &Path) {
        for f in LINUX_X86_64.files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(&p, "x").expect("file");
        }
        for d in LINUX_X86_64.dirs {
            std::fs::create_dir_all(dir.join(d)).expect("dir");
        }
    }

    #[test]
    fn a_whole_runtime_opens_and_a_missing_file_is_named() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-runtime");
        assert!(Runtime::at(dir.join("none"), &LINUX_X86_64).is_err());
        fake_runtime(&dir);
        assert_eq!(Runtime::at(&*dir, &LINUX_X86_64).expect("whole").root(), &*dir);
        assert!(Runtime::at(&*dir, &MACOS_ARM64).is_err(), "another host's");
        std::fs::remove_file(dir.join("lib64/libart.so")).expect("remove");
        let e = Runtime::at(&*dir, &LINUX_X86_64).expect_err("incomplete").to_string();
        assert!(e.contains("lib64/libart.so") && e.contains("lacks 1 file"), "{e}");
    }
}
