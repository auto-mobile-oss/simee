//! `adb` for arm64 Linux, where Google publishes no platform-tools.
//!
//! simee builds `adb` and `fastboot` from AOSP's platform-tools sources (CI,
//! `.github/workflows/adb-arm64.yml`, `scripts/adb-build.sh`), statically linked, and publishes the
//! archive as a simee release asset. `emu -provision` installs it as the `platform-tools` package,
//! so staging, the rollback copy and the history work as they do for Google's archive. Google's
//! archive always wins: this applies only to a host whose manifest has none. The archive is pinned
//! by size and SHA-256 in `adb-pin.txt`; one that differs is deleted, never unpacked.
use std::path::{Path, PathBuf};

use crate::{Download, Error, Host, Manifest, Result, Revision, Sdk, install_dir, io, tracing};

/// The repository package this build stands in for.
pub const PACKAGE: &str = "platform-tools";
/// Where simee's releases are served from.
pub const RELEASES_URL: &str = "https://github.com/auto-mobile-oss/simee/releases/download/";

/// The text of `adb-pin.txt`.
const PIN: &str = include_str!("../adb-pin.txt");

/// The build the pin names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub version: Revision,
    pub android_tools: String,
    pub release: String,
    pub asset: String,
    pub size: u64,
    pub sha256: String,
    pub sha1: String,
}

/// Parses a pin file. `Ok(None)` while no build is published (empty `sha256`); an error for a
/// file that is malformed.
pub fn parse_pin(text: &str) -> Result<Option<Pin>> {
    let get = |key: &str| -> String {
        text.lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default()
    };
    let need = |key: &str| {
        let v = get(key);
        if v.is_empty() { Err(Error::Manifest(format!("adb-pin.txt: no {key}"))) } else { Ok(v) }
    };
    let version: Revision = need("version")?.parse()?;
    let sha256 = get("sha256");
    if sha256.is_empty() {
        return Ok(None);
    }
    let bad = |what: &str| Error::Manifest(format!("adb-pin.txt: {what}"));
    let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let sha1 = need("sha1")?;
    if !hex(&sha256, 64) || !hex(&sha1, 40) {
        return Err(bad("sha256 and sha1 are lowercase hex of 64 and 40 digits"));
    }
    let size = need("size")?.parse().map_err(|_| bad("size is not a number"))?;
    Ok(Some(Pin { version, android_tools: need("android_tools")?, release: need("release")?, asset: need("asset")?, size, sha256, sha1 }))
}

/// The pin compiled in.
pub fn pin() -> Result<Option<Pin>> {
    parse_pin(PIN)
}

/// Whether Google's repository has no `adb` for `host` and simee builds one: arm64 Linux.
pub fn builds_for(host: Host) -> bool {
    host == (Host { os: "linux", arch: "aarch64" })
}

