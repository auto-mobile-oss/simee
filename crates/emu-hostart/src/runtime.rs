//! An installed runtime directory: what `emu-sdk` unpacked (`Sdk::install_host_art`), checked
//! against the files a run loads ([`sim_core::host_art::FILES`]).

use std::path::{Path, PathBuf};

use sim_core::host_art;

use crate::{Error, Result};

/// A runtime that is whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    root: PathBuf,
}

impl Runtime {
    /// The runtime under `root`; the files it lacks, if any, are named in the error.
    pub fn at(root: impl Into<PathBuf>) -> Result<Runtime> {
        let root = root.into();
        let missing = missing(&root);
        if missing.is_empty() {
            Ok(Runtime { root })
        } else {
            let shown: Vec<&str> = missing.iter().map(String::as_str).take(5).collect();
            Err(Error::Setup(format!(
                "the host ART runtime at {} lacks {} file(s) ({}{}): install it again with `simee tooling_install`'s host-art step or delete the directory so the next run fetches it",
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
}

/// The relative paths a run loads that `root` doesn't have.
pub fn missing(root: &Path) -> Vec<String> {
    let files = host_art::FILES.iter().filter(|f| !root.join(f).is_file()).map(|f| (*f).to_owned());
    let dirs = host_art::DIRS.iter().filter(|d| !root.join(d).is_dir()).map(|d| format!("{d}/"));
    files.chain(dirs).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fake_runtime(dir: &Path) {
        for f in host_art::FILES {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(&p, "x").expect("file");
        }
        for d in host_art::DIRS {
            std::fs::create_dir_all(dir.join(d)).expect("dir");
        }
    }

    #[test]
    fn a_whole_runtime_opens_and_a_missing_file_is_named() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-runtime");
        assert!(Runtime::at(dir.join("none")).is_err());
        fake_runtime(&dir);
        assert_eq!(Runtime::at(&*dir).expect("whole").root(), &*dir);
        std::fs::remove_file(dir.join("lib64/libart.so")).expect("remove");
        let e = Runtime::at(&*dir).expect_err("incomplete").to_string();
        assert!(e.contains("lib64/libart.so") && e.contains("lacks 1 file"), "{e}");
    }
}
