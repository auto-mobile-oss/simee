//! `host_app` (#4487), experimental: an APK's activity started on host ART, a list of steps done in that one process,
//! and what each showed. No device, no emulator, no KVM, and nothing left running: the process ends with the call, as
//! `host_test`'s do.
//!
//! No system runs behind the app. `emu-hostart`'s program answers what it asks of one, and the answer of this method
//! says where that answer was only a default (`stood_in`, `exact`: `sim_core::host_app`), so a caller can tell what a
//! run proves. The runtime, layoutlib and the framework are the ones `host_test` installs and keeps.
//!
//! One backend so far. The stock path, the same steps on a booted device, is #5583.

use std::path::PathBuf;
use std::time::Duration;

use emu_hostart::app;
use emu_hostart::runtime::Runtime;
use emu_hostart::sandbox::Sandbox;
use serde_json::{Value, json};
use sim_core::host_app::{self, Step, StoodIn};
use sim_core::host_art::{Build, Framework};
use sim_core::platform::Platform;

use crate::host_test::{Host, OUTPUT_KEPT, OUTPUT_SHOWN, WorkDir, optional_path, tail_text};
use crate::params::{opt_bool, str_param};

pub(crate) const METHODS: &[&str] = &["host_app"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The most a run may take, and what it may when the call doesn't say.
const MAX_TIMEOUT_S: u64 = 3600;
const DEFAULT_TIMEOUT_S: u64 = 120;

/// What the call asked for, checked.
struct Request {
    apk: PathBuf,
    activity: Option<String>,
    /// As given, for the answer.
    lines: Vec<String>,
    steps: Vec<Step>,
    strict: bool,
    /// Whether the app's code is confined to the run's folder, with no network.
    sandbox: bool,
    timeout: Duration,
    install: bool,
    system_image: Option<PathBuf>,
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let apk = optional_path(p, "apk")?.ok_or("`host_app` needs `apk`, the app's APK file on this host")?;
        let activity = str_param(p, "activity").map(str::to_owned);
        if activity.as_deref().is_some_and(|a| !a.contains('.') || a.contains(['/', ' '])) {
            return Err("`activity` is a class name with its package, such as com.example.MainActivity".into());
        }
        let lines: Vec<String> = match p.get("steps") {
            None | Some(Value::Null) => vec!["observe".into()],
            Some(Value::Array(a)) => a
                .iter()
                .map(|s| s.as_str().map(str::to_owned).ok_or_else(|| format!("`steps` holds strings such as `tap Settings`, not {s}")))
                .collect::<Result<_, _>>()?,
            Some(v) => return Err(format!("`steps` is a list of strings such as `tap Settings`, not {v}")),
        };
        let timeout_s = match p.get("timeout_s").filter(|v| !v.is_null()) {
            None => DEFAULT_TIMEOUT_S,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=MAX_TIMEOUT_S).contains(n))
                .ok_or_else(|| format!("`timeout_s` is whole seconds from 1 to {MAX_TIMEOUT_S}, not {v}"))?,
        };
        let steps = host_app::parse_steps(&lines)?;
        for path in steps.iter().filter_map(|s| if let Step::Screenshot(Some(path)) = s { Some(path) } else { None }) {
            crate::params::shot_path_ready(path)?;
        }
        Ok(Request {
            apk,
            activity,
            steps,
            lines,
            strict: opt_bool(p, "strict")?.unwrap_or(false),
            sandbox: opt_bool(p, "sandbox")?.unwrap_or(true),
            timeout: Duration::from_secs(timeout_s),
            install: opt_bool(p, "install")?.unwrap_or(false),
            system_image: optional_path(p, "system_image")?,
        })
    }
}

/// The deadline a call's defaults decide, in seconds: what `schema.rs` checks the advertised default against.
#[cfg(test)]
pub(crate) fn options(p: &Value) -> Result<u64, String> {
    Request::parse(p).map(|r| r.timeout.as_secs())
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    run_with(&Host::real(), &app::find_compiler, &Sandbox::of_host, p)
}

type Compiler<'a> = &'a dyn Fn() -> emu_hostart::Result<PathBuf>;

type FindSandbox<'a> = &'a dyn Fn() -> emu_hostart::Result<Sandbox>;

fn run_with(host: &Host, compiler: Compiler<'_>, sandbox: FindSandbox<'_>, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    crate::backend::run(
        "host_app",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| check(host, sandbox, &req), |_: &mut (), found| act(host, compiler, &req, found)),
        (
            |_: &mut ()| {
                Err::<(), String>("host_app has no stock path yet: do the steps on a booted device with launch, act and observe".into())
            },
            |_: &mut (), ()| Err("host_app has no stock path yet".into()),
        ),
    )
}

/// What the check found.
struct Found {
    build: &'static Build,
    runtime: Option<PathBuf>,
    image: PathBuf,
    /// The APK's own native libraries that won't load.
    libraries: Vec<StoodIn>,
    sandbox: Option<Sandbox>,
}