/// The release server: `$SIMEE_ADB_BASE_URL` (a mirror, or `file://` offline), else
/// [`RELEASES_URL`]. The archive is checked against the pin whichever it is.
pub fn base_url() -> String {
    match std::env::var("SIMEE_ADB_BASE_URL") {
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

/// The download of `pin` under `base` (ending in `/`).
pub fn download(pin: &Pin, base: &str) -> Download {
    Download {
        path: PACKAGE.into(),
        revision: pin.version,
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("{base}{}/{}", pin.release, pin.asset),
        size: pin.size,
        sha1: pin.sha1.clone(),
    }
}

/// The `platform-tools` download for `host`: Google's newest stable archive when it has one, else
/// on arm64 Linux simee's pinned build. Any other host without one gets the manifest's error, and
/// so does arm64 Linux while the pin names no published build.
pub fn resolve(manifest: &Manifest, host: Host, pin: Option<&Pin>, base: &str) -> Result<Download> {
    match manifest.resolve(PACKAGE, host) {
        Err(e @ Error::NoArchive(..)) if builds_for(host) => match pin {
            Some(p) => Ok(download(p, base)),
            None => Err(e),
        },
        r => r,
    }
}

impl Sdk {
    /// Installs the pinned build `d` ([`download`]): fetched (resuming a partial download),
    /// checked against `pin`'s size and SHA-256 (a bad archive is deleted), then installed like any
    /// package (sha1 too, stage, apply, rollback copy, history).
    pub fn install_adb(&self, d: &Download, pin: &Pin) -> Result<PathBuf> {
        self.install_adb_inner(d, pin, false).map(|p| p.unwrap_or_default())
    }

    /// [`Sdk::install_adb`] for a first install: `None`, replacing nothing, when the package
    /// appeared while this run fetched it (see [`Sdk::install_new`]).
    pub fn install_adb_new(&self, d: &Download, pin: &Pin) -> Result<Option<PathBuf>> {
        self.install_adb_inner(d, pin, true)
    }

    fn install_adb_inner(&self, d: &Download, pin: &Pin, only_new: bool) -> Result<Option<PathBuf>> {
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}.part", d.file_name()));
        // The package lock covers the fetch too: two runs resuming into one `.part` would corrupt
        // it and fail the SHA-256 check.
        let _lock = self.lock_package(&d.path)?;
        if only_new && self.is_installed(&install_dir(&d.path)) {
            return Ok(None);
        }
        self.fetch_archive(d, &part)?;
        let got = std::fs::metadata(&part).map_err(io(&part))?.len();
        if got != pin.size {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "size", expected: pin.size.to_string(), got: got.to_string() });
        }
        self.say(&format!("verifying {}", d.file_name()));
        let sha = tracing::sha256_file(&part).map_err(io(&part))?;
        if sha != pin.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "sha256", expected: pin.sha256.clone(), got: sha });
        }
        let staged = self.stage_locked(d, false, |_| Ok(()))?;
        if only_new && self.is_installed(&install_dir(&d.path)) {
            return Ok(None);
        }
        Ok(Some(self.apply_locked(&staged, "install")?.dest))
    }
}

/// The installed `adb`, when the SDK's platform-tools has one.
pub fn executable(sdk_root: &Path) -> Option<PathBuf> {
    let p = sdk_root.join(PACKAGE).join("adb");
    p.is_file().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "version=37.0.3\nandroid_tools=37.0.3\nrelease=adb-37.0.3\nasset=a.zip\nsize=12\nsha256=";

    fn full() -> String {
        format!("{FULL}{}\nsha1={}\n", "ab".repeat(32), "cd".repeat(20))
    }

    #[test]
    fn the_compiled_in_pin_parses() {
        pin().expect("adb-pin.txt is well formed");
    }

    #[test]
    fn an_unpublished_pin_is_none_and_a_published_one_parses() {
        assert_eq!(parse_pin("# c\nversion=37.0.3\nsha256=\n").expect("unpublished"), None);
        let p = parse_pin(&full()).expect("parse").expect("published");
        assert_eq!((p.version.to_string().as_str(), p.size, p.asset.as_str()), ("37.0.3", 12, "a.zip"));
        assert_eq!(download(&p, "https://x/").url, "https://x/adb-37.0.3/a.zip");
    }

    #[test]
    fn a_malformed_pin_is_an_error() {
        assert!(parse_pin("sha256=ab\n").is_err(), "no version");
        assert!(parse_pin(&full().replace("sha1=", "sha1=zz")).is_err(), "bad sha1");
        assert!(parse_pin(&full().replace("size=12", "size=big")).is_err(), "bad size");
        assert!(parse_pin(&full().replace("asset=a.zip\n", "")).is_err(), "no asset");
    }

    #[test]
    fn only_arm64_linux_builds() {
        assert!(builds_for(Host { os: "linux", arch: "aarch64" }));
        assert!(!builds_for(Host { os: "linux", arch: "x64" }));
        assert!(!builds_for(Host::MACOS_ARM64));
    }
}
