//! The native half, built from the source this crate carries by the user's own Xcode the first time it is needed, and again
//! when Xcode, the iOS runtime or simee changes: each gets a directory of its own, named for all three.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use emu_hostart::launch::{self, Leftovers};
use emu_hostart::lock;
use sha2::{Digest as _, Sha256};
use sim_core::host_test::Ending;

use crate::{Error, Result};

const SOURCES: [(&str, &str); 12] = [
    ("app.h", include_str!("../native/app.h")),
    ("names.h", include_str!("../native/names.h")),
    ("info.plist", include_str!("../native/info.plist")),
    ("launch.c", include_str!("../native/launch.c")),
    ("compiler.c", include_str!("../native/compiler.c")),
    ("ports.c", include_str!("../native/ports.c")),
    ("dns.c", include_str!("../native/dns.c")),
    ("trustd.c", include_str!("../native/trustd.c")),
    ("frames.m", include_str!("../native/frames.m")),
    ("stand_ins.m", include_str!("../native/stand_ins.m")),
    ("steps.m", include_str!("../native/steps.m")),
    ("unavailable.m", include_str!("../native/unavailable.m")),
];

/// The oldest simulator the libraries load on.
const TARGET: &str = "arm64-apple-ios18.0-simulator";
/// How long one compiler run may take, on a busy Mac.
const COMPILE: Duration = Duration::from_secs(300);

/// The built files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    pub launcher: PathBuf,
    /// Put into the app.
    pub library: PathBuf,
    /// Put into the runtime's shader compiler.
    pub compiler_library: PathBuf,
    /// Put into the runtime's trustd.
    pub trust_library: PathBuf,
}

impl Native {
    fn at(dir: &Path) -> Native {
        Native {
            launcher: dir.join("simee-host-app"),
            library: dir.join("app.dylib"),
            compiler_library: dir.join("compiler.dylib"),
            trust_library: dir.join("trustd.dylib"),
        }
    }

    fn is_built(&self) -> bool {
        [&self.launcher, &self.library, &self.compiler_library, &self.trust_library].iter().all(|f| f.is_file())
    }
}

/// How the compilers are started, and what names their Xcode.
pub struct Toolchain<'a> {
    /// `xcrun`. Its environment is cleared but for what the build needs.
    pub xcrun: &'a dyn Fn() -> Command,
    /// The Xcode simee uses.
    pub developer_dir: String,
    /// The Xcode's directory and build.
    pub identity: String,
}

/// The Xcode that simee uses. An error says how to get one.
pub fn xcode() -> Result<Toolchain<'static>> {
    let dir = sim_apple_tooling::xcode_host::developer_dir()
        .map_err(|e| Error::Setup(format!("host_app builds a small library with Xcode the first time, and there is none to use: {e}")))?;
    // Beside `Contents/Developer`; it changes with each Xcode, also one installed over another.
    let version = Path::new(&dir).parent().map(|c| c.join("version.plist")).and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    // macOS's own `xcrun`, also where `SIMEE_XCRUN` names another for simee's other work: this builds the sandbox's launcher.
    let xcrun = &|| Command::new("/usr/bin/xcrun");
    Ok(Toolchain { xcrun, identity: format!("{dir}\0{}", hex(&Sha256::digest(version))), developer_dir: dir })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The directory of a build: simee's version, its source, the Xcode and the runtime decide it.
fn directory(cache: &Path, xcode: &Toolchain<'_>, runtime_build: &str, simee: &str, sources: &[(&str, &str)]) -> PathBuf {
    let mut sha = Sha256::new();
    for part in [simee, TARGET, &xcode.identity, runtime_build] {
        sha.update(part);
        sha.update([0]);
    }
    for (name, text) in sources {
        sha.update(name);
        sha.update([0]);
        sha.update(text);
    }
    cache.join(format!("native-{}", &hex(&sha.finalize())[..16]))
}

/// The native half under `cache` for the runtime of this build, made unless it is there.
pub fn build(cache: &Path, xcode: &Toolchain<'_>, runtime_build: &str, canceled: &(dyn Fn() -> bool + Sync)) -> Result<Native> {
    let dir = directory(cache, xcode, runtime_build, env!("CARGO_PKG_VERSION"), &SOURCES);
    let made = Native::at(&dir);
    if made.is_built() {
        return Ok(made);
    }
    let _lock = lock::take(&cache.join(".native.lock"), COMPILE, &|| {}, canceled)?;
    if made.is_built() {
        return Ok(made);
    }
    let tmp = cache.join(".native");
    write_sources(&tmp)?;
    let out = Native::at(&tmp);
    clang(xcode, &tmp, "macosx", &LAUNCHER, &out.launcher, canceled)?;
    let simulator = ["-target", TARGET, "-O1", "-dynamiclib"];
    clang(xcode, &tmp, "iphonesimulator", &[&simulator[..], &["compiler.c"]].concat(), &out.compiler_library, canceled)?;
    clang(xcode, &tmp, "iphonesimulator", &[&simulator[..], &["trustd.c"]].concat(), &out.trust_library, canceled)?;
    let app = [
        "-fobjc-arc",
        "-Wno-deprecated-declarations",
        "-Wl,-undefined,dynamic_lookup",
        "-framework",
        "Foundation",
        "-framework",
        "UIKit",
        "-framework",
        "QuartzCore",
        "-framework",
        "Metal",
        "ports.c",
        "dns.c",
        "frames.m",
        "stand_ins.m",
        "steps.m",
        "unavailable.m",
    ];
    clang(xcode, &tmp, "iphonesimulator", &[&simulator[..], &app].concat(), &out.library, canceled)?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir).map_err(Error::io(&dir))?;
    remove_old(cache, &dir);
    Ok(made)
}

