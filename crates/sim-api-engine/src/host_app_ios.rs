//! `host_app` for iOS (experimental, docs/design/host-app-ios.md): an app built for the simulator as one process on an Apple
//! silicon Mac, on the installed iOS runtime's own libraries, with no simulator booted. `sim-hostapp` starts and ends it; this
//! is the call's checks and its answer, in the shape Android's has.
//!
//! `sandbox: false` runs it unconfined, as this user, with the network unless `network: false`; `force` lifts only the check of the iOS
//! version.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::host::Native;
use sim_core::apple_runtime::Runtime;
use sim_core::host_app::{Step, StoodIn};
use sim_core::host_app_ios as pure;
use sim_core::platform::Platform;
use sim_core::spans::span;
use sim_hostapp::run::{self, App, Outcome};
use sim_hostapp::runtime::{self, Files};
use sim_hostapp::{native, support};

use crate::host_app::{steps_of, timeout_of};
use crate::host_test::{OUTPUT_KEPT, OUTPUT_SHOWN, WorkDir, optional_path, tail_text};
use crate::left;
use crate::params::{opt_bool, str_param};

/// What the call asked for, checked.
struct Request {
    app: PathBuf,
    runtime: Option<String>,
    force: bool,
    network: bool,
    dns: Option<String>,
    sandbox: bool,
    lines: Vec<String>,
    steps: Vec<Step>,
    timeout: Duration,
    frames: crate::host_app_frames::Asked,
}

/// Android's own parameters, and why an iOS app has none of them.
const NOT_HERE: [(&str, &str); 7] = [
    ("activity", "an iOS app has one way in"),
    ("grant", "host_app can't give an iOS app a permission yet"),
    ("animations", "host_app can't turn an iOS app's animations off yet"),
    ("strict", "no list of reviewed answers exists for iOS, so every run is inexact"),
    ("install", "the iOS runtime is Xcode's to install: Settings, Components"),
    ("system_image", "`runtime` names the iOS version"),
    ("network_shape", "host_app doesn't shape an iOS app's network yet (issue 6178)"),
];

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let app = optional_path(p, "app")?.ok_or("`app` is the .app that Xcode built for the simulator")?;
        if !p["apk"].is_null() {
            return Err("`apk` is an Android app and `app` an iOS one: give one of them".into());
        }
        for (name, why) in NOT_HERE {
            if !p[name].is_null() {
                return Err(format!("`{name}` is for Android: {why}"));
            }
        }
        let sandbox = opt_bool(p, "sandbox")?.unwrap_or(true);
        let network = opt_bool(p, "network")?.unwrap_or(!sandbox);
        let dns = sim_core::host_app::dns(&p["dns"])?;
        if dns.is_some() && !network {
            return Err("`dns` needs a network: `network: true`, or `sandbox: false` without `network: false`".into());
        }
        let (lines, steps) = steps_of(p)?;
        pure::check_steps(&steps)?;
        Ok(Request {
            app,
            runtime: str_param(p, "runtime").map(str::to_owned),
            force: opt_bool(p, "force")?.unwrap_or(false),
            sandbox,
            network,
            dns,
            lines,
            steps,
            timeout: timeout_of(p)?,
            frames: crate::host_app_frames::Asked::parse(p)?,
        })
    }
}

/// What a run asks of this host before anything starts.
struct Host<'a> {
    support: &'a dyn Fn() -> sim_hostapp::Result<()>,
    runtimes: &'a dyn Fn() -> sim_hostapp::Result<Vec<Runtime>>,
}

/// What a call's defaults decide: the deadline in seconds, `force` and `network`.
#[cfg(any(test, feature = "testing"))]
pub fn options(p: &Value) -> Result<(u64, bool, bool), String> {
    Request::parse(p).map(|r| (r.timeout.as_secs(), r.force, r.network))
}

/// What a call is refused for by its parameters alone.
pub fn check_params(p: &Value) -> Result<(), String> {
    Request::parse(p).map(drop)
}

pub fn call(p: &Value) -> Result<Value, String> {
    run_with(&Host { support: &support, runtimes: &runtime::installed }, p)
}

fn run_with(host: &Host<'_>, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    let none = "host_app has no stock path for iOS yet: do the steps on a booted simulator with launch, tap and observe";
    crate::backend::run(
        "host_app",
        Platform::Ios,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| check(host, &req), |_: &mut (), found: Found| act(&req, &found)),
        (|_: &mut ()| Err::<(), String>(none.into()), |_: &mut (), ()| Err(none.into())),
    )
}

/// What the check found.
struct Found {
    runtime: Runtime,
    app: App,
}

fn check(host: &Host<'_>, req: &Request) -> Result<Found, String> {
    let text = |e: sim_hostapp::Error| e.to_string();
    (host.support)().map_err(text)?;
    let installed = span("start.runtimes", || (host.runtimes)()).map_err(text)?;
    let runtime = pure::choose(&installed, req.runtime.as_deref(), req.force)?.clone();
    let app = run::check_app(&req.app, &runtime.version).map_err(text)?;
    Ok(Found { runtime, app })
}

