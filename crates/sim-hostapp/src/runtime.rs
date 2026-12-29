//! The installed iOS runtimes, and where one keeps its libraries.

use std::path::{Path, PathBuf};
use std::process::Command;

use sim_core::apple_runtime::{self, Runtime};

use crate::{Error, Result};

/// The runtimes CoreSimulator knows. No simulator is started for it.
pub fn installed() -> Result<Vec<Runtime>> {
    let mut list = sim_apple_tooling::xcode_host::xcrun();
    list.args(["simctl", "runtime", "list", "-j"]);
    apple_runtime::parse_runtimes(&said(&mut list, "simctl runtime list")?).map_err(Error::Setup)
}

pub(crate) fn said(command: &mut Command, name: &str) -> Result<String> {
    let out = command.output().map_err(|e| Error::Setup(format!("{name}: {e}")))?;
    if !out.status.success() {
        return Err(Error::Setup(format!("{name} failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A runtime's files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    /// Its `RuntimeRoot`.
    pub root: PathBuf,
    /// Its shared library cache's directory.
    pub shared_cache: PathBuf,
}

/// Where CoreSimulator keeps the library caches that a runtime doesn't bring, in a directory per macOS build.
pub const MADE_CACHES: &str = "/Library/Developer/CoreSimulator/Caches/dyld";

/// The files of `runtime`, whose image has to be mounted.
pub fn files(runtime: &Runtime, made_caches: &Path, macos_build: &str) -> Result<Files> {
    let label = runtime.label();
    let mount = runtime
        .mount_path
        .as_deref()
        .ok_or_else(|| Error::Setup(format!("{label} isn't mounted: start a simulator with it once, or restart this Mac")))?;
    let all = Path::new(mount).join("Library/Developer/CoreSimulator/Profiles/Runtimes");
    let bundle = std::fs::read_dir(&all)
        .map_err(Error::io(&all))?
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.extension().is_some_and(|e| e == "simruntime"))
        .ok_or_else(|| Error::Setup(format!("{label} has no runtime in {}", all.display())))?;
    let root = bundle.join("Contents/Resources/RuntimeRoot");
    let root = std::fs::canonicalize(&root).map_err(Error::io(&root))?;
    // iOS 27 brings its cache; for an older one CoreSimulator makes it on the Mac when a simulator first starts.
    let own = root.join("System/Library/Caches/com.apple.dyld");
    if own.is_dir() {
        return Ok(Files { shared_cache: own, root });
    }
    let made = made_caches.join(macos_build);
    let suffix = format!(".{}", runtime.build);
    let found = std::fs::read_dir(&made)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(&suffix)));
    let cache = found.ok_or_else(|| {
        Error::Setup(format!(
            "{label} has no shared library cache on this Mac yet: start a simulator with it once, and CoreSimulator makes one"
        ))
    })?;
    Ok(Files { shared_cache: std::fs::canonicalize(&cache).map_err(Error::io(&cache))?, root })
}

/// This Mac's build, such as `26C5`: what [`MADE_CACHES`] names its directories by.
pub fn macos_build() -> Result<String> {
    said(Command::new("/usr/bin/sw_vers").arg("-buildVersion"), "sw_vers")
}

#[cfg(all(test, unix))]
mod tests {
    use sim_core::scratch::Scratch;

    use super::*;

    fn runtime(mount: Option<&Path>) -> Runtime {
        let json = serde_json::json!({"x": {"identifier": "x", "runtimeIdentifier": "com.apple.CoreSimulator.SimRuntime.iOS-26-5",
            "platformIdentifier": "com.apple.platform.iphonesimulator", "version": "26.5", "build": "23F77", "state": "Ready", "mountPath": mount}});
        apple_runtime::parse_runtimes(&json.to_string()).expect("a list").remove(0)
    }

    #[test]
    fn a_runtimes_own_cache_goes_before_the_one_made_on_the_mac() {
        let dir = Scratch::new("hostapp-runtime");
        let root = dir.join("m/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS 26.5.simruntime/Contents/Resources/RuntimeRoot");
        std::fs::create_dir_all(&root).expect("a root");
        let r = runtime(Some(&dir.join("m")));
        let caches = dir.join("caches");
        let none = files(&r, &caches, "26C5").expect_err("no cache").to_string();
        assert!(none.contains("start a simulator with it once"), "{none}");

        // The cache of this macOS and this runtime, not another's.
        for name in ["26C5/a.24B8117", "25A1/a.23F77", "26C5/b.23F77"] {
            std::fs::create_dir_all(caches.join(name)).expect("a cache");
        }
        let made = files(&r, &caches, "26C5").expect("files");
        assert!(made.shared_cache.ends_with("26C5/b.23F77"), "{made:?}");

        std::fs::create_dir_all(root.join("System/Library/Caches/com.apple.dyld")).expect("its own");
        let own = files(&r, &caches, "26C5").expect("files");
        assert!(own.shared_cache.starts_with(&own.root), "{own:?}");
    }

    #[test]
    fn an_unmounted_runtime_says_so() {
        let e = files(&runtime(None), Path::new(MADE_CACHES), "26C5").expect_err("not mounted").to_string();
        assert!(e.contains("isn't mounted"), "{e}");
    }
}
