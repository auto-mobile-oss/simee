//! Camera links (#323): which camera source feeds each device camera. `camera_sources` lists the
//! host's cameras (real and virtual) and the synthetic kinds from `sim-camera`, with the host's
//! camera permission (read, never prompted for); `camera_link`, `camera_unlink` and
//! `camera_links` set, remove and report each device camera's source.
//!
//! This crate sits below `simee-api` (#3423): the method table's `call` and `resolve` come through
//! [`Methods`], what the calling session holds through [`Ctx`], and what the process is (a server or
//! not, its sockets, a simulator's surfaces) through [`Process`], which `simee-api` implements.
//!
//! Links are saved with the device (Android: `<avd>/simee/cameras.ini`, `sim_android::save_cameras`),
//! so every boot passes them to emu as `-camera-back` / `-camera-front` and they survive a server
//! restart. A running Android device is relinked live through emu's console (`camera link`).
//! Capture runs in emu, which shows the test card while a linked camera is unplugged; here a
//! webcam link whose camera the host no longer lists reports `source missing`.
//!
//! Another device's screen (`device:`, #325) is the exception: emu never captures it (emu links
//! neither device stack). The server captures it ([`device`]) and serves it to the
//! camera over a feed (`sim_camera::feed`) on `sim_android::camera_feed_socket`, one per camera,
//! and emu reads that as `feed:<socket>`: relinked live to it, and handed it at boot in place of
//! the saved `device:` link. The feed lives in the server, so a link made in another process is
//! handed to a running server, and a boot (re)starts the feeds of its saved `device:` links before
//! emu needs them; until a feed is served, emu shows the test card and tries again, backing off.
//!
//! iOS (`ios_link`): the same file under the simulator's data directory
//! (`<data>/simee/cameras.ini`). Each linked camera of a booted simulator is a `sim_camera::feed::Feed`
//! this process serves, the back camera on `<data>/cam.sock` and the front on `<data>/cam-front.sock`
//! (#691: the shim reads the socket of the camera an app has open, so the two link independently,
//! as on Android), and the shim is injected device-wide with `launchctl setenv` in the device. The feed lives as long as this process, so only a server (`simee serve`) links a
//! booted simulator; any other process hands the call to a running server or says it needs one.
//! A boot through simee reapplies the saved link ([`ios_booted`]); a shutdown, erase or delete
//! stops the feed ([`ios_stopped`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{Value, json};
use sim_android::{CAMERA_FACINGS, Device, saved_cameras, update_cameras};
use sim_camera::catalog::SYNTHETIC;
use sim_camera::{Authorization, HostCamera, SourceSpec};

pub use device::SourceDevice;
use sim_api_core::Methods;
use sim_api_core::params::{need_str, str_param};
use sim_core::platform::Platform;

#[cfg_attr(not(unix), allow(dead_code))]
pub mod device;
#[cfg(all(any(test, feature = "testing"), unix))]
pub mod testing;
#[cfg(all(test, unix))]
mod tests;

