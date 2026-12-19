//! A prebuilt, patched `qemu-system-x86_64` for software mode (#4397), fetched instead of built
//! with `scripts/qemu-build.sh`, from simee's QEMU repository (auto-mobile-oss/qemu) the way
//! [`crate::fork`] fetches the gfxstream renderer.
//!
//! `qemu-pin.txt` names one release tag and, per host, an archive pinned by size and SHA-256.
//! [`Sdk::install_qemu`] takes the package lock, downloads the archive through the resumable
//! download (the partial file is named by the pin's hash), deletes it if its size or SHA-256
//! differs from the pin (it is never unpacked then), unpacks it and renames the tree into
//! `<sdk>/simee/qemu/<release>` whole. An archive holds `bin/qemu-system-x86_64`, `lib/` (bundled
//! shared libraries, RUNPATH `$ORIGIN/../lib`), `share/qemu/`, `COPYING` and `BUILD-INFO.json`.
//! The binaries need glibc 2.35 or newer ([`MIN_GLIBC`]); [`host_glibc_verdict`] says whether this
//! host has it. While the pin names no archive for the host (nothing is released yet), the error says so and
//! names the build script: [`Error::Command`] with [`UNAVAILABLE`].
use std::path::{Path, PathBuf};

use crate::{Download, Error, Host, Result, Revision, Sdk, io, stage};

/// The text of `qemu-pin.txt`.
const PIN: &str = include_str!("../qemu-pin.txt");
/// Where the QEMU releases are served from.
pub const RELEASES_URL: &str = "https://github.com/auto-mobile-oss/qemu/releases/download/";
/// A mirror (or `file://` directory) of [`RELEASES_URL`]; archives are checked against the pin either way.
pub const BASE_URL_ENV: &str = "SIMEE_QEMU_BASE_URL";
/// The package name installs lock and are recorded under.
pub const PACKAGE: &str = "simee;qemu";
/// The binary an archive holds, relative to its root.
pub const BINARY: &str = "bin/qemu-system-x86_64";
/// What a fetch says while the pin has no archive for the host.
pub const UNAVAILABLE: &str =
    "no prebuilt QEMU is published for this host yet: build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh))";

/// The oldest glibc the prebuilt binaries run on: they are built on Ubuntu 22.04, and CI ran them
/// in a bare `ubuntu:22.04` container.
pub const MIN_GLIBC: (u32, u32) = (2, 35);

/// `getconf GNU_LIBC_VERSION`'s output (`glibc 2.35`) as (major, minor).
pub fn parse_glibc(text: &str) -> Option<(u32, u32)> {
    let v = text.trim().strip_prefix("glibc ")?;
    let mut it = v.split('.');
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Whether a host whose glibc is `have` (`None`: not glibc, or unreadable) can run the prebuilt
/// QEMU; the error says why not and how to build one instead.
pub fn glibc_verdict(have: Option<(u32, u32)>) -> std::result::Result<(), String> {
    let need = format!("glibc {}.{} or newer", MIN_GLIBC.0, MIN_GLIBC.1);
    match have {
        Some(v) if v >= MIN_GLIBC => Ok(()),
        Some((a, b)) => Err(format!(
            "the prebuilt QEMU needs {need} and this host has glibc {a}.{b}: build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh))"
        )),
        None => Err(format!(
            "the prebuilt QEMU needs {need} and this host's glibc version could not be read (musl?): build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh))"
        )),
    }
}

/// [`glibc_verdict`] of this host (`getconf GNU_LIBC_VERSION`).
pub fn host_glibc_verdict() -> std::result::Result<(), String> {
    let out = std::process::Command::new("getconf").arg("GNU_LIBC_VERSION").output().ok().filter(|o| o.status.success());
    glibc_verdict(out.and_then(|o| parse_glibc(&String::from_utf8_lossy(&o.stdout))))
}

/// One host's archive in the pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub host: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// What `qemu-pin.txt` names; `commit` and `assets` are empty while nothing is released.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub release: String,
    pub qemu: String,
    pub commit: String,
    pub assets: Vec<Asset>,
}

impl Pin {
    /// The archive for `host`, when the release has one.
    pub fn asset_for(&self, host: Host) -> Option<&Asset> {
        let key = host_key(host)?;
        self.assets.iter().find(|a| a.host == key)
    }
}

