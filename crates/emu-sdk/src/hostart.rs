//! The pinned runtimes behind `host_test` (#4486): simee's own build of Android 16's host ART for Linux x86_64
//! and for Apple silicon Macs (#5102), and layoutlib's host `libandroid_runtime`, each fetched through the
//! resumable download and checked against its pinned size and SHA-256 before anything is unpacked, never at
//! build time.
//!
//! The runtime's archive is small (about 29 MB); a run loads nearly all of it, and what [`sim_core::host_art::Build`]
//! names is kept under `<sdk>/simee/host-art/<release>/`, the rest dropped after the unpack and the archive
//! deleted. From layoutlib's jar only the native library, ICU data, keyboard layout
//! and fonts are kept, under `<sdk>/simee/host-art/layoutlib-<version>/`.
use std::path::{Path, PathBuf};

use sim_core::host_art::{ApiProfile, Build};

use crate::archive::Archive;
use crate::{Download, Error, Result, Revision, Sdk, io, stage};

/// One pinned download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// simee's own host ART of Android 16 for Linux x86_64, a release of auto-mobile-oss/host-art. Pinned by size
/// and SHA-256 of the archive its `linux` workflow made (run 52671114041 of host-art's pull request 4, which adds `bin/dex2oat`; artifact `art-0.0.0_r0-0-linux-x86_64`).
///
/// PLACEHOLDER: the archive has no release yet, so the URL below is the one it will have by the release's name
/// and `NOT-RELEASED` in its place. The owner publishes the release and replaces `NOT-RELEASED`; until then
/// [`Sdk::install_host_art`] refuses this pin with a message that says so, and nothing is fetched from it.
pub const RUNTIME_LINUX: Pinned = Pinned {
    url: "https://github.com/auto-mobile-oss/host-art/releases/download/NOT-RELEASED/art-0.0.0_r0-0-linux-x86_64.tar.gz",
    size: 34_253_827,
    sha256: "11e74965efbeb831a0db46ecc6f2fcf32d1a77c2d95d8601e0d44622e0b29806",
};

/// simee's own host ART for Apple silicon Macs, a release of its fork of Android's sources,
/// auto-mobile-oss/host-art, whose notes have these lines. A new build gets a new release name, never
/// a new file under an old one.
pub const RUNTIME_MACOS: Pinned = Pinned {
    url: "https://github.com/auto-mobile-oss/host-art/releases/download/art-16.0.0_r4-3/art-16.0.0_r4-3-macos-aarch64.tar.gz",
    size: 29_232_446,
    sha256: "5563bafa2d4cacf5f40e3fcfd30c5f2afa77c955a6d0c30fd21cb16f5c763830",
};

/// Whether `pin` is still the placeholder of a release that doesn't exist.
pub fn unreleased(pin: &Pinned) -> bool {
    pin.url.contains("/NOT-RELEASED/")
}

/// The archive of `build`.
pub fn runtime_pin(build: &Build) -> &'static Pinned {
    if build.release == sim_core::host_art::MACOS_ARM64.release { &RUNTIME_MACOS } else { &RUNTIME_LINUX }
}

/// layoutlib's `layoutlib-runtime` 16.0.1 for Linux, matched to Android 16's framework, from Google's Maven.
/// Pinned by size and SHA-256 on 2026-12-30; Maven's `.sha256` and `.sha1` beside the jar say the same.
pub const LAYOUTLIB_LINUX: Pinned = Pinned {
    url: "https://dl.google.com/dl/android/maven2/com/android/tools/layoutlib/layoutlib-runtime/16.0.1/layoutlib-runtime-16.0.1-linux.jar",
    size: 76_575_755,
    sha256: "f7d108d5032e6676f6598d65f6083935b0eeebc5ece9bcc1ab5cf43180790add",
};

/// layoutlib's `layoutlib-runtime` 16.0.1 for Apple silicon, matched to Android 16's framework, from
/// Google's Maven. Pinned by size and SHA-256 on 2026-12-25.
pub const LAYOUTLIB_MACOS: Pinned = Pinned {
    url: "https://dl.google.com/dl/android/maven2/com/android/tools/layoutlib/layoutlib-runtime/16.0.1/layoutlib-runtime-16.0.1-mac-arm.jar",
    size: 76_293_149,
    sha256: "770d776178bef370cc63e36b264c6dc8a910d81c3973d2bb84af82db39e7243e",
};