fn check(host: &Host, sandbox: FindSandbox<'_>, req: &Request) -> Result<Found, String> {
    let build = host.support()?;
    if !req.apk.is_file() {
        return Err(format!("apk {} isn't a file", req.apk.display()));
    }
    let libraries: Vec<StoodIn> = app::not_loaded(&req.apk).map_err(|e| e.to_string())?.iter().map(|l| StoodIn::library(l)).collect();
    let unknown: Vec<&str> = libraries.iter().filter(|l| l.harmless().is_none()).map(|l| l.name.as_str()).collect();
    if req.strict && !unknown.is_empty() {
        return Err(format!("strict: the APK has native libraries that don't load on this host (issue 5573): {}", unknown.join(", ")));
    }
    let sandbox = if req.sandbox { Some(sandbox().map_err(|e| e.to_string())?) } else { None };
    let runtime = host.installed_runtime(build, req.install)?;
    let image = host.image(build.profile, req.system_image.as_deref(), req.install)?;
    Ok(Found { build, runtime, image, libraries, sandbox })
}

fn act(host: &Host, compiler: Compiler<'_>, req: &Request, found: Found) -> Result<Value, String> {
    let text = |e: emu_hostart::Error| e.to_string();
    let canceled = &crate::progress::call_canceled;
    let profile = found.build.profile;
    let runtime = host.open_runtime(found.build, found.runtime)?;
    let framework = host.open_framework(&found.image, profile)?;
    let resources = emu_hostart::framework::resources(&found.image, &host.framework_cache(), profile, canceled).map_err(text)?;
    let cache = host.sdk_root.join("simee/host-art/host-app");
    let native = app::native(&cache, compiler, canceled).map_err(text)?;
    let mut ready =
        Ready { runtime, framework, resources, native, sandbox: found.sandbox, stubs: PathBuf::new(), apk: PathBuf::new(), image: None };
    ready.apk = app::mappable(&req.apk, &cache, canceled).map_err(text)?;
    let work = WorkDir::new(&host.work_root)?;
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    ready.stubs = app::stubs(&ready.host(), &dir, compiler).map_err(text)?;
    drop(work);
    #[cfg(unix)]
    let session = boot_image::find(&mut ready, &cache);
    let answer = launch(host, req, found.build, found.libraries, &ready);
    // After the call, so that no run shares the processor with it.
    #[cfg(unix)]
    boot_image::make_later(ready, session, &cache, &host.work_root);
    answer
}

/// The boot image runs start from (#5702): used when it is there, and made by `simee serve` once a run needed it. A
/// run never waits for it, and one that fails to be made costs only the time it would have saved.
#[cfg(unix)]
mod boot_image {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use emu_hostart::boot_profile;
    use emu_hostart::image::{self, Made, Store};

    use super::{Ready, WorkDir, app};

    fn store(cache: &Path) -> Option<Store> {
        Store::at(cache.join("boot-image")).ok()
    }

    /// Has `ready` start from its image, if there is one, and gives the session that was made in.
    pub(super) fn find(ready: &mut Ready, cache: &Path) -> Option<String> {
        if !boot_profile::can_make(&ready.host()) {
            return None;
        }
        let image = boot_profile::find(&ready.host(), &store(cache)?).ok()??;
        ready.image = Some(image.location);
        Some(image.session)
    }

    /// In a server that will be there long enough: makes the image on a thread of its own, when there is none or the
    /// host was started again since.
    pub(super) fn make_later(ready: Ready, session: Option<String>, cache: &Path, work_root: &Path) {
        static MAKING: AtomicBool = AtomicBool::new(false);
        let Some(now) = image::session() else { return };
        if !crate::serving() || session.as_deref() == Some(now.as_str()) || !boot_profile::can_make(&ready.host()) {
            return;
        }
        if MAKING.swap(true, Ordering::Relaxed) {
            return;
        }
        let (cache, work_root) = (cache.to_owned(), work_root.to_owned());
        let made = std::thread::Builder::new().name("boot-image".into()).spawn(move || {
            if let Err(why) = make(&ready, &now, &cache, &work_root) {
                eprintln!("simee: no boot image for host ART: {why}");
            }
            MAKING.store(false, Ordering::Relaxed);
        });
        if made.is_err() {
            MAKING.store(false, Ordering::Relaxed);
        }
    }

    pub(super) fn make(ready: &Ready, session: &str, cache: &Path, work_root: &Path) -> Result<Made, String> {
        let store = store(cache).ok_or("its folder isn't this user's alone")?;
        let work = WorkDir::new(work_root)?;
        let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
        let host = app::Host { canceled: &|| false, ..ready.host() };
        boot_profile::make(&host, &ready.stubs, &store, session, &dir).map_err(|e| e.to_string())
    }
}

/// Everything a run needs, installed and built.
struct Ready {
    runtime: Runtime,
    framework: Framework,
    resources: PathBuf,
    native: app::Native,
    sandbox: Option<Sandbox>,
    /// What answers the framework's missing natives.
    stubs: PathBuf,
    /// The APK, or a copy ART can map.
    apk: PathBuf,
    /// The boot image it starts from, if one was made.
    image: Option<PathBuf>,
}

