//! One run: the app checked, a folder made for it, its processes started, waited for and ended, and what they wrote read.
//!
//! The run's directory has the launcher's own files in `control/`, which the app can't read, the app's home in `run/`, the only
//! place it writes, and the shader compiler's in `compiler/`. Whatever is in `run/` afterwards may be anything the app put
//! there, so it is read as `emu_hostart::launch::open_plain` does: no links, a bounded size.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use emu_hostart::launch::{self, Leftovers};
use serde_json::Value;
use sim_core::apple_runtime::Runtime;
use sim_core::host_app::Step;
use sim_core::host_app_ios::{self as pure, Bundle, End, Paths, Report};
use sim_core::host_test::Ending;

use crate::native::Native;
use crate::runtime::Files;
use crate::{Error, Result};

/// An app that a run can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub dir: PathBuf,
    pub program: PathBuf,
    pub bundle: Bundle,
}

/// How much of a program is read for what it is built for: its headers are in the first few pages.
const HEADERS: u64 = 1 << 20;

/// Checks the `.app` at `path` for a run on iOS `version`.
pub fn check_app(path: &Path, version: &str) -> Result<App> {
    let wrong = |why: String| Error::Setup(format!("{}: {why}", path.display()));
    if !path.is_dir() {
        let what =
            if path.exists() { "isn't a .app directory; host_app takes the app Xcode built for the simulator" } else { "isn't there" };
        return Err(wrong(what.into()));
    }
    let dir = std::fs::canonicalize(path).map_err(Error::io(path))?;
    let info = info_plist(&dir.join("Info.plist")).map_err(|e| wrong(e.to_string()))?;
    let bundle = pure::bundle(&info, version).map_err(wrong)?;
    let program = dir.join(&bundle.executable);
    let mut head = Vec::new();
    std::fs::File::open(&program).and_then(|f| f.take(HEADERS).read_to_end(&mut head)).map_err(Error::io(&program))?;
    pure::built_for_simulator(&head).map_err(wrong)?;
    Ok(App { program: std::fs::canonicalize(&program).map_err(Error::io(&program))?, dir, bundle })
}

/// An `Info.plist` as JSON. Xcode writes a binary one, which macOS's own tool turns into text.
fn info_plist(path: &Path) -> Result<Value> {
    let bytes = std::fs::read(path).map_err(Error::io(path))?;
    let text = if bytes.starts_with(b"bplist") {
        crate::runtime::said(Command::new("/usr/bin/plutil").args(["-convert", "xml1", "-o", "-"]).arg(path), "plutil")?
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    sim_core::plist::xml_to_json(&text).ok_or_else(|| Error::Setup("its Info.plist can't be read".into()))
}

/// Where the Mac keeps the device types.
pub const DEVICE_TYPES: &str = "/Library/Developer/CoreSimulator/Profiles/DeviceTypes";

/// One run.
pub struct Request<'a> {
    pub native: &'a Native,
    pub runtime: &'a Runtime,
    pub files: &'a Files,
    pub device_types: &'a Path,
    pub app: &'a App,
    pub steps: &'a [Step],
    pub network: bool,
    /// The run's own names, one `host NAME ADDRESS` or `server ADDRESS:PORT` a line (`sim_core::host_app::dns`).
    pub dns: Option<&'a str>,
    /// Has the app stay after its steps, to do those that come through this pipe until its other end is closed
    /// (`emu_hostart::feed`, `native/kept.m`).
    pub fed: Option<&'a std::fs::File>,
    /// False runs the app's processes unconfined, as this user: only for an app of the caller's own.
    pub sandbox: bool,
    /// An empty directory for this run.
    pub work: &'a Path,
    /// Where the GPU service keeps its compiled shaders ([`shader_cache`]).
    pub shader_cache: &'a Path,
    pub timeout: Duration,
    /// The most output bytes kept, from the end.
    pub output_limit: usize,
    /// Called once with the launcher's PID, which is also the group's, as soon as it started.
    pub on_start: &'a (dyn Fn(u32) + Sync),
    /// Asked while waiting: true ends the run's processes and the wait.
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// What a run left.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub report: Report,
    pub ending: Ending,
    pub end: Option<End>,
    /// The last bytes that the run's processes wrote to stdout and stderr.
    pub output: Vec<u8>,
    pub truncated: bool,
    /// The launcher's PID, which is also the group of all of the run's processes. The app's own is in `report.started`.
    pub pid: u32,
    pub elapsed: Duration,
    pub canceled: bool,
}

/// The most of a results file read.
const MAX_RESULTS: u64 = 256 << 20;
/// The most of a picture read: its pixels, uncompressed, are under it.
const MAX_PICTURE: u64 = 32 << 20;

