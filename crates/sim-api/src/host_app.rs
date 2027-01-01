//! `host_app` (#4487), experimental: an APK's activity started on host ART, a list of steps done in that one process,
//! and what each showed. No device, no emulator, no KVM, and nothing left running: the process ends with the call, as
//! `host_test`'s do, unless the call says `keep` (#5838, [`runs`]). `prototype` on `host-art` keeps its apps itself
//! ([`Staying`]).
//!
//! No system runs behind the app. `emu-hostart`'s program answers what it asks of one, and the answer of this method
//! says where that answer was only a default (`stood_in`, `exact`: `sim_core::host_app`), so a caller can tell what a
//! run proves. The runtime, layoutlib and the framework are the ones `host_test` installs and keeps.
//!
//! One backend so far. The stock path, the same steps on a booted device, is #5583. An iOS app (`app`) goes to `host_app_ios.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use emu_hostart::app;
use emu_hostart::launch::Outcome;
use emu_hostart::runtime::Runtime;
use emu_hostart::sandbox::Sandbox;
use serde_json::{Value, json};
use sim_core::host_app::{self, NetSeen, Shape, Step, StoodIn};
use sim_core::host_art::{Build, Framework};
use sim_core::platform::Platform;
use sim_core::spans::span;
use sim_netshape::Profile;

use crate::host_app::runs::Asked;
use crate::host_test::{Host, OUTPUT_KEPT, OUTPUT_SHOWN, WorkDir, optional_path, tail_text};
use crate::left;
use crate::params::{opt_bool, str_param};

pub(crate) const METHODS: &[&str] = &["host_app"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The most a run may take, and what it may when the call doesn't say.
const MAX_TIMEOUT_S: u64 = 3600;
const DEFAULT_TIMEOUT_S: u64 = 120;

/// What the call asked for, checked.
#[derive(Clone)]
struct Request {
    apk: PathBuf,
    activity: Option<String>,
    /// As given, for the answer.
    lines: Vec<String>,
    steps: Vec<Step>,
    /// Permissions the app starts with, as if the user had given them before.
    grant: Vec<String>,
    /// Whether the app's animations take their time.
    animations: bool,
    strict: bool,
    /// Whether the app's code is confined to the run's folder, with no network.
    sandbox: bool,
    /// Whether the phone is on Wi-Fi and the app's connections are this host's; else it is in flight mode.
    network: bool,
    /// `dns` as the app's process reads it (`host_app::dns`).
    dns: Option<String>,
    /// `network_shape`, when the call gave one: the network the run starts with.
    shape: Option<Shape>,
    /// That network, for what changes it.
    start: Option<Profile>,
    /// The network in force after each step, when the run shapes one by then.
    networks: Vec<Option<Profile>>,
    timeout: Duration,
    install: bool,
    system_image: Option<PathBuf>,
    /// How long the app stays unused after the call, for one that stays.
    keep: Option<Duration>,
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let apk = optional_path(p, "apk")?
            .ok_or("`host_app` needs `apk`, the app's APK or bundle (.apkm, .xapk, .apks, or a directory of splits) on this host, `app`, an iOS app's .app built for the simulator, or `from_device`, a device to take the app from")?;
        let activity = str_param(p, "activity").map(str::to_owned);
        if activity.as_deref().is_some_and(|a| !a.contains('.') || a.contains(['/', ' '])) {
            return Err("`activity` is a class name with its package, such as com.example.MainActivity".into());
        }
        if let Some(name) = ["runtime", "force"].into_iter().find(|n| !p[*n].is_null()) {
            return Err(format!("`{name}` is for an iOS app (`app`), not for an APK"));
        }
        let sandbox = opt_bool(p, "sandbox")?.unwrap_or(true);
        let network = opt_bool(p, "network")?.unwrap_or(!sandbox);
        if network && sandbox {
            return Err("`network: true` needs `sandbox: false`: a confined Android app has no network. Do that for an app of your own only, since it then runs as you".into());
        }
        let dns = host_app::dns(&p["dns"])?;
        if dns.is_some() && !network {
            return Err("`dns` needs a network: with `sandbox: false`, and without `network: false`".into());
        }
        let mut now = None;
        let shape = match &p["network_shape"] {
            Value::Null => None,
            asked => {
                let (profile, set_fail) = next_network(asked, &Profile::default())?;
                let shape = shape_of(&profile, set_fail);
                now = Some(profile);
                Some(shape)
            }
        };
        if shape.is_some() && !network {
            return Err("`network_shape` needs a network: with `sandbox: false`, and without `network: false`".into());
        }
        let (lines, mut steps) = steps_of(p)?;
        let networks = networks(&lines, &mut steps, network, now.clone())?;
        let grant: Vec<String> = match p.get("grant") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a.iter().map(permission).collect::<Result<_, _>>()?,
            Some(v) => return Err(format!("`grant` is a list of permissions such as android.permission.CAMERA, not {v}")),
        };
        Ok(Request {
            apk,
            activity,
            steps,
            lines,
            grant,
            animations: opt_bool(p, "animations")?.unwrap_or(true),
            strict: opt_bool(p, "strict")?.unwrap_or(false),
            sandbox,
            network,
            dns,
            shape,
            start: now,
            networks,
            timeout: timeout_of(p)?,
            install: opt_bool(p, "install")?.unwrap_or(false),
            system_image: optional_path(p, "system_image")?,
            keep: runs::keep_of(p)?,
        })
    }

    fn asked(&self) -> Asked {
        Asked { lines: self.lines.clone(), steps: self.steps.clone(), networks: self.networks.clone(), timeout: self.timeout }
    }
}