/// The pin's name for `host`: the hosts software mode runs on (no hypervisor, so Linux).
pub fn host_key(host: Host) -> Option<&'static str> {
    match (host.os, host.arch) {
        ("linux", "x64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn one_component(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Parses a pin file: `release` and `qemu` are required; `commit` (40 lowercase hex digits) and
/// `asset`s come together or not at all; every digest is 64 lowercase hex digits; no host
/// appears twice.
pub fn parse_pin(text: &str) -> Result<Pin> {
    let bad = |what: String| Error::Manifest(format!("qemu-pin.txt: {what}"));
    let lines: Vec<(&str, &str)> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let get = |key: &str| lines.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned());
    let release = get("release").filter(|v| !v.is_empty()).ok_or_else(|| bad("no release".into()))?;
    if !one_component(&release) {
        return Err(bad(format!("release {release:?} is not a tag name")));
    }
    let qemu = get("qemu").filter(|v| !v.is_empty()).ok_or_else(|| bad("no qemu version".into()))?;
    let commit = get("commit").unwrap_or_default();
    let mut assets: Vec<Asset> = Vec::new();
    for (_, v) in lines.iter().filter(|(k, _)| *k == "asset") {
        let f: Vec<&str> = v.split_whitespace().collect();
        let [host, file, size, sha256] = f.as_slice() else {
            return Err(bad(format!("asset {v:?}: expected `<host> <file> <size> <sha256>`")));
        };
        if !hex64(sha256) {
            return Err(bad(format!("asset {host}: sha256 is 64 lowercase hex digits")));
        }
        if !one_component(file) {
            return Err(bad(format!("asset {host}: {file:?} is not a file name")));
        }
        let size = size.parse().map_err(|_| bad(format!("asset {host}: size is not a number")))?;
        if assets.iter().any(|a| a.host == *host) {
            return Err(bad(format!("asset {host} appears twice")));
        }
        assets.push(Asset { host: (*host).to_owned(), file: (*file).to_owned(), size, sha256: (*sha256).to_owned() });
    }
    if assets.is_empty() != commit.is_empty() {
        return Err(bad("commit and asset go together: both or neither".into()));
    }
    if !commit.is_empty() && !(commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) {
        return Err(bad("commit is 40 lowercase hex digits".into()));
    }
    Ok(Pin { release, qemu, commit, assets })
}

/// The pin compiled in.
pub fn pin() -> Result<Pin> {
    parse_pin(PIN)
}

/// The release server: [`BASE_URL_ENV`], else [`RELEASES_URL`]; ends in `/`.
pub fn base_url() -> String {
    match std::env::var(BASE_URL_ENV) {
        Ok(b) if !b.is_empty() => {
            if b.ends_with('/') {
                b
            } else {
                b + "/"
            }
        }
        _ => RELEASES_URL.to_owned(),
    }
}

/// The download of `asset` from `pin`'s release under `base` (ending in `/`).
pub fn download(pin: &Pin, asset: &Asset, base: &str) -> Download {
    Download {
        path: asset.file.clone(),
        revision: Revision::default(),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("{base}{}/{}", pin.release, asset.file),
        size: asset.size,
        sha1: String::new(),
    }
}

/// The newest installed prebuilt QEMU under `sdk_root` (tags sort by date), if any.
pub fn installed(sdk_root: &Path) -> Option<PathBuf> {
    let mut tags: Vec<String> = std::fs::read_dir(sdk_root.join("simee/qemu"))
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && sdk_root.join("simee/qemu").join(n).join(BINARY).is_file())
        .collect();
    tags.sort();
    tags.pop().map(|t| dir(sdk_root, &t).join(BINARY))
}

/// `<sdk>/simee/qemu/<release>`.
pub fn dir(sdk_root: &Path, release: &str) -> PathBuf {
    sdk_root.join("simee/qemu").join(release)
}

impl Sdk {
    /// The installed prebuilt QEMU of `pin`'s release, when there is one.
    pub fn installed_qemu(&self, pin: &Pin) -> Option<PathBuf> {
        let bin = dir(self.root(), &pin.release).join(BINARY);
        bin.is_file().then_some(bin)
    }