/// The camera methods, dispatched by [`call`].
pub const METHODS: &[&str] = &["camera_sources", "camera_link", "camera_unlink", "camera_links"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Where the host's cameras and its camera permission come from: the host, or a fake in tests.
pub trait Host: Send {
    /// The host's cameras (never needs the permission, never prompts).
    fn cameras(&self) -> Result<Vec<HostCamera>, String>;
    /// The host's camera permission, read without prompting.
    fn permission(&self) -> Result<Authorization, String>;
    /// What a permission status means here: the fix naming the app macOS attributes it to, and
    /// what the person can do (a fake knows no responsible app).
    fn advice(&self, status: Authorization) -> sim_camera::tcc::Advice {
        sim_camera::tcc::advise(status, None, false)
    }
    /// The device a `device:` source names, as a link checks it: the names it goes by (`booted`
    /// resolved) and its screen size now. `None`: no such device now (the link is saved as
    /// written, for when there is one).
    fn source_device(&self, query: &str) -> Result<Option<SourceDevice>, String> {
        let _ = query;
        Ok(None)
    }
}

/// The host's own cameras (AVFoundation on macOS, V4L2 on Linux) and TCC status.
struct HostCameras;

impl Host for HostCameras {
    fn cameras(&self) -> Result<Vec<HostCamera>, String> {
        sim_camera::host_cameras().map_err(|e| e.to_string())
    }

    fn permission(&self) -> Result<Authorization, String> {
        sim_camera::tcc::status().map_err(|e| e.to_string())
    }

    fn advice(&self, status: Authorization) -> sim_camera::tcc::Advice {
        sim_camera::tcc::host_advice(status)
    }

    fn source_device(&self, query: &str) -> Result<Option<SourceDevice>, String> {
        device::describe(query)
    }
}

/// Host cameras and a permission given by the caller instead of the host's (front ends' tests).
struct Fixed {
    cameras: Vec<HostCamera>,
    permission: Authorization,
}

impl Host for Fixed {
    fn cameras(&self) -> Result<Vec<HostCamera>, String> {
        Ok(self.cameras.clone())
    }

    fn permission(&self) -> Result<Authorization, String> {
        Ok(self.permission)
    }
}

/// A server or client of the simee API, as the camera methods see the process they run in: what
/// `simee-api` knows of its sockets, its own server and the simulator service.
pub trait Process: Send + Sync {
    /// Whether this process serves the API (`simee serve`, the desktop): its feeds outlive a call.
    fn serving(&self) -> bool;
    /// Whether this process is the desktop (the other server is then `simee serve`).
    fn is_desktop(&self) -> bool;
    /// Whether this process serves the API on `socket`.
    fn serves_on(&self, socket: &Path) -> bool;
    /// The socket `simee serve` listens on.
    fn default_socket(&self) -> PathBuf;
    /// The socket the desktop's API listens on.
    fn desktop_socket(&self) -> PathBuf;
    /// Connects to the simee server on `socket` and handshakes (`peer`: another simee program of
    /// this build, like the desktop, whose executable differs); `None` when none answers.
    fn connect(&self, socket: &Path, peer: bool) -> Option<Box<dyn Peer>>;
    /// How a simulator's feed hands frames to its shim as surfaces (#679); `None`: as bytes. `data_dir`
    /// is the simulator's data directory, which says the device set it is in (#3279).
    fn surfaces(&self, udid: &str, data_dir: &Path) -> Option<Arc<dyn sim_camera::feed::SurfaceLink>>;
}

/// A connection to another simee server, after its handshake: one call.
pub trait Peer {
    /// Calls `method`, waiting at most `timeout` for the answer: a server that took the call but
    /// never answers (wedged, or waiting on something this process holds) is an error, not a hang.
    fn call(self: Box<Self>, method: &str, params: &Value, timeout: std::time::Duration) -> Result<Value, String>;
}

/// What the camera methods read of the session that calls them: the table through [`Methods`], the
/// Android backend, the iOS device sets and the camera state the session keeps.
pub trait Ctx: Methods {
    /// The process this session runs in.
    fn process(&self) -> &'static dyn Process;
    /// The Android backend.
    fn android(&mut self) -> &sim_android::Android;
    /// The iOS device set this call names (`None`: the default set).
    fn call_device_set(&self) -> Result<Option<String>, String>;
    /// The iOS device set the environment names: the one a camera's `device:` source is found in.
    fn environment_device_set(&self) -> Result<Option<String>, String>;
    /// The session's camera state.
    fn camera(&mut self) -> &mut Session;
    /// The camera state and the iOS backend's simulators, together.
    fn camera_and_ios(&mut self) -> (&mut Session, Box<dyn IosHost + '_>);
}

/// The camera host a connection reads, made on first use; in tests, fakes of the iOS side too.
#[derive(Default)]
pub struct Session {
    host: Option<Box<dyn Host>>,
    /// The simulators and their launchctl (none: the iOS backend's).
    ios: Option<Box<dyn IosHost>>,
    /// The feeds, the shim, the server, and whether this process serves (none: this process's).
    env: Option<Env>,
}

impl Session {
    /// A session whose host has these cameras, (id, name, virtual) each, and whose camera
    /// permission is authorized or denied.
    pub fn fixed(cameras: &[(&str, &str, bool)], authorized: bool) -> Session {
        let cameras = cameras
            .iter()
            .map(|&(id, name, is_virtual)| HostCamera {
                id: id.into(),
                name: name.into(),
                kind: if is_virtual { sim_camera::CameraKind::Virtual } else { sim_camera::CameraKind::External },
                is_virtual,
                manufacturer: None,
                model: None,
                transport: None,
                path: None,
                formats: Vec::new(),
            })
            .collect();
        let permission = if authorized { Authorization::Authorized } else { Authorization::Denied };
        Session { host: Some(Box::new(Fixed { cameras, permission })), ..Session::default() }
    }
}

/// Dispatches one camera method.
pub fn call(s: &mut dyn Ctx, method: &str, p: &Value) -> Result<Value, String> {
    resume_feeds(s);
    match method {
        "camera_sources" => {
            let kind = str_param(p, "kind");
            with_env(s, |host, env| sources(host, env, kind))
        }
        "camera_links" => match str_param(p, "device") {
            None => {
                let android = s.android().clone();
                let mut rows = Vec::new();
                for info in android.devices() {
                    let d = android.device(&info.udid)?;
                    rows.extend(with_env(s, |host, env| link_rows(host, env, &d)));
                }
                // Simulators too, where the host has them (none on a host without the service).
                rows.extend(with_ios(s, |host, ios, env| {
                    let targets = ios.targets().unwrap_or_default();
                    Ok(targets.iter().flat_map(|t| ios_rows(host, &mut *ios, env, t)).collect::<Vec<_>>())
                })?);
                Ok(Value::Array(rows))
            }
            Some(_) => match target(s, p)? {
                Target::Android(d) => Ok(Value::Array(with_env(s, |host, env| link_rows(host, env, &d)))),
                Target::Ios(q) => with_ios(s, |host, ios, env| {
                    let t = ios.target(&q)?;
                    Ok(Value::Array(ios_rows(host, ios, env, &t)))
                }),
            },
        },
        "camera_link" => {
            let facings = facings(Some(need_str(p, "facing")?))?;
            let source = need_str(p, "source")?;
            device_source_in_environment_set(s, source)?;
            match target(s, p)? {
                Target::Android(d) => with_env(s, |host, env| link(host, env, &d, &facings, source)),
                Target::Ios(q) => with_ios(s, |host, ios, env| ios_link(host, ios, env, &q, &facings, source, p)),
            }
        }
        "camera_unlink" => {
            let facings = facings(str_param(p, "facing"))?;
            match target(s, p)? {
                Target::Android(d) => with_env(s, |host, env| unlink(host, env, &d, &facings)),
                Target::Ios(q) => with_ios(s, |host, ios, env| ios_unlink(host, ios, env, &q, &facings, p)),
            }
        }
        other => Err(format!("unknown camera method `{other}`")),
    }
}

/// Refuses a `device:` `source` from a call on another iOS device set than the environment's
/// (#409): the link outlives the call, and its device is found in the environment's set each time
/// its feed opens, so from a farm's set `device:booted` would be the default set's booted
/// simulator, and `device:farm-2` never found.
fn device_source_in_environment_set(s: &dyn Ctx, source: &str) -> Result<(), String> {
    if !matches!(SourceSpec::parse(source.trim()), Ok(SourceSpec::Device(_))) {
        return Ok(());
    }
    let (call, env) = (s.call_device_set()?, s.environment_device_set()?);
    if call == env {
        return Ok(());
    }
    let name = |set: &Option<String>| set.as_deref().map_or_else(|| "the default set".to_owned(), |dir| format!("the device set {dir}"));
    Err(format!(
        "a camera's `{}` source is found in the environment's device set ({}), not this call's ({}): link it from a call on \
         the environment's set, or run the server with {}={}",
        source.trim(),
        name(&env),
        name(&call),
        sim_core::device::DEVICE_SET_ENV,
        call.as_deref().unwrap_or("")
    ))
}

/// `boot`'s `camera_back` / `camera_front`: linked (and saved) before the boot, so the boot
/// passes them to emu (Android) or reapplies them ([`ios_booted`]). Then, on Android, the feeds of
/// the saved `device:` links are served before emu needs them (`serve_saved_feeds`).
pub fn before_boot(s: &mut dyn Ctx, p: &Value) -> Result<(), String> {
    resume_feeds(s);
    let asked: Vec<(&str, &str)> =
        [("back", "camera_back"), ("front", "camera_front")].into_iter().filter_map(|(f, k)| Some((f, str_param(p, k)?))).collect();
    for (_, source) in &asked {
        device_source_in_environment_set(s, source)?;
    }
    if asked.is_empty() {
        // Nothing to link: the boot reports a device it can't find itself.
        if let Ok(Target::Android(d)) = target(s, p) {
            with_env(s, |_, env| serve_saved_feeds(env, &d));
        }
        return Ok(());
    }
    match target(s, p)? {
        Target::Android(d) => with_env(s, |host, env| {
            for (facing, source) in asked {
                link(host, env, &d, &[facing], source)?;
            }
            serve_saved_feeds(env, &d);
            Ok(())
        }),
        Target::Ios(q) => with_ios(s, |host, ios, env| ios_before_boot(host, ios, env, &q, &asked)),
    }
}

/// `boot_many`'s Android devices (`udids`): the feeds of their saved `device:` links served before
/// emu needs them, by the helper `boot` uses (`serve_saved_feeds`); a device that can't be read
/// is left to the boot to report.
pub fn before_boot_many(s: &mut dyn Ctx, udids: &[String]) {
    resume_feeds(s);
    let android = s.android().clone();
    for udid in udids {
        if let Ok(d) = android.device(udid) {
            with_env(s, |_, env| serve_saved_feeds(env, &d));
        }
    }
}

/// Once per server, on its first camera call or boot (lazily, not at start: a server that never
/// touches a camera pays nothing, and any call that shows or changes a link comes through here
/// first): serves again the feeds that running devices' emus read for their saved `device:` links.
/// A server that starts while such a device runs (the last server stopped or was upgraded, or
/// `boot_many` booted it elsewhere) would otherwise leave that camera on the test card. Only a
/// camera emu reads from its feed socket now (`camera list`) is served.
fn resume_feeds(s: &mut dyn Ctx) {
    if !with_env(s, |_, env| env.serving && !env.feeds.resumed.swap(true, Ordering::SeqCst)) {
        return;
    }
    let android = s.android().clone();
    for info in android.devices() {
        let Ok(d) = android.device(&info.udid) else { continue };
        if d.running.as_ref().is_some_and(|r| r.simee) {
            with_env(s, |_, env| serve_read_feeds(env, &d));
        }
    }
}

/// Serves the saved `device:` links of running `d` whose camera its emu reads from the feed socket.
fn serve_read_feeds(env: &Env, d: &Device) {
    let (Some(avd), Some(live)) = (&d.avd, live(d)) else { return };
    for (facing, source) in saved_cameras(&avd.dir).into_iter().filter(|(_, s)| is_device(s)) {
        let socket = sim_android::camera_feed_socket(&avd.dir, &facing);
        let reads = live.iter().any(|(f, l)| *f == facing && l.strip_prefix("feed:").is_some_and(|p| Path::new(p) == socket));
        if !reads || env.feeds.source(&feed_key(d, &facing)).as_deref() == Some(source.as_str()) {
            continue;
        }
        if let Err(e) = serve_android(env, d, &facing, &source) {
            eprintln!("simee: {}'s {facing} camera ({source}) shows the test card: {e}", d.info.name);
        }
    }
}

/// Runs `f` with the camera host and this process's environment (or the session's fakes).
fn with_env<T>(s: &mut dyn Ctx, f: impl FnOnce(&dyn Host, &Env) -> T) -> T {
    let process = s.process();
    let Session { host, env, .. } = s.camera();
    let own;
    let env = match env {
        Some(env) => &*env,
        None => {
            own = Env::host(process);
            &own
        }
    };
    f(&**host.get_or_insert_with(|| Box::new(HostCameras)), env)
}

/// The device a call names: an Android device, or a simulator's query for the iOS side.
enum Target {
    Android(Box<Device>),
    Ios(String),
}

fn target(s: &mut dyn Ctx, p: &Value) -> Result<Target, String> {
    let (platform, udid) = s.resolve(p)?;
    match platform {
        Platform::Ios => Ok(Target::Ios(udid)),
        Platform::Android => s.android().device(&udid).map(|d| Target::Android(Box::new(d))),
    }
}

/// `facing`: back, front or both (none: both).
fn facings(facing: Option<&str>) -> Result<Vec<&'static str>, String> {
    match facing {
        None | Some("both") => Ok(CAMERA_FACINGS.to_vec()),
        Some(f) => CAMERA_FACINGS
            .iter()
            .find(|c| **c == f)
            .map(|c| vec![*c])
            .ok_or_else(|| format!("unknown facing `{f}`: a device camera is back, front or both")),
    }
}

/// `camera_sources`: every source a camera can link to, and the host's camera permission.
fn sources(host: &dyn Host, env: &Env, kind: Option<&str>) -> Result<Value, String> {
    let (want_host, want_virtual_only, want_synthetic) = match kind {
        None => (true, false, true),
        Some("host") => (true, false, false),
        Some("virtual") => (true, true, false),
        Some("synthetic") => (false, false, true),
        Some(other) => {
            return Err(format!("unknown kind `{other}`: host (the host's cameras), virtual (its virtual cameras) or synthetic"));
        }
    };
    let mut out = json!({"permission": permission_json(host)});
    let mut list = Vec::new();
    if want_host {
        match host.cameras() {
            Ok(cameras) => list.extend(cameras.iter().filter(|c| !want_virtual_only || c.is_virtual).map(|c| {
                json!({"source": c.source_id(), "name": c.name, "kind": c.kind, "virtual": c.is_virtual, "manufacturer": c.manufacturer,
                    "model": c.model, "transport": c.transport, "formats": c.formats})
            })),
            Err(e) => out["cameras_error"] = json!(e),
        }
    }
    if want_synthetic {
        list.extend(SYNTHETIC.iter().map(|k| {
            json!({"source": k.example, "name": k.prefix, "kind": "synthetic", "virtual": false, "description": k.description,
                "supported": k.supported})
        }));
    }
    out["sources"] = Value::Array(list);
    out["ready"] = ready_json(&*env.shim);
    Ok(out)
}

/// Whether each platform can link a camera from this process: Android always (emu serves its own
/// camera), iOS when the capture shim is built and insertable (`error` says what is missing).
fn ready_json(shim: &Shim) -> Value {
    let ios = match shim() {
        Ok(path) => json!({"ready": true, "shim": path.display().to_string()}),
        Err(e) => json!({"ready": false, "error": e}),
    };
    json!({"android": {"ready": true}, "ios": ios})
}

/// The host's camera permission: its status, the fix when it blocks a capture, what the person
/// can do about it (`action`: `none`, `ask`, `open-settings` or `reset-and-ask`) and the app macOS
/// attributes it to (`responsible`: `name`, `bundle_id`, `path`, `is_self`; null when unknown).
fn permission_json(host: &dyn Host) -> Value {
    match host.permission() {
        Ok(status) => {
            let a = host.advice(status);
            json!({"status": status.as_str(), "fix": a.fix, "action": a.action, "responsible": a.responsible})
        }
        Err(e) => json!({"status": "unknown", "fix": e, "action": "none", "responsible": null}),
    }
}

/// A source to save: its canonical id (a host camera by its stable id) and, for a host camera, its
/// name.
struct Resolved {
    id: String,
    name: Option<String>,
}

/// Refuses a value emu's console would change: it splits a command on whitespace and joins it
/// with single spaces, so a run of whitespace (or a tab, or a control character) would link
/// differently live than from the saved file at boot.
fn console_safe(value: &str) -> Result<(), String> {
    if value.chars().any(char::is_control) || value.chars().any(|c| c.is_whitespace() && c != ' ') || value.contains("  ") {
        return Err(
            "a source id can't contain control characters, or whitespace other than single spaces (the device console would change it, so the live link and the next boot would differ)"
                .into(),
        );
    }
    Ok(())
}

/// The device a camera `source` shows the screen of (`device:<udid or name>[:x,y,w,h]`), as written:
/// the device that call names besides its own `device`, which a policy must judge too.
pub fn source_device(source: &str) -> Option<String> {
    match SourceSpec::parse(source.trim()) {
        Ok(SourceSpec::Device(spec)) => Some(spec.device),
        _ => None,
    }
}

/// Resolves `source` to what `camera_link` saves: a host camera found by id, name, index or part
/// of its name (and the permission to capture it checked), a synthetic source checked, another
/// device's screen (never the `target` device's own, which goes by those names, `booted`
/// resolved first; its region checked against the screen it has now), `none` (camera off), or
/// `emulated` (the test card, as the stock emulator says).
fn resolve_source(host: &dyn Host, source: &str, target: &[&str]) -> Result<Resolved, String> {
    let source = source.trim();
    if source.contains(['\n', '\r']) {
        return Err("a source id is one line".into());
    }
    console_safe(source)?;
    let plain = |id: &str| Ok(Resolved { id: id.to_owned(), name: None });
    match source {
        "none" => return plain("none"),
        "emulated" | "virtualscene" => return plain("pattern:testcard"),
        _ => {}
    }
    let mut spec = SourceSpec::parse(source).map_err(|e| e.to_string())?;
    sim_camera::device::refuse_feedback(&spec, target).map_err(|e| e.to_string())?;
    if let SourceSpec::Device(device) = &mut spec {
        resolve_device(host, device, target)?;
    }
    match &spec {
        // What a boot hands emu in a `device:` link's place, and the server serves: never linked by
        // hand (a boot would drop it, so the link would say applied and then vanish).
        SourceSpec::Feed(_) => {
            Err("feed: is simee's own plumbing (the socket the server serves another device's screen on), not a source to link: \
             link device:<udid or name>[:x,y,w,h] for another device's screen"
                .into())
        }
        // A file the device's emulator opens later, from its own working directory: an absolute
        // path to a file that exists now.
        SourceSpec::Image(path) | SourceSpec::Video(path) if !path.is_absolute() => {
            Err(format!("{}:{}: give an absolute path (the device opens it, not this shell)", spec.kind(), path.display()))
        }
        SourceSpec::Image(path) | SourceSpec::Video(path) if !path.is_file() => {
            Err(format!("{}:{}: no such file", spec.kind(), path.display()))
        }
        SourceSpec::Video(path) if !cfg!(any(target_os = "macos", target_os = "linux")) => Err(format!(
            "video:{}: video files play on macOS (AVFoundation) and Linux only; here, use image:<path> for a still",
            path.display()
        )),
        SourceSpec::Webcam(query) => {
            let cameras = host.cameras()?;
            let camera = sim_camera::resolve_webcam(query, &cameras).map_err(|e| match e {
                sim_camera::Error::NotFound { .. } => {
                    let synthetic: Vec<&str> = SYNTHETIC.iter().filter(|k| k.supported).map(|k| k.example).collect();
                    format!("{e}; or link a synthetic source: {} (`camera_sources` lists them)", synthetic.join(", "))
                }
                e => e.to_string(),
            })?;
            let status = host.permission()?;
            if let Some(fix) = host.advice(status).fix {
                return Err(format!("{} ({}) can't be captured: camera permission is {}: {fix}", camera.name, camera.id, status.as_str()));
            }
            Ok(Resolved { id: camera.source_id(), name: Some(camera.name.clone()) })
        }
        _ => plain(&spec.to_string()),
    }
}

/// Checks a `device:` source against the device it names now: `booted` or a name resolved (to the
/// simulator's UDID or the AVD's id, which is saved: whatever is booted or created later can't
/// turn the link into a self-link or another device's feed), the resolved names
/// refused when they are the `target`'s own, and the region checked against the screen. A device
/// that isn't there now passes as written.
fn resolve_device(host: &dyn Host, device: &mut sim_camera::DeviceSpec, target: &[&str]) -> Result<(), String> {
    let Some(found) = host.source_device(&device.device)? else { return Ok(()) };
    for name in &found.names {
        let named = sim_camera::DeviceSpec { device: name.clone(), region: device.region };
        sim_camera::device::refuse_feedback(&SourceSpec::Device(named), target)
            .map_err(|e| if device.is_booted() { format!("device:booted is {name}: {e}") } else { e.to_string() })?;
    }
    // The identity is saved, not the query: a name or id another device may come to answer
    // (a second simulator of that name booting, an AVD created under it) would open that device
    // instead of the one the policy approved.
    if let Some(id) = found.names.first() {
        device.device.clone_from(id);
    }
    if let Some(screen) = found.screen {
        sim_camera::device::check_region(&device.device, device.region, screen).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// What a running device's emulator links each camera to now (`camera list`): `None` for a
/// device that isn't running under simee's emu, or an emulator that doesn't say.
fn live(d: &Device) -> Option<Vec<(String, String)>> {
    d.running.as_ref().filter(|r| r.simee)?;
    let lines = d.console(&["camera list".to_owned()]).ok()?;
    let links: Vec<(String, String)> = lines
        .iter()
        .filter_map(|l| l.split_once(':'))
        .map(|(f, s)| (f.trim().to_owned(), s.trim().to_owned()))
        .filter(|(f, _)| CAMERA_FACINGS.contains(&f.as_str()))
        .collect();
    (!links.is_empty()).then_some(links)
}

/// Relinks camera `facing` of a running device live, through emu's console.
fn relink(d: &Device, facing: &str, source: &str) -> Result<(), String> {
    d.console(&[format!("camera link {facing} {source}")]).map(drop).map_err(|e| {
        if e.contains("unknown command") {
            format!(
                "{}'s emu has no camera console (`camera link`, #321): rebuild it (`cargo build --release -p simee-emu`), \
                 reboot the device with `simee boot`, then link again",
                d.info.name
            )
        } else {
            format!("camera link {facing} {source}: {e}")
        }
    })
}

/// The saved links of `d`'s AVD.
fn saved(d: &Device) -> Result<(std::path::PathBuf, Vec<(String, String)>), String> {
    let avd = d.avd.as_ref().ok_or_else(|| format!("{}: its config.ini or system image can't be read", d.info.name))?;
    Ok((avd.dir.clone(), saved_cameras(&avd.dir)))
}

/// Refuses a device the stock emulator runs: it has no `camera link`.
fn simee_or_off(d: &Device) -> Result<bool, String> {
    match &d.running {
        None => Ok(false),
        Some(r) if r.simee => Ok(true),
        Some(r) => Err(format!(
            "{} is running under the stock emulator (PID {}), which can't relink cameras; shut it down, link, and boot it with `simee boot {}`",
            d.info.name, r.pid, d.info.udid
        )),
    }
}

/// Whether a saved or resolved source id is another device's screen, which the server serves to
/// the camera as a feed.
fn is_device(source: &str) -> bool {
    source.split_once(':').is_some_and(|(kind, _)| kind.eq_ignore_ascii_case("device"))
}

/// The key of an Android camera's feed among [`Feeds`] (an iOS simulator's is its UDID).
fn feed_key(d: &Device, facing: &str) -> String {
    format!("android:{}:{facing}", d.info.udid)
}

/// The socket camera `facing` of `d`'s AVD is served on: the path a boot hands emu
/// (`sim_android::camera_feed_socket`), checked to be the one `sim_camera::feed::socket_path_in`
/// gives (which also makes a fallback directory private).
#[cfg(unix)]
fn feed_socket(d: &Device, facing: &str) -> Result<PathBuf, String> {
    let avd = d.avd.as_ref().ok_or_else(|| format!("{}: its config.ini or system image can't be read", d.info.name))?;
    feed_socket_for(&avd.dir, facing)
}

/// [`feed_socket`] for the AVD in `avd_dir`.
#[cfg(unix)]
fn feed_socket_for(avd_dir: &Path, facing: &str) -> Result<PathBuf, String> {
    let boot = sim_android::camera_feed_socket(avd_dir, facing);
    let state = sim_android::state_dir(avd_dir);
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let served = sim_camera::feed::socket_path_in(&state, &format!("cam-{facing}.sock")).map_err(|e| e.to_string())?;
    if served != boot {
        return Err(format!("the camera feed's socket {} isn't the one a boot hands emu ({})", served.display(), boot.display()));
    }
    console_safe(&served.display().to_string()).map_err(|_| {
        format!("the camera feed's socket {} has whitespace emu's console would change: move the AVD to a plain path", served.display())
    })?;
    Ok(served)
}

#[cfg(not(unix))]
fn feed_socket(_d: &Device, _facing: &str) -> Result<PathBuf, String> {
    Err("another device's screen as a camera needs Unix sockets (its feed)".into())
}

/// Serves `source` (a `device:` id) to camera `facing` of `d` on its feed socket: the feed's
/// socket, and what [`Feeds::link`] did.
fn serve_android(env: &Env, d: &Device, facing: &str, source: &str) -> Result<(PathBuf, Linked), String> {
    let socket = feed_socket(d, facing)?;
    let spec = SourceSpec::parse(source).map_err(|e| e.to_string())?;
    let linked = env.feeds.link(&feed_key(d, facing), &socket, None, spec)?;
    Ok((socket, linked))
}

/// Before `d` boots: serves the feeds of its saved `device:` links (the boot hands emu their
/// sockets), here on a server, or by handing each link to a running server. A failure is reported
/// on stderr and the boot goes on (emu shows the test card until the feed is served).
fn serve_saved_feeds(env: &Env, d: &Device) {
    let Some(avd) = &d.avd else { return };
    for (facing, source) in saved_cameras(&avd.dir).into_iter().filter(|(_, s)| is_device(s)) {
        // Served already (a link made just now, or an earlier boot's): nothing to do.
        if env.serving && env.feeds.source(&feed_key(d, &facing)).as_deref() == Some(source.as_str()) {
            continue;
        }
        let served = if env.serving {
            serve_android(env, d, &facing, &source).map(drop)
        } else {
            match (env.server)("camera_link", &json!({"device": d.info.udid, "facing": facing, "source": source})) {
                Some(r) => r.map(drop),
                None => Err("no simee server (`simee serve`) of this build answers to serve its feed: start one, then link again".into()),
            }
        };
        if let Err(e) = served {
            eprintln!("simee: {}'s {facing} camera ({source}) shows the test card: {e}", d.info.name);
        }
    }
}

/// The error for a running device's `device:` link in a process whose feed would end with the call.
fn needs_server_android(d: &Device) -> String {
    format!(
        "{} is running, and another device's screen reaches its camera through a feed the simee server serves for as long as it \
         runs, but this call runs in its own process and no server of this build answers: start `simee serve`, then link again \
         (nothing was linked or saved)",
        d.info.name
    )
}

/// `facing` as a call names it (`both` for both cameras).
fn facing_param(facings: &[&str]) -> &'static str {
    match facings {
        [f] => CAMERA_FACINGS.iter().find(|c| *c == f).copied().unwrap_or("both"),
        _ => "both",
    }
}

/// `camera_link`: checks the source, relinks a running device live, then saves the link. Another
/// device's screen is served as a feed by the server ([`serve_android`]), which the camera is
/// relinked to; a call outside the server that links one, or replaces one, is handed to it.
fn link(host: &dyn Host, env: &Env, d: &Device, facings: &[&str], source: &str) -> Result<Value, String> {
    let resolved = resolve_source(host, source, &[&d.info.udid, &d.info.name])?;
    let (dir, links) = saved(d)?;
    let running = simee_or_off(d)?;
    let screen = is_device(&resolved.id);
    let replaces_screen = links.iter().any(|(f, s)| facings.contains(&f.as_str()) && is_device(s));
    let mut note = None;
    if (screen || replaces_screen) && !env.serving {
        // The server holds the feeds: it links, serves and saves this.
        let p = json!({"device": d.info.udid, "facing": facing_param(facings), "source": source});
        if let Some(r) = (env.server)("camera_link", &p) {
            return r;
        }
        if screen && running {
            return Err(needs_server_android(d));
        }
        if screen {
            note = Some(
                "another device's screen reaches this camera through a feed the simee server serves: have `simee serve` running when it \
                 boots, or it shows the test card"
                    .to_owned(),
            );
        }
    }
    // Feeds first (on a server), so a live relink finds them; each camera's console value.
    // Feeds started here (stopped again on a failure) and feeds switched or restarted here with
    // their previous sources (switched back, #1524), as `serve_live` does for a simulator.
    let mut started: Vec<&str> = Vec::new();
    let mut switched: Vec<(&str, String)> = Vec::new();
    let undo = |started: &[&str], switched: &[(&str, String)]| -> Vec<String> {
        for facing in started {
            env.feeds.stop(&feed_key(d, facing));
        }
        switched
            .iter()
            .rev()
            .map(|(facing, previous)| match serve_android(env, d, facing, previous) {
                Ok(_) => format!("the {facing} camera's feed was put back on {previous}"),
                Err(e) => format!("the {facing} camera's feed couldn't be put back on {previous}: {e}"),
            })
            .collect()
    };
    let mut values: Vec<String> = Vec::new();
    for facing in facings {
        if screen && env.serving {
            let previous = env.feeds.source(&feed_key(d, facing));
            let (socket, new) = serve_android(env, d, facing, &resolved.id).map_err(|e| with_restored(e, &undo(&started, &switched)))?;
            // Only a feed nobody served before stops on a failure: a switched or restarted one
            // served the camera, and goes back to what it served.
            match new {
                Linked::Started => started.push(facing),
                Linked::Switched | Linked::Restarted => switched.extend(previous.filter(|p| *p != resolved.id).map(|p| (*facing, p))),
            }
            values.push(format!("feed:{}", socket.display()));
        } else {
            values.push(resolved.id.clone());
        }
    }
    if running {
        let before = live(d);
        let mut done: Vec<(&str, String)> = Vec::new();
        for (facing, value) in facings.iter().zip(&values) {
            if let Err(e) = relink(d, facing, value) {
                // Put back what was relinked before the failure, and save nothing.
                let mut restored = Vec::new();
                for (done_facing, previous) in done.iter().rev() {
                    match relink(d, done_facing, previous) {
                        Ok(()) => restored.push(format!("the {done_facing} camera was put back on {previous}")),
                        Err(re) => restored.push(format!("the {done_facing} camera is still on {} ({re})", resolved.id)),
                    }
                }
                restored.extend(undo(&started, &switched));
                return Err(with_restored(e, &restored));
            }
            let previous = before
                .as_ref()
                .and_then(|b| b.iter().find(|(f, _)| f == facing))
                .map(|(_, s)| s.clone())
                .or_else(|| links.iter().find(|(f, _)| f == facing).map(|(_, s)| s.clone()))
                .unwrap_or_else(|| default_link(d, facing));
            done.push((facing, previous));
            let was_off = before.as_ref().is_some_and(|b| b.iter().any(|(f, s)| f == facing && s == "none"));
            if was_off && resolved.id != "none" {
                note = Some(format!(
                    "the guest lists its cameras once, at boot: reboot {} for its new {facing} camera to appear (the link is saved for that boot)",
                    d.info.name
                ));
            }
        }
    }
    // A camera that was on another device's screen and isn't now: its feed has no reader left.
    if !screen && env.serving {
        for facing in facings {
            env.feeds.stop(&feed_key(d, facing));
        }
    }
    update_cameras(&dir, |links| {
        for facing in facings {
            links.retain(|(f, _)| f != facing);
            links.push(((*facing).to_owned(), resolved.id.clone()));
        }
    })?;
    let mut out = json!({"device": d.info.udid, "applied": if running { "live" } else { "at_boot" }, "links": link_rows(host, env, d)});
    if let Some(name) = resolved.name {
        out["name"] = json!(name);
    }
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    Ok(out)
}

/// What camera `facing` is without a link: the AVD's own `hw.camera.<facing>`, as emu reads it
/// (`none` or empty: no camera; a source id as it is; any other stock value: the test card; an
/// absent key: stock's default, `emulated` for the back camera and `none` for the front).
fn avd_default(d: &Device, facing: &str) -> String {
    avd_camera(d.avd.as_ref().and_then(|a| a.get(&format!("hw.camera.{facing}"))), facing)
}

/// [`avd_default`] for a config value (`None`: the key is absent).
fn avd_camera(value: Option<&str>, facing: &str) -> String {
    match value.map(str::trim) {
        None => if facing == "back" { "emulated" } else { "none" }.into(),
        Some("" | "none") => "none".into(),
        Some(v) if v.contains(':') => v.into(),
        Some(_) => "emulated".into(),
    }
}

/// [`avd_default`] as emu reports it live: the stock test-card values are `pattern:testcard`.
fn default_link(d: &Device, facing: &str) -> String {
    match avd_default(d, facing).as_str() {
        "emulated" => "pattern:testcard".into(),
        other => other.into(),
    }
}

/// `camera_unlink`: removes the links; a running device goes back to the AVD's own cameras live.
/// A camera on another device's screen stops its feed (outside the server, the call is handed to
/// it, which holds the feed).
fn unlink(host: &dyn Host, env: &Env, d: &Device, facings: &[&str]) -> Result<Value, String> {
    let (dir, links) = saved(d)?;
    if !env.serving && links.iter().any(|(f, s)| facings.contains(&f.as_str()) && is_device(s)) {
        let p = json!({"device": d.info.udid, "facing": facing_param(facings)});
        if let Some(r) = (env.server)("camera_unlink", &p) {
            return r;
        }
    }
    let running = simee_or_off(d)?;
    let mut now = Vec::new();
    for facing in facings {
        let default = avd_default(d, facing);
        if running {
            relink(d, facing, &default_link(d, facing))?;
        }
        now.push(json!({"facing": facing, "source": default}));
    }
    if env.serving {
        for facing in facings {
            env.feeds.stop(&feed_key(d, facing));
        }
    }
    let unlinked: Vec<String> = links.iter().filter(|(f, _)| facings.contains(&f.as_str())).map(|(f, _)| f.clone()).collect();
    update_cameras(&dir, |links| links.retain(|(f, _)| !facings.contains(&f.as_str())))?;
    Ok(json!({"device": d.info.udid, "unlinked": unlinked, "now": now, "applied": if running { "live" } else { "at_boot" },
        "links": link_rows(host, env, d)}))
}

/// What emu reports for camera `facing` of `d`, with its feed (`feed:<the socket this camera is
/// served on>`) shown as the `device:` source it serves: what the server's feed serves, or, in a
/// process that doesn't hold it, the saved link. `true` when this process serves feeds and holds
/// none for it.
fn shown_live(env: &Env, d: &Device, facing: &str, live: String, saved: Option<&String>) -> (String, bool) {
    let Some(path) = live.strip_prefix("feed:") else { return (live, false) };
    let ours = d.avd.as_ref().is_some_and(|a| Path::new(path) == sim_android::camera_feed_socket(&a.dir, facing));
    if !ours {
        return (live, false);
    }
    match env.feeds.source(&feed_key(d, facing)) {
        Some(served) => (served, false),
        None => (saved.cloned().unwrap_or(live), env.serving),
    }
}

/// One row per linked camera of `d`: the saved link and, on a running device, what emu reports.
fn link_rows(host: &dyn Host, env: &Env, d: &Device) -> Vec<Value> {
    let saved = d.avd.as_ref().map(|a| saved_cameras(&a.dir)).unwrap_or_default();
    let live = live(d);
    let running = d.running.as_ref().is_some_and(|r| r.simee);
    let mut cameras: Option<Option<Vec<HostCamera>>> = None;
    let mut rows = Vec::new();
    for facing in CAMERA_FACINGS {
        let find = |list: &[(String, String)]| list.iter().find(|(f, _)| f == facing).map(|(_, s)| s.clone());
        let saved = find(&saved);
        let (live, unserved) = match live.as_deref().and_then(find) {
            Some(l) => {
                let (l, unserved) = shown_live(env, d, facing, l, saved.as_ref());
                (Some(l), unserved)
            }
            None => (None, false),
        };
        let (source, mut state) = match (&saved, &live) {
            (None, None) => continue,
            (None, Some(l)) if l == "none" => continue,
            // The AVD's own camera (emu maps the stock values to the test card): nobody linked it.
            (None, Some(l)) if *l == default_link(d, facing) => continue,
            (None, Some(l)) => (l.clone(), "unsaved"),
            (Some(s), Some(l)) if s != l => (s.clone(), "relinked"),
            (Some(s), _) => (s.clone(), if running { "linked" } else { "saved" }),
        };
        let effective = live.clone().unwrap_or_else(|| source.clone());
        let mut row = json!({"device": d.info.udid, "platform": "android", "facing": facing, "source": source});
        if live.is_some() {
            row["live"] = json!(live);
        }
        if effective == "none" {
            state = "off";
        } else if unserved {
            state = "feed missing";
            row["fix"] = json!(
                "its emu reads another device's screen from a feed this server doesn't serve (its saved link changed, or it was booted \
                 with no server running): link it again, or reboot \
                 the device with `simee boot`; it shows the test card meanwhile"
            );
        } else {
            webcam_state(host, &effective, &mut cameras, &mut row, &mut state, "the device shows the test card until it is back");
        }
        row["state"] = json!(state);
        rows.push(row);
    }
    rows
}

/// For a webcam link: the camera's name, or `source missing` / `permission missing` with the
/// fix, into `row` and `state` (`meanwhile`: what the device shows while the camera is missing).
/// `cameras` keeps the host's listing across rows.
fn webcam_state(
    host: &dyn Host,
    effective: &str,
    cameras: &mut Option<Option<Vec<HostCamera>>>,
    row: &mut Value,
    state: &mut &'static str,
    meanwhile: &str,
) {
    let Some(query) = effective.strip_prefix("webcam:") else { return };
    let cams = cameras.get_or_insert_with(|| host.cameras().ok());
    match cams.as_deref().map(|c| sim_camera::resolve_webcam(query, c)) {
        Some(Ok(c)) => {
            row["name"] = json!(c.name);
            if let Ok(status) = host.permission()
                && let Some(fix) = host.advice(status).fix
            {
                *state = "permission missing";
                row["fix"] = json!(fix);
            }
        }
        Some(Err(sim_camera::Error::NotFound { .. })) => {
            *state = "source missing";
            row["fix"] =
                json!(format!("the host doesn't list this camera now (unplugged, or its app quit): {meanwhile}, or link another source"));
        }
        _ => {}
    }
}

// ---- iOS: the simulator side of a link (#323, on #322's feed and shim) ----

/// The shim the device-wide injection inserts (`shims/ios-camera/build.sh` builds it), and the
/// hooks it loads from beside itself.
const SHIM: &str = "libsimee-camera.dylib";
const SHIM_HOOKS: &str = "libsimee-camera-hooks.dylib";

/// Names the shim to insert instead of the one found beside the simee executable.
pub const SHIM_ENV: &str = "SIMEE_CAMERA_SHIM";

const DYLD_INSERT: &str = "DYLD_INSERT_LIBRARIES";

/// What a feed serves when a reader doesn't ask for a size: a portrait phone camera at 30 fps, as
/// #322 measured.
#[cfg_attr(not(unix), allow(dead_code))]
const FEED_SPEC: (u32, u32, u32) = (720, 960, 30);

const RELAUNCH: &str = "apps that were already running get the camera when relaunched (`simee terminate`, then `simee launch`), and an app \
     needs its camera permission (`simee privacy <udid> grant camera <bundle id>`)";

/// A simulator as the camera links see it.
#[derive(Clone, Debug)]
pub struct IosTarget {
    pub udid: String,
    pub name: String,
    pub data_dir: PathBuf,
    pub booted: bool,
}

/// The simulators, and `launchctl` inside one: the iOS backend, or a fake in tests.
pub trait IosHost {
    /// The simulator `query` (a UDID or name) names.
    fn target(&mut self, query: &str) -> Result<IosTarget, String>;
    /// Every simulator.
    fn targets(&mut self) -> Result<Vec<IosTarget>, String>;
    /// Runs the device's own launchctl with `args` and `env` added: its stdout and stderr.
    fn launchctl(&mut self, udid: &str, args: &[String], env: &[(String, String)]) -> Result<(String, String), String>;
}

/// A running feed of one camera (a simulator's or an Android device's):
/// `sim_camera::feed::Feed`, or a fake in tests. Dropping it stops it (and removes its socket).
pub trait LiveFeed: Send {
    /// The source id it serves now.
    fn source(&self) -> String;
    fn set_source(&self, source: SourceSpec);
    fn path(&self) -> PathBuf;
}

#[cfg(unix)]
impl LiveFeed for sim_camera::feed::Feed {
    fn source(&self) -> String {
        sim_camera::feed::Feed::source(self).to_string()
    }

    fn set_source(&self, source: SourceSpec) {
        sim_camera::feed::Feed::set_source(self, source);
    }

    fn path(&self) -> PathBuf {
        sim_camera::feed::Feed::path(self).to_owned()
    }
}

/// What a call says when a feed it would serve (or stop) is another process's: the desktop owns a
/// feed it serves (#690, #870).
#[cfg_attr(not(unix), allow(dead_code))]
pub const DESKTOP_SERVES: &str = "the simee desktop serves this device's camera: change it there, or quit it";

/// The same, in the desktop: the other server is `simee serve`.
#[cfg_attr(not(unix), allow(dead_code))]
const SERVER_SERVES: &str = "a `simee serve` process serves this device's camera: change it there, or stop it";

/// Who a process that finds a feed served by another process says serves it.
#[cfg_attr(not(unix), allow(dead_code))]
fn other_serves(process: &dyn Process) -> &'static str {
    if process.is_desktop() { SERVER_SERVES } else { DESKTOP_SERVES }
}

/// What [`Feeds::link`] did to a camera's feed. A rollback undoes each differently: a started
/// feed is stopped, a switched or restarted one goes back to its previous source (a restarted
/// feed served the camera before, so stopping it would leave the link saved with no feed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Linked {
    /// The running feed moved to the new source.
    Switched,
    /// No feed ran: one was started.
    Started,
    /// A feed ran, but its socket was gone (the device was erased under it) or moved: a new one was started.
    Restarted,
}