/// The network in force after each step, when the run shapes one by then, which it does from `now` on if there is one. Each
/// network step gets its own here.
fn networks(lines: &[String], steps: &mut [Step], network: bool, mut now: Option<Profile>) -> Result<Vec<Option<Profile>>, String> {
    let mut all = Vec::new();
    for (line, step) in lines.iter().zip(steps) {
        if let Step::Network { asked, shape } = step {
            if !network {
                return Err(format!("step `{line}`: it needs a network, with `sandbox: false` and without `network: false`"));
            }
            match next_network(asked, now.as_ref().unwrap_or(&Profile::default())) {
                Ok((profile, set_fail)) => {
                    *shape = Some(shape_of(&profile, set_fail));
                    now = Some(profile);
                }
                // A step that can't be done: the run ends at it, with this.
                Err(why) => *shape = Some(Shape { error: Some(why), ..Shape::default() }),
            }
        }
        all.push(now.clone());
    }
    Ok(all)
}

/// The network after `asked`, `network_shape`'s parameters as that method checks them, over `now`; and whether its
/// `fail` is set by it. A preset replaces what there was, its `fail` too.
fn next_network(asked: &Value, now: &Profile) -> Result<(Profile, bool), String> {
    let Some(fields) = asked.as_object() else {
        return Err(format!("`network_shape` is an object such as {{\"preset\": \"offline\"}}, not {asked}"));
    };
    let given = |name: &str| fields.get(name).filter(|v| !v.is_null());
    if let Some(name) = fields.keys().find(|k| given(k).is_some() && !host_app::SHAPE_FIELDS.contains(&k.as_str())) {
        return Err(format!("`network_shape` of host_app takes no `{name}` (fields: {})", host_app::SHAPE_FIELDS.join(", ")));
    }
    // The method passes over these in another form.
    if let Some(v) = given("offline").filter(|v| !v.is_boolean()) {
        return Err(format!("`offline` is true or false, not {v}"));
    }
    if let Some(v) = given("preset").filter(|v| !v.is_string()) {
        return Err(format!("`preset` is a preset's name, not {v}"));
    }
    let mut profile = crate::params::shape_profile(asked, now.clone())?;
    let fail = crate::params::network_fail(asked)?;
    let set_fail = matches!(fail, Some(Some(_)));
    if let Some(fail) = fail {
        // When it counts from is the app's process's to say, as the step is reached.
        profile.fail = fail.map(|what| sim_netshape::ProfileFail { what, since_ms: 0 });
    }
    Ok((profile, set_fail))
}