/// In a run's directory, what the app's process tells of each thing it did.
pub fn results(work: &Path) -> PathBuf {
    work.join("run/results.jsonl")
}

/// Step `i` of the run in `work`, as the app's process reads it. The path in it has no links: `work` is the real one.
pub fn step_line(work: &Path, i: usize, step: &Step) -> String {
    step.to_json(&picture(&work.join("run"), i).to_string_lossy()).to_string()
}

/// Removes step `i`'s picture, once it was read.
pub fn forget_picture(work: &Path, i: usize) {
    let _ = std::fs::remove_file(picture(&work.join("run"), i));
}

/// Where step `i`'s picture is, in the run's directory.
fn picture(run: &Path, i: usize) -> PathBuf {
    run.join(format!("step-{i}.png"))
}

/// Step `i`'s picture, as PNG.
pub fn read_picture(work: &Path, i: usize) -> Result<Vec<u8>> {
    let path = picture(&work.join("run"), i);
    let mut png = Vec::new();
    launch::open_plain(&path).and_then(|f| f.take(MAX_PICTURE).read_to_end(&mut png)).map_err(Error::io(&path))?;
    Ok(png)
}

/// The GPU service's shader cache, made if missing. macOS picks it: the user's cache directory and the identifier in the
/// launcher (`native/info.plist`).
pub fn shader_cache() -> Result<PathBuf> {
    let caches = crate::runtime::said(Command::new("/usr/bin/getconf").arg("DARWIN_USER_CACHE_DIR"), "getconf")?;
    let dir = Path::new(&caches).join("dev.simee.host-app-gpu");
    std::fs::create_dir_all(&dir).map_err(Error::io(&dir))?;
    std::fs::canonicalize(&dir).map_err(Error::io(&dir))
}

/// Metal has the shader compiler keep what it reads of its own headers in the caches of the app that asks, where the compiler
/// may not write. So that directory is a link to one in the compiler's own folder. The app can point it elsewhere and gains nothing
/// by it: the kernel goes by where a file really is.
fn module_cache(run: &Path, compiler_tmp: &Path, bundle: &str) -> Result<()> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if bundle.starts_with('.') || !bundle.chars().all(plain) {
        return Ok(()); // no identifier Xcode takes, and this makes directories by it
    }
    let (here, there) = (run.join("Library/Caches").join(bundle), compiler_tmp.join("com.apple.metalfe"));
    for dir in [&here, &there] {
        std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    }
    let link = here.join("com.apple.metalfe");
    sim_core::hostfs::symlink(&there, &link).map_err(Error::io(&link))
}

/// The command of a run whose folders are made under `req.work`.
fn command(req: &Request<'_>) -> Result<Command> {
    let work = std::fs::canonicalize(req.work).map_err(Error::io(req.work))?;
    let (control, run, compiler_tmp) = (work.join("control"), work.join("run"), work.join("compiler"));
    let trust_home = work.join("trustd");
    let homes = ["tmp", "Documents", "Library/Caches", "Library/Preferences"].map(|d| run.join(d));
    for dir in homes.iter().chain([&control, &compiler_tmp, &trust_home]) {
        std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    }
    module_cache(&run, &compiler_tmp, &req.app.bundle.id)?;
    let real = |p: &Path| std::fs::canonicalize(p).map_err(Error::io(p));
    let (library, compiler_library) = (real(&req.native.library)?, real(&req.native.compiler_library)?);
    let paths = Paths {
        runtime: &req.files.root,
        shared_cache: &req.files.shared_cache,
        device_types: req.device_types,
        app: &req.app.dir,
        program: &req.app.program,
        library: &library,
        compiler_library: &compiler_library,
        trust_library: &real(&req.native.trust_library)?,
        trust_home: &trust_home,
        run: &run,
        compiler_tmp: &compiler_tmp,
        shader_cache: req.shader_cache,
    };
    let mut profiles = pure::profiles(&paths, req.network).map_err(Error::Unconfined)?;
    if !req.sandbox {
        (profiles.app, profiles.compiler) = (pure::OFFLINE.into(), pure::OFFLINE.into());
    }
    let steps: String = req.steps.iter().enumerate().map(|(i, s)| step_line(&work, i, s) + "\n").collect();
    for (path, text) in [
        (control.join("app.sb"), profiles.app),
        (control.join("compiler.sb"), profiles.compiler),
        (control.join("trustd.sb"), profiles.trustd),
        (control.join("gpu.sb"), profiles.gpu),
        (run.join("steps.jsonl"), steps),
    ] {
        std::fs::write(&path, text).map_err(Error::io(&path))?;
    }
    let mut c = Command::new(real(&req.native.launcher)?);
    c.env_clear().current_dir(&run);
    c.arg(&control).arg(paths.compiler()).arg(&compiler_library);
    c.arg(paths.trustd()).arg(paths.trust_library).arg(&trust_home).arg(pure::launch_mode(req.sandbox, req.network));
    c.args(pure::environment(&paths, &req.runtime.version, &req.runtime.build).into_iter().map(|(k, v)| format!("{k}={v}")));
    c.args(req.dns.map(|d| format!("SIMEE_DNS={d}")));
    c.args(req.fed.map(|_| "SIMEE_KEPT=1"));
    c.arg("--").arg(&req.app.program);
    c.stdin(match req.fed {
        Some(steps) => Stdio::from(steps.try_clone().map_err(Error::io(req.work))?),
        None => Stdio::null(),
    });
    Ok(c)
}