/// Starts a feed: the key it is kept under (a simulator's camera, `<udid>:<facing>` ([`ios_key`]), or
/// an Android camera's `android:<avd>:<facing>`), its socket, a simulator's data directory, and its
/// source.
type Serve = dyn Fn(&str, &Path, Option<&Path>, SourceSpec) -> Result<Box<dyn LiveFeed>, String> + Send + Sync;

/// The feeds this process serves: one per linked simulator camera (`<udid>:<facing>`), one per
/// Android camera linked to another device's screen (`android:<avd>:<facing>`).
pub struct Feeds {
    serve: Box<Serve>,
    live: Mutex<HashMap<String, Box<dyn LiveFeed>>>,
    /// The feeds running devices read were served again ([`resume_feeds`]): once per server.
    resumed: AtomicBool,
}

/// This process's feeds, made on first use (a process that never links serves none).
static FEEDS: OnceLock<Arc<Feeds>> = OnceLock::new();

impl Feeds {
    pub fn new(
        serve: impl Fn(&str, &Path, Option<&Path>, SourceSpec) -> Result<Box<dyn LiveFeed>, String> + Send + Sync + 'static,
    ) -> Feeds {
        Feeds { serve: Box::new(serve), live: Mutex::new(HashMap::new()), resumed: AtomicBool::new(false) }
    }