/// `profile` as the app's process takes it. The phone has no network while every host is offline.
fn shape_of(profile: &Profile, set_fail: bool) -> Shape {
    let fail = profile.fail.as_ref().map(|f| {
        let (host, limit, seconds) = (f.what.host.as_deref(), f.what.limit, f.what.duration_s);
        format!("{} {} {} {}", f.what.kind.as_str(), host.unwrap_or("*"), limit.unwrap_or(0), seconds.unwrap_or(0))
    });
    Shape {
        flight: profile.offline && profile.rules.iter().all(|r| r.offline != Some(false)),
        conf: Profile { fail: None, ..profile.clone() }.to_conf(),
        fail,
        set_fail,
        error: None,
    }
}

/// A step's `network`: the profile in force after it, and `fail`'s hits and whether it ended, as `network_state` has
/// them.
fn network_json(profile: &Profile, seen: NetSeen) -> Value {
    let mut v = json!({"profile": profile, "hits": 0});
    if let Some(f) = &profile.fail {
        let limit = f.what.limit;
        // The shaper counts a call before it knows it is past the limit.
        let hits = limit.map_or(seen.hits, |l| seen.hits.min(l));
        let ended = seen.timed_out || limit.is_some_and(|l| seen.hits >= l);
        v["hits"] = json!(hits);
        v["fail"] = json!(sim_core::net_fail::Report { fail: f.what.clone(), hits, ended });
    }
    v
}

/// The call's steps, as given and read; a path a picture goes to is checked now, not when it is taken.
pub(crate) fn steps_of(p: &Value) -> Result<(Vec<String>, Vec<Step>), String> {
    let lines: Vec<String> = match p.get("steps") {
        None | Some(Value::Null) => vec!["observe".into()],
        Some(Value::Array(a)) => a
            .iter()
            .map(|s| s.as_str().map(str::to_owned).ok_or_else(|| format!("`steps` holds strings such as `tap Settings`, not {s}")))
            .collect::<Result<_, _>>()?,
        Some(v) => return Err(format!("`steps` is a list of strings such as `tap Settings`, not {v}")),
    };
    let steps = host_app::parse_steps(&lines)?;
    for path in steps.iter().filter_map(|s| if let Step::Screenshot(Some(path)) = s { Some(path) } else { None }) {
        crate::params::shot_path_ready(path)?;
    }
    Ok((lines, steps))
}

/// How long the run may take.
pub(crate) fn timeout_of(p: &Value) -> Result<Duration, String> {
    let secs = match p.get("timeout_s").filter(|v| !v.is_null()) {
        None => DEFAULT_TIMEOUT_S,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=MAX_TIMEOUT_S).contains(n))
            .ok_or_else(|| format!("`timeout_s` is whole seconds from 1 to {MAX_TIMEOUT_S}, not {v}"))?,
    };
    Ok(Duration::from_secs(secs))
}

/// A permission's name: one line, with a dot in it.
fn permission(v: &Value) -> Result<String, String> {
    let known = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
    let name = v.as_str().filter(|n| n.contains('.') && n.chars().all(known));
    name.map(str::to_owned).ok_or_else(|| format!("`grant` holds permissions such as android.permission.CAMERA, not {v}"))
}

/// The deadline a call's defaults decide, in seconds: what `schema.rs` checks the advertised default against.
#[cfg(test)]
pub(crate) fn options(p: &Value) -> Result<u64, String> {
    Request::parse(p).map(|r| r.timeout.as_secs())
}

/// What a call is refused for by its parameters alone: `from_device` asks before it reads the device.
pub(crate) fn check_params(p: &Value) -> Result<(), String> {
    Request::parse(p).map(drop)
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    if p["bundle_id"].is_string() || p["dry_run"] == true {
        return Err("`bundle_id` and `dry_run` go with `from_device`, which takes the app from a device".into());
    }
    if !p["app"].is_null() {
        return crate::host_app_ios::call(p);
    }
    runs::check(p)?;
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
    /// The APK, or a copy ART can map; for a bundle, a directory with its APKs.
    apk: PathBuf,
    /// The APK's own native libraries that won't load.
    libraries: Vec<StoodIn>,
    sandbox: Option<Sandbox>,
    network: bool,
}