fn act(req: &Request, found: &Found) -> Result<Value, String> {
    let screen = (pure::SCREEN.width_px, pure::SCREEN.height_px);
    crate::host_app_frames::with_frames(&req.frames, Platform::Ios, screen, req.timeout, &mut |frames| act_with(req, found, frames))
}

fn act_with(req: &Request, found: &Found, frames: Option<&std::fs::File>) -> Result<Value, String> {
    let text = |e: sim_hostapp::Error| e.to_string();
    let canceled = &crate::progress::call_canceled;
    let files: Files =
        runtime::files(&found.runtime, Path::new(runtime::MADE_CACHES), &runtime::macos_build().map_err(text)?).map_err(text)?;
    let cache = sim_core::dirs::cache_subdir("host-app-ios");
    let native = span("start.native", || native::build(&cache, &native::xcode()?, &found.runtime.build, canceled)).map_err(text)?;
    let shaders = run::shader_cache().map_err(text)?;
    let records = left::records("host-app-ios");
    if let Some(records) = &records {
        left::end(records, &Native, &left::kill_group);
    }
    // Dropped after the folder: a record without a folder is harmless, and a folder without a record stays.
    let record = Mutex::new(None);
    let work = WorkDir::new(&std::env::temp_dir())?;
    crate::progress::call_progress("running the app on the iOS runtime's libraries");
    let out = run::run(&run::Request {
        native: &native,
        runtime: &found.runtime,
        files: &files,
        device_types: Path::new(run::DEVICE_TYPES),
        app: &found.app,
        steps: &req.steps,
        network: req.network,
        dns: req.dns.as_deref(),
        sandbox: req.sandbox,
        frames,
        work: &work.0,
        shader_cache: &shaders,
        timeout: req.timeout,
        output_limit: OUTPUT_KEPT,
        on_start: &|pid| {
            *record.lock().unwrap_or_else(|p| p.into_inner()) = records.as_deref().and_then(|to| left::record(to, &Native, pid, &[&work.0]))
        },
        canceled,
    })
    .map_err(text)?;
    if out.canceled {
        return Err("canceled: host_app was canceled and its processes were killed".into());
    }
    answer(req, found, &out, &|i| run::read_picture(&work.0, i).map_err(|e| e.to_string()))
}

fn answer(req: &Request, found: &Found, out: &Outcome, picture: &dyn Fn(usize) -> Result<Vec<u8>, String>) -> Result<Value, String> {
    let report = &out.report;
    let status = report.status(&out.ending, out.end.as_ref(), req.steps.len());
    let started = report.started.clone().unwrap_or_default();
    let stood_in = |s: &[StoodIn]| json!(s.iter().map(StoodIn::to_json).collect::<Vec<_>>());
    let mut steps = Vec::new();
    for (i, (done, line)) in report.steps.iter().zip(&req.lines).enumerate() {
        let mut v = json!({"step": line, "ok": done.ok, "ms": done.ms, "texts": done.texts, "settled": done.settled});
        if let (Some(x), Some(y)) = (done.x, done.y) {
            v["x"] = json!(x);
            v["y"] = json!(y);
        }
        if let Some(error) = &done.error {
            v["error"] = json!(error);
        }
        if let Some(tree) = &done.tree {
            v["elements"] = json!(pure::elements(tree, started.pid, &found.app.bundle.id)?);
        }
        if let (Step::Screenshot(path), true) = (&req.steps[i], done.ok) {
            let png = picture(i)?;
            v["screenshot"] = crate::params::inline_bytes(|| {
                let kept = path.as_ref().map_or(json!({}), |p| json!({"path": p}));
                crate::params::png_result(pure::SCREEN.width_px, pure::SCREEN.height_px, png, &kept)
            })?;
        }
        if !done.stood_in.is_empty() {
            v["stood_in"] = stood_in(&done.stood_in);
        }
        steps.push(v);
    }
    let mut v = json!({
        "status": status,
        "ok": status == "done",
        "platform": "ios",
        "bundle_id": found.app.bundle.id,
        "steps": steps,
        "stood_in": stood_in(&started.stood_in),
        // No system runs behind the app, and nobody has reviewed what that changes on iOS.
        "exact": false,
        "sandboxed": req.sandbox,
        "network": req.network,
        "screen": {"width": pure::SCREEN.width_px, "height": pure::SCREEN.height_px, "scale": pure::SCREEN.scale},
        "runtime": {"release": found.runtime.version, "build": found.runtime.build},
        "pid": if started.pid == 0 { out.pid } else { started.pid },
        "duration_ms": out.elapsed.as_millis() as u64,
        "timeout_s": req.timeout.as_secs(),
        "output": tail_text(&out.output),
        "output_truncated": out.truncated || out.output.len() > OUTPUT_SHOWN,
    });
    if report.started.is_some() {
        v["start_ms"] = json!(started.ms);
    }
    if let Some(error) = report.error(&out.ending, out.end.as_ref(), &req.lines) {
        v["error"] = json!(error);
    }
    if let Some((_, stack)) = &report.threw {
        v["stack"] = json!(stack);
    }
    Ok(v)
}

#[cfg(all(test, unix))]
#[path = "host_app_ios_tests.rs"]
mod tests;