/// When a process started, which with its PID names it: on the clock that `launch.c`'s `name_app` uses.
#[cfg(target_os = "macos")]
fn start_of(pid: i32) -> Option<u64> {
    sim_coresim::procs::usage(pid).map(|u| u.start_ns)
}

#[cfg(not(target_os = "macos"))]
fn start_of(_: i32) -> Option<u64> {
    None
}

/// Ends the app by its own PID, should it have left the run's group. `named` is the launcher's file, with when it started: a PID
/// that is another process's by now isn't signaled.
fn end_app(named: &str) {
    let mut words = named.split_whitespace();
    let (Some(pid), Some(start)) = (words.next().and_then(|w| w.parse::<i32>().ok()), words.next().and_then(|w| w.parse::<u64>().ok()))
    else {
        return;
    };
    if pid > 1 && start_of(pid) == Some(start) {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

/// Runs the launcher's `command`, whose standard input is set, to its end, its deadline or a cancel, and leaves none of the run's processes.
fn supervise(command: &mut Command, control: &Path, req: &Limits<'_>) -> Result<launch::Supervised> {
    let seen = launch::supervise_reading(command, Leftovers::Kill, req.timeout, req.output_limit, req.on_start, req.canceled);
    end_app(&launch::read_text(&control.join("app"), 1 << 10)?);
    Ok(seen?)
}

/// What [`supervise`] takes of a [`Request`].
struct Limits<'a> {
    timeout: Duration,
    output_limit: usize,
    on_start: &'a (dyn Fn(u32) + Sync),
    canceled: &'a (dyn Fn() -> bool + Sync),
}

/// Does the run. An error means that the app didn't start; anything the app did is in the outcome.
pub fn run(req: &Request<'_>) -> Result<Outcome> {
    let model = req.device_types.join(format!("{}.simdevicetype", pure::MODEL));
    if !model.is_dir() {
        return Err(Error::Setup(format!(
            "host_app shows apps on an {}, and Xcode's device type for it isn't in {}",
            pure::MODEL,
            req.device_types.display()
        )));
    }
    let control = req.work.join("control");
    let limits = Limits { timeout: req.timeout, output_limit: req.output_limit, on_start: req.on_start, canceled: req.canceled };
    let seen = supervise(&mut command(req)?, &control, &limits)?;
    let ended = launch::read_text(&control.join("ended"), 4 << 10)?;
    let report = pure::parse(&launch::read_text(&results(req.work), MAX_RESULTS)?);
    let end = pure::end(&ended);
    let on = || format!("{} on macOS {}", req.runtime.label(), macos());
    match &end {
        Some(End::Unavailable(name)) => {
            return Err(Error::Unavailable(format!("macOS has no `{name}`, which host_app needs for iOS ({})", on())));
        }
        Some(End::Unconfined(why)) => return Err(Error::Unconfined(why.clone())),
        // Once it had started, what it did is worth more than the error alone.
        Some(End::Failed(why)) if report.started.is_none() => return Err(Error::Setup(format!("the app didn't start: {why}"))),
        _ => {}
    }
    if let Some(name) = &report.unavailable {
        return Err(Error::Unavailable(format!("this iOS has no `{name}`, which host_app needs ({})", on())));
    }
    Ok(Outcome {
        report,
        ending: seen.ending,
        end,
        output: seen.output,
        truncated: seen.truncated,
        pid: seen.pid,
        elapsed: seen.elapsed,
        canceled: seen.canceled,
    })
}

fn macos() -> String {
    crate::runtime::macos_build().unwrap_or_else(|_| "of an unknown build".into())
}

#[cfg(all(test, unix))]
#[path = "run_tests.rs"]
mod tests;

#[cfg(all(test, target_os = "macos"))]
#[path = "hostile_tests.rs"]
mod hostile_tests;