fn check(host: &Host, sandbox: FindSandbox<'_>, req: &Request) -> Result<Found, String> {
    let build = host.support()?;
    if !req.apk.exists() {
        return Err(format!("apk {} isn't there", req.apk.display()));
    }
    let copy = || app::mappable(&req.apk, &cache(host), &crate::progress::call_canceled);
    let apk = span("start.mappable_copy", copy).map_err(|e| e.to_string())?;
    span("start.check", || check_copy(host, sandbox, req, build, apk))
}

/// The rest of it, on what ART will map.
fn check_copy(host: &Host, sandbox: FindSandbox<'_>, req: &Request, build: &'static Build, apk: PathBuf) -> Result<Found, String> {
    let libraries: Vec<StoodIn> = app::not_loaded(&apk).map_err(|e| e.to_string())?.iter().map(|l| StoodIn::library(l)).collect();
    let unknown: Vec<&str> = libraries.iter().filter(|l| l.harmless().is_none()).map(|l| l.name.as_str()).collect();
    if req.strict && !unknown.is_empty() {
        return Err(format!("strict: the APK has native libraries that don't load on this host (issue 5573): {}", unknown.join(", ")));
    }
    let sandbox = if req.sandbox { Some(sandbox().map_err(|e| e.to_string())?) } else { None };
    let runtime = host.installed_runtime(build, req.install)?;
    let image = host.image(build.profile, req.system_image.as_deref(), req.install)?;
    Ok(Found { build, runtime, image, apk, libraries, sandbox, network: req.network })
}

/// What this method makes once and keeps.
fn cache(host: &Host) -> PathBuf {
    host.sdk_root.join("simee/host-art/host-app")
}

fn act(host: &Host, compiler: Compiler<'_>, req: &Request, mut found: Found) -> Result<Value, String> {
    let libraries = std::mem::take(&mut found.libraries);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut ready = ready(host, compiler, found)?;
    #[cfg(unix)]
    let without = if req.install { boot_image::now(&mut ready, host) } else { boot_image::missing(&ready) };
    #[cfg(not(unix))]
    let without: Option<String> = None;
    #[cfg(unix)]
    if req.install
        && let Some(why) = template_code::now(&mut ready, host)
    {
        crate::progress::call_progress(&format!("the prototype template isn't compiled: {why}"));
    }
    let ready = std::sync::Arc::new(ready);
    let mut answer = start(host, req, libraries, &ready);
    if let (Ok(v), Some(why)) = (&mut answer, without) {
        v["no_boot_image"] = json!(why);
    }
    // After the call, so that no run shares the processor with it.
    #[cfg(unix)]
    {
        boot_image::later(ready.clone(), host);
        template_code::later(ready, host);
    }
    answer
}

/// Starts the app for this call alone, or to stay.
fn start(host: &Host, req: &Request, libraries: Vec<StoodIn>, with: &std::sync::Arc<Ready>) -> Result<Value, String> {
    match req.keep {
        None => launch(host, req, libraries, with),
        Some(idle) => keep(host, req, idle, libraries, with),
    }
}

/// The OpenGL an app's own renderer gets: what the emulator's renderer comes with. None is fetched for this.
fn opengl(sdk_root: &Path) -> Option<PathBuf> {
    let folder = std::fs::canonicalize(emu_sdk::renderer::find_lib64(sdk_root)?.join("gles_angle")).ok()?;
    app::OPENGL.iter().all(|f| folder.join(f).is_file()).then_some(folder)
}