/// The jar of the layoutlib `profile` takes.
pub fn layoutlib_pin(profile: &ApiProfile) -> &'static Pinned {
    if profile.native_lib.contains("/mac-arm/") { &LAYOUTLIB_MACOS } else { &LAYOUTLIB_LINUX }
}

/// The package name installs lock and are recorded under.
pub const PACKAGE: &str = "simee;host-art";

/// What of layoutlib's jar is kept: the library, ICU's data, the keyboard layout and the fonts.
fn keep_layoutlib(member: &str, native_lib: &str) -> bool {
    member == native_lib
        || (member.starts_with("data/icu/") && member.ends_with(".dat"))
        || member == "data/keyboards/Generic.kcm"
        || (member.starts_with("data/fonts/") && !member.ends_with('/'))
}

/// `<sdk>/simee/host-art/<release>`.
pub fn runtime_dir(sdk_root: &Path, release: &str) -> PathBuf {
    sdk_root.join("simee/host-art").join(release)
}

/// `<sdk>/simee/host-art/layoutlib-<version>`.
pub fn layoutlib_dir(sdk_root: &Path, version: &str) -> PathBuf {
    sdk_root.join("simee/host-art").join(format!("layoutlib-{version}"))
}

/// Whether `dir` holds every file of `build` a run loads.
pub fn runtime_complete(dir: &Path, build: &Build) -> bool {
    build.files.iter().all(|f| dir.join(f).is_file()) && build.dirs.iter().all(|d| dir.join(d).is_dir())
}

fn download(pin: &Pinned) -> Download {
    Download {
        path: pin.url.to_owned(),
        revision: Revision::default(),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: pin.url.to_owned(),
        size: pin.size,
        sha1: String::new(),
    }
}

impl Sdk {
    /// The installed runtime `build`, when it is whole.
    pub fn installed_host_art(&self, build: &Build) -> Option<PathBuf> {
        let dir = runtime_dir(self.root(), build.release);
        runtime_complete(&dir, build).then_some(dir)
    }

    /// The installed layoutlib of `profile`, when its native library is there.
    pub fn installed_layoutlib(&self, profile: &ApiProfile) -> Option<PathBuf> {
        let dir = layoutlib_dir(self.root(), profile.layoutlib);
        dir.join(profile.native_lib).is_file().then_some(dir)
    }

