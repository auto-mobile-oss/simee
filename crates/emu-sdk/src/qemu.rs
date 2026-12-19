//! A prebuilt, patched `qemu-system-x86_64` for software mode (#4397), fetched instead of built
//! with `scripts/qemu-build.sh`.
//!
//! `qemu-pin.txt` names a release, where its archives are served from and, per host, an archive
//! pinned by size and SHA-256. [`Sdk::install_qemu`] downloads it through the resumable download,
//! deletes it if the size or SHA-256 differs from the pin (it is never unpacked then), unpacks it
//! beside the SDK in `<sdk>/simee/qemu/<release>` and checks the binary is there. While the pin
//! names no archive for the host (nothing is published yet), the error says so and names the build
//! script: [`Error::Command`] with [`UNAVAILABLE`].
use std::path::{Path, PathBuf};

use crate::{Download, Error, Host, Result, Revision, Sdk, io, stage};

/// The text of `qemu-pin.txt`.
const PIN: &str = include_str!("../qemu-pin.txt");
/// The package name installs lock and are recorded under.
pub const PACKAGE: &str = "simee;qemu";
/// The binary an archive holds, relative to its root.
pub const BINARY: &str = "bin/qemu-system-x86_64";
/// What a fetch says while the pin has no archive for the host.
pub const UNAVAILABLE: &str =
    "no prebuilt QEMU is published for this host yet: build one with scripts/qemu-build.sh (export EMU_QEMU=$(scripts/qemu-build.sh))";

/// One host's archive in the pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub host: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// What `qemu-pin.txt` names; `base` and `assets` are empty while nothing is published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub release: String,
    pub qemu: String,
    pub base: String,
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

/// Parses a pin file: `release` and `qemu` are required; `base` (ending in `/`) and `asset`s come
/// together or not at all; every digest is 64 lowercase hex digits; no host appears twice.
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
    let base = get("base").unwrap_or_default();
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
    if assets.is_empty() != base.is_empty() {
        return Err(bad("base and asset go together: both or neither".into()));
    }
    if !base.is_empty() && !base.ends_with('/') {
        return Err(bad("base ends in /".into()));
    }
    Ok(Pin { release, qemu, base, assets })
}