fn ready(host: &Host, compiler: Compiler<'_>, found: Found) -> Result<Ready, String> {
    let text = |e: emu_hostart::Error| e.to_string();
    let canceled = &crate::progress::call_canceled;
    let profile = found.build.profile;
    let runtime = span("start.runtime", || host.open_runtime(found.build, found.runtime))?;
    let (framework, resources) = span("start.framework", || {
        let framework = host.open_framework(&found.image, profile)?;
        let resources = emu_hostart::framework::resources(&found.image, &host.framework_cache(), profile, canceled).map_err(text)?;
        Ok::<_, String>((framework, resources))
    })?;
    let native = span("start.native", || app::native(&cache(host), compiler, canceled)).map_err(text)?;
    let certificates = found
        .network
        .then(|| emu_hostart::framework::certificates(&found.image, &host.framework_cache(), profile, canceled).map_err(text))
        .transpose()?;
    let mut ready = Ready {
        certificates,
        runtime,
        framework,
        resources,
        native,
        sandbox: found.sandbox,
        stubs: PathBuf::new(),
        apk: found.apk,
        opengl: opengl(&host.sdk_root),
        codecs: crate::host_codecs::program(),
        image: None,
        code: None,
    };
    let work = WorkDir::new(&host.work_root)?;
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    ready.stubs = span("start.stubs", || app::stubs(&ready.host(), &dir, compiler)).map_err(text)?;
    drop(work);
    #[cfg(unix)]
    {
        span("start.boot_image", || boot_image::find(&mut ready, host));
        span("start.template_code", || template_code::find(&mut ready, host));
    }
    Ok(ready)
}

/// An app that stays on host ART after its start, for `prototype` (#5769): always confined, one process for one APK.
pub(crate) struct Staying {
    ready: std::sync::Arc<Ready>,
    work: WorkDir,
    libraries: Vec<StoodIn>,
    steps: Vec<Step>,
}

impl Staying {
    /// Gets everything `apk` needs ready, and `steps` for it to do once it is up. Nothing is installed: `host_app` does
    /// that when it is asked to.
    pub(crate) fn prepare(apk: &Path, steps: &[&str]) -> Result<Staying, String> {
        let host = Host::real();
        let req = Request::parse(&json!({"apk": apk, "steps": steps}))?;
        let mut found = check(&host, &Sandbox::of_host, &req)?;
        let libraries = std::mem::take(&mut found.libraries);
        Ok(Staying {
            ready: ready(&host, &app::find_compiler, found)?.into(),
            work: WorkDir::new(&host.work_root)?,
            libraries,
            steps: req.steps,
        })
    }

    /// The APK's native libraries that don't load here.
    pub(crate) fn libraries(&self) -> &[StoodIn] {
        &self.libraries
    }

    /// The run's folder, the only one the app writes in.
    pub(crate) fn folder(&self) -> &Path {
        &self.work.0
    }

    /// Runs the app until it ends or `canceled` says so; `on_start` gets its PID. The answer is why it ended, when that was not asked for.
    pub(crate) fn run(
        &self,
        live: app::Live<'_>,
        longest: Duration,
        on_start: &(dyn Fn(u32) + Sync),
        canceled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<String>, String> {
        let dir = std::fs::canonicalize(&self.work.0).map_err(|e| format!("{}: {e}", self.work.0.display()))?;
        let out = app::run(&app::Request {
            host: app::Host { canceled, ..self.ready.host() },
            stubs: &self.ready.stubs,
            work: &dir,
            apk: &self.ready.apk,
            activity: None,
            steps: &self.steps,
            grant: &[],
            animations: true,
            online: None,
            shape: None,
            dns: None,
            strict: None,
            live: Some(live),
            fed: None,
            code: self.ready.code.as_deref(),
            limits: app::Limits { timeout: longest, output: OUTPUT_KEPT, on_start },
        })
        .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            boot_image::later(self.ready.clone(), &Host::real());
            template_code::later(self.ready.clone(), &Host::real());
        }
        if out.canceled {
            return Ok(None);
        }
        Ok(host_app::parse(&out.results).error(&out.ending, &[]).map(|e| match tail_text(&out.output).trim() {
            "" => e,
            said => format!("{e}; it printed: {said}"),
        }))
    }
}