    /// This process's feeds: real ones, all reading one capture hub (so two cameras linked to one
    /// source share one capture), whose opener reads other devices' screens too.
    fn host(process: &'static dyn Process) -> Arc<Feeds> {
        FEEDS
            .get_or_init(|| Arc::new(Feeds::new(move |key, socket, data, source| serve_host_feed(process, key, socket, data, source))))
            .clone()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Box<dyn LiveFeed>>> {
        self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Serves `source` to `udid`'s shim on `socket`: relinks its running feed live (every reader
    /// moves without reconnecting), or starts one ([`Linked`] says which). `data_dir`: a simulator's.
    fn link(&self, udid: &str, socket: &Path, data_dir: Option<&Path>, source: SourceSpec) -> Result<Linked, String> {
        let stale = {
            let mut live = self.lock();
            // A feed whose socket is gone (the device was erased under it) or moved is started anew.
            if let Some(feed) = live.get(udid).filter(|f| f.path() == socket && socket.exists()) {
                feed.set_source(source);
                return Ok(Linked::Switched);
            }
            live.remove(udid)
        };
        let linked = if stale.is_some() { Linked::Restarted } else { Linked::Started };
        // Dropping a feed joins its readers (up to their write timeout): not under the lock every
        // other device's link and `camera_links` take.
        if let Some(stale) = stale {
            sim_api_core::shutdown::forget(&stale.path());
        }
        let feed = (self.serve)(udid, socket, data_dir, source)?;
        // The feed lives in a static, so it never drops on a signal's exit: the shutdown removes
        // its socket instead (its listener stays open until the process ends).
        sim_api_core::shutdown::remove_on_exit(&feed.path());
        self.lock().insert(udid.to_owned(), feed);
        Ok(linked)
    }

    /// Stops `udid`'s feed; whether one ran.
    fn stop(&self, udid: &str) -> bool {
        let feed = self.lock().remove(udid);
        if let Some(feed) = &feed {
            sim_api_core::shutdown::forget(&feed.path());
        }
        feed.is_some()
    }

    /// Stops every feed this process serves, removing their sockets (the desktop's quit).
    fn stop_all(&self) {
        let feeds = std::mem::take(&mut *self.lock());
        for feed in feeds.values() {
            sim_api_core::shutdown::forget(&feed.path());
        }
        drop(feeds);
    }

    /// The source `udid`'s feed serves now.
    fn source(&self, udid: &str) -> Option<String> {
        self.lock().get(udid).map(|f| f.source())
    }
}

#[cfg(unix)]
fn serve_host_feed(
    process: &dyn Process,
    key: &str,
    socket: &Path,
    data_dir: Option<&Path>,
    source: SourceSpec,
) -> Result<Box<dyn LiveFeed>, String> {
    static HUB: OnceLock<Arc<sim_camera::Hub>> = OnceLock::new();
    let hub = HUB.get_or_init(|| Arc::new(sim_camera::Hub::new(device::DeviceOpener::default()))).clone();
    let (w, h, fps) = FEED_SPEC;
    let spec = sim_camera::FrameSpec::new(w, h, fps).map_err(|e| e.to_string())?;
    // A simulator's shim of protocol 2 takes its frames as surfaces handed into the device (#679);
    // an Android camera's reader (emu) reads bytes.
    let udid = key.rsplit_once(':').map_or(key, |(udid, _)| udid);
    let surfaces = data_dir.filter(|_| sim_core::device::is_udid(udid)).and_then(|dir| process.surfaces(udid, dir));
    let feed = sim_camera::feed::Feed::serve_with(hub, socket, source, spec, surfaces).map_err(|e| match e {
        // This process holds no feed on the socket (`Feeds::link` relinks its own): another does.
        sim_camera::Error::Busy(_) if sim_camera::feed::is_served(socket) => {
            format!("{} (a feed is already served on {} by another simee process)", other_serves(process), socket.display())
        }
        e => e.to_string(),
    })?;
    Ok(Box::new(feed))
}

#[cfg(not(unix))]
fn serve_host_feed(
    _process: &dyn Process,
    _key: &str,
    _socket: &Path,
    _data_dir: Option<&Path>,
    _source: SourceSpec,
) -> Result<Box<dyn LiveFeed>, String> {
    Err("a camera feed needs Unix sockets".into())
}

/// The socket camera `facing` of a simulator listens on (`sim_camera::feed::facing_socket_path`).
#[cfg(unix)]
fn socket_path(data_dir: &Path, facing: &str) -> Result<PathBuf, String> {
    sim_camera::feed::facing_socket_path(data_dir, facing).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn socket_path(data_dir: &Path, facing: &str) -> Result<PathBuf, String> {
    Ok(data_dir.join(if facing == "front" { "cam-front.sock" } else { "cam.sock" }))
}

/// The socket variables the shim reads: the back camera's and the front camera's.
#[cfg(unix)]
const SOCKET_ENV: &str = sim_camera::feed::SOCKET_ENV;
#[cfg(not(unix))]
const SOCKET_ENV: &str = "SIMEE_CAMERA_SOCKET";
#[cfg(unix)]
const FRONT_SOCKET_ENV: &str = sim_camera::feed::FRONT_SOCKET_ENV;
#[cfg(not(unix))]
const FRONT_SOCKET_ENV: &str = "SIMEE_CAMERA_SOCKET_FRONT";

/// A socket variable's value for a camera the device doesn't have: the shim leaves it out.
#[cfg(unix)]
const NO_CAMERA: &str = sim_camera::feed::NO_CAMERA;
#[cfg(not(unix))]
const NO_CAMERA: &str = "none";

/// The variable that names camera `facing`'s socket to the shim.
fn socket_env(facing: &str) -> &'static str {
    if facing == "front" { FRONT_SOCKET_ENV } else { SOCKET_ENV }
}

/// The key a simulator camera's feed is kept under.
fn ios_key(udid: &str, facing: &str) -> String {
    format!("{udid}:{facing}")
}

/// The cameras `links` turns on (a source other than `none`), with their sources, back first.
fn linked(links: &[(String, String)]) -> Vec<(&'static str, String)> {
    CAMERA_FACINGS.iter().filter_map(|f| links.iter().find(|(lf, s)| lf == f && s != "none").map(|(_, s)| (*f, s.clone()))).collect()
}

type Shim = dyn Fn() -> Result<PathBuf, String>;
type Server = dyn Fn(&str, &Value) -> Option<Result<Value, String>>;

/// What an iOS link needs of this process: its feeds, the shim, whether it is a server (whose
/// feeds outlive the call), and the server to hand a call to when it isn't one.
pub struct Env {
    process: &'static dyn Process,
    feeds: Arc<Feeds>,
    shim: Box<Shim>,
    serving: bool,
    /// Calls a running server of this build (`None`: none answers).
    server: Box<Server>,
    /// Calls the other simee server of this build (the desktop's API from `simee serve`, `simee
    /// serve`'s from the desktop), whose feed this process can't stop itself (`None`: none
    /// answers). Never this process's own.
    #[cfg_attr(not(unix), allow(dead_code))]
    peer: Box<Server>,
}

impl Env {
    /// This process's.
    fn host(process: &'static dyn Process) -> Env {
        Env {
            process,
            feeds: Feeds::host(process),
            shim: Box::new(|| find_shim(std::env::var_os(SHIM_ENV).map(PathBuf::from), std::env::current_exe().ok())),
            serving: process.serving(),
            // The desktop serves the API too, so a call outside a server is handed to it when
            // no `simee serve` answers: it holds the feed it serves.
            server: Box::new(move |method, params| {
                call_socket(process, &process.default_socket(), method, params, false)
                    .or_else(|| call_peer(process, &peer_sockets(process), method, params))
            }),
            // `simee serve` only on the exact-executable handshake (the CLI's own), the desktop
            // as a peer: a peer handshake doesn't check the executable, so it never reaches a
            // stale `simee serve` of the same build and environment.
            peer: Box::new(move |method, params| {
                let default = process.default_socket();
                let serve = (!process.serves_on(&default)).then(|| call_socket(process, &default, method, params, false)).flatten();
                serve.or_else(|| call_peer(process, &peer_sockets(process), method, params))
            }),
        }
    }

    /// An environment with these fakes, in a process that serves on no socket.
    #[cfg(all(any(test, feature = "testing"), unix))]
    pub fn fake(
        feeds: Arc<Feeds>,
        shim: impl Fn() -> Result<PathBuf, String> + 'static,
        serving: bool,
        server: impl Fn(&str, &Value) -> Option<Result<Value, String>> + 'static,
    ) -> Env {
        Env { process: &testing::PROCESS, feeds, shim: Box::new(shim), serving, server: Box::new(server), peer: Box::new(|_, _| None) }
    }

    /// This environment with the other server answered by `peer`.
    #[cfg(all(any(test, feature = "testing"), unix))]
    pub fn with_peer(mut self, peer: impl Fn(&str, &Value) -> Option<Result<Value, String>> + 'static) -> Env {
        self.peer = Box::new(peer);
        self
    }

    /// Whether a server answers that a call can be handed to.
    fn server_answers(&self) -> bool {
        (self.server)("identity", &Value::Null).is_some_and(|r| r.is_ok())
    }
}

/// Calls `method` on the server at `socket` (`peer`: another simee program of this build, like the
/// desktop, whose executable differs); `None` when none answers.
fn call_socket(process: &dyn Process, socket: &Path, method: &str, params: &Value, peer: bool) -> Option<Result<Value, String>> {
    call_socket_within(process, socket, method, params, peer, FORWARD_TIMEOUT)
}

/// [`call_socket`], waiting at most `timeout` for the answer.
fn call_socket_within(
    process: &dyn Process,
    socket: &Path,
    method: &str,
    params: &Value,
    peer: bool,
    timeout: std::time::Duration,
) -> Option<Result<Value, String>> {
    let client = process.connect(socket, peer)?;
    let start = std::time::Instant::now();
    Some(client.call(method, params, timeout).map_err(|e| match start.elapsed() >= timeout {
        true => no_answer(socket, method, timeout, &e),
        false => e,
    }))
}

/// Why a call handed to the server on `socket` failed when it didn't answer within `timeout`.
/// Nothing here was touched yet, but the call went out: that server may still finish it.
fn no_answer(socket: &Path, method: &str, timeout: std::time::Duration, e: &str) -> String {
    format!(
        "the simee server on {} didn't answer {method} within {timeout:?} ({e}): nothing was changed here, but that server \
         may still finish the call, so its change may yet take effect; check `camera_links` before trying again",
        socket.display()
    )
}

/// How long a call handed to another simee server may take: its camera link or unlink waits for
/// the device's lock and then runs a few device `launchctl`s, each bounded by
/// [`sim_api_core::launchd_env::TIMEOUT`].
const FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The sockets a program of another executable may serve on, peered without an executable check:
/// the desktop's alone. `simee serve`'s socket is reached only by the exact handshake.
fn peer_sockets(process: &dyn Process) -> Vec<PathBuf> {
    vec![process.desktop_socket()]
}

/// Calls `method` on the first of `sockets` that a peer answers on, skipping those this process
/// serves on itself: a call to its own socket would wait for the very call that made it.
fn call_peer(process: &dyn Process, sockets: &[PathBuf], method: &str, params: &Value) -> Option<Result<Value, String>> {
    sockets.iter().filter(|s| !process.serves_on(s)).find_map(|s| call_socket(process, s, method, params, true))
}

/// Runs `f` with the camera host, the simulators (the iOS backend's, or the session's fake) and
/// this process's environment (or the session's fake).
fn with_ios<T>(s: &mut dyn Ctx, f: impl FnOnce(&dyn Host, &mut dyn IosHost, &Env) -> Result<T, String>) -> Result<T, String> {
    let process = s.process();
    let (camera, mut backend) = s.camera_and_ios();
    let own;
    let env = match &camera.env {
        Some(env) => env,
        None => {
            own = Env::host(process);
            &own
        }
    };
    let host: &dyn Host = &**camera.host.get_or_insert_with(|| Box::new(HostCameras));
    let sims: &mut dyn IosHost = match camera.ios.as_deref_mut() {
        Some(fake) => fake,
        None => &mut *backend,
    };
    f(host, sims, env)
}

/// The shim to insert: `explicit` (`SIMEE_CAMERA_SHIM`), else `ios-camera/` beside the simee
/// executable or one directory up (`target/ios-camera`, where `shims/ios-camera/build.sh` puts it
/// for `target/{debug,release}/simee`), around the path simee was run by and then the file it links
/// to. Its hooks must be beside it. A missing shim names the
/// build command.
pub fn find_shim(explicit: Option<PathBuf>, exe: Option<PathBuf>) -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = match explicit {
        Some(path) => vec![std::path::absolute(&path).unwrap_or(path)],
        None => {
            let exes = exe.as_deref().map(sim_core::exe::invoked_and_linked).unwrap_or_default();
            let dirs = exes.iter().filter_map(|e| e.parent());
            dirs.flat_map(|d| [d.join("ios-camera").join(SHIM), d.parent().unwrap_or(d).join("ios-camera").join(SHIM)]).collect()
        }
    };
    for shim in &candidates {
        if shim.is_file() && shim.with_file_name(SHIM_HOOKS).is_file() {
            let found = std::fs::canonicalize(shim).unwrap_or_else(|_| shim.clone());
            insertable(&found)?;
            return Ok(found);
        }
    }
    let looked: Vec<String> = candidates.iter().map(|c| c.display().to_string()).collect();
    Err(format!(
        "the iOS camera shim isn't built: run `shims/ios-camera/build.sh` (it writes target/ios-camera/{SHIM} and {SHIM_HOOKS}), or set \
         {SHIM_ENV} to a {SHIM} with {SHIM_HOOKS} beside it; looked for {}",
        if looked.is_empty() { "nothing (this executable's path is unknown)".to_owned() } else { looked.join(", ") }
    ))
}

/// Refuses a library path dyld would split or misread in `DYLD_INSERT_LIBRARIES` (a `:` joins
/// libraries; a line break or NUL ends the value).
fn insertable(path: &Path) -> Result<(), String> {
    let text = path.display().to_string();
    match text.chars().find(|c| matches!(c, ':' | '\n' | '\r' | '\0')) {
        None => Ok(()),
        Some(c) => Err(format!(
            "the iOS camera shim path {text} has {c:?}, which dyld treats specially in DYLD_INSERT_LIBRARIES: build or copy the shim to a \
             path without `:` or line breaks and set {SHIM_ENV} to it"
        )),
    }
}

/// Copies the shim and its hooks to a stable path in the device's data directory
/// (`<data>/simee/camera-<hash of both>/`), which the injection inserts instead of the build's
/// own: a rebuild, a `cargo clean` or a removed worktree can no longer leave the device inserting a
/// library that is gone. Written whole to a temporary directory, then renamed in; an erase removes
/// it with the link.
fn stage_shim(data_dir: &Path, shim: &Path) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let hooks = shim.with_file_name(SHIM_HOOKS);
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("reading {}: {e}", p.display()));
    let (shim_bytes, hooks_bytes) = (read(shim)?, read(&hooks)?);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&shim_bytes, &hooks_bytes).hash(&mut hasher);
    let base = data_dir.join("simee");
    let dir = base.join(format!("camera-{:016x}", hasher.finish()));
    let staged = dir.join(SHIM);
    insertable(&staged)?;
    let whole = |d: &Path| {
        std::fs::read(d.join(SHIM)).is_ok_and(|b| b == shim_bytes) && std::fs::read(d.join(SHIM_HOOKS)).is_ok_and(|b| b == hooks_bytes)
    };
    if whole(&dir) {
        return Ok(staged);
    }
    let fail = |what: &str, e: std::io::Error| format!("staging the iOS camera shim in {}: {what}: {e}", dir.display());
    let tmp = base.join(format!(".camera-{}.tmp", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    std::fs::create_dir_all(&tmp).map_err(|e| fail("creating", e))?;
    let written = std::fs::write(tmp.join(SHIM), &shim_bytes).and_then(|()| std::fs::write(tmp.join(SHIM_HOOKS), &hooks_bytes));
    if let Err(e) = written {
        std::fs::remove_dir_all(&tmp).ok();
        return Err(fail("writing", e));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in [SHIM, SHIM_HOOKS] {
            std::fs::set_permissions(tmp.join(name), std::fs::Permissions::from_mode(0o755)).ok();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    if let Err(e) = std::fs::rename(&tmp, &dir) {
        std::fs::remove_dir_all(&tmp).ok();
        // Another call may have put the same content there first.
        if !whole(&dir) {
            return Err(fail("renaming", e));
        }
    }
    Ok(staged)
}

/// Removes the staged shims of other builds beside `keep`, except any the device's launchd still
/// inserts ([`sim_api_core::launchd_env::prune_staged`]). The caller holds the device's lock.
fn prune_staged(ios: &mut dyn IosHost, udid: &str, data_dir: &Path, keep: &Path) {
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    sim_api_core::launchd_env::prune_staged(&mut launchctl, data_dir, keep, "camera-");
}

/// The camera shim in launchd's `DYLD_INSERT_LIBRARIES`: any build of it, by file name.
const LIBRARY: sim_api_core::launchd_env::Library =
    sim_api_core::launchd_env::Library { what: "the iOS camera shim", owned: sim_core::dyld::Owned::Name(SHIM) };

/// The device launchd's `key` ([`sim_api_core::launchd_env::getenv`]).
fn getenv(ios: &mut dyn IosHost, udid: &str, key: &str) -> Result<String, String> {
    sim_api_core::launchd_env::getenv(&mut |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e), key)
}

/// Injects the shim device-wide (launchd's environment, which every process started from now on
/// inherits) through [`sim_api_core::launchd_env::insert`], keeping every other inserted library (the
/// network shaper's, the CarPlay shim's). True when the environment changed (apps already running
/// don't have the camera until relaunched); false when it was already so. The caller holds the
/// device's lock.
/// `sockets` names each camera's socket, `none` for a camera the device doesn't have.
fn inject(ios: &mut dyn IosHost, udid: &str, shim: &Path, sockets: &[(&str, String)]) -> Result<bool, String> {
    let vars: Vec<(&str, &str)> = sockets.iter().map(|(facing, socket)| (socket_env(facing), socket.as_str())).collect();
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    sim_api_core::launchd_env::insert(&mut launchctl, LIBRARY, &shim.display().to_string(), &vars)
}

/// Takes the shim out of the device's launchd environment (another inserted library stays), then
/// reads it back: an environment that still holds the shim is an error. The caller holds the
/// device's lock.
fn uninject(ios: &mut dyn IosHost, udid: &str) -> Result<(), String> {
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    sim_api_core::launchd_env::remove(&mut launchctl, LIBRARY, &[SOCKET_ENV, FRONT_SOCKET_ENV])
        .map(|_| ())
        .map_err(|e| format!("{e}: nothing was unlinked; try again, or reboot the device"))
}

/// The error for a booted simulator's link in a process whose feed would end with the call.
fn needs_server(t: &IosTarget) -> String {
    format!(
        "{} is booted, and its camera feed is served by the simee server for as long as it runs, but this call runs in its own \
         process and no server of this build answers: start `simee serve`, then link again (nothing was linked or saved)",
        t.name
    )
}

/// Whether another process serves camera `facing`'s feed socket of the simulator whose data
/// directory is `data_dir` (a stale socket file nobody accepts on is nobody's).
#[cfg(unix)]
fn served_elsewhere(data_dir: &Path, facing: &str) -> bool {
    socket_path(data_dir, facing).is_ok_and(|s| sim_camera::feed::is_served(&s))
}

#[cfg(not(unix))]
fn served_elsewhere(_data_dir: &Path, _facing: &str) -> bool {
    false
}

/// An error with what was put back before it was reported.
fn with_restored(e: String, restored: &[String]) -> String {
    if restored.is_empty() { e } else { format!("{e}; {}", restored.join("; ")) }
}

/// Puts booted `t`'s cameras on `links` (ids [`resolve_source`] gave): serves the linked cameras
/// in `serve` their sources, serves every other linked camera whose feed nobody serves its saved
/// source (the shim names its socket: a server restarted under a running device), leaves another
/// linked camera on the feed it has, and injects the shim naming each camera's socket (`none` for
/// one that is off), or takes it out when no camera is linked. Only then, after every step that
/// can fail, are the feeds of cameras that are off stopped. Whether the injection changed (running
/// apps need a relaunch). When serving or the injection fails, the feeds started here stop, the
/// feeds switched or restarted here go back to their previous sources, the feeds of cameras being
/// turned off keep running, and the error says what was put back (and names the other camera when
/// it was its saved link that couldn't be served again).
fn serve_live(ios: &mut dyn IosHost, env: &Env, t: &IosTarget, links: &[(String, String)], serve: &[&str]) -> Result<bool, String> {
    let on = linked(links);
    let stop_off = || {
        for facing in CAMERA_FACINGS.iter().filter(|f| !on.iter().any(|(o, _)| o == *f)) {
            env.feeds.stop(&ios_key(&t.udid, facing));
        }
    };
    if on.is_empty() {
        uninject(ios, &t.udid)?;
        stop_off();
        return Ok(false);
    }
    let shim = stage_shim(&t.data_dir, &(env.shim)()?)?;
    let relink = |facing: &str, source: &str| {
        SourceSpec::parse(source)
            .map_err(|e| e.to_string())
            .and_then(|spec| env.feeds.link(&ios_key(&t.udid, facing), &socket_path(&t.data_dir, facing)?, Some(&t.data_dir), spec))
    };
    // Feeds started here (stopped again on a failure) and feeds switched or restarted here with
    // their previous sources (switched back).
    let mut started: Vec<&str> = Vec::new();
    let mut switched: Vec<(&str, String)> = Vec::new();
    let undo = |started: &[&str], switched: &[(&str, String)]| -> Vec<String> {
        for facing in started {
            env.feeds.stop(&ios_key(&t.udid, facing));
        }
        switched
            .iter()
            .rev()
            .map(|(facing, previous)| match relink(facing, previous) {
                Ok(_) => format!("the {facing} camera was put back on {previous}"),
                Err(e) => format!("the {facing} camera couldn't be put back on {previous}: {e}"),
            })
            .collect()
    };
    for (facing, source) in &on {
        let previous = env.feeds.source(&ios_key(&t.udid, facing));
        let asked = serve.contains(facing);
        if !asked && (previous.is_some() || served_elsewhere(&t.data_dir, facing)) {
            continue;
        }
        match relink(facing, source) {
            Ok(Linked::Started) => started.push(*facing),
            Ok(Linked::Switched | Linked::Restarted) => switched.extend(previous.filter(|p| p != source).map(|p| (*facing, p))),
            Err(e) => {
                // The other camera's saved link, served again for this call: say which it was.
                let e = if asked { e } else { format!("the {facing} camera's saved link ({source}) couldn't be served again: {e}") };
                return Err(with_restored(e, &undo(&started, &switched)));
            }
        }
    }
    let mut sockets = Vec::new();
    for facing in CAMERA_FACINGS {
        let socket = if on.iter().any(|(f, _)| *f == facing) {
            match socket_path(&t.data_dir, facing) {
                Ok(s) => s.display().to_string(),
                Err(e) => return Err(with_restored(e, &undo(&started, &switched))),
            }
        } else {
            NO_CAMERA.to_owned()
        };
        sockets.push((facing, socket));
    }
    let changed = inject(ios, &t.udid, &shim, &sockets).map_err(|e| with_restored(e, &undo(&started, &switched)))?;
    stop_off();
    prune_staged(ios, &t.udid, &t.data_dir, &shim);
    Ok(changed)
}

/// `camera_link` on a simulator: checks the source (and that the shim is built), serves it live
/// to `facings` on a booted device (a server only: elsewhere the call is handed to a running
/// server), then saves it for them; the other camera keeps its link.
fn ios_link(
    host: &dyn Host,
    ios: &mut dyn IosHost,
    env: &Env,
    query: &str,
    facings: &[&str],
    source: &str,
    p: &Value,
) -> Result<Value, String> {
    let t = ios.target(query)?;
    // A booted device's link outside a server is handed to the server, which takes the device's
    // lock itself: held here across that call, each would wait on the other for ever (#1393).
    let _one_at_a_time = if t.booted && !env.serving { None } else { Some(sim_api_core::launchd_env::hold(&t.udid, &t.data_dir)?) };
    let resolved = resolve_source(host, source, &[&t.udid, &t.name])?;
    let on = resolved.id != "none";
    if on {
        (env.shim)()?;
    }
    let relink = |links: &mut Vec<(String, String)>| {
        links.retain(|(f, _)| !facings.contains(&f.as_str()));
        links.extend(facings.iter().map(|f| ((*f).to_owned(), resolved.id.clone())));
    };
    let mut notes: Vec<&str> = Vec::new();
    let applied = if t.booted {
        if !env.serving {
            let mut p = p.clone();
            p["device"] = json!(t.udid);
            return (env.server)("camera_link", &p).unwrap_or_else(|| Err(needs_server(&t)));
        }
        let mut links = saved_cameras(&t.data_dir);
        relink(&mut links);
        if serve_live(ios, env, &t, &links, facings)? && on {
            notes.push(RELAUNCH);
        }
        "live"
    } else {
        if !env.serving {
            notes.push(
                "the boot hands the link to the simee server, which serves the camera feed: have `simee serve` running when it boots",
            );
        }
        "at_boot"
    };
    update_cameras(&t.data_dir, relink)?;
    let mut out = json!({"device": t.udid, "applied": applied, "links": ios_rows(host, ios, env, &t)});
    if let Some(name) = resolved.name {
        out["name"] = json!(name);
    }
    if !notes.is_empty() {
        out["note"] = json!(notes.join("; "));
    }
    Ok(out)
}

/// `camera_unlink` on a simulator: stops the feeds of `facings` and takes them out of the shim's
/// environment (the shim itself when no camera stays linked), then removes their saved links.
/// A camera whose feed another process serves is unlinked there first (that process stops its
/// feed, takes the camera out of the shim and saves that), and only then are this process's own
/// feeds stopped, so a refusal leaves them as they were.
///
/// Every call handed to another process is made before this one takes the device's lock
/// ([`sim_api_core::launchd_env::hold`]): the other process's unlink takes that lock too, so holding it
/// across the call would have each wait on the other for ever (#1393). This process then reads the
/// saved links and the device's environment under the lock, after the other has written its
/// part, so it never writes back what that call just changed.
///
/// Between that hand-off and the lock, the other process can link one of `facings` (the desktop's
/// `camera_link` takes and releases the lock in that window): unlinking it here would leave its
/// feed running with no saved link. So the cameras another process serves are checked again under
/// the lock, and when one is new, the lock is let go and the hand-off made again, up to
/// [`UNLINK_TRIES`] times before the unlink is refused (#1408).
fn ios_unlink(host: &dyn Host, ios: &mut dyn IosHost, env: &Env, query: &str, facings: &[&str], p: &Value) -> Result<Value, String> {
    let t = ios.target(query)?;
    if t.booted && !env.serving {
        // The server holds the feeds: it stops them. With none, there is no feed to stop.
        let mut p = p.clone();
        p["device"] = json!(t.udid);
        if let Some(r) = (env.server)("camera_unlink", &p) {
            return r;
        }
    }
    // The cameras of `facings` another process serves (none outside a server, or on a device that
    // isn't running: no feed is served then).
    let foreign = || -> Vec<&str> {
        if !(t.booted && env.serving) {
            return Vec::new();
        }
        facings.iter().copied().filter(|f| env.feeds.source(&ios_key(&t.udid, f)).is_none() && served_elsewhere(&t.data_dir, f)).collect()
    };
    let mut unlinked: Vec<String> = Vec::new();
    let mut tries = 0;
    let _one_at_a_time = loop {
        // Read before each hand-off: the other process removes the cameras it unlinks.
        for (f, _) in saved_cameras(&t.data_dir) {
            if facings.contains(&f.as_str()) && !unlinked.contains(&f) {
                unlinked.push(f);
            }
        }
        let handed = foreign();
        if !handed.is_empty() {
            stop_foreign_feeds(env, &t, &handed, p)?;
        }
        let held = sim_api_core::launchd_env::hold(&t.udid, &t.data_dir)?;
        let linked_since = foreign();
        if linked_since.is_empty() {
            break held;
        }
        drop(held);
        tries += 1;
        if tries == UNLINK_TRIES {
            return Err(relinked_meanwhile(env.process, &linked_since));
        }
    };
    unlinked.sort_by_key(|f| CAMERA_FACINGS.iter().position(|c| c == f));
    let mut links = saved_cameras(&t.data_dir);
    links.retain(|(f, _)| !facings.contains(&f.as_str()));
    if t.booted {
        // Stops the feeds of `facings` once the shim no longer names them, so a failure keeps them.
        serve_live(ios, env, &t, &links, &[])?;
    }
    update_cameras(&t.data_dir, |saved| saved.retain(|(f, _)| !facings.contains(&f.as_str())))?;
    let now: Vec<Value> = facings.iter().map(|f| json!({"facing": f, "source": "none"})).collect();
    let applied = if t.booted { "live" } else { "at_boot" };
    Ok(json!({"device": t.udid, "unlinked": unlinked, "now": now, "applied": applied, "links": ios_rows(host, ios, env, &t)}))
}

/// The feeds of `t`'s cameras `foreign` aren't this process's but another's (the desktop, from
/// `simee serve`; `simee serve`, from the desktop): asks it to unlink those cameras alone (its
/// call stops their feeds, takes them out of the shim and saves that), or refuses saying whose
/// feeds they are.
#[cfg(unix)]
fn stop_foreign_feeds(env: &Env, t: &IosTarget, foreign: &[&str], p: &Value) -> Result<(), String> {
    let who = other_serves(env.process);
    // A call another server forwarded here goes no further: two servers each handing the call to
    // the other would wait on each other for ever. It is refused before this process stops a feed.
    if p["forwarded"] == json!(true) {
        return Err(format!("{who} (nothing was unlinked)"));
    }
    let mut p = p.clone();
    p["device"] = json!(t.udid);
    // Only the cameras it serves: the others are this process's to unlink.
    p["facing"] = json!(facing_param(foreign));
    p["forwarded"] = json!(true);
    match (env.peer)("camera_unlink", &p) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(format!("{who}; asking it to unlink failed: {e} (nothing was unlinked)")),
        None => Err(format!("{who} (nothing was unlinked)")),
    }
}

#[cfg(not(unix))]
fn stop_foreign_feeds(_env: &Env, _t: &IosTarget, _foreign: &[&str], _p: &Value) -> Result<(), String> {
    Ok(())
}

/// How many times [`ios_unlink`] hands cameras to another process before it gives up: each try
/// that finds a camera newly linked there under the device's lock lets the lock go and tries again.
const UNLINK_TRIES: usize = 3;

/// The refusal when another process kept linking `facings` while an unlink handed them over.
fn relinked_meanwhile(process: &dyn Process, facings: &[&str]) -> String {
    let cameras = match facings {
        [f] => format!("the {f} camera was"),
        _ => "both cameras were".to_owned(),
    };
    format!(
        "{cameras} linked again by another process each of the {UNLINK_TRIES} times this unlink handed it over, so this \
         process unlinked nothing (what that process unlinked stays unlinked); try again once it stops linking ({})",
        other_serves(process)
    )
}

/// `boot`'s camera flags on a simulator: each camera's source, checked and saved like
/// `camera_link`, for the boot to reapply. A boot outside a server needs a running one to hand the
/// links to, so without one the boot is refused before it starts.
fn ios_before_boot(host: &dyn Host, ios: &mut dyn IosHost, env: &Env, query: &str, asked: &[(&str, &str)]) -> Result<(), String> {
    if !env.serving && !env.server_answers() {
        return Err(
            "an iOS device's camera feed is served by the simee server, and no server of this build answers: start `simee serve`, \
             then boot again (nothing was linked or saved)"
                .into(),
        );
    }
    for (facing, source) in asked {
        let p = json!({"device": query, "facing": facing, "source": source});
        ios_link(host, ios, env, query, &[facing], source, &p)?;
    }
    Ok(())
}

/// After a simulator booted through simee: serves its saved link and injects the shim, here on a
/// server, or by handing the link to a running server. A failure is reported on stderr (the boot
/// itself succeeded; `camera_links` shows the link as not served).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ios_booted(ios: &mut dyn IosHost, process: &'static dyn Process, udid: &str) {
    if let Err(e) = reapply(ios, &Env::host(process), udid) {
        sim_core::serve_log::warn("sim_api_camera", &format!("simee: {udid}'s saved camera link wasn't applied: {e}"));
    }
}

