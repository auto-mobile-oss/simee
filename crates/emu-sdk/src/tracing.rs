//! `libtracing_perfetto.so`, the native library of `androidx.tracing:tracing-perfetto-binary`.
//!
//! An app that bundles Compose's `runtime-tracing` (Compose up to 1.12) without that artifact
//! can't name its composables until the library is pushed to it; `ui_updates {source: "trace"}`
//! does that, from `<sdk>/simee/tracing-perfetto/<version>/<abi>/`. The library is Apache-2.0 on
//! Google's Maven, a 3 to 4 MB file per ABI inside an AAR. It is fetched only when the user asks
//! (`emu -provision-tracing <version>`), from a version pinned here with the AAR's size and
//! SHA-256: the app checks the library against hashes it knows, so a version it didn't ask for
//! is no use, and an archive that differs from the pin is never unpacked.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::Digest as _;

use crate::{Download, Error, Result, Revision, Sdk, TempDir, io, replace_dir, stage};

/// Google's Maven repository.
pub const MAVEN_URL: &str = "https://dl.google.com/android/maven2/";
/// The Maven coordinates of the artifact.
const ARTIFACT: &str = "androidx/tracing/tracing-perfetto-binary";
/// The library's file name, in the AAR and where it is kept.
pub const LIBRARY: &str = "libtracing_perfetto.so";
/// What simee records inside an install it made.
const MARKER: &str = ".simee-tracing";
/// The ABIs the AAR holds under `jni/`; an install keeps these.
pub const ABIS: &[&str] = &["arm64-v8a", "armeabi-v7a", "x86", "x86_64"];
/// The ABIs of the emulators simee boots: a missing one is an archive that isn't the pinned one.
const REQUIRED_ABIS: &[&str] = &["arm64-v8a", "x86_64"];

/// A version of the artifact: its AAR's size and SHA-256 (the `.aar.sha256` Google's Maven
/// publishes says the same).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub version: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The versions simee fetches: the ones Compose's `runtime-tracing` asks for.
pub const PINNED: &[Pinned] = &[
    Pinned { version: "1.0.0", size: 4_340_343, sha256: "e36809d054202758488687ec60ed81a3cbd87bd027a87f05aa3f64451e6d3098" },
    Pinned { version: "1.0.1", size: 4_147_855, sha256: "e42bb39e5aa180299d94ba230011371bb4b2f6234afda44a0a2e6f830751d4c6" },
];

/// The Maven repository to fetch from: `$SIMEE_MAVEN_BASE_URL` (a mirror, or `file://` offline),
/// else [`MAVEN_URL`]. The archive is checked against the pin whichever it is.
pub fn maven_base() -> String {
    match std::env::var("SIMEE_MAVEN_BASE_URL") {
        Ok(base) if !base.is_empty() => {
            if base.ends_with('/') {
                base
            } else {
                base + "/"
            }
        }
        _ => MAVEN_URL.to_owned(),
    }
}

/// `<sdk>/simee/tracing-perfetto`: one directory per version.
pub fn root(sdk_root: &Path) -> PathBuf {
    sdk_root.join("simee").join("tracing-perfetto")
}

/// `<sdk>/simee/tracing-perfetto/<version>`: one directory per ABI.
pub fn dir(sdk_root: &Path, version: &str) -> PathBuf {
    root(sdk_root).join(version)
}

/// The installed library of `version` for `abi`.
pub fn library(sdk_root: &Path, version: &str, abi: &str) -> Option<PathBuf> {
    let p = dir(sdk_root, version).join(abi).join(LIBRARY);
    p.is_file().then_some(p)
}

/// Whether `version` is installed: every required ABI's library is there.
pub fn installed(sdk_root: &Path, version: &str) -> bool {
    REQUIRED_ABIS.iter().all(|abi| library(sdk_root, version, abi).is_some())
}