/// The boot image runs start from (#5702): used when it is there. A server makes one once a run needed it, and a
/// call that installs what a run needs makes one first. No other run waits for it, and one that can't be made costs only
/// the time it would have saved.
#[cfg(unix)]
mod boot_image {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use emu_hostart::boot_profile;
    use emu_hostart::image::{self, Made, Store};

    use super::{Host, Path, Ready, WorkDir, app, cache};

    fn store(host: &Host) -> Result<Store, String> {
        Store::at(cache(host).join("boot-image"), host.support()?.isa).map_err(|e| e.to_string())
    }

    /// Has `ready` start from its image, if there is one.
    pub(super) fn find(ready: &mut Ready, host: &Host) {
        if boot_profile::can_make(&ready.host())
            && let Ok(store) = store(host)
        {
            let found = boot_profile::find(&ready.host(), &store).ok().flatten();
            ready.image = found.map(|i| (i.location, i.session));
        }
    }

    /// The session this is, when `ready` has no image of it and could have one.
    fn wanted(ready: &Ready) -> Option<String> {
        let now = image::session()?;
        let has = ready.image.as_ref().is_some_and(|(_, session)| *session == now);
        (!has && boot_profile::can_make(&ready.host())).then_some(now)
    }

    /// What to tell a caller whose run starts slower than it could.
    pub(super) fn missing(ready: &Ready) -> Option<String> {
        let none = ready.image.is_none() && boot_profile::can_make(&ready.host());
        none.then(|| "none is made yet: `install` makes one, in about 8 s, and later starts take half the time".into())
    }

    /// Makes the image before the run that asked to have things installed. The answer is why there is none.
    pub(super) fn now(ready: &mut Ready, host: &Host) -> Option<String> {
        let session = wanted(ready)?;
        crate::progress::call_progress("making a boot image, so that apps start faster");
        let made = store(host).and_then(|store| make(ready, &session, &store, &host.work_root, &crate::progress::call_canceled));
        match made {
            Ok(Made::Image(i)) => ready.image = Some((i.location, i.session)),
            Ok(Made::Busy) => return Some("another simee is making it".into()),
            Ok(Made::Skipped(why)) | Err(why) => return Some(why),
        }
        None
    }

    /// In a process that will be there long enough (a server): makes the image on a thread of its own, when there is none or the
    /// host was started again since.
    pub(super) fn later(ready: Arc<Ready>, host: &Host) {
        static MAKING: AtomicBool = AtomicBool::new(false);
        if !crate::long_lived() {
            return;
        }
        let (Some(session), Ok(store)) = (wanted(&ready), store(host)) else { return };
        if MAKING.swap(true, Ordering::Relaxed) {
            return;
        }
        let work_root = host.work_root.clone();
        let made = std::thread::Builder::new().name("boot-image".into()).spawn(move || {
            if let Err(why) = make(&ready, &session, &store, &work_root, &crate::shutdown::shutting_down)
                && !crate::shutdown::shutting_down()
            {
                eprintln!("simee: no boot image for host ART: {why}");
            }
            MAKING.store(false, Ordering::Relaxed);
        });
        if made.is_err() {
            MAKING.store(false, Ordering::Relaxed);
        }
    }

    fn make(ready: &Ready, session: &str, store: &Store, work_root: &Path, canceled: &(dyn Fn() -> bool + Sync)) -> Result<Made, String> {
        let work = WorkDir::new(work_root)?;
        let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
        let host = app::Host { canceled, ..ready.host() };
        boot_profile::make(&host, &ready.stubs, store, session, &dir).map_err(|e| e.to_string())
    }
}

pub(crate) mod push;
pub(crate) mod runs;
pub(crate) mod setup;
#[cfg(unix)]
mod template_code;

/// Everything a run needs, installed and built.
struct Ready {
    /// Those the phone trusts, for one that is on Wi-Fi.
    certificates: Option<PathBuf>,
    runtime: Runtime,
    framework: Framework,
    resources: PathBuf,
    native: app::Native,
    sandbox: Option<Sandbox>,
    /// What answers the framework's missing natives.
    stubs: PathBuf,
    apk: PathBuf,
    opengl: Option<PathBuf>,
    /// What decodes video.
    codecs: Option<PathBuf>,
    /// The boot image it starts from, if one was made, and the session it was made in.
    image: Option<(PathBuf, String)>,
    /// The app's own compiled code, for one with a template's.
    code: Option<PathBuf>,
}