/// [`ios_booted`]'s work: what was applied (`None`: no saved link).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn reapply(ios: &mut dyn IosHost, env: &Env, udid: &str) -> Result<Option<Value>, String> {
    let t = ios.target(udid)?;
    // Outside a server the links are handed to one, which takes the device's lock itself (#1393).
    let _one_at_a_time = if env.serving { Some(sim_api_core::launchd_env::hold(&t.udid, &t.data_dir)?) } else { None };
    let links = saved_cameras(&t.data_dir);
    let on = linked(&links);
    if on.is_empty() || !t.booted {
        return Ok(None);
    }
    if env.serving {
        let injected = serve_live(ios, env, &t, &links, CAMERA_FACINGS.as_slice())?;
        let cameras: Vec<Value> = on.iter().map(|(f, s)| json!({"facing": f, "source": s})).collect();
        return Ok(Some(json!({"device": t.udid, "cameras": cameras, "injected": injected})));
    }
    // One call per source: both cameras on one source are one link.
    let mut results = Vec::new();
    for (i, (_, source)) in on.iter().enumerate() {
        if on[..i].iter().any(|(_, s)| s == source) {
            continue;
        }
        let same: Vec<&str> = on.iter().filter(|(_, s)| s == source).map(|(f, _)| *f).collect();
        let p = json!({"device": t.udid, "facing": facing_param(&same), "source": source});
        match (env.server)("camera_link", &p) {
            Some(r) => results.push(r?),
            None => {
                return Err("no simee server (`simee serve`) of this build answers to serve its feeds: start one, then link again".into());
            }
        }
    }
    Ok(Some(if results.len() == 1 { results.remove(0) } else { Value::Array(results) }))
}

