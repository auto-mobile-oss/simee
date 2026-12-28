//! `host_app`'s program (#4487): an APK's activity on host ART, for the steps of one call.
//!
//! Two parts. The Kotlin one is a checked-in dex like the runner's ([`DEX`], built from `app/src` by `app/build.sh`;
//! a test fails while they disagree). The native one, `app/native/hostapp.c`, is built on this host the first time it
//! is needed and kept by the hash of its source, as `sim-netshape` does with its shaper: one small C file, with the
//! host's own C compiler. Beside it goes `emu-elfload`'s library, which loads the app's own ([`LOADER`]). [`run`] starts both through [`crate::launch`], over the runner, which sets the framework up
//! as it does for tests and then calls the program in place of them.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};
use sim_core::host_app::Step;
use sim_core::host_art::Framework;
use sim_core::host_test::Ending;

use crate::launch::{self, Leftovers};
use crate::runtime::Runtime;
use crate::sandbox::Sandbox;
use crate::{Error, Result, lock};

/// The program.
pub const DEX: &[u8] = include_bytes!("../app/HostApp.dex");
/// The native half's source.
pub const NATIVE: &str = include_str!("../app/native/hostapp.c");
/// What loads an APK's arm64 libraries in the program's process, on a host that can: an Apple silicon Mac.
pub const LOADER: Option<&[u8]> = emu_elfload::LIBRARY;
/// Its file beside the native half, where the program looks.
const LOADER_FILE: &str = "libsimee_loader.dylib";
/// Its main class.
const MAIN: &str = "simee.host.HostApp";

const EXTENSION: &str = if cfg!(target_os = "macos") { "dylib" } else { "so" };
/// Small libraries of their own that framework classes load by name. Their natives are answered like the others, so
/// what is loaded only has to be a library: they are copies of the native half.
const LOADED_BY_NAME: [&str; 4] = ["stats_jni", "framework-connectivity-jni", "framework-connectivity-tiramisu-jni", "media_jni"];

/// How long the compiler gets: it takes about a second.
const COMPILE: Duration = Duration::from_secs(120);

/// The native half, built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    /// Holds [`Native::library`] and the ones loaded by name.
    pub dir: PathBuf,
    pub library: PathBuf,
}

/// The host's C compiler.
pub fn find_compiler() -> Result<PathBuf> {
    ["cc", "clang", "gcc"].iter().find_map(|c| sim_core::exe::find(c)).ok_or_else(|| {
        let get = if cfg!(target_os = "macos") { "xcode-select --install" } else { "install gcc or clang with the libc headers" };
        Error::Setup(format!("host_app builds a small C library on this host the first time and found no C compiler: {get}"))
    })
}

/// The native half for this host under `cache`, built with `compiler` unless it is there.
pub fn native(cache: &Path, compiler: &dyn Fn() -> Result<PathBuf>, canceled: &(dyn Fn() -> bool + Sync)) -> Result<Native> {
    let sources = Sha256::new().chain_update(NATIVE).chain_update(LOADER.unwrap_or_default()).finalize();
    let sha: String = sources.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let dir = cache.join(format!("native-{sha}"));
    let file = |dir: &Path, name: &str| dir.join(format!("lib{name}.{EXTENSION}"));
    let made = Native { library: file(&dir, "hostapp"), dir };
    if made.library.is_file() {
        return Ok(made);
    }
    let _lock = lock::take(&cache.join(".native.lock"), COMPILE, &|| {}, canceled)?;
    if made.library.is_file() {
        return Ok(made);
    }
    let tmp = cache.join(".native");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let source = tmp.join("hostapp.c");
    std::fs::write(&source, NATIVE).map_err(Error::io(&source))?;
    let library = file(&tmp, "hostapp");
    let compiler = compiler()?;
    let mut command = Command::new(&compiler);
    command.args(["-shared", "-fPIC", "-O1", "-fvisibility=hidden", "-o"]).arg(&library).arg(&source);
    let seen = launch::supervise(&mut command, Leftovers::Kill, COMPILE, 16 << 10, &|_| {}, canceled)?;
    if seen.ending != Ending::Completed || !library.is_file() {
        let said = String::from_utf8_lossy(&seen.output);
        return Err(Error::Setup(format!("{} couldn't build host_app's C library: {}", compiler.display(), said.trim())));
    }
    for name in LOADED_BY_NAME {
        let copy = file(&tmp, name);
        std::fs::copy(&library, &copy).map_err(Error::io(&copy))?;
    }
    if let Some(loader) = LOADER {
        let path = tmp.join(LOADER_FILE);
        std::fs::write(&path, loader).map_err(Error::io(&path))?;
    }
    let _ = std::fs::remove_dir_all(&made.dir);
    std::fs::rename(&tmp, &made.dir).map_err(Error::io(&made.dir))?;
    Ok(made)
}

/// The native libraries an APK carries that won't load here, by file name: all of them where there is no [`LOADER`],
/// and those it has no arm64 build of where there is.
pub fn not_loaded(apk: &Path) -> Result<Vec<String>> {
    not_loaded_with(LOADER.is_some(), apk)
}

