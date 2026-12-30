//! An installed runtime directory: what `emu-sdk` unpacked (`Sdk::install_host_art`), checked
//! against the files a run of its build loads ([`sim_core::host_art::Build`]).

use std::path::{Path, PathBuf};

use sim_core::host_art::Build;

use crate::{Error, Result, mapped};

/// A runtime that is whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    root: PathBuf,
    build: &'static Build,
    boot_dir: Option<PathBuf>,
}

impl Runtime {
    /// The `build` installed under `root`; the files it lacks, if any, are named in the error.
    pub fn at(root: impl Into<PathBuf>, build: &'static Build) -> Result<Runtime> {
        let root = root.into();
        let missing = missing(&root, build);
        if missing.is_empty() {
            Ok(Runtime { root, build, boot_dir: None })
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

    /// Starts from copies of the boot jars it reads at each start, whose dex can be mapped, made under
    /// `cache` on first use. Only for speed: where they can't be made, it reads its own.
    pub fn with_mapped_boot_jars(mut self, cache: &Path, canceled: &dyn Fn() -> bool) -> Runtime {
        let jars = self.build.jars_read_at_start();
        let dir = cache.join(self.build.release);
        if !jars.is_empty() && jars.iter().all(|j| mapped::kept(&self.root.join(j), &dir, canceled).is_ok()) {
            self.boot_dir = Some(dir);
        }
        self
    }

    /// Where the copies of [`Build::jars_read_at_start`] are, once made.
    pub fn boot_dir(&self) -> Option<&Path> {
        self.boot_dir.as_deref()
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

    #[test]
    fn copies_are_of_the_boot_jars_a_start_reads_and_never_a_reason_to_fail() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-boot");
        let cache = dir.join("boot");
        let of = |build| Runtime { root: dir.join("rt"), build, boot_dir: None };
        for build in [&LINUX_X86_64, &MACOS_ARM64] {
            assert_eq!(of(build).with_mapped_boot_jars(&cache, &|| false).boot_dir(), None, "no jar to copy");
        }
        let jar = dir.join("rt/framework/core-all.jar");
        std::fs::create_dir_all(jar.parent().expect("parent")).expect("dirs");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&jar).expect("jar"));
        zip.start_file("classes.dex", zip::write::SimpleFileOptions::default()).expect("entry");
        zip.finish().expect("done");
        for build in [&LINUX_X86_64, &MACOS_ARM64] {
            let made = of(build).with_mapped_boot_jars(&cache, &|| false);
            assert_eq!(made.boot_dir(), Some(&*cache.join(build.release)));
            assert!(cache.join(build.release).join("core-all.jar").is_file());
        }
    }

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
        // Both hosts load the same files, each its own libraries: the compiler is one of them.
        let compiler = dir.join(sim_core::host_art::COMPILER);
        std::fs::rename(&compiler, dir.join("away")).expect("moved");
        for build in [&LINUX_X86_64, &MACOS_ARM64] {
            let e = Runtime::at(&*dir, build).expect_err("no compiler").to_string();
            assert!(e.contains("bin/dex2oat") && e.contains("lacks 1 file"), "{e}");
        }
        std::fs::rename(dir.join("away"), &compiler).expect("back");
        std::fs::remove_file(dir.join("framework/core-all.jar")).expect("remove");
        let e = Runtime::at(&*dir, &LINUX_X86_64).expect_err("incomplete").to_string();
        assert!(e.contains("framework/core-all.jar") && e.contains("lacks 1 file"), "{e}");
    }
}