impl Ready {
    fn host(&self) -> app::Host<'_> {
        app::Host {
            runtime: &self.runtime,
            framework: &self.framework,
            resources: &self.resources,
            native: &self.native,
            opengl: self.opengl.as_deref(),
            codecs: self.codecs.as_deref().map(|program| app::Codecs {
                program,
                args: &[crate::host_codecs::COMMAND],
                formats: crate::host_codecs::FORMATS,
            }),
            image: self.image.as_ref().map(|(at, _)| at.as_path()),
            sandbox: self.sandbox.as_ref(),
            canceled: &crate::progress::call_canceled,
        }
    }
}

/// Runs the app for the call alone.
fn launch(host: &Host, req: &Request, libraries: Vec<StoodIn>, with: &Ready) -> Result<Value, String> {
    let work = WorkDir::new(&host.work_root)?;
    // The runtime wants one path for the files it is given, with no links in it.
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    crate::progress::call_progress("running the app on host ART");
    let limits = app::Limits { timeout: req.timeout, output: OUTPUT_KEPT, on_start: &|_| {} };
    let out = run_app(req, with, &dir, None, limits, &crate::progress::call_canceled)?;
    if out.canceled {
        return Err("canceled: host_app was canceled and its process was killed".into());
    }
    answer(req, libraries, with, &dir, 0, &out)
}