/// How long a build is kept that another one was made after: a run may still be starting from it, and somebody may go back.
const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Removes the builds of long ago but for `this`. One that is wanted after all is made again.
fn remove_old(cache: &Path, this: &Path) {
    for entry in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        let old = || entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > KEPT);
        if entry.file_name().to_string_lossy().starts_with("native-") && entry.path() != this && old() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

const LAUNCHER: [&str; 4] = ["-O1", "-Wno-deprecated-declarations", "-Wl,-sectcreate,__TEXT,__info_plist,info.plist", "launch.c"];

/// The sources in `dir`, made anew.
fn write_sources(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    for (name, text) in SOURCES {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(Error::io(&path))?;
    }
    Ok(())
}

/// The launcher alone, with these texts of its source replaced first. The product has no switch for any of it.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn launcher_for_test(dir: &Path, xcode: &Toolchain<'_>, changes: &[(&str, &str)]) -> Result<PathBuf> {
    write_sources(dir)?;
    let source = dir.join("launch.c");
    let mut text = std::fs::read_to_string(&source).map_err(Error::io(&source))?;
    for (from, to) in changes {
        assert_eq!(text.matches(from).count(), 1, "launch.c has this once: {from}");
        text = text.replace(from, to);
    }
    std::fs::write(&source, text).map_err(Error::io(&source))?;
    let out = dir.join("simee-host-app");
    clang(xcode, dir, "macosx", &LAUNCHER, &out, &|| false)?;
    Ok(out)
}

/// Makes a launcher that doesn't confine, to see that what the sandbox stops works without it.
#[cfg(all(test, target_os = "macos"))]
pub(crate) const UNCONFINED: [(&str, &str); 2] = [
    (
        "static int confined(const char *path, char *why, size_t room) {\n",
        "static int confined(const char *path, char *why, size_t room) {\n  if (path) return 1;\n",
    ),
    (
        "static const char *leaks(const char *profile, const char *mode) {\n",
        "static const char *leaks(const char *profile, const char *mode) {\n  if (profile) return NULL;\n",
    ),
];

/// One compiler run. It gets none of simee's environment: clang takes options from there, which would be in a build that is kept.
fn clang(xcode: &Toolchain<'_>, dir: &Path, sdk: &str, args: &[&str], out: &Path, canceled: &(dyn Fn() -> bool + Sync)) -> Result<()> {
    let mut command = (xcode.xcrun)();
    command.env_clear().env("DEVELOPER_DIR", &xcode.developer_dir).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    command.args(["--sdk", sdk, "clang"]).args(args).arg("-o").arg(out).current_dir(dir);
    let seen = launch::supervise(&mut command, Leftovers::Kill, COMPILE, 16 << 10, &|_| {}, canceled)?;
    if seen.canceled {
        return Err(Error::Setup("canceled while its library was built".into()));
    }
    if seen.ending != Ending::Completed || !out.is_file() {
        return Err(Error::Setup(why(String::from_utf8_lossy(&seen.output).trim())));
    }
    Ok(())
}

/// Why Xcode didn't build it, from what it said.
fn why(said: &str) -> String {
    let lower = said.to_lowercase();
    let start = "host_app builds a small library with Xcode the first time, and";
    if lower.contains("license") && lower.contains("agree") {
        return format!("{start} Xcode's license isn't accepted: read and accept it with `sudo xcodebuild -license`");
    }
    if lower.contains("cannot be located") || lower.contains("unable to find utility") || lower.contains("unable to find sdk") {
        return format!(
            "{start} the Xcode in use hasn't got the iOS simulator SDK or a compiler: the command line tools alone aren't enough. It said: {said}"
        );
    }
    if lower.contains("runfirstlaunch") || lower.contains("first launch") {
        return format!("{start} Xcode hasn't finished its setup: open it once, or run `sudo xcodebuild -runFirstLaunch`. It said: {said}");
    }
    format!("{start} that failed: {said}")
}

#[cfg(all(test, unix))]
#[path = "native_tests.rs"]
mod tests;