/// The pin compiled in.
pub fn pin() -> Result<Pin> {
    parse_pin(PIN)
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
    pub fn install_qemu(&self, pin: &Pin, host: Host) -> Result<PathBuf> {
        let asset = pin.asset_for(host).ok_or_else(|| Error::Command(UNAVAILABLE.to_owned()))?;
        // One install at a time: the partial download and the unpack directory are shared state.
        let _lock = self.lock_package(PACKAGE)?;
        if let Some(bin) = self.installed_qemu(pin) {
            return Ok(bin);
        }
        let url = format!("{}{}", pin.base, asset.file);
        let d = Download {
            path: asset.file.clone(),
            revision: Revision::default(),
            api_level: None,
            tags: Vec::new(),
            channel: "stable".into(),
            url,
            size: asset.size,
            sha1: String::new(),
        };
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
        if !tmp.join(BINARY).is_file() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(Error::Command(format!("{} holds no {BINARY}", asset.file)));
        }
        let _ = std::fs::remove_dir_all(&root);
        std::fs::rename(&tmp, &root).map_err(io(&root))?;
        Ok(root.join(BINARY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "5a8289c7940dc77d3873c81a6c29ba3afe1446fc9d36e77fa1658cdbecb84b22";
    const LINUX: Host = Host { os: "linux", arch: "x64" };

    fn text(extra: &str) -> String {
        format!("release=qemu-11.1.3-1\nqemu=11.1.3\n{extra}")
    }

    #[test]
    fn the_pin_in_the_tree_parses_and_publishes_nothing_yet() {
        let p = pin().expect("qemu-pin.txt parses");
        assert!(p.assets.is_empty() && p.base.is_empty(), "{p:?}: fill in base and asset together");
        assert_eq!(p.qemu, "11.1.3");
    }

    #[test]
    fn a_pin_with_archives_parses() {
        let p = parse_pin(&text(&format!("base=https://example.test/dl/\nasset=linux-x86_64 q.tar.gz 12 {SHA}\n"))).expect("parses");
        assert_eq!(p.asset_for(LINUX).map(|a| a.size), Some(12));
        assert!(p.asset_for(Host { os: "macosx", arch: "aarch64" }).is_none(), "software mode is Linux");
        assert!(p.asset_for(Host { os: "linux", arch: "aarch64" }).is_none(), "no arm64 archive in this pin");
    }

    #[test]
    fn a_malformed_pin_is_refused() {
        let a = |s: &str| format!("base=https://x/\nasset={s}\n");
        for (what, t) in [
            ("no release", "qemu=11.1.3\n".to_owned()),
            ("no qemu", "release=r\n".to_owned()),
            ("path in the tag", "release=../r\nqemu=1\n".to_owned()),
            ("assets without base", text(&format!("asset=linux-x86_64 q.tar.gz 1 {SHA}\n"))),
            ("base without assets", text("base=https://x/\n")),
            ("base without a slash", text(&format!("base=https://x\nasset=linux-x86_64 q.tar.gz 1 {SHA}\n"))),
            ("short sha", text(&a("linux-x86_64 q.tar.gz 1 abc"))),
            ("uppercase sha", text(&a(&format!("linux-x86_64 q.tar.gz 1 {}", SHA.to_uppercase())))),
            ("path in the file", text(&a(&format!("linux-x86_64 ../q.tar.gz 1 {SHA}")))),
            ("size not a number", text(&a(&format!("linux-x86_64 q.tar.gz big {SHA}")))),
            (
                "same host twice",
                text(&format!("base=https://x/\nasset=linux-x86_64 a.tar.gz 1 {SHA}\nasset=linux-x86_64 b.tar.gz 1 {SHA}\n")),
            ),
        ] {
            assert!(parse_pin(&t).is_err(), "{what} should be refused");
        }
    }

    #[test]
    fn an_unpublished_pin_says_it_is_unavailable_and_names_the_build_script() {
        let dir = std::env::temp_dir().join(format!("emu-sdk-qemu-none-{}", std::process::id()));
        let sdk = Sdk::new(&dir).expect("sdk");
        let err = sdk.install_qemu(&pin().expect("pin"), LINUX).expect_err("nothing is published");
        let msg = err.to_string();
        assert!(msg.contains("no prebuilt QEMU") && msg.contains("scripts/qemu-build.sh"), "{msg}");
        assert!(!dir.join("simee").exists(), "nothing is created");
    }

    #[cfg(unix)]
    mod install {
        use super::*;

        /// A pin served from `file://` with one archive holding the binary; returns it and the SDK.
        fn served(tag: &str, corrupt_sha: bool) -> (Pin, Sdk, PathBuf) {
            let work = std::env::temp_dir().join(format!("emu-sdk-qemu-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&work);
            let web = work.join("web");
            let tree = work.join("tree/bin");
            std::fs::create_dir_all(&web).expect("web");
            std::fs::create_dir_all(&tree).expect("tree");
            std::fs::write(tree.join("qemu-system-x86_64"), "#!/bin/sh\n").expect("binary");
            let archive = web.join("q.tar.gz");
            let ok = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(work.join("tree"))
                .arg("bin")
                .status()
                .expect("tar")
                .success();
            assert!(ok);
            let size = std::fs::metadata(&archive).expect("meta").len();
            let sha = crate::tracing::sha256_file(&archive).expect("sha");
            let sha = if corrupt_sha { SHA.to_owned() } else { sha };
            let pin =
                parse_pin(&text(&format!("base=file://{}/\nasset=linux-x86_64 q.tar.gz {size} {sha}\n", web.display()))).expect("pin");
            let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
            sdk.quiet = true;
            (pin, sdk, work)
        }

        #[test]
        fn a_verified_archive_installs_the_binary() {
            let (pin, sdk, work) = served("ok", false);
            let bin = sdk.install_qemu(&pin, LINUX).expect("installs");
            assert_eq!(bin, dir(sdk.root(), &pin.release).join(BINARY));
            assert!(bin.is_file());
            assert_eq!(sdk.installed_qemu(&pin), Some(bin.clone()));
            assert_eq!(sdk.install_qemu(&pin, LINUX).expect("again"), bin, "an install is kept");
            let _ = std::fs::remove_dir_all(work);
        }

        #[test]
        fn two_concurrent_installs_both_end_with_the_binary() {
            let (pin, sdk, work) = served("race", false);
            let (pin, sdk) = (std::sync::Arc::new(pin), std::sync::Arc::new(sdk));
            let bins: Vec<PathBuf> = (0..2)
                .map(|_| {
                    let (pin, sdk) = (pin.clone(), sdk.clone());
                    std::thread::spawn(move || sdk.install_qemu(&pin, LINUX).expect("installs"))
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
            let (pin, sdk, work) = served("bad", true);
            let err = sdk.install_qemu(&pin, LINUX).expect_err("sha mismatch");
            assert!(matches!(err, Error::Verify { what: "sha256", .. }), "{err}");
            assert!(sdk.installed_qemu(&pin).is_none());
            assert!(!sdk.downloads().join(format!("{}-q.tar.gz.part", &SHA[..16])).exists(), "the bad download is deleted");
            let _ = std::fs::remove_dir_all(work);
        }
    }
}