    /// Installs `pin`'s archive for `host`: [`UNAVAILABLE`] when the pin has none, else fetched,
    /// checked against the pin's size and SHA-256, unpacked and moved into
    /// `<sdk>/simee/qemu/<release>` whole. Returns the binary's path; an install already there is
    /// kept.
    pub fn install_qemu(&self, pin: &Pin, host: Host, base: &str) -> Result<PathBuf> {
        let asset = pin.asset_for(host).ok_or_else(|| Error::Command(UNAVAILABLE.to_owned()))?;
        // One install at a time: the partial download and the unpack directory are shared state.
        let _lock = self.lock_package(PACKAGE)?;
        if let Some(bin) = self.installed_qemu(pin) {
            return Ok(bin);
        }
        let d = download(pin, asset, base);
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        // The hash keeps two pins of the same file name apart.
        let part = dl.join(format!("{}-{}.part", &asset.sha256[..16], asset.file));
        self.fetch_checked(&d, &asset.sha256, &part)?;
        self.check_canceled()?;
        self.say(&format!("unpacking {}", asset.file));
        let root = dir(self.root(), &pin.release);
        let parent = root.parent().expect("a directory under simee/qemu");
        std::fs::create_dir_all(parent).map_err(io(parent))?;
        let tmp = parent.join(format!(".unpack-{}", stage::unique()));
        std::fs::create_dir_all(&tmp).map_err(io(&tmp))?;
        let status = self.run(std::process::Command::new("tar").arg("-xzf").arg(&part).arg("-C").arg(&tmp))?;
        let _ = std::fs::remove_file(&part);
        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(Error::Command(format!("tar of {} failed ({status})", asset.file)));
        }
        // The tree sits at the archive's root, or under one top directory.
        let tree = if tmp.join(BINARY).is_file() {
            tmp.clone()
        } else {
            let mut dirs = std::fs::read_dir(&tmp).map_err(io(&tmp))?.flatten().map(|e| e.path()).filter(|p| p.is_dir());
            match (dirs.next(), dirs.next()) {
                (Some(d), None) if d.join(BINARY).is_file() => d,
                _ => {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return Err(Error::Command(format!("{} holds no {BINARY}", asset.file)));
                }
            }
        };
        let _ = std::fs::remove_dir_all(&root);
        let moved = std::fs::rename(&tree, &root).map_err(io(&root));
        let _ = std::fs::remove_dir_all(&tmp);
        moved?;
        Ok(root.join(BINARY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "93bd3103388cd6b896238a69387d6342759b4116";
    const SHA: &str = "5a8289c7940dc77d3873c81a6c29ba3afe1446fc9d36e77fa1658cdbecb84b22";
    const LINUX: Host = Host { os: "linux", arch: "x64" };

    fn text(extra: &str) -> String {
        format!("release=simee-2026.12.20\nqemu=11.1.3\n{extra}")
    }

    #[test]
    fn the_pin_in_the_tree_parses_and_names_both_linux_hosts() {
        let p = pin().expect("qemu-pin.txt parses");
        assert_eq!((p.release.as_str(), p.qemu.as_str()), ("simee-2026.12.19", "11.1.3"));
        for (host, key) in [(LINUX, "linux-x86_64"), (Host { os: "linux", arch: "aarch64" }, "linux-arm64")] {
            let a = p.asset_for(host).unwrap_or_else(|| panic!("no asset for {key}"));
            assert_eq!(a.file, format!("qemu-{}-{}-{key}.tar.gz", p.qemu, p.release));
        }
        assert!(p.asset_for(Host { os: "macosx", arch: "aarch64" }).is_none(), "software mode is Linux");
    }

    #[test]
    fn the_hosts_glibc_decides_whether_the_prebuilt_qemu_can_run() {
        assert_eq!(parse_glibc("glibc 2.35\n"), Some((2, 35)));
        assert_eq!(parse_glibc("glibc 2.39"), Some((2, 39)));
        assert_eq!(parse_glibc("musl"), None);
        assert!(glibc_verdict(Some((2, 35))).is_ok() && glibc_verdict(Some((2, 40))).is_ok() && glibc_verdict(Some((3, 0))).is_ok());
        let old = glibc_verdict(Some((2, 31))).expect_err("2.31 is too old");
        assert!(old.contains("glibc 2.35 or newer") && old.contains("glibc 2.31") && old.contains("qemu-build.sh"), "{old}");
        assert!(glibc_verdict(None).expect_err("unreadable").contains("could not be read"));
    }

    #[test]
    fn a_pin_with_archives_parses() {
        let p = parse_pin(&text(&format!("commit={COMMIT}\nasset=linux-x86_64 q.tar.gz 12 {SHA}\n"))).expect("parses");
        assert_eq!(p.asset_for(LINUX).map(|a| a.size), Some(12));
        assert!(p.asset_for(Host { os: "macosx", arch: "aarch64" }).is_none(), "software mode is Linux");
        assert!(p.asset_for(Host { os: "linux", arch: "aarch64" }).is_none(), "no arm64 archive in this fixture");
    }

    #[test]
    fn a_malformed_pin_is_refused() {
        let a = |s: &str| format!("commit={COMMIT}\nasset={s}\n");
        for (what, t) in [
            ("no release", "qemu=11.1.3\n".to_owned()),
            ("no qemu", "release=r\n".to_owned()),
            ("path in the tag", "release=../r\nqemu=1\n".to_owned()),
            ("assets without commit", text(&format!("asset=linux-x86_64 q.tar.gz 1 {SHA}\n"))),
            ("commit without assets", text(&format!("commit={COMMIT}\n"))),
            ("short commit", text(&format!("commit=abc\nasset=linux-x86_64 q.tar.gz 1 {SHA}\n"))),
            ("short sha", text(&a("linux-x86_64 q.tar.gz 1 abc"))),
            ("uppercase sha", text(&a(&format!("linux-x86_64 q.tar.gz 1 {}", SHA.to_uppercase())))),
            ("path in the file", text(&a(&format!("linux-x86_64 ../q.tar.gz 1 {SHA}")))),
            ("size not a number", text(&a(&format!("linux-x86_64 q.tar.gz big {SHA}")))),
            (
                "same host twice",
                text(&format!("commit={COMMIT}\nasset=linux-x86_64 a.tar.gz 1 {SHA}\nasset=linux-x86_64 b.tar.gz 1 {SHA}\n")),
            ),
        ] {
            assert!(parse_pin(&t).is_err(), "{what} should be refused");
        }
    }

    #[test]
    fn a_host_with_no_archive_says_it_is_unavailable_and_names_the_build_script() {
        let dir = std::env::temp_dir().join(format!("emu-sdk-qemu-none-{}", std::process::id()));
        let sdk = Sdk::new(&dir).expect("sdk");
        let err = sdk
            .install_qemu(&pin().expect("pin"), Host { os: "macosx", arch: "aarch64" }, "file:///none/")
            .expect_err("no archive for macOS");
        let msg = err.to_string();
        assert!(msg.contains("no prebuilt QEMU") && msg.contains("qemu-build.sh"), "{msg}");
        assert!(!dir.join("simee").exists(), "nothing is created");
    }

    /// The real release over the network: fetch, verify, install, run `--version`. Run with
    /// `cargo nextest run -p simee-emu-sdk --run-ignored only real_release` on a Linux host.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "downloads about 50 MB from GitHub"]
    fn the_real_release_fetches_verifies_installs_and_runs() {
        let dir = std::env::temp_dir().join(format!("emu-sdk-qemu-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sdk = Sdk::new(&dir).expect("sdk");
        let host = if cfg!(target_arch = "aarch64") { Host { os: "linux", arch: "aarch64" } } else { LINUX };
        let bin = sdk.install_qemu(&pin().expect("pin"), host, &base_url()).expect("installs");
        let out = std::process::Command::new(&bin).arg("--version").output().expect("runs");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.starts_with("QEMU emulator version 11.1"), "{text}");
        eprintln!("{}", text.lines().next().unwrap_or_default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    mod install {
        use super::*;

        /// A release served from `file://<work>/web/<release>/`: one archive holding the tree
        /// (bin, lib, share), at its root or under `top`. Returns the pin, the SDK, the work
        /// directory and the base URL.
        fn served(tag: &str, corrupt_sha: bool, top: Option<&str>) -> (Pin, Sdk, PathBuf, String) {
            let work = std::env::temp_dir().join(format!("emu-sdk-qemu-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&work);
            let release = "simee-2026.12.20";
            let web = work.join("web").join(release);
            let tree = work.join("tree");
            let root = top.map_or(tree.clone(), |t| tree.join(t));
            std::fs::create_dir_all(&web).expect("web");
            for d in ["bin", "lib", "share/qemu"] {
                std::fs::create_dir_all(root.join(d)).expect("tree");
            }
            std::fs::write(root.join("bin/qemu-system-x86_64"), "#!/bin/sh\n").expect("binary");
            std::fs::write(root.join("lib/libx.so"), "x").expect("lib");
            let archive = web.join("q.tar.gz");
            let ok =
                std::process::Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&tree).arg(".").status().expect("tar").success();
            assert!(ok);
            let size = std::fs::metadata(&archive).expect("meta").len();
            let sha = crate::tracing::sha256_file(&archive).expect("sha");
            let sha = if corrupt_sha { SHA.to_owned() } else { sha };
            let pin = parse_pin(&text(&format!("commit={COMMIT}\nasset=linux-x86_64 q.tar.gz {size} {sha}\n"))).expect("pin");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            let base = format!("file://{}/", work.join("web").display());
            (pin, sdk, work, base)
        }

        #[test]
        fn a_verified_archive_installs_the_binary() {
            let (pin, sdk, work, base) = served("ok", false, None);
            let bin = sdk.install_qemu(&pin, LINUX, &base).expect("installs");
            assert_eq!(bin, dir(sdk.root(), &pin.release).join(BINARY));
            assert!(bin.is_file());
            let root = dir(sdk.root(), &pin.release);
            assert!(root.join("lib/libx.so").is_file() && root.join("share/qemu").is_dir(), "the whole tree is installed");
            assert_eq!(sdk.installed_qemu(&pin), Some(bin.clone()));
            assert_eq!(installed(sdk.root()), Some(bin.clone()), "emu finds it without the pin");
            assert_eq!(sdk.install_qemu(&pin, LINUX, &base).expect("again"), bin, "an install is kept");
            let _ = std::fs::remove_dir_all(work);
        }

        #[test]
        fn an_archive_with_one_top_directory_installs_too() {
            let (pin, sdk, work, base) = served("top", false, Some("qemu-11.1.3"));
            let bin = sdk.install_qemu(&pin, LINUX, &base).expect("installs");
            assert!(bin.is_file());
            let _ = std::fs::remove_dir_all(work);
        }

        #[test]
        fn the_download_url_is_base_release_file() {
            let (pin, _sdk, work, _) = served("url", false, None);
            let d = download(&pin, &pin.assets[0], "https://mirror.test/dl/");
            assert_eq!(d.url, "https://mirror.test/dl/simee-2026.12.20/q.tar.gz");
            assert!(RELEASES_URL.starts_with("https://github.com/auto-mobile-oss/qemu/releases/download/"));
            let _ = std::fs::remove_dir_all(work);
        }

        #[test]
        fn two_concurrent_installs_both_end_with_the_binary() {
            let (pin, sdk, work, base) = served("race", false, None);
            let (pin, sdk, base) = (std::sync::Arc::new(pin), std::sync::Arc::new(sdk), std::sync::Arc::new(base));
            let bins: Vec<PathBuf> = (0..2)
                .map(|_| {
                    let (pin, sdk, base) = (pin.clone(), sdk.clone(), base.clone());
                    std::thread::spawn(move || sdk.install_qemu(&pin, LINUX, &base).expect("installs"))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|t| t.join().expect("thread"))
                .collect();
            assert_eq!(bins[0], bins[1]);
            assert!(bins[0].is_file());
            let left: Vec<_> = std::fs::read_dir(dir(sdk.root(), &pin.release).parent().expect("parent")).expect("dir").flatten().collect();
            assert_eq!(left.len(), 1, "no unpack directory is left behind: {left:?}");
            let _ = std::fs::remove_dir_all(work);
        }

        #[test]
        fn an_archive_off_the_pin_is_deleted_and_never_unpacked() {
            let (pin, sdk, work, base) = served("bad", true, None);
            let err = sdk.install_qemu(&pin, LINUX, &base).expect_err("sha mismatch");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            assert!(sdk.installed_qemu(&pin).is_none());
            assert!(!sdk.downloads().join(format!("{}-q.tar.gz.part", &SHA[..16])).exists(), "the bad download is deleted");
            let _ = std::fs::remove_dir_all(work);
        }
    }
}