    /// Installs the runtime `build` from the archive `pin` names: fetched, checked against the pin, unpacked
    /// to the files a run loads and moved into `<sdk>/simee/host-art/<release>` whole. An install
    /// already there is kept.
    pub fn install_host_art(&self, pin: &Pinned, build: &Build) -> Result<PathBuf> {
        let release = build.release;
        let _lock = self.lock_package(PACKAGE)?;
        if let Some(dir) = self.installed_host_art(build) {
            return Ok(dir);
        }
        if unreleased(pin) {
            return Err(Error::Command(format!(
                "the host ART {release} for this host has no release to fetch yet (its pin in emu-sdk's hostart.rs is a placeholder)"
            )));
        }
        let part = self.fetch_to_part(pin)?;
        self.check_canceled()?;
        self.say("unpacking the runtime part of the host ART archive");
        let root = runtime_dir(self.root(), release);
        let parent = root.parent().expect("a directory under simee/host-art");
        std::fs::create_dir_all(parent).map_err(io(parent))?;
        let tmp = parent.join(format!(".unpack-{}", stage::unique()));
        std::fs::create_dir_all(&tmp).map_err(io(&tmp))?;
        // The archive's one top directory is `<release>/`; only the members a run loads come out.
        let mut cmd = std::process::Command::new("tar");
        cmd.arg("-xzf").arg(&part).arg("-C").arg(&tmp).arg("--strip-components=1");
        for m in build.files.iter().chain(build.dirs) {
            cmd.arg(format!("{release}/{m}"));
        }
        let status = self.run(&mut cmd);
        let _ = std::fs::remove_file(&part);
        let status = match status {
            Ok(s) => s,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e);
            }
        };
        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(Error::Command(format!("tar of the host ART archive failed ({status})")));
        }
        if !runtime_complete(&tmp, build) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(Error::Command("the host ART archive lacks files a run loads".to_owned()));
        }
        let _ = std::fs::remove_dir_all(&root);
        let moved = std::fs::rename(&tmp, &root).map_err(io(&root));
        if moved.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        moved?;
        Ok(root)
    }

    /// Installs the layoutlib of `profile` from the jar `pin` names: its native library, ICU data,
    /// keyboard layout and fonts under `<sdk>/simee/host-art/layoutlib-<version>`.
    pub fn install_layoutlib(&self, pin: &Pinned, profile: &ApiProfile) -> Result<PathBuf> {
        let _lock = self.lock_package(PACKAGE)?;
        if let Some(dir) = self.installed_layoutlib(profile) {
            return Ok(dir);
        }
        let part = self.fetch_to_part(pin)?;
        self.check_canceled()?;
        let root = layoutlib_dir(self.root(), profile.layoutlib);
        let parent = root.parent().expect("a directory under simee/host-art");
        std::fs::create_dir_all(parent).map_err(io(parent))?;
        let tmp = parent.join(format!(".unpack-{}", stage::unique()));
        std::fs::create_dir_all(&tmp).map_err(io(&tmp))?;
        let unpacked = Archive::open(&part)
            .and_then(|mut a| a.extract(&tmp, &|m: &str| keep_layoutlib(m, profile.native_lib), &|| self.check_canceled()));
        let _ = std::fs::remove_file(&part);
        let result = unpacked.and_then(|_| {
            if tmp.join(profile.native_lib).is_file() {
                std::fs::remove_dir_all(&root).ok();
                std::fs::rename(&tmp, &root).map_err(io(&root))
            } else {
                Err(Error::Command(format!("the layoutlib jar holds no {}", profile.native_lib)))
            }
        });
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        result?;
        Ok(root)
    }

    /// Fetches `pin` into the downloads directory, checks its size and SHA-256 and returns the
    /// partial file's path (deleted by a mismatch, which is an error).
    fn fetch_to_part(&self, pin: &Pinned) -> Result<PathBuf> {
        let d = download(pin);
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}-{}.part", &pin.sha256[..16], d.file_name()));
        self.fetch_checked(&d, pin.sha256, &part)?;
        Ok(part)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Command;

    use sim_core::host_art::{LINUX_X86_64, MACOS_ARM64};

    use super::*;

    #[cfg(unix)]
    const RELEASE: &str = LINUX_X86_64.release;
    /// Its layoutlib's library.
    const NATIVE_LIB: &str = LINUX_X86_64.profile.native_lib;

    /// A runtime tarball with every file of the runtime (and some a run doesn't load), served
    /// from a `file://` URL. Returns its pin, the SDK and the work directory.
    #[cfg(unix)]
    fn served(tag: &str, corrupt: bool) -> (Pinned, Sdk, sim_core::scratch::Scratch) {
        let work = sim_core::scratch::Scratch::new(&format!("emu-sdk-hostart-{tag}"));
        let top = work.join("tree").join(RELEASE);
        for f in LINUX_X86_64.files {
            let p = top.join(f);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(&p, format!("file {f}")).expect("file");
        }
        for d in LINUX_X86_64.dirs {
            std::fs::create_dir_all(top.join(d).join("javalib")).expect("dir");
            std::fs::write(top.join(d).join("javalib/x.jar"), "jar").expect("jar");
        }
        // What a run doesn't load, which stays in the archive.
        std::fs::create_dir_all(top.join("framework")).expect("framework");
        std::fs::write(top.join("framework/tradefed.jar"), "big").expect("big");
        std::fs::create_dir_all(top.join("lib64")).expect("lib64");
        std::fs::write(top.join("lib64/libvulkan.so"), "gpu").expect("unrelated lib");
        let archive = work.join("art.tar.gz");
        assert!(
            Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(work.join("tree")).arg(RELEASE).status().expect("tar").success()
        );
        let size = std::fs::metadata(&archive).expect("meta").len();
        let sha = if corrupt { "0".repeat(64) } else { crate::tracing::sha256_file(&archive).expect("sha") };
        let url: &'static str = Box::leak(format!("file://{}", archive.display()).into_boxed_str());
        let sha: &'static str = Box::leak(sha.into_boxed_str());
        let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
        sdk.quiet = true;
        (Pinned { url, size, sha256: sha }, sdk, work)
    }

    #[test]
    fn the_pins_in_the_tree_are_well_formed() {
        for p in [RUNTIME_LINUX, RUNTIME_MACOS, LAYOUTLIB_LINUX, LAYOUTLIB_MACOS] {
            assert!(p.url.starts_with("https://") && p.size > 0);
            assert!(p.sha256.len() == 64 && p.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{}", p.sha256);
        }
        assert_eq!(runtime_pin(&LINUX_X86_64), &RUNTIME_LINUX);
        assert_eq!(runtime_pin(&MACOS_ARM64), &RUNTIME_MACOS);
        for (build, pin) in [(&LINUX_X86_64, &LAYOUTLIB_LINUX), (&MACOS_ARM64, &LAYOUTLIB_MACOS)] {
            assert_eq!(layoutlib_pin(build.profile), pin);
            assert!(pin.url.contains(&format!("/{}/", build.profile.layoutlib)), "{}", pin.url);
        }
        let release = MACOS_ARM64.release;
        assert!(
            RUNTIME_MACOS.url.ends_with(&format!("/{release}/{release}-macos-aarch64.tar.gz")),
            "the archive of the release a run looks for"
        );
        // Linux's has no release yet: its URL has the archive's name under a placeholder in the place of the tag.
        let release = LINUX_X86_64.release;
        assert!(RUNTIME_LINUX.url.ends_with(&format!("/{release}-linux-x86_64.tar.gz")), "{}", RUNTIME_LINUX.url);
        assert_eq!(unreleased(&RUNTIME_LINUX), RUNTIME_LINUX.url.contains("/NOT-RELEASED/"));
        assert!(!unreleased(&RUNTIME_MACOS));
    }

    #[test]
    fn only_what_a_run_loads_is_kept_from_layoutlibs_jar() {
        assert!(keep_layoutlib(NATIVE_LIB, NATIVE_LIB));
        assert!(keep_layoutlib("data/icu/icudt75l.dat", NATIVE_LIB));
        assert!(keep_layoutlib("data/keyboards/Generic.kcm", NATIVE_LIB));
        assert!(keep_layoutlib("data/fonts/Roboto-Regular.ttf", NATIVE_LIB));
        for no in ["data/keyboards/Vendor_0000.kcm", "licenses/linux/LICENSE", "build.prop", "META-INF/MANIFEST.MF", "data/fonts/"] {
            assert!(!keep_layoutlib(no, NATIVE_LIB), "{no}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_verified_archive_installs_only_the_runtime_part_and_deletes_the_download() {
        let (pin, sdk, _work) = served("ok", false);
        let dir = sdk.install_host_art(&pin, &LINUX_X86_64).expect("installs");
        assert_eq!(dir, runtime_dir(sdk.root(), RELEASE));
        assert!(runtime_complete(&dir, &LINUX_X86_64));
        assert!(
            !dir.join("framework/tradefed.jar").exists() && !dir.join("lib64/libvulkan.so").exists(),
            "what a run doesn't load is left out"
        );
        assert_eq!(std::fs::read_to_string(dir.join("bin/dalvikvm64")).expect("read"), "file bin/dalvikvm64");
        assert_eq!(sdk.installed_host_art(&LINUX_X86_64), Some(dir.clone()));
        assert!(std::fs::read_dir(sdk.downloads()).map_or(true, |d| d.flatten().next().is_none()), "the archive is deleted");
        assert_eq!(sdk.install_host_art(&pin, &LINUX_X86_64).expect("again"), dir, "an install is kept");
    }

    #[test]
    fn a_pin_with_no_release_yet_is_refused_before_anything_is_fetched() {
        let work = sim_core::scratch::Scratch::new("emu-sdk-hostart-unreleased");
        let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let err = sdk.install_host_art(&RUNTIME_LINUX, &LINUX_X86_64).expect_err("a placeholder");
        assert!(err.to_string().contains("no release to fetch yet"), "{err}");
        assert!(!sdk.downloads().exists() || std::fs::read_dir(sdk.downloads()).map_or(true, |d| d.flatten().next().is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_that_differs_from_its_pin_is_deleted_and_never_unpacked() {
        let (pin, sdk, _work) = served("bad", true);
        let err = sdk.install_host_art(&pin, &LINUX_X86_64).expect_err("sha256 differs");
        assert!(err.to_string().contains("sha256"), "{err}");
        assert!(sdk.installed_host_art(&LINUX_X86_64).is_none());
        assert!(!runtime_dir(sdk.root(), RELEASE).exists(), "nothing was unpacked");
        assert!(std::fs::read_dir(sdk.downloads()).map_or(true, |d| d.flatten().next().is_none()), "the bad archive is deleted");
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_missing_a_file_a_run_loads_is_refused_whole() {
        let (mut pin, sdk, work) = served("short", false);
        // Rebuild the archive without the libcore jar and pin that one.
        let top = work.join("tree").join(RELEASE);
        std::fs::remove_file(top.join("framework/core-all.jar")).expect("remove");
        let archive = work.join("short.tar.gz");
        assert!(
            Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(work.join("tree")).arg(RELEASE).status().expect("tar").success()
        );
        pin.size = std::fs::metadata(&archive).expect("meta").len();
        pin.sha256 = Box::leak(crate::tracing::sha256_file(&archive).expect("sha").into_boxed_str());
        pin.url = Box::leak(format!("file://{}", archive.display()).into_boxed_str());
        let err = sdk.install_host_art(&pin, &LINUX_X86_64).expect_err("incomplete");
        assert!(err.to_string().contains("tar") || err.to_string().contains("lacks"), "{err}");
        assert!(sdk.installed_host_art(&LINUX_X86_64).is_none());
        assert!(
            std::fs::read_dir(runtime_dir(sdk.root(), RELEASE).parent().expect("parent"))
                .map_or(true, |d| d.flatten().all(|e| e.file_name() != RELEASE))
        );
    }

    #[test]
    fn layoutlibs_jar_installs_its_library_icu_keyboard_and_fonts() {
        let work = sim_core::scratch::Scratch::new("emu-sdk-hostart-layoutlib");
        let jar = work.join("ll.jar");
        let bytes = crate::testing::stored_zip(&[
            (NATIVE_LIB, b"elf".as_slice()),
            ("data/icu/icudt75l.dat", b"icu"),
            ("data/keyboards/Generic.kcm", b"kcm"),
            ("data/keyboards/Other.kcm", b"no"),
            ("data/fonts/Roboto-Regular.ttf", b"font"),
            ("licenses/linux/LICENSE", b"text"),
        ]);
        std::fs::write(&jar, bytes).expect("jar");
        let size = std::fs::metadata(&jar).expect("meta").len();
        let sha: &'static str = Box::leak(crate::tracing::sha256_file(&jar).expect("sha").into_boxed_str());
        // `file:///C:/dir/ll.jar` on Windows.
        let (slash, path) = (if cfg!(windows) { "/" } else { "" }, jar.display().to_string().replace('\\', "/"));
        let url: &'static str = Box::leak(format!("file://{slash}{path}").into_boxed_str());
        let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let dir = sdk.install_layoutlib(&Pinned { url, size, sha256: sha }, LINUX_X86_64.profile).expect("installs");
        assert_eq!(dir, layoutlib_dir(sdk.root(), "16.0.1"));
        assert_eq!(std::fs::read(dir.join(NATIVE_LIB)).expect("lib"), b"elf");
        assert!(dir.join("data/icu/icudt75l.dat").is_file() && dir.join("data/keyboards/Generic.kcm").is_file());
        assert!(dir.join("data/fonts/Roboto-Regular.ttf").is_file());
        assert!(!dir.join("licenses").exists() && !dir.join("data/keyboards/Other.kcm").exists());
        assert_eq!(sdk.installed_layoutlib(LINUX_X86_64.profile), Some(dir));
    }
}