impl Ready {
    fn host(&self) -> app::Host<'_> {
        app::Host {
            runtime: &self.runtime,
            framework: &self.framework,
            resources: &self.resources,
            native: &self.native,
            image: self.image.as_deref(),
            sandbox: self.sandbox.as_ref(),
            canceled: &crate::progress::call_canceled,
        }
    }
}

fn launch(host: &Host, req: &Request, build: &'static Build, libraries: Vec<StoodIn>, with: &Ready) -> Result<Value, String> {
    let work = WorkDir::new(&host.work_root)?;
    // The runtime wants one path for the files it is given, with no links in it.
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    crate::progress::call_progress("running the app on host ART");
    let out = app::run(&app::Request {
        host: with.host(),
        stubs: &with.stubs,
        work: &dir,
        apk: &with.apk,
        activity: req.activity.as_deref(),
        steps: &req.steps,
        strict: req.strict.then(host_app::reviewed).as_deref(),
        limits: app::Limits { timeout: req.timeout, output: OUTPUT_KEPT, on_start: &|_| {} },
    })
    .map_err(|e| e.to_string())?;
    if out.canceled {
        return Err("canceled: host_app was canceled and its process was killed".into());
    }
    let report = host_app::parse(&out.results);
    let status = report.status(&out.ending, req.steps.len());
    let mut steps = Vec::new();
    for (i, done) in report.steps.iter().enumerate().take(req.steps.len()) {
        steps.push(step_json(&dir, i, req, done)?);
    }
    let stood_in = |s: &[StoodIn]| json!(s.iter().map(StoodIn::to_json).collect::<Vec<_>>());
    let mut v = json!({
        "status": status,
        "ok": status == "done",
        "steps": steps,
        "exact": report.exact() && libraries.iter().all(|l| l.harmless().is_some()),
        "sandboxed": with.sandbox.is_some(),
        "screen": {"width": host_app::WIDTH, "height": host_app::HEIGHT, "dpi": host_app::DPI},
        "runtime": {"release": build.release, "api": build.profile.api},
        "pid": out.pid,
        "duration_ms": out.elapsed.as_millis() as u64,
        "timeout_s": req.timeout.as_secs(),
        "output": tail_text(&out.output),
        "output_truncated": out.truncated || out.output.len() > OUTPUT_SHOWN,
    });
    // What the start asked for: with the libraries, all of it is known before the first step.
    let mut start = libraries;
    if let Some(s) = &report.started {
        v["package"] = json!(s.package);
        v["activity"] = json!(s.activity);
        v["start_ms"] = json!(s.ms);
        start.extend(s.stood_in.iter().cloned());
    }
    start.extend(report.before_failing.iter().cloned());
    v["stood_in"] = stood_in(&start);
    if let Some(refused) = &report.refused {
        v["refused"] = refused.to_json();
    }
    if let Some(error) = report.error(&out.ending, &req.lines) {
        let output = String::from_utf8_lossy(&out.output);
        v["error"] = match host_app::loader_said(&out.ending, &output) {
            Some(why) => json!(format!("{error}: {why}")),
            None => json!(error),
        };
    }
    if let Some((_, stack)) = &report.failed {
        v["stack"] = json!(stack);
    }
    Ok(v)
}

/// One step of the answer.
fn step_json(work: &std::path::Path, i: usize, req: &Request, done: &host_app::StepResult) -> Result<Value, String> {
    let mut v = json!({"step": req.lines[i], "ok": done.ok, "ms": done.ms, "texts": done.texts});
    if let Some(top) = done.activities.last() {
        v["activity"] = json!(top);
    }
    if done.home {
        v["home"] = json!(true);
    }
    if let (Some(x), Some(y)) = (done.x, done.y) {
        v["x"] = json!(x);
        v["y"] = json!(y);
    }
    if let Some(error) = &done.error {
        v["error"] = json!(error);
    }
    if let Some(xml) = &done.xml {
        let tree = sim_core::a11y::uiautomator::parse(xml).map_err(|e| format!("{}: {e}", req.lines[i]))?;
        v["elements"] = json!(sim_core::a11y::flatten(&tree));
    }
    if let (Step::Screenshot(path), true) = (&req.steps[i], done.ok) {
        let png = app::read_screenshot(work, i).map_err(|e| e.to_string())?;
        let shot = crate::params::inline_bytes(|| {
            crate::params::png_result(host_app::WIDTH, host_app::HEIGHT, png, &path.as_ref().map_or(json!({}), |p| json!({"path": p})))
        })?;
        v["screenshot"] = shot;
    }
    if !done.stood_in.is_empty() {
        v["stood_in"] = json!(done.stood_in.iter().map(StoodIn::to_json).collect::<Vec<_>>());
    }
    Ok(v)
}

#[cfg(all(test, unix))]
#[path = "host_app_tests.rs"]
mod tests;