fn not_loaded_with(loader: bool, apk: &Path) -> Result<Vec<String>> {
    let file = std::fs::File::open(apk).map_err(Error::io(apk))?;
    let zip =
        zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| Error::Setup(format!("{}: not an APK: {e}", apk.display())))?;
    let named = |n: &str| {
        let mut parts = n.split('/');
        let (lib, abi, file, end) = (parts.next(), parts.next()?, parts.next()?, parts.next());
        (lib == Some("lib") && end.is_none() && file.ends_with(".so")).then(|| (file.to_owned(), abi == "arm64-v8a"))
    };
    let all: Vec<(String, bool)> = zip.file_names().filter_map(|n| named(&n.ok()?)).collect();
    let loads = |file: &str| loader && all.iter().any(|(f, arm64)| *arm64 && f == file);
    let mut found: Vec<String> = all.iter().filter(|(f, _)| !loads(f)).map(|(f, _)| f.clone()).collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// One run.
pub struct Request<'a> {
    pub runtime: &'a Runtime,
    pub framework: &'a Framework,
    /// The image's `framework-res.apk`, with `platform.xml` beside it ([`crate::framework::resources`]).
    pub resources: &'a Path,
    pub native: &'a Native,
    /// A scratch directory: the app's files and the screenshots land here too ([`screenshot`]).
    pub work: &'a Path,
    pub apk: &'a Path,
    /// The activity's class, or the launcher's.
    pub activity: Option<&'a str>,
    pub steps: &'a [Step],
    /// Ends the run at the first stand-in that isn't on this list (`sim_core::host_app::reviewed`).
    pub strict: Option<&'a str>,
    /// What confines the app's code to `work`; without one it runs as this user.
    pub sandbox: Option<&'a Sandbox>,
    pub timeout: Duration,
    pub output_limit: usize,
    pub on_start: &'a (dyn Fn(u32) + Sync),
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// Where step `i` puts its picture.
pub fn screenshot(work: &Path, i: usize) -> PathBuf {
    work.join(format!("step-{i}.png"))
}

/// A picture a step left in `work`.
pub fn read_screenshot(work: &Path, i: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let path = screenshot(work, i);
    let mut png = Vec::new();
    launch::open_plain(&path).and_then(|f| f.take(MAX_SCREENSHOT).read_to_end(&mut png)).map_err(Error::io(&path))?;
    Ok(png)
}

/// The most of a picture read: its pixels, uncompressed, are under it.
const MAX_SCREENSHOT: u64 = 32 << 20;

/// What a run reads outside its folder: the runtime, the framework, layoutlib, the program's native half and the app.
fn reads(req: &Request<'_>) -> Vec<PathBuf> {
    let f = req.framework;
    let mut paths = vec![req.runtime.root().to_owned(), req.native.dir.clone(), req.apk.to_owned()];
    paths.extend(req.runtime.boot_dir().map(Path::to_owned));
    paths.extend(f.boot_jars.iter().map(|(_, jar)| jar.clone()));
    paths.extend(f.native_lib.parent().map(Path::to_owned));
    paths.extend([f.icu_data.clone(), f.keyboard.clone(), f.build_prop.clone(), f.fonts.clone()]);
    paths.extend([req.resources.to_owned(), req.resources.with_file_name("platform.xml")]);
    paths
}

/// Runs the app. Its results are `sim_core::host_app`'s to read.
pub fn run(req: &Request<'_>) -> Result<launch::Outcome> {
    let put = |name: &str, bytes: &[u8]| {
        let path = req.work.join(name);
        std::fs::write(&path, bytes).map_err(Error::io(&path)).map(|()| path)
    };
    std::fs::create_dir_all(req.work).map_err(Error::io(req.work))?;
    let dex = put("HostApp.dex", DEX)?;
    let steps: String =
        req.steps.iter().enumerate().map(|(i, s)| format!("{}\n", s.to_json(&screenshot(req.work, i).to_string_lossy()))).collect();
    let steps = put("steps.jsonl", steps.as_bytes())?;
    let text = |p: &Path| p.display().to_string();
    let mut args = vec!["--main".to_owned(), MAIN.to_owned(), text(&req.native.library), text(req.resources), text(req.apk)];
    args.extend([req.activity.unwrap_or_default().to_owned(), text(req.work), text(&steps)]);
    if let Some(reviewed) = req.strict {
        args.push(text(&put("reviewed.txt", reviewed.as_bytes())?));
    }
    let confine = |command: &Command| match req.sandbox {
        Some(sandbox) => sandbox.confine(command, req.work, &reads(req), req.canceled),
        None => Err(Error::Setup("no sandbox".into())),
    };
    launch::run(&launch::Request {
        runtime: req.runtime,
        work: req.work,
        classpath: &[dex],
        framework: Some(req.framework),
        runner_args: &args,
        libraries: Some(&req.native.dir),
        cwd: Some(req.work),
        confine: if req.sandbox.is_some() { Some(&confine) } else { None },
        timeout: req.timeout,
        output_limit: req.output_limit,
        on_start: req.on_start,
        canceled: req.canceled,
    })
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