/// Runs the app's process in `dir`: with the request's steps to its end, or, with `fed`, with those that come there.
fn run_app(
    req: &Request,
    with: &Ready,
    dir: &Path,
    fed: Option<&std::fs::File>,
    limits: app::Limits<'_>,
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Outcome, String> {
    app::run(&app::Request {
        host: app::Host { canceled, ..with.host() },
        stubs: &with.stubs,
        work: dir,
        apk: &with.apk,
        activity: req.activity.as_deref(),
        steps: if fed.is_some() { &[] } else { &req.steps },
        grant: &req.grant,
        animations: req.animations,
        online: with.certificates.as_deref(),
        shape: req.shape.as_ref(),
        dns: req.dns.as_deref(),
        strict: req.strict.then(host_app::reviewed).as_deref(),
        live: None,
        fed,
        code: with.code.as_deref(),
        limits,
    })
    .map_err(|e| e.to_string())
}

/// Starts the app and keeps it (#5838).
fn keep(host: &Host, req: &Request, idle: Duration, libraries: Vec<StoodIn>, with: &std::sync::Arc<Ready>) -> Result<Value, String> {
    let records = left::records("host-app");
    if let Some(records) = &records {
        left::end(records, &sim_android::host::Native, &left::kill_group);
    }
    let work = WorkDir::new(&host.work_root)?;
    let dir = std::fs::canonicalize(&work.0).map_err(|e| format!("{}: {e}", work.0.display()))?;
    crate::progress::call_progress("starting the app on host ART");
    let app = Kept { req: req.clone(), ready: with.clone(), libraries, dir };
    runs::start(Box::new(app), work, idle, &req.asked(), req.start.clone(), records)
}

/// An app that stays, as [`runs`] has it.
struct Kept {
    req: Request,
    ready: std::sync::Arc<Ready>,
    /// The APK's own native libraries that don't load.
    libraries: Vec<StoodIn>,
    /// The run's folder, with no links in its path.
    dir: PathBuf,
}

impl runs::App for Kept {
    fn platform(&self) -> Platform {
        Platform::Android
    }

    fn about(&self) -> Value {
        json!({"app": self.req.apk, "sandboxed": self.req.sandbox, "network": self.req.network})
    }

    fn results(&self) -> PathBuf {
        app::results(&self.dir)
    }

    fn read(&self, p: &Value, now: Option<Profile>) -> Result<Asked, String> {
        let (lines, mut steps) = steps_of(p)?;
        let networks = networks(&lines, &mut steps, self.req.network, now)?;
        Ok(Asked { lines, steps, networks, timeout: timeout_of(p)? })
    }

    fn line(&self, i: usize, step: &Step) -> String {
        app::step_line(&self.dir, i, step)
    }

    fn run(&self, steps: &std::fs::File, on_start: &(dyn Fn(u32) + Sync), over: &(dyn Fn() -> bool + Sync)) -> Result<runs::Ended, String> {
        let limits = app::Limits { timeout: runs::NEVER, output: OUTPUT_KEPT, on_start };
        let out = run_app(&self.req, &self.ready, &self.dir, Some(steps), limits, over)?;
        // Steps that failed are their calls' to tell.
        let mut report = host_app::parse(&out.results);
        report.steps.retain(|s| s.crashed);
        let why = report.error(&out.ending, &[]).map(|e| match host_app::loader_said(&out.ending, &String::from_utf8_lossy(&out.output)) {
            Some(why) => format!("{e}: {why}"),
            None => e,
        });
        Ok(runs::Ended { ending: out.ending, end: None, output: (out.output, out.truncated), why })
    }

    fn answer(&self, told: runs::Told<'_>) -> Result<Value, String> {
        let Asked { lines, steps, networks, timeout } = told.asked;
        let req = Request { lines: lines.clone(), steps: steps.clone(), networks: networks.clone(), timeout: *timeout, ..self.req.clone() };
        let (output, truncated) = told.output;
        let out = Outcome {
            ending: told.ending,
            results: told.results,
            output,
            truncated,
            pid: told.pid,
            elapsed: told.elapsed,
            canceled: false,
        };
        let libraries = if told.starts { self.libraries.clone() } else { Vec::new() };
        answer(&req, libraries, &self.ready, &self.dir, told.first, &out)
    }

    fn forget(&self, i: usize) {
        app::forget_screenshot(&self.dir, i);
    }
}

/// What the call answers of an app that ran in `dir`, whose first step was the run's step `first`.
fn answer(req: &Request, libraries: Vec<StoodIn>, with: &Ready, dir: &Path, first: usize, out: &Outcome) -> Result<Value, String> {
    let build = with.runtime.build();
    let report = host_app::parse(&out.results);
    let status = report.status(&out.ending, req.steps.len());
    let mut steps = Vec::new();
    for (i, done) in report.steps.iter().enumerate().take(req.steps.len()) {
        let mut step = step_json(dir, first, i, req, done)?;
        if let Some(profile) = req.networks.get(i).and_then(Option::as_ref) {
            step["network"] = network_json(profile, done.net.unwrap_or_default());
        }
        steps.push(step);
    }
    let stood_in = |s: &[StoodIn]| json!(s.iter().map(StoodIn::to_json).collect::<Vec<_>>());
    let mut v = json!({
        "status": status,
        "ok": status == "done",
        "platform": "android",
        "steps": steps,
        "exact": report.exact() && libraries.iter().all(|l| l.harmless().is_some()),
        "sandboxed": with.sandbox.is_some(),
        "network": req.network,
        "boot_image": with.image.is_some(),
        "compiled": with.code.is_some(),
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

/// One step of the answer: the call's step `i`, whose first was the run's step `first`.
fn step_json(work: &Path, first: usize, i: usize, req: &Request, done: &host_app::StepResult) -> Result<Value, String> {
    let mut v = json!({"step": req.lines[i], "ok": done.ok, "ms": done.ms, "texts": done.texts});
    if let Some(top) = done.activities.last() {
        v["activity"] = json!(top);
    }
    if done.home {
        v["home"] = json!(true);
    }
    let (width, height) = done.screen();
    if width > height {
        v["screen"] = json!({"width": width, "height": height});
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
        let png = app::read_screenshot(work, first + i).map_err(|e| e.to_string())?;
        let shot = crate::params::inline_bytes(|| {
            crate::params::png_result(width, height, png, &path.as_ref().map_or(json!({}), |p| json!({"path": p})))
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