/// Stops every camera feed this process serves and removes their sockets, so a quitting desktop
/// leaves no dead `cam.sock` for a device's shim to keep dialing (#870).
pub fn stop_feeds() {
    if let Some(feeds) = FEEDS.get() {
        feeds.stop_all();
    }
}

/// After a simulator shut down, was erased or deleted: its feed (if this process serves one) stops.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ios_stopped(udid: &str) {
    if let Some(feeds) = FEEDS.get() {
        for facing in CAMERA_FACINGS {
            feeds.stop(&ios_key(udid, facing));
        }
    }
}

/// One row per saved camera link of simulator `t`, with what its feed serves when this process
/// serves one (`live`); a feed another process serves is `linked`, without `live`.
fn ios_rows(host: &dyn Host, ios: &mut dyn IosHost, env: &Env, t: &IosTarget) -> Vec<Value> {
    let saved = saved_cameras(&t.data_dir);
    let lives: Vec<Option<String>> =
        CAMERA_FACINGS.iter().map(|f| if t.booted { env.feeds.source(&ios_key(&t.udid, f)) } else { None }).collect();
    // What the device's launchd inserts now (a tool outside simee may have replaced the variable):
    // read when a feed serves one of its cameras, and only once.
    let injected =
        lives.iter().any(Option::is_some).then(|| getenv(ios, &t.udid, DYLD_INSERT).map(|d| sim_core::dyld::holds(&d, LIBRARY.owned)));
    let mut cameras: Option<Option<Vec<HostCamera>>> = None;
    let mut rows = Vec::new();
    for (facing, live) in CAMERA_FACINGS.iter().zip(&lives) {
        let Some((_, source)) = saved.iter().find(|(f, _)| f == facing) else { continue };
        let mut row = json!({"device": t.udid, "platform": "ios", "facing": facing, "source": source});
        let mut state = if source == "none" {
            "off"
        } else if !t.booted {
            "saved"
        } else {
            match live {
                Some(l) => {
                    row["live"] = json!(l);
                    match &injected {
                        Some(Ok(false)) => {
                            row["fix"] = json!(
                                "the camera shim is no longer in the device's DYLD_INSERT_LIBRARIES (something outside simee, such as \
                                 `simctl spawn launchctl`, replaced it): link it again"
                            );
                            "shim missing"
                        }
                        Some(Err(e)) => {
                            row["fix"] = json!(format!("the device's DYLD_INSERT_LIBRARIES couldn't be read: {e}"));
                            "shim missing"
                        }
                        _ if l == source => "linked",
                        _ => "relinked",
                    }
                }
                // `simee mcp` and other calls outside the server: the feed is live, only not ours.
                None if served_elsewhere(&t.data_dir, facing) => "linked",
                None => {
                    row["fix"] = json!(if env.serving {
                        "no feed is served for it now (the device booted outside simee, or the server restarted): link it again, or \
                         reboot it with `simee boot`"
                    } else {
                        "its feed is served by `simee serve`, and this call didn't run on one: start the server, then link again"
                    });
                    "saved"
                }
            }
        };
        if state != "off" {
            let effective = row["live"].as_str().unwrap_or(source.as_str()).to_owned();
            webcam_state(host, &effective, &mut cameras, &mut row, &mut state, "its apps get no frames until it is back");
        }
        row["state"] = json!(state);
        rows.push(row);
    }
    rows
}