/// The pinned `version`, or an error naming the pinned ones.
pub fn pinned(version: &str) -> Result<Pinned> {
    PINNED.iter().find(|p| p.version == version).copied().ok_or_else(|| {
        let known: Vec<&str> = PINNED.iter().map(|p| p.version).collect();
        Error::Command(format!(
            "libtracing_perfetto.so {version} isn't one simee fetches (it has {}); the app's `requiredVersion` says which it needs",
            known.join(", ")
        ))
    })
}

/// What a request for a version resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub pin: Pinned,
    /// The AAR's URL under `base`.
    pub url: String,
}

/// The AAR of `version` under the Maven repository `base` (ending in `/`).
pub fn resolve(version: &str, base: &str) -> Result<Plan> {
    let pin = pinned(version)?;
    Ok(Plan { pin, url: format!("{base}{ARTIFACT}/{version}/tracing-perfetto-binary-{version}.aar") })
}

/// Lowercase hex SHA-256 of a file, streamed.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        h.update(&buf[..n]);
    }
}

impl Sdk {
    /// Fetches the AAR `plan` names (resuming a partial download), checks its size and SHA-256
    /// against the pin (a bad archive is deleted), unpacks `jni/<abi>/libtracing_perfetto.so` for
    /// each ABI into `<sdk>/simee/tracing-perfetto/<version>` and deletes the archive. Returns
    /// that directory. An install of the version is replaced whole.
    pub fn install_tracing_perfetto(&self, plan: &Plan) -> Result<PathBuf> {
        let pin = plan.pin;
        let d = Download {
            path: "androidx.tracing:tracing-perfetto-binary".into(),
            revision: Revision::default(),
            api_level: None,
            tags: Vec::new(),
            channel: "stable".into(),
            url: plan.url.clone(),
            size: pin.size,
            sha1: String::new(),
        };
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}.part", d.file_name()));
        self.fetch_archive(&d, &part)?;
        let got = std::fs::metadata(&part).map_err(io(&part))?.len();
        if got != pin.size {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "size", expected: pin.size.to_string(), got: got.to_string() });
        }
        self.say(&format!("verifying {}", d.file_name()));
        let sha = sha256_file(&part).map_err(io(&part))?;
        if sha != pin.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "sha256", expected: pin.sha256.to_owned(), got: sha });
        }

        let members = self.archive_members(&part)?;
        let tmp = TempDir(dl.join(format!("tracing-{}", stage::unique())));
        let top = tmp.0.join(pin.version);
        for abi in ABIS {
            let member = format!("jni/{abi}/{LIBRARY}");
            if !members.contains(&member) {
                if REQUIRED_ABIS.contains(abi) {
                    return Err(Error::Command(format!("{} has no {member}", part.display())));
                }
                continue;
            }
            let out = top.join(abi);
            std::fs::create_dir_all(&out).map_err(io(&out))?;
            self.unzip_member(&part, &member, &out.join(LIBRARY))?;
        }
        let marker = top.join(MARKER);
        let text = format!("version={}\nsha256={}\nurl={}\n", pin.version, pin.sha256, plan.url);
        std::fs::write(&marker, text).map_err(io(&marker))?;

        let dest = dir(&self.root, pin.version);
        replace_dir(&top, &dest, &dl)?;
        let _ = std::fs::remove_file(&part);
        Ok(dest)
    }

    /// Unzips one member to `out` (`unzip -p`).
    fn unzip_member(&self, archive: &Path, member: &str, out: &Path) -> Result<()> {
        let file = std::fs::File::create(out).map_err(io(out))?;
        let status = Command::new(&self.unzip)
            .arg("-p")
            .arg(archive)
            .arg(member)
            .stdout(Stdio::from(file))
            .status()
            .map_err(|e| self.tool_error(&self.unzip, e))?;
        if !status.success() {
            return Err(Error::Command(format!("unzip of {member} from {} failed ({status})", archive.display())));
        }
        Ok(())
    }
}
