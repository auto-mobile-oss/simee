//! Camera links (#323): which camera source feeds each device camera. `camera_sources` lists the
//! host's cameras (real and virtual) and the synthetic kinds from `sim-camera`, with the host's
//! camera permission (read, never prompted for); `camera_link`, `camera_unlink` and
//! `camera_links` set, remove and report each device camera's source.
//!
//! Links are saved with the device (Android: `<avd>/simee/cameras.ini`, `sim_android::save_cameras`),
//! so every boot passes them to emu as `-camera-back` / `-camera-front` and they survive a server
//! restart. A running Android device is relinked live through emu's console (`camera link`).
//! Capture runs in emu, which shows the test card while a linked camera is unplugged; here a
//! webcam link whose camera the host no longer lists reports `source missing`.
//!
//! Another device's screen (`device:`, #325) is the exception: emu never captures it (emu links
//! neither device stack). The server captures it ([`crate::camera_device`]) and serves it to the
//! camera over a feed (`sim_camera::feed`) on `sim_android::camera_feed_socket`, one per camera,
//! and emu reads that as `feed:<socket>`: relinked live to it, and handed it at boot in place of
//! the saved `device:` link. The feed lives in the server, so a link made in another process is
//! handed to a running server, and a boot (re)starts the feeds of its saved `device:` links before
//! emu needs them; until a feed is served, emu shows the test card and tries again, backing off.
//!
//! iOS ([`ios_link`]): the same file under the simulator's data directory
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

pub(crate) use crate::camera_device::SourceDevice;
use sim_core::platform::Platform;

use crate::methods::Session as Calls;
use crate::params::{need_str, str_param};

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
        crate::camera_device::describe(query)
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

    fn host(&mut self) -> &dyn Host {
        &**self.host.get_or_insert_with(|| Box::new(HostCameras))
    }
}

/// Dispatches one camera method.
pub fn call(s: &mut Calls, method: &str, p: &Value) -> Result<Value, String> {
    resume_feeds(s);
    match method {
        "camera_sources" => sources(s.camera.host(), str_param(p, "kind")),
        "camera_links" => match str_param(p, "device") {
            None => {
                let android = s.android.backend().clone();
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
fn device_source_in_environment_set(s: &Calls, source: &str) -> Result<(), String> {
    if !matches!(SourceSpec::parse(source.trim()), Ok(SourceSpec::Device(_))) {
        return Ok(());
    }
    let (call, env) = (s.ios.set()?, crate::methods::environment_set(s)?);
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
/// the saved `device:` links are served before emu needs them ([`serve_saved_feeds`]).
pub fn before_boot(s: &mut Calls, p: &Value) -> Result<(), String> {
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
/// emu needs them, by the helper `boot` uses ([`serve_saved_feeds`]); a device that can't be read
/// is left to the boot to report.
pub fn before_boot_many(s: &mut Calls, udids: &[String]) {
    resume_feeds(s);
    let android = s.android.backend().clone();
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
fn resume_feeds(s: &mut Calls) {
    if !with_env(s, |_, env| env.serving && !env.feeds.resumed.swap(true, Ordering::SeqCst)) {
        return;
    }
    let android = s.android.backend().clone();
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
fn with_env<T>(s: &mut Calls, f: impl FnOnce(&dyn Host, &Env) -> T) -> T {
    let Session { host, env, .. } = &mut s.camera;
    let own;
    let env = match env {
        Some(env) => &*env,
        None => {
            own = Env::host();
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

fn target(s: &mut Calls, p: &Value) -> Result<Target, String> {
    let (platform, udid) = crate::methods::resolve(s, p)?;
    match platform {
        Platform::Ios => Ok(Target::Ios(udid)),
        Platform::Android => s.android.backend().device(&udid).map(|d| Target::Android(Box::new(d))),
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
fn sources(host: &dyn Host, kind: Option<&str>) -> Result<Value, String> {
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
    Ok(out)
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
            Err(format!("{}:{}: give an absolute path (the device's emulator opens it, not this shell)", spec.kind(), path.display()))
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
    let boot = sim_android::camera_feed_socket(&avd.dir, facing);
    let state = sim_android::display::socket(&avd.dir).parent().map(Path::to_path_buf).unwrap_or_default();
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
    let linked = env.feeds.link(&feed_key(d, facing), &socket, spec)?;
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
/// (none or absent: no camera; a source id as it is; any other stock value: the test card).
fn avd_default(d: &Device, facing: &str) -> String {
    match d.avd.as_ref().and_then(|a| a.get(&format!("hw.camera.{facing}"))).map(str::trim) {
        None | Some("" | "none") => "none".into(),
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
            relink(d, facing, &default)?;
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
pub(crate) struct IosTarget {
    pub udid: String,
    pub name: String,
    pub data_dir: PathBuf,
    pub booted: bool,
}

/// The simulators, and `launchctl` inside one: the iOS backend, or a fake in tests.
pub(crate) trait IosHost {
    /// The simulator `query` (a UDID or name) names.
    fn target(&mut self, query: &str) -> Result<IosTarget, String>;
    /// Every simulator.
    fn targets(&mut self) -> Result<Vec<IosTarget>, String>;
    /// Runs the device's own launchctl with `args` and `env` added: its stdout and stderr.
    fn launchctl(&mut self, udid: &str, args: &[String], env: &[(String, String)]) -> Result<(String, String), String>;
}

/// The iOS backend's simulators.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Backend<'a>(&'a mut crate::ios::Session);

#[cfg(target_os = "macos")]
impl IosHost for Backend<'_> {
    fn target(&mut self, query: &str) -> Result<IosTarget, String> {
        crate::ios::camera_device(self.0, query)
    }

    fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
        crate::ios::camera_devices(self.0)
    }

    fn launchctl(&mut self, udid: &str, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
        crate::ios::camera_launchctl(self.0, udid, args, env)
    }
}

#[cfg(not(target_os = "macos"))]
impl IosHost for Backend<'_> {
    fn target(&mut self, query: &str) -> Result<IosTarget, String> {
        Err(format!("no device matches `{query}` ({})", crate::ios::REASON))
    }

    fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
        Ok(Vec::new())
    }

    fn launchctl(&mut self, _udid: &str, _args: &[String], _env: &[(String, String)]) -> Result<(String, String), String> {
        Err(crate::ios::REASON.into())
    }
}

/// A running feed of one camera (a simulator's or an Android device's):
/// `sim_camera::feed::Feed`, or a fake in tests. Dropping it stops it (and removes its socket).
pub(crate) trait LiveFeed: Send {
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
pub(crate) const DESKTOP_SERVES: &str = "the simee desktop serves this device's camera: change it there, or quit it";

/// The same, in the desktop: the other server is `simee serve`.
#[cfg_attr(not(unix), allow(dead_code))]
const SERVER_SERVES: &str = "a `simee serve` process serves this device's camera: change it there, or stop it";

/// Who a process that finds a feed served by another process says serves it.
#[cfg_attr(not(unix), allow(dead_code))]
fn other_serves() -> &'static str {
    if crate::forward::is_desktop() { SERVER_SERVES } else { DESKTOP_SERVES }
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
/// an Android camera's `android:<avd>:<facing>`), its socket and its source.
type Serve = dyn Fn(&str, &Path, SourceSpec) -> Result<Box<dyn LiveFeed>, String> + Send + Sync;

/// The feeds this process serves: one per linked simulator camera (`<udid>:<facing>`), one per
/// Android camera linked to another device's screen (`android:<avd>:<facing>`).
pub(crate) struct Feeds {
    serve: Box<Serve>,
    live: Mutex<HashMap<String, Box<dyn LiveFeed>>>,
    /// The feeds running devices read were served again ([`resume_feeds`]): once per server.
    resumed: AtomicBool,
}

/// This process's feeds, made on first use (a process that never links serves none).
static FEEDS: OnceLock<Arc<Feeds>> = OnceLock::new();

impl Feeds {
    pub(crate) fn new(serve: impl Fn(&str, &Path, SourceSpec) -> Result<Box<dyn LiveFeed>, String> + Send + Sync + 'static) -> Feeds {
        Feeds { serve: Box::new(serve), live: Mutex::new(HashMap::new()), resumed: AtomicBool::new(false) }
    }

    /// This process's feeds: real ones, all reading one capture hub (so two cameras linked to one
    /// source share one capture), whose opener reads other devices' screens too.
    fn host() -> Arc<Feeds> {
        FEEDS.get_or_init(|| Arc::new(Feeds::new(serve_host_feed))).clone()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Box<dyn LiveFeed>>> {
        self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Serves `source` to `udid`'s shim on `socket`: relinks its running feed live (every reader
    /// moves without reconnecting), or starts one ([`Linked`] says which).
    fn link(&self, udid: &str, socket: &Path, source: SourceSpec) -> Result<Linked, String> {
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
            crate::shutdown::forget(&stale.path());
        }
        let feed = (self.serve)(udid, socket, source)?;
        // The feed lives in a static, so it never drops on a signal's exit: the shutdown removes
        // its socket instead (its listener stays open until the process ends).
        crate::shutdown::remove_on_exit(&feed.path());
        self.lock().insert(udid.to_owned(), feed);
        Ok(linked)
    }

    /// Stops `udid`'s feed; whether one ran.
    fn stop(&self, udid: &str) -> bool {
        let feed = self.lock().remove(udid);
        if let Some(feed) = &feed {
            crate::shutdown::forget(&feed.path());
        }
        feed.is_some()
    }

    /// Stops every feed this process serves, removing their sockets (the desktop's quit).
    fn stop_all(&self) {
        let feeds = std::mem::take(&mut *self.lock());
        for feed in feeds.values() {
            crate::shutdown::forget(&feed.path());
        }
        drop(feeds);
    }

    /// The source `udid`'s feed serves now.
    fn source(&self, udid: &str) -> Option<String> {
        self.lock().get(udid).map(|f| f.source())
    }
}

#[cfg(unix)]
fn serve_host_feed(key: &str, socket: &Path, source: SourceSpec) -> Result<Box<dyn LiveFeed>, String> {
    static HUB: OnceLock<Arc<sim_camera::Hub>> = OnceLock::new();
    let hub = HUB.get_or_init(|| Arc::new(sim_camera::Hub::new(crate::camera_device::DeviceOpener::default()))).clone();
    let (w, h, fps) = FEED_SPEC;
    let spec = sim_camera::FrameSpec::new(w, h, fps).map_err(|e| e.to_string())?;
    // A simulator's shim of protocol 2 takes its frames as surfaces handed into the device (#679);
    // an Android camera's reader (emu) reads bytes.
    let udid = key.rsplit_once(':').map_or(key, |(udid, _)| udid);
    let surfaces = if sim_core::device::is_udid(udid) { crate::ios::camera_surfaces(udid) } else { None };
    let feed = sim_camera::feed::Feed::serve_with(hub, socket, source, spec, surfaces).map_err(|e| match e {
        // This process holds no feed on the socket (`Feeds::link` relinks its own): another does.
        sim_camera::Error::Busy(_) if sim_camera::feed::is_served(socket) => {
            format!("{} (a feed is already served on {} by another simee process)", other_serves(), socket.display())
        }
        e => e.to_string(),
    })?;
    Ok(Box::new(feed))
}

#[cfg(not(unix))]
fn serve_host_feed(_key: &str, _socket: &Path, _source: SourceSpec) -> Result<Box<dyn LiveFeed>, String> {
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
pub(crate) struct Env {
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
    fn host() -> Env {
        Env {
            feeds: Feeds::host(),
            shim: Box::new(|| find_shim(std::env::var_os(SHIM_ENV).map(PathBuf::from), std::env::current_exe().ok())),
            serving: crate::serving(),
            // The desktop serves the API too, so a call outside a server is handed to it when
            // no `simee serve` answers: it holds the feed it serves.
            server: Box::new(|method, params| {
                call_socket(&crate::default_socket(), method, params, false).or_else(|| call_peer(&peer_sockets(), method, params))
            }),
            // `simee serve` only on the exact-executable handshake (the CLI's own), the desktop
            // as a peer: a peer handshake doesn't check the executable, so it never reaches a
            // stale `simee serve` of the same build and environment.
            peer: Box::new(|method, params| {
                let default = crate::default_socket();
                let serve = (!crate::forward::serves_on(&default)).then(|| call_socket(&default, method, params, false)).flatten();
                serve.or_else(|| call_peer(&peer_sockets(), method, params))
            }),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn fake(
        feeds: Arc<Feeds>,
        shim: impl Fn() -> Result<PathBuf, String> + 'static,
        serving: bool,
        server: impl Fn(&str, &Value) -> Option<Result<Value, String>> + 'static,
    ) -> Env {
        Env { feeds, shim: Box::new(shim), serving, server: Box::new(server), peer: Box::new(|_, _| None) }
    }

    /// This environment with the other server answered by `peer`.
    #[cfg(all(test, unix))]
    pub(crate) fn with_peer(mut self, peer: impl Fn(&str, &Value) -> Option<Result<Value, String>> + 'static) -> Env {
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
fn call_socket(socket: &Path, method: &str, params: &Value, peer: bool) -> Option<Result<Value, String>> {
    call_socket_within(socket, method, params, peer, FORWARD_TIMEOUT)
}

/// [`call_socket`], waiting at most `timeout` for the answer.
fn call_socket_within(
    socket: &Path,
    method: &str,
    params: &Value,
    peer: bool,
    timeout: std::time::Duration,
) -> Option<Result<Value, String>> {
    let client = if peer {
        crate::Client::handshake_peer(socket, crate::HANDSHAKE_TIMEOUT)
    } else {
        crate::Client::handshake(socket, crate::HANDSHAKE_TIMEOUT)
    }
    .ok()?;
    let start = std::time::Instant::now();
    Some(call_bounded(client, method, params, timeout).map_err(|e| match start.elapsed() >= timeout {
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

/// Calls `method` on `client`, waiting at most `timeout` for the answer: a server that took the
/// call but never answers (wedged, or waiting on something this process holds) is an error, not a
/// hang. A socket has read and write deadlines.
#[cfg(unix)]
fn call_bounded(mut client: crate::Client, method: &str, params: &Value, timeout: std::time::Duration) -> Result<Value, String> {
    crate::transport::set_timeouts(client.stream.get_ref(), Some(timeout)).map_err(|e| e.to_string())?;
    client.call(method, params)
}

/// A pipe has no deadline ([`crate::transport::set_timeouts`] does nothing there), so the call
/// runs on a thread this one stops waiting for at `timeout`. That thread ends when the server
/// answers or the pipe breaks, or with the process.
#[cfg(not(unix))]
fn call_bounded(mut client: crate::Client, method: &str, params: &Value, timeout: std::time::Duration) -> Result<Value, String> {
    let (method, params) = (method.to_owned(), params.clone());
    within(timeout, move || client.call(&method, &params))?
}

/// Runs `f` on a thread of its own: its result, or an error when it isn't done within `timeout`
/// (the thread runs on to its end, unwaited) or the thread couldn't start.
#[cfg_attr(unix, allow(dead_code))]
fn within<T: Send + 'static>(timeout: std::time::Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("simee-forward".into())
        .spawn(move || drop(tx.send(f())))
        .map_err(|e| format!("starting the call's thread: {e}"))?;
    rx.recv_timeout(timeout).map_err(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => "timed out".to_owned(),
        std::sync::mpsc::RecvTimeoutError::Disconnected => "the call's thread ended without an answer".to_owned(),
    })
}

/// How long a call handed to another simee server may take: its camera link or unlink waits for
/// the device's lock and then runs a few device `launchctl`s, each bounded by
/// [`crate::launchd_env::TIMEOUT`].
const FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The sockets a program of another executable may serve on, peered without an executable check:
/// the desktop's alone. `simee serve`'s socket is reached only by the exact handshake.
fn peer_sockets() -> Vec<PathBuf> {
    vec![crate::desktop_socket()]
}

/// Calls `method` on the first of `sockets` that a peer answers on, skipping those this process
/// serves on itself: a call to its own socket would wait for the very call that made it.
fn call_peer(sockets: &[PathBuf], method: &str, params: &Value) -> Option<Result<Value, String>> {
    sockets.iter().filter(|s| !crate::forward::serves_on(s)).find_map(|s| call_socket(s, method, params, true))
}

/// Runs `f` with the camera host, the simulators (the iOS backend's, or the session's fake) and
/// this process's environment (or the session's fake).
fn with_ios<T>(s: &mut Calls, f: impl FnOnce(&dyn Host, &mut dyn IosHost, &Env) -> Result<T, String>) -> Result<T, String> {
    let Calls { ios, camera, .. } = s;
    let own;
    let env = match &camera.env {
        Some(env) => env,
        None => {
            own = Env::host();
            &own
        }
    };
    let host: &dyn Host = &**camera.host.get_or_insert_with(|| Box::new(HostCameras));
    let mut backend;
    let sims: &mut dyn IosHost = match camera.ios.as_deref_mut() {
        Some(fake) => fake,
        None => {
            backend = Backend(ios);
            &mut backend
        }
    };
    f(host, sims, env)
}

/// The shim to insert: `explicit` (`SIMEE_CAMERA_SHIM`), else `ios-camera/` beside the simee
/// executable or one directory up (`target/ios-camera`, where `shims/ios-camera/build.sh` puts it
/// for `target/{debug,release}/simee`). Its hooks must be beside it. A missing shim names the
/// build command.
pub(crate) fn find_shim(explicit: Option<PathBuf>, exe: Option<PathBuf>) -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = match explicit {
        Some(path) => vec![std::path::absolute(&path).unwrap_or(path)],
        None => {
            let dir = exe.as_deref().and_then(Path::parent);
            dir.into_iter().flat_map(|d| [d.join("ios-camera").join(SHIM), d.parent().unwrap_or(d).join("ios-camera").join(SHIM)]).collect()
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
/// inserts ([`crate::launchd_env::prune_staged`]). The caller holds the device's lock.
fn prune_staged(ios: &mut dyn IosHost, udid: &str, data_dir: &Path, keep: &Path) {
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    crate::launchd_env::prune_staged(&mut launchctl, data_dir, keep, "camera-");
}

/// The camera shim in launchd's `DYLD_INSERT_LIBRARIES`: any build of it, by file name.
const LIBRARY: crate::launchd_env::Library =
    crate::launchd_env::Library { what: "the iOS camera shim", owned: sim_core::dyld::Owned::Name(SHIM) };

/// The device launchd's `key` ([`crate::launchd_env::getenv`]).
fn getenv(ios: &mut dyn IosHost, udid: &str, key: &str) -> Result<String, String> {
    crate::launchd_env::getenv(&mut |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e), key)
}

/// Injects the shim device-wide (launchd's environment, which every process started from now on
/// inherits) through [`crate::launchd_env::insert`], keeping every other inserted library (the
/// network shaper's, the CarPlay shim's). True when the environment changed (apps already running
/// don't have the camera until relaunched); false when it was already so. The caller holds the
/// device's lock.
/// `sockets` names each camera's socket, `none` for a camera the device doesn't have.
fn inject(ios: &mut dyn IosHost, udid: &str, shim: &Path, sockets: &[(&str, String)]) -> Result<bool, String> {
    let vars: Vec<(&str, &str)> = sockets.iter().map(|(facing, socket)| (socket_env(facing), socket.as_str())).collect();
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    crate::launchd_env::insert(&mut launchctl, LIBRARY, &shim.display().to_string(), &vars)
}

/// Takes the shim out of the device's launchd environment (another inserted library stays), then
/// reads it back: an environment that still holds the shim is an error. The caller holds the
/// device's lock.
fn uninject(ios: &mut dyn IosHost, udid: &str) -> Result<(), String> {
    let mut launchctl = |a: &[String], e: &[(String, String)]| ios.launchctl(udid, a, e);
    crate::launchd_env::remove(&mut launchctl, LIBRARY, &[SOCKET_ENV, FRONT_SOCKET_ENV])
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
            .and_then(|spec| env.feeds.link(&ios_key(&t.udid, facing), &socket_path(&t.data_dir, facing)?, spec))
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
    let _one_at_a_time = if t.booted && !env.serving { None } else { Some(crate::launchd_env::hold(&t.udid, &t.data_dir)?) };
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
/// ([`crate::launchd_env::hold`]): the other process's unlink takes that lock too, so holding it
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
        let held = crate::launchd_env::hold(&t.udid, &t.data_dir)?;
        let linked_since = foreign();
        if linked_since.is_empty() {
            break held;
        }
        drop(held);
        tries += 1;
        if tries == UNLINK_TRIES {
            return Err(relinked_meanwhile(&linked_since));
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
    let who = other_serves();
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
fn relinked_meanwhile(facings: &[&str]) -> String {
    let cameras = match facings {
        [f] => format!("the {f} camera was"),
        _ => "both cameras were".to_owned(),
    };
    format!(
        "{cameras} linked again by another process each of the {UNLINK_TRIES} times this unlink handed it over, so this \
         process unlinked nothing (what that process unlinked stays unlinked); try again once it stops linking ({})",
        other_serves()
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
pub(crate) fn ios_booted(ios: &mut crate::ios::Session, udid: &str) {
    if let Err(e) = reapply(&mut Backend(ios), &Env::host(), udid) {
        eprintln!("simee: {udid}'s saved camera link wasn't applied: {e}");
    }
}

/// [`ios_booted`]'s work: what was applied (`None`: no saved link).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn reapply(ios: &mut dyn IosHost, env: &Env, udid: &str) -> Result<Option<Value>, String> {
    let t = ios.target(udid)?;
    // Outside a server the links are handed to one, which takes the device's lock itself (#1393).
    let _one_at_a_time = if env.serving { Some(crate::launchd_env::hold(&t.udid, &t.data_dir)?) } else { None };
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
pub(crate) fn ios_stopped(udid: &str) {
    if let Some(feeds) = FEEDS.get() {
        for facing in CAMERA_FACINGS {
            feeds.stop(&ios_key(udid, facing));
        }
    }
}

/// One row per saved camera link of simulator `t`, with what its feed serves when this process
/// serves one.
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

#[cfg(all(test, unix))]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use sim_android::testing::{FakeEmulator, fake_emulator};
    use sim_camera::{Authorization, CameraKind, HostCamera};

    use super::Host;
    use crate::methods::{Session, call};

    /// A host whose cameras, permission and source devices (by the name a `device:` id gives) the
    /// test sets.
    #[derive(Clone)]
    struct FakeHost {
        cameras: Arc<Mutex<Vec<HostCamera>>>,
        permission: Arc<Mutex<Authorization>>,
        devices: Arc<Mutex<Vec<(String, super::SourceDevice)>>>,
    }

    impl Host for FakeHost {
        fn cameras(&self) -> Result<Vec<HostCamera>, String> {
            Ok(self.cameras.lock().expect("cameras").clone())
        }
        fn permission(&self) -> Result<Authorization, String> {
            Ok(*self.permission.lock().expect("permission"))
        }
        fn source_device(&self, query: &str) -> Result<Option<super::SourceDevice>, String> {
            Ok(self.devices.lock().expect("devices").iter().find(|(n, _)| n.eq_ignore_ascii_case(query)).map(|(_, d)| d.clone()))
        }
    }

    impl FakeHost {
        /// A source device `query` finds, going by `names`, with a screen of `screen`.
        fn device(&self, query: &str, names: &[&str], screen: Option<(u32, u32)>) {
            let d = super::SourceDevice { names: names.iter().map(|n| (*n).to_owned()).collect(), screen };
            self.devices.lock().expect("devices").push((query.to_owned(), d));
        }
    }

    fn camera(id: &str, name: &str, is_virtual: bool) -> HostCamera {
        HostCamera {
            id: id.into(),
            name: name.into(),
            kind: if is_virtual { CameraKind::Virtual } else { CameraKind::BuiltIn },
            is_virtual,
            manufacturer: None,
            model: None,
            transport: None,
            path: None,
            formats: Vec::new(),
        }
    }

    fn host() -> FakeHost {
        FakeHost {
            cameras: Arc::new(Mutex::new(vec![
                camera("FACETIME-1", "FaceTime HD Camera", false),
                camera("OBS-VCAM", "OBS Virtual Camera", true),
                camera("CAMO-1", "Camo Camera", true),
            ])),
            permission: Arc::new(Mutex::new(Authorization::Authorized)),
            devices: Arc::default(),
        }
    }

    struct Fixture {
        root: std::path::PathBuf,
        android: sim_android::Android,
        host: FakeHost,
    }

    impl Fixture {
        fn new(tag: &str) -> Fixture {
            let root = std::path::PathBuf::from("/tmp").join(format!("sa-cam-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
            std::fs::create_dir_all(&image).expect("image dir");
            std::fs::write(image.join("system.img"), b"s").expect("system.img");
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
            let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
            android.running_dir = Some(root.join("running"));
            android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
            Fixture { root, android, host: host() }
        }

        /// A fresh session (a server restart: nothing in memory carries over). It sees no
        /// simulators and no running server: the host's own (a developer's simulators with saved
        /// links, a simee server) never reach these tests.
        fn session(&self) -> Session {
            let env =
                Env::fake(Feeds::host(), || Err("no iOS camera shim in these tests".into()), crate::serving(), |_: &str, _: &Value| None);
            let camera = super::Session { host: Some(Box::new(self.host.clone())), ios: Some(Box::new(NoSims)), env: Some(env) };
            Session { camera, ..Session::with_android(self.android.clone()) }
        }

        fn running(&self) -> FakeEmulator {
            fake_emulator(&self.android, "phone")
        }

        fn saved(&self) -> String {
            std::fs::read_to_string(self.root.join("avd/phone.avd/simee/cameras.ini")).unwrap_or_default()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
        call(s, method, &p)
    }

    #[test]
    fn sources_list_host_cameras_with_the_virtual_flag_synthetics_and_the_permission() {
        let f = Fixture::new("sources");
        let mut s = f.session();
        let all = run(&mut s, "camera_sources", json!({})).expect("sources");
        assert_eq!(all["permission"], json!({"status": "authorized", "fix": null, "action": "none", "responsible": null}));
        let sources: Vec<&str> = all["sources"].as_array().expect("list").iter().map(|r| r["source"].as_str().expect("id")).collect();
        assert_eq!(sources[..3], ["webcam:FACETIME-1", "webcam:OBS-VCAM", "webcam:CAMO-1"]);
        assert!(sources.contains(&"pattern:testcard") && sources.contains(&"qr:hello"));
        assert_eq!(all["sources"][1]["virtual"], true);
        assert_eq!(all["sources"][0]["virtual"], false);
        let virt = run(&mut s, "camera_sources", json!({"kind": "virtual"})).expect("virtual");
        assert_eq!(virt["sources"].as_array().map(Vec::len), Some(2));
        let synth = run(&mut s, "camera_sources", json!({"kind": "synthetic"})).expect("synthetic");
        assert!(synth["sources"].as_array().expect("list").iter().all(|r| r["kind"] == "synthetic"));
        assert!(run(&mut s, "camera_sources", json!({"kind": "webcams"})).expect_err("kind").contains("unknown kind `webcams`: host"));
        // A missing permission is reported, with its fix, and listing still works (it never prompts).
        *f.host.permission.lock().expect("p") = Authorization::NotDetermined;
        let all = run(&mut s, "camera_sources", json!({})).expect("sources");
        assert_eq!(all["permission"]["status"], "not-determined");
        assert!(all["permission"]["fix"].as_str().expect("fix").contains("restart the simee server"));
        assert_eq!(all["permission"]["action"], "none", "a process without a usage description can't ask");
        *f.host.permission.lock().expect("p") = Authorization::Denied;
        let all = run(&mut s, "camera_sources", json!({})).expect("sources");
        assert_eq!(all["permission"]["action"], "open-settings");
    }

    #[test]
    fn a_shut_down_device_saves_the_link_for_its_boot_and_it_survives_a_restart() {
        let f = Fixture::new("saved");
        let mut s = f.session();
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:hello"})).expect("link");
        assert_eq!(r["applied"], "at_boot");
        assert_eq!(
            r["links"],
            json!([{"device": "phone", "platform": "android", "facing": "back", "source": "qr:hello", "state": "saved"}])
        );
        // Part of a camera's name finds it; it is saved by its stable id.
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "obs"})).expect("obs");
        assert_eq!(r["name"], "OBS Virtual Camera");
        assert_eq!(f.saved(), "back=qr:hello\nfront=webcam:OBS-VCAM\n");
        drop(s);
        // A new server process reads the same links back from the device's state.
        let mut s = f.session();
        let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
        assert_eq!(rows[1]["source"], "webcam:OBS-VCAM");
        assert_eq!(rows[1]["name"], "OBS Virtual Camera");
        assert_eq!(rows[1]["state"], "saved");
        assert_eq!(run(&mut s, "camera_links", json!({})).expect("all"), rows, "every device's links");
        // Swap, then unlink one and both.
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "emulated"})).expect("swap");
        assert_eq!(f.saved(), "back=pattern:testcard\nfront=pattern:testcard\n");
        let r = run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink front");
        assert_eq!(r["unlinked"], json!(["front"]));
        assert_eq!(f.saved(), "back=pattern:testcard\n");
        run(&mut s, "camera_unlink", json!({"device": "phone"})).expect("unlink both");
        assert_eq!(f.saved(), "", "no links: no file");
        assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links"), json!([]));
    }

    #[test]
    fn a_running_device_relinks_live_through_the_console() {
        let f = Fixture::new("live");
        let emulator = f.running();
        let mut s = f.session();
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:hello"})).expect("link");
        assert_eq!(r["applied"], "live");
        assert_eq!(r["links"][0]["state"], "linked");
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "camo"})).expect("swap");
        run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "back"})).expect("unlink");
        let console: Vec<String> =
            emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
        // Unlinked, the back camera goes back to the AVD's own (a new AVD has none).
        assert_eq!(
            console,
            ["camera link back qr:hello", "camera link back webcam:CAMO-1", "camera link front webcam:CAMO-1", "camera link back none"]
        );
        assert_eq!(f.saved(), "front=webcam:CAMO-1\n");
    }

    fn set_avd_cameras(f: &Fixture, back: &str, front: &str) {
        let path = f.root.join("avd/phone.avd/config.ini");
        let mut text = std::fs::read_to_string(&path).expect("config.ini");
        text.push_str(&format!("\nhw.camera.back={back}\nhw.camera.front={front}\n"));
        std::fs::write(&path, text).expect("config.ini");
    }

    #[test]
    fn the_avds_own_default_cameras_are_not_listed_as_links() {
        let f = Fixture::new("defaults");
        set_avd_cameras(&f, "virtualscene", "emulated");
        let emulator = f.running();
        // emu maps both stock values to the test card at boot, and `camera list` says so.
        *emulator.cameras.lock().expect("cameras") =
            vec![("back".into(), "pattern:testcard".into()), ("front".into(), "pattern:testcard".into())];
        let mut s = f.session();
        assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links"), json!([]), "nobody linked these");
        // A link made from the console only is still shown.
        emulator.cameras.lock().expect("cameras")[0].1 = "qr:console".into();
        let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
        assert_eq!((rows.as_array().map(Vec::len), rows[0]["state"].clone()), (Some(1), json!("unsaved")));
        // A saved link shows, and after the unlink the camera is on its default again: no row.
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "solid:red"})).expect("link");
        let r = run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink");
        assert_eq!(r["now"], json!([{"facing": "front", "source": "emulated"}]));
        assert_eq!(r["links"].as_array().map(Vec::len), Some(1), "only the console-linked back camera: {}", r["links"]);
        assert_eq!(r["links"][0]["facing"], "back");
    }

    #[test]
    fn a_source_whose_whitespace_the_console_would_change_is_refused() {
        let f = Fixture::new("whitespace");
        let emulator = f.running();
        let mut s = f.session();
        for source in ["qr:a  b", "text:a\tb", "qr:a\u{a0}b", "text:a\u{7}b"] {
            let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": source})).expect_err(source);
            assert!(err.contains("whitespace") || err.contains("control"), "{source:?}: {err}");
        }
        assert_eq!(f.saved(), "");
        assert!(emulator.console.lock().expect("console").iter().all(|c| !c.starts_with("camera link")), "nothing reached the console");
        // A single space is kept as it is, live and at boot.
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:a b"})).expect("single space");
        assert_eq!(f.saved(), "back=qr:a b\n");
        assert_eq!(emulator.cameras.lock().expect("cameras")[0].1, "qr:a b");
    }

    #[test]
    fn both_rolls_the_back_camera_back_when_the_front_relink_fails() {
        let f = Fixture::new("both-fails");
        let emulator = f.running();
        *emulator.cameras.lock().expect("cameras") = vec![("back".into(), "qr:old".into()), ("front".into(), "solid:red".into())];
        *emulator.camera_link_fails.lock().expect("fails") = Some("front".into());
        let mut s = f.session();
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:old"})).expect("saved back");
        assert_eq!(f.saved(), "back=qr:old\n");
        let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "qr:new"})).expect_err("front fails");
        assert!(err.contains("camera link front qr:new") && err.contains("back camera was put back on qr:old"), "{err}");
        assert_eq!(f.saved(), "back=qr:old\n", "nothing new was saved");
        let live = emulator.cameras.lock().expect("cameras").clone();
        assert!(live.contains(&("back".into(), "qr:old".into())), "the back camera is on its previous source: {live:?}");
        let console: Vec<String> =
            emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
        assert_eq!(
            console[1..],
            ["camera link back qr:new", "camera link front qr:new", "camera link back qr:old"],
            "back, front (fails), back restored"
        );
        // Both succeeding still links and saves both.
        *emulator.camera_link_fails.lock().expect("fails") = None;
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "qr:new"})).expect("both");
        assert_eq!(f.saved(), "back=qr:new\nfront=qr:new\n");
    }

    #[test]
    fn boot_links_its_camera_flags_first() {
        let f = Fixture::new("boot");
        let emulator = f.running();
        let mut s = f.session();
        // The links are applied and saved before the boot itself runs (stopped here by an iOS-only
        // parameter, so no boot wait asks a real adb about the fake).
        let p = json!({"device": "phone", "camera_back": "solid:orange", "camera_front": "qr:front", "settle": true});
        let err = run(&mut s, "boot", p).expect_err("settle is iOS's");
        assert!(err.contains("for iOS devices only"), "{err}");
        assert_eq!(f.saved(), "back=solid:orange\nfront=qr:front\n");
        let console: Vec<String> =
            emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect();
        assert_eq!(console, ["camera link back solid:orange", "camera link front qr:front"]);
        let err = run(&mut s, "boot", json!({"device": "phone", "camera_back": "video:/x.mp4"})).expect_err("missing file");
        assert!(err.contains("video:/x.mp4") && err.contains("no such file"), "{err}");
    }

    /// `video:` links the way `image:` does: an absolute path to a file that exists, checked at
    /// link time (the device's emulator opens it, not the shell that linked it).
    #[test]
    fn a_video_file_links_like_an_image() {
        let f = Fixture::new("video");
        let mut s = f.session();
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        let err = link(&mut s, "video:clip.mp4").expect_err("relative");
        assert!(err.contains("video:clip.mp4") && err.contains("absolute path"), "{err}");
        let missing = f.root.join("missing.mp4");
        let err = link(&mut s, &format!("video:{}", missing.display())).expect_err("missing");
        assert!(err.contains("missing.mp4") && err.contains("no such file"), "{err}");
        let err = link(&mut s, &format!("video:{}", f.root.display())).expect_err("a directory");
        assert!(err.contains("no such file"), "{err}");
        let clip = f.root.join("clip.mp4");
        std::fs::write(&clip, b"a movie").expect("clip");
        let linked = link(&mut s, &format!("video:{}", clip.display()));
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            linked.expect("an existing file links");
            assert_eq!(f.saved(), format!("back=video:{}\n", clip.display()));
            let p = json!({"device": "phone", "camera_front": format!("video:{}", clip.display()), "settle": true});
            let err = run(&mut s, "boot", p).expect_err("settle is iOS's");
            assert!(err.contains("for iOS devices only"), "{err}");
            assert_eq!(f.saved(), format!("back=video:{}\nfront=video:{}\n", clip.display(), clip.display()), "boot links it too");
        } else {
            let err = linked.expect_err("no decoder here");
            assert!(err.contains("macOS") && err.contains("Linux"), "{err}");
            assert_eq!(f.saved(), "");
        }
        let sources = run(&mut s, "camera_sources", json!({"kind": "synthetic"})).expect("sources");
        let video = sources["sources"].as_array().expect("list").iter().find(|r| r["name"] == "video").cloned().expect("video row");
        // Linux lists it only in a build with an H.264 decoder; a link to a file still goes
        // through, and an H.264 file is refused when the source opens, naming the feature.
        assert_eq!(video["supported"], cfg!(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))), "{video}");
    }

    #[test]
    fn errors_name_the_fix() {
        let f = Fixture::new("errors");
        let mut s = f.session();
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        let err = link(&mut s, "camera").expect_err("ambiguous");
        assert!(err.contains("matches more than one camera") && err.contains("OBS Virtual Camera (OBS-VCAM)"), "{err}");
        let err = link(&mut s, "brio").expect_err("absent");
        assert!(err.contains("no camera matches \"brio\"") && err.contains("pattern:testcard"), "{err}");
        let err = link(&mut s, "image:photo.jpg").expect_err("relative");
        assert!(err.contains("absolute path"), "{err}");
        let err = link(&mut s, "solid:nope").expect_err("color");
        assert!(!err.is_empty());
        assert!(run(&mut s, "camera_link", json!({"device": "phone", "facing": "side", "source": "qr:x"})).is_err());
        *f.host.permission.lock().expect("p") = Authorization::Denied;
        let err = link(&mut s, "obs").expect_err("denied");
        assert!(err.contains("camera permission is denied") && err.contains("System Settings"), "{err}");
        link(&mut s, "qr:no permission needed").expect("synthetic sources need none");
        assert_eq!(f.saved(), "back=qr:no permission needed\n", "only the good link was saved");
    }

    #[test]
    fn an_unplugged_camera_is_source_missing() {
        let f = Fixture::new("missing");
        let mut s = f.session();
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "obs"})).expect("link");
        f.host.cameras.lock().expect("cameras").retain(|c| c.id != "OBS-VCAM");
        let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
        assert_eq!(rows[0]["state"], "source missing");
        assert!(rows[0]["fix"].as_str().expect("fix").contains("test card"));
        f.host.cameras.lock().expect("cameras").push(camera("OBS-VCAM", "OBS Virtual Camera", true));
        assert_eq!(run(&mut s, "camera_links", json!({"device": "phone"})).expect("links")[0]["state"], "saved");
    }

    #[test]
    fn the_docs_and_schemas_agree_with_the_method_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let Ok(api) = std::fs::read_to_string(root.join("docs/api.md")) else {
            eprintln!("skipped: not in the simee workspace, so docs/api.md isn't here");
            return;
        };
        let cli = std::fs::read_to_string(root.join("docs/cli.md")).expect("docs/cli.md");
        let camera = std::fs::read_to_string(root.join("docs/camera.md")).expect("docs/camera.md");
        for (method, params, doc) in crate::METHODS.iter().filter(|(m, ..)| super::is_method(m) || *m == "boot") {
            let platforms: Vec<&str> = crate::platforms(method).iter().map(|p| p.label()).collect();
            let row = format!("| `{method}` | {} | {} | {} |", platforms.join(", "), params.replace('|', "\\|"), doc.replace('|', "\\|"));
            assert!(api.contains(&row), "docs/api.md's row for `{method}` differs from METHODS; it should be\n{row}");
            let named = camera.contains(&format!("`{method}`")) || camera.contains(&format!("`{method} {{"));
            assert!(named, "docs/camera.md doesn't name `{method}`");
            assert!(crate::output_schema(method).is_some(), "{method} has no output schema");
            let schema = crate::input_schema(method).expect("input schema");
            for (name, prop) in schema["properties"].as_object().expect("properties") {
                assert!(prop.get("type").is_some(), "{method}'s `{name}` has no type in schema.rs");
            }
        }
        assert_eq!(crate::input_schema("camera_link").expect("schema")["required"], json!(["device", "facing", "source"]));
        assert_eq!(crate::input_schema("camera_unlink").expect("schema")["properties"]["facing"]["enum"], json!(["back", "front", "both"]));
        for command in
            ["simee camera sources", "simee camera link", "simee camera unlink", "simee camera links", "--camera-back", "--camera-front"]
        {
            assert!(cli.contains(command) && camera.contains(command), "docs/cli.md and docs/camera.md show `{command}`");
        }
    }

    #[test]
    fn camera_sources_needs_no_device() {
        use sim_core::platform::Platform;
        assert_eq!(crate::platforms("camera_sources"), Platform::ALL);
    }

    // ---- iOS: a fake simulator (its launchd environment) and fake feeds ----

    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::{Env, Feeds, IosHost, IosTarget, LiveFeed};

    const UDID: &str = "0053A2F9-1FD0-4409-BCF1-6D32F934C172";
    const SHAPER: &str = "/opt/netshape/libsimee-netshape.dylib";

    /// One simulator: its state, and the environment its launchd holds; every launchctl call.
    /// A host with no simulators.
    struct NoSims;

    impl IosHost for NoSims {
        fn target(&mut self, query: &str) -> Result<IosTarget, String> {
            Err(format!("no device matches `{query}`"))
        }
        fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
            Ok(Vec::new())
        }
        fn launchctl(&mut self, udid: &str, _: &[String], _: &[(String, String)]) -> Result<(String, String), String> {
            panic!("launchctl on {udid}, with no simulators")
        }
    }

    #[derive(Clone)]
    struct FakeIos {
        target: Arc<Mutex<IosTarget>>,
        env: Arc<Mutex<HashMap<String, String>>>,
        calls: Arc<Mutex<Vec<String>>>,
        /// Every launchctl dies in dyld (an inserted library that can't load), whatever it is asked.
        broken: Arc<std::sync::atomic::AtomicBool>,
        /// `unsetenv` and `setenv` do nothing.
        sticky: Arc<std::sync::atomic::AtomicBool>,
    }

    impl IosHost for FakeIos {
        fn target(&mut self, query: &str) -> Result<IosTarget, String> {
            let t = self.target.lock().expect("target").clone();
            if query == t.udid || query == t.name { Ok(t) } else { Err(format!("no device matches `{query}`")) }
        }
        fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
            Ok(vec![self.target.lock().expect("target").clone()])
        }
        fn launchctl(&mut self, udid: &str, args: &[String], extra: &[(String, String)]) -> Result<(String, String), String> {
            assert_eq!(udid, UDID);
            let dies = "dyld[7]: Library not loaded: /gone/libsimee-camera.dylib\n".to_owned();
            if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok((String::new(), dies));
            }
            // An inserted library whose file holds `bad` doesn't load.
            let inserted = extra.iter().find(|(k, _)| k == "DYLD_INSERT_LIBRARIES").map(|(_, v)| v.clone()).unwrap_or_default();
            if inserted.split(':').any(|p| std::fs::read(p).is_ok_and(|b| b == b"bad")) {
                return Ok((String::new(), dies));
            }
            let sticky = self.sticky.load(std::sync::atomic::Ordering::SeqCst);
            let mut env = self.env.lock().expect("env");
            let out = match args[0].as_str() {
                "getenv" => env.get(&args[1]).map(|v| format!("{v}\n")).unwrap_or_default(),
                "setenv" => {
                    for kv in args[1..].chunks(2).filter(|_| !sticky) {
                        env.insert(kv[0].clone(), kv[1].clone());
                    }
                    String::new()
                }
                "unsetenv" => {
                    if !sticky {
                        env.remove(&args[1]);
                    }
                    String::new()
                }
                other => panic!("launchctl {other}"),
            };
            if args[0] != "getenv" {
                self.calls.lock().expect("calls").push(args.join(" "));
            }
            Ok((out, String::new()))
        }
    }

    /// A feed that makes its socket file, and logs serve, relink and stop.
    struct FakeFeed {
        path: PathBuf,
        source: Mutex<String>,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl LiveFeed for FakeFeed {
        fn source(&self) -> String {
            self.source.lock().expect("source").clone()
        }
        fn set_source(&self, source: sim_camera::SourceSpec) {
            self.log.lock().expect("log").push(format!("relink {source}"));
            *self.source.lock().expect("source") = source.to_string();
        }
        fn path(&self) -> PathBuf {
            self.path.clone()
        }
    }

    impl Drop for FakeFeed {
        fn drop(&mut self) {
            self.log.lock().expect("log").push("stop".into());
            std::fs::remove_file(&self.path).ok();
        }
    }

    type Forwarded = Arc<Mutex<Vec<(String, Value)>>>;

    struct Ios {
        f: Fixture,
        sim: FakeIos,
        feeds: Arc<Feeds>,
        log: Arc<Mutex<Vec<String>>>,
        shim: PathBuf,
        forwarded: Forwarded,
    }

    impl Ios {
        fn new(tag: &str, booted: bool) -> Ios {
            let f = Fixture::new(&format!("ios-{tag}"));
            let data_dir = f.root.join("ios/data");
            std::fs::create_dir_all(&data_dir).expect("data dir");
            let shim = f.root.join("ios-camera/libsimee-camera.dylib");
            std::fs::create_dir_all(shim.parent().expect("dir")).expect("shim dir");
            std::fs::write(&shim, b"shim").expect("shim");
            std::fs::write(shim.with_file_name("libsimee-camera-hooks.dylib"), b"hooks").expect("hooks");
            let target = IosTarget { udid: UDID.into(), name: "iPhone 17".into(), data_dir, booted };
            let sim = FakeIos {
                target: Arc::new(Mutex::new(target)),
                env: Arc::default(),
                calls: Arc::default(),
                broken: Arc::default(),
                sticky: Arc::default(),
            };
            let log: Arc<Mutex<Vec<String>>> = Arc::default();
            let feed_log = log.clone();
            let feeds = Arc::new(Feeds::new(move |_: &str, path: &Path, source: sim_camera::SourceSpec| {
                std::fs::write(path, b"").map_err(|e| e.to_string())?;
                feed_log.lock().expect("log").push(format!("serve {source} on {}", path.display()));
                Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: feed_log.clone() })
                    as Box<dyn LiveFeed>)
            }));
            Ios { f, sim, feeds, log, shim, forwarded: Arc::default() }
        }

        fn socket(&self) -> String {
            self.socket_of("back")
        }

        /// Camera `facing`'s feed socket.
        fn socket_of(&self, facing: &str) -> String {
            let name = if facing == "front" { "cam-front.sock" } else { "cam.sock" };
            self.sim.target.lock().expect("target").data_dir.join(name).display().to_string()
        }

        /// The environment: serving or not, a server that answers or none, the shim built or not.
        fn env(&self, serving: bool, server: bool, shim: bool) -> Env {
            let path = self.shim.clone();
            let forwarded = self.forwarded.clone();
            Env::fake(
                self.feeds.clone(),
                move || {
                    if shim { Ok(path.clone()) } else { Err("the iOS camera shim isn't built: run `shims/ios-camera/build.sh`".into()) }
                },
                serving,
                move |method, p| {
                    server.then(|| {
                        forwarded.lock().expect("forwarded").push((method.to_owned(), p.clone()));
                        Ok(json!({"forwarded": method}))
                    })
                },
            )
        }

        fn session(&self, env: Env) -> Session {
            let camera =
                super::Session { host: Some(Box::new(self.f.host.clone())), ios: Some(Box::new(self.sim.clone())), env: Some(env) };
            Session { camera, ..Session::with_android(self.f.android.clone()) }
        }

        fn saved(&self) -> String {
            let dir = self.sim.target.lock().expect("target").data_dir.clone();
            std::fs::read_to_string(dir.join("simee/cameras.ini")).unwrap_or_default()
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.lock().expect("log"))
        }

        fn take_calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.sim.calls.lock().expect("calls"))
        }

        /// The copy of the shim the device inserts: stable, in the device's data directory.
        fn staged(&self) -> PathBuf {
            let dir = self.sim.target.lock().expect("target").data_dir.join("simee");
            let mut copies: Vec<PathBuf> = std::fs::read_dir(&dir)
                .expect("simee dir")
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("camera-")))
                .collect();
            assert_eq!(copies.len(), 1, "one staged copy: {copies:?}");
            copies.remove(0).join("libsimee-camera.dylib")
        }

        fn launchd(&self, key: &str) -> Option<String> {
            self.sim.env.lock().expect("env").get(key).cloned()
        }
    }

    #[test]
    fn an_ios_link_serves_a_feed_injects_the_shim_relinks_live_and_unlinks() {
        let ios = Ios::new("live", true);
        // The network shaper is injected already: the camera joins it.
        ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), SHAPER.into());
        let mut s = ios.session(ios.env(true, false, true));
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"})).expect("link");
        assert_eq!(r["applied"], "live");
        let note = r["note"].as_str().expect("note");
        assert!(note.contains("relaunched") && note.contains("simee privacy"), "{note}");
        let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
        assert_eq!(ios.take_log(), [format!("serve qr:hello on {back}"), format!("serve qr:hello on {front}")]);
        let dyld = format!("{SHAPER}:{}", ios.staged().display());
        assert!(ios.staged().is_file() && ios.staged().with_file_name("libsimee-camera-hooks.dylib").is_file());
        assert!(ios.staged().starts_with(ios.sim.target.lock().expect("target").data_dir.join("simee")));
        assert_eq!(
            ios.take_calls(),
            [format!("setenv DYLD_INSERT_LIBRARIES {dyld} SIMEE_CAMERA_SOCKET {back} SIMEE_CAMERA_SOCKET_FRONT {front}")]
        );
        assert_eq!(ios.saved(), "back=qr:hello\nfront=qr:hello\n");
        let rows = r["links"].as_array().expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            json!({"device": UDID, "platform": "ios", "facing": "back", "source": "qr:hello", "live": "qr:hello", "state": "linked"})
        );

        // A relink moves the running feed: no new feed, no launchctl, no relaunch note.
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "emulated"})).expect("relink");
        assert_eq!(ios.take_log(), ["relink pattern:testcard", "relink pattern:testcard"]);
        assert!(ios.take_calls().is_empty());
        assert!(r.get("note").is_none(), "{r}");
        assert_eq!(ios.saved(), "back=pattern:testcard\nfront=pattern:testcard\n");

        // The device was erased under the feeds (their sockets are gone): the next link starts them anew.
        std::fs::remove_file(&back).expect("socket");
        std::fs::remove_file(&front).expect("socket");
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "solid:red"})).expect("after erase");
        let log = ios.take_log();
        assert_eq!(
            log,
            ["stop".to_owned(), format!("serve solid:red on {back}"), "stop".to_owned(), format!("serve solid:red on {front}")]
        );

        // Unlinking one camera leaves the other: its feed runs on, the shim stays, the front is gone.
        let r = run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "front"})).expect("unlink front");
        assert_eq!(r["unlinked"], json!(["front"]));
        assert_eq!(r["now"], json!([{"facing": "front", "source": "none"}]));
        assert_eq!(r["links"].as_array().map(Vec::len), Some(1), "{r}");
        assert_eq!(r["links"][0]["state"], "linked");
        assert_eq!(ios.take_log(), ["stop"]);
        assert_eq!(
            ios.take_calls(),
            [format!("setenv DYLD_INSERT_LIBRARIES {dyld} SIMEE_CAMERA_SOCKET {back} SIMEE_CAMERA_SOCKET_FRONT none")]
        );
        assert_eq!(ios.saved(), "back=solid:red\n");

        // Unlinking the last one takes the shim out; the shaper stays inserted.
        let r = run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
        assert_eq!(r["unlinked"], json!(["back"]));
        assert_eq!(ios.take_log(), ["stop"]);
        assert_eq!(
            ios.take_calls(),
            [
                format!("setenv DYLD_INSERT_LIBRARIES {SHAPER}"),
                "unsetenv SIMEE_CAMERA_SOCKET".to_owned(),
                "unsetenv SIMEE_CAMERA_SOCKET_FRONT".to_owned()
            ]
        );
        assert_eq!((ios.launchd("DYLD_INSERT_LIBRARIES"), ios.launchd("SIMEE_CAMERA_SOCKET")), (Some(SHAPER.into()), None));
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), None);
        assert_eq!(ios.saved(), "");
        assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links"), json!([]));

        // `none` turns the camera off: no feed, no injection, saved as off.
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "none"})).expect("none");
        assert_eq!(r["links"][0]["state"], "off");
        assert!(ios.take_log().is_empty());
        assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(SHAPER.into()));
    }

    /// #691: the back and front cameras link to different sources, each on its own feed, and a
    /// camera without a link is named `none` to the shim, which leaves it out.
    #[test]
    fn an_ios_devices_back_and_front_cameras_link_independently() {
        let ios = Ios::new("faces", true);
        let mut s = ios.session(ios.env(true, false, true));
        let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "emulated"})).expect("back");
        assert!(r["note"].as_str().is_some_and(|n| !n.contains("both")), "{r}");
        assert_eq!(ios.take_log(), [format!("serve pattern:testcard on {back}")], "the front has no feed");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), Some(back.clone()));
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT").as_deref(), Some("none"), "no front camera");
        assert_eq!(ios.saved(), "back=pattern:testcard\n");
        assert_eq!(r["links"].as_array().map(Vec::len), Some(1));

        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:hello"})).expect("front");
        assert_eq!(ios.take_log(), [format!("serve qr:hello on {front}")], "the back's feed runs on untouched");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), Some(back.clone()));
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));
        assert_eq!(ios.saved(), "back=pattern:testcard\nfront=qr:hello\n");
        let rows = r["links"].as_array().expect("rows");
        let row = |facing: &str| rows.iter().find(|r| r["facing"] == facing).cloned().expect("row");
        assert_eq!((row("back")["live"].clone(), row("back")["state"].clone()), (json!("pattern:testcard"), json!("linked")));
        assert_eq!((row("front")["live"].clone(), row("front")["state"].clone()), (json!("qr:hello"), json!("linked")));

        ios.take_calls();
        // Relinking the front moves only its feed: the environment already names both.
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "solid:blue"})).expect("relink");
        assert_eq!(ios.take_log(), ["relink solid:blue"]);
        let calls = ios.take_calls();
        assert!(calls.is_empty(), "no launchctl: {calls:?}");
        assert!(r.get("note").is_none(), "{r}");

        // Turning the back off keeps the front: the back's feed stops and the shim leaves it out.
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect("back off");
        assert_eq!(ios.take_log(), ["stop"]);
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET").as_deref(), Some("none"));
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));
        assert_eq!(ios.saved(), "back=none\nfront=solid:blue\n");

        // A shutdown stops both cameras' feeds.
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:b"})).expect("back again");
        ios.take_log();
        for facing in ["back", "front"] {
            assert!(ios.feeds.stop(&super::ios_key(UDID, facing)), "{facing} served");
        }
    }

    #[test]
    fn a_saved_ios_link_is_reapplied_when_the_device_boots() {
        let ios = Ios::new("boot", false);
        let mut s = ios.session(ios.env(true, false, true));
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "obs"})).expect("link");
        assert_eq!((r["applied"].clone(), r["name"].clone()), (json!("at_boot"), json!("OBS Virtual Camera")));
        assert!(ios.take_log().is_empty() && ios.take_calls().is_empty(), "nothing runs for a shut-down device");
        drop(s);
        // A server restart: the link is read back from the device's data directory.
        let mut s = ios.session(ios.env(true, false, true));
        let rows = run(&mut s, "camera_links", json!({})).expect("every device");
        let ios_rows: Vec<&Value> = rows.as_array().expect("rows").iter().filter(|r| r["platform"] == "ios").collect();
        assert_eq!(ios_rows.len(), 2);
        assert_eq!((ios_rows[0]["state"].clone(), ios_rows[0]["name"].clone()), (json!("saved"), json!("OBS Virtual Camera")));

        // The device boots: on a server, the feed starts and the shim is injected.
        ios.sim.target.lock().expect("target").booted = true;
        let env = ios.env(true, false, true);
        let mut sim = ios.sim.clone();
        let r = super::reapply(&mut sim, &env, UDID).expect("reapply").expect("a saved link");
        assert_eq!(r["injected"], true);
        let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
        assert_eq!(ios.take_log(), [format!("serve webcam:OBS-VCAM on {back}"), format!("serve webcam:OBS-VCAM on {front}")]);
        assert_eq!((ios.launchd("SIMEE_CAMERA_SOCKET"), ios.launchd("SIMEE_CAMERA_SOCKET_FRONT")), (Some(back), Some(front)));
        assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "linked");
        // Booted again (a `boot` of a booted device): the same feeds, nothing to inject.
        let r = super::reapply(&mut sim, &env, UDID).expect("again").expect("link");
        assert_eq!(r["injected"], false);
        assert_eq!(ios.take_log(), ["relink webcam:OBS-VCAM", "relink webcam:OBS-VCAM"]);

        // A boot outside a server hands the link to a running one, or says it needs one.
        let r = super::reapply(&mut sim, &ios.env(false, true, true), UDID).expect("forwarded").expect("link");
        assert_eq!(r, json!({"forwarded": "camera_link"}));
        let forwarded = ios.forwarded.lock().expect("forwarded").clone();
        assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": UDID, "facing": "both", "source": "webcam:OBS-VCAM"}))]);
        let err = super::reapply(&mut sim, &ios.env(false, false, true), UDID).expect_err("no server");
        assert!(err.contains("simee serve"), "{err}");
        // Two sources: one call per camera, each with its own.
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:front"})).expect("front");
        ios.forwarded.lock().expect("forwarded").clear();
        let r = super::reapply(&mut sim, &ios.env(false, true, true), UDID).expect("forwarded").expect("links");
        assert_eq!(r.as_array().map(Vec::len), Some(2), "{r}");
        let forwarded: Vec<Value> = ios.forwarded.lock().expect("forwarded").iter().map(|(_, p)| p.clone()).collect();
        assert_eq!(
            forwarded,
            [
                json!({"device": UDID, "facing": "back", "source": "webcam:OBS-VCAM"}),
                json!({"device": UDID, "facing": "front", "source": "qr:front"})
            ]
        );
        // A device with no saved link: nothing to do.
        run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
        assert_eq!(super::reapply(&mut sim, &env, UDID), Ok(None));
    }

    #[test]
    fn a_booted_ios_link_outside_a_server_goes_to_the_server_or_needs_one() {
        let ios = Ios::new("client", true);
        // No server: refused, and nothing changes.
        let mut s = ios.session(ios.env(false, false, true));
        let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:x"})).expect_err("no server");
        assert!(err.contains("start `simee serve`") && err.contains("nothing was linked or saved"), "{err}");
        assert!(ios.take_log().is_empty() && ios.take_calls().is_empty());
        assert_eq!(ios.saved(), "");
        // A running server of this build gets the call, with the device by its UDID.
        let mut s = ios.session(ios.env(false, true, true));
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:x"})).expect("forwarded");
        assert_eq!(r, json!({"forwarded": "camera_link"}));
        let forwarded = ios.forwarded.lock().expect("forwarded").clone();
        assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": UDID, "facing": "back", "source": "qr:x"}))]);
        assert_eq!(ios.saved(), "", "the server saves it");
        // A shut-down device's link is only saved, so it needs no server; the note says the boot will.
        ios.sim.target.lock().expect("target").booted = false;
        let mut s = ios.session(ios.env(false, false, true));
        let r = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"})).expect("saved");
        assert!(r["note"].as_str().expect("note").contains("`simee serve` running when it boots"), "{r}");
        assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n");
        // Unlinking a booted device with no server takes the shim out of its environment itself.
        ios.sim.target.lock().expect("target").booted = true;
        ios.sim.env.lock().expect("env").insert("SIMEE_CAMERA_SOCKET".into(), ios.socket());
        run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
        assert_eq!(ios.take_calls(), ["unsetenv SIMEE_CAMERA_SOCKET"]);
        assert_eq!(ios.saved(), "");
    }

    #[test]
    fn a_missing_shim_names_the_build_command() {
        let ios = Ios::new("shim", true);
        let mut s = ios.session(ios.env(true, false, false));
        let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"})).expect_err("no shim");
        assert!(err.contains("shims/ios-camera/build.sh"), "{err}");
        assert!(ios.take_log().is_empty() && ios.take_calls().is_empty());
        assert_eq!(ios.saved(), "");
        // Turning the camera off needs no shim.
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "none"})).expect("off");

        // Where the shim is looked for: beside the executable, one directory up (target/ios-camera
        // for target/release/simee), or the path SIMEE_CAMERA_SHIM gives; its hooks must be beside it.
        let root = ios.f.root.join("find");
        let exe = root.join("target/release/simee");
        let err = super::find_shim(None, Some(exe.clone())).expect_err("not built");
        assert!(err.contains("shims/ios-camera/build.sh") && err.contains("SIMEE_CAMERA_SHIM"), "{err}");
        assert!(err.contains(&root.join("target/ios-camera/libsimee-camera.dylib").display().to_string()), "{err}");
        let built = root.join("target/ios-camera");
        std::fs::create_dir_all(&built).expect("dir");
        std::fs::write(built.join("libsimee-camera.dylib"), b"").expect("shim");
        assert!(super::find_shim(None, Some(exe.clone())).is_err(), "the hooks must be beside it");
        std::fs::write(built.join("libsimee-camera-hooks.dylib"), b"").expect("hooks");
        let found = super::find_shim(None, Some(exe)).expect("found");
        assert!(found.is_absolute() && found.ends_with("target/ios-camera/libsimee-camera.dylib"), "{}", found.display());
        assert_eq!(super::find_shim(Some(built.join("libsimee-camera.dylib")), None).ok(), Some(found));
        assert!(super::find_shim(Some(root.join("nope.dylib")), None).is_err());
        assert!(super::find_shim(None, None).expect_err("no exe").contains("unknown"));
        // simee.app (scripts/desktop-app.sh) carries it beside the desktop's executable.
        let bundled = root.join("simee.app/Contents/MacOS");
        std::fs::create_dir_all(bundled.join("ios-camera")).expect("bundle");
        std::fs::write(bundled.join("ios-camera/libsimee-camera.dylib"), b"").expect("shim");
        std::fs::write(bundled.join("ios-camera/libsimee-camera-hooks.dylib"), b"").expect("hooks");
        let found = super::find_shim(None, Some(bundled.join("simee-desktop"))).expect("bundled");
        assert!(found.ends_with("simee.app/Contents/MacOS/ios-camera/libsimee-camera.dylib"), "{}", found.display());
    }

    #[test]
    fn boot_flags_on_ios_link_each_camera_and_need_a_server() {
        let ios = Ios::new("flags", false);
        let mut s = ios.session(ios.env(true, false, true));
        let p = json!({"device": UDID, "camera_back": "qr:a", "camera_front": "qr:b"});
        super::before_boot(&mut s, &p).expect("two sources");
        assert_eq!(ios.saved(), "back=qr:a\nfront=qr:b\n");
        super::before_boot(&mut s, &json!({"device": UDID, "camera_front": "qr:c"})).expect("one");
        assert_eq!(ios.saved(), "back=qr:a\nfront=qr:c\n", "the back keeps its link");
        // A boot that runs outside a server needs one to hand the links to at boot.
        let mut s = ios.session(ios.env(false, false, true));
        let err = super::before_boot(&mut s, &json!({"device": UDID, "camera_back": "qr:d"})).expect_err("no server");
        assert!(err.contains("simee serve"), "{err}");
        assert_eq!(ios.saved(), "back=qr:a\nfront=qr:c\n", "unchanged");
        let mut s = ios.session(ios.env(false, true, true));
        super::before_boot(&mut s, &json!({"device": UDID, "camera_back": "qr:d"})).expect("a server answers");
        assert_eq!(ios.saved(), "back=qr:d\nfront=qr:c\n");
    }

    fn link_qr(s: &mut Session) -> Result<Value, String> {
        run(s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:x"}))
    }

    #[test]
    fn the_device_inserts_a_stable_copy_that_outlives_its_build() {
        let ios = Ios::new("stable", true);
        let mut s = ios.session(ios.env(true, false, true));
        link_qr(&mut s).expect("link");
        let staged = ios.staged();
        assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(staged.display().to_string()));
        // The build goes away (cargo clean, a removed worktree, a rewrite in place).
        std::fs::remove_dir_all(ios.shim.parent().expect("dir")).expect("clean");
        assert!(staged.is_file(), "the inserted copy is the device's own");
        // A rebuilt shim is a new copy, and the old one goes.
        std::fs::create_dir_all(ios.shim.parent().expect("dir")).expect("dir");
        std::fs::write(&ios.shim, b"shim2").expect("shim");
        std::fs::write(ios.shim.with_file_name("libsimee-camera-hooks.dylib"), b"hooks").expect("hooks");
        link_qr(&mut s).expect("relink");
        let again = ios.staged();
        assert_ne!(again, staged);
        assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), Some(again.display().to_string()));
        assert!(!staged.exists());
        run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
        assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), None);
    }

    #[test]
    fn a_shim_that_does_not_load_is_refused_before_the_device_is_touched() {
        let ios = Ios::new("noload", true);
        std::fs::write(&ios.shim, b"bad").expect("bad shim");
        let mut s = ios.session(ios.env(true, false, true));
        let err = link_qr(&mut s).expect_err("doesn't load");
        assert!(err.contains("doesn't load") && err.contains("Library not loaded"), "{err}");
        assert!(ios.take_calls().is_empty(), "no setenv");
        assert_eq!(ios.launchd("DYLD_INSERT_LIBRARIES"), None);
        assert_eq!(ios.saved(), "");
        let started = [format!("serve qr:x on {}", ios.socket_of("back")), format!("serve qr:x on {}", ios.socket_of("front"))];
        assert_eq!(
            ios.take_log(),
            [&started[..], &["stop".to_owned(), "stop".to_owned()]].concat(),
            "the feeds started for it are stopped"
        );
    }

    #[test]
    fn a_launchctl_that_dies_in_dyld_is_an_error_not_unset() {
        let ios = Ios::new("dies", true);
        let mut s = ios.session(ios.env(true, false, true));
        link_qr(&mut s).expect("link");
        ios.take_calls();
        ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("broken device");
        assert!(err.contains("reboot") && err.contains("dyld"), "{err}");
        assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n", "nothing reports an unlink that didn't happen");
        ios.sim.broken.store(false, std::sync::atomic::Ordering::SeqCst);
        // An environment that still holds the shim afterwards is not an unlink.
        ios.sim.sticky.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("sticky");
        assert!(err.contains("still in the device"), "{err}");
        assert_eq!(ios.saved(), "back=qr:x\nfront=qr:x\n");
        ios.sim.sticky.store(false, std::sync::atomic::Ordering::SeqCst);
        run(&mut s, "camera_unlink", json!({"device": UDID})).expect("unlink");
        assert_eq!(ios.saved(), "");
    }

    #[test]
    fn a_shim_path_dyld_would_split_is_refused() {
        let root = Ios::new("colon", true).f.root.join("a:b");
        std::fs::create_dir_all(&root).expect("dir");
        std::fs::write(root.join("libsimee-camera.dylib"), b"").expect("shim");
        std::fs::write(root.join("libsimee-camera-hooks.dylib"), b"").expect("hooks");
        let err = super::find_shim(Some(root.join("libsimee-camera.dylib")), None).expect_err("colon");
        assert!(err.contains("':'") && err.contains("SIMEE_CAMERA_SHIM"), "{err}");
    }

    #[test]
    fn camera_links_says_shim_missing_when_a_network_command_replaced_the_variable() {
        let ios = Ios::new("replaced", true);
        let mut s = ios.session(ios.env(true, false, true));
        link_qr(&mut s).expect("link");
        assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "linked");
        // network_shape / network_clear sets or unsets the whole variable.
        ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), SHAPER.into());
        let rows = run(&mut s, "camera_links", json!({"device": UDID})).expect("links");
        assert_eq!(rows[0]["state"], "shim missing", "{rows}");
        assert!(rows[0]["fix"].as_str().expect("fix").contains("link it again"), "{rows}");
        ios.sim.env.lock().expect("env").remove("DYLD_INSERT_LIBRARIES");
        assert_eq!(run(&mut s, "camera_links", json!({"device": UDID})).expect("links")[0]["state"], "shim missing");
    }

    #[test]
    fn a_link_and_an_unlink_of_one_device_run_one_at_a_time() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let ios = Ios::new("serial", true);
        let data_dir = ios.sim.target.lock().expect("target").data_dir.clone();
        let guard = crate::launchd_env::hold(UDID, &data_dir).expect("held");
        let done = Arc::new(AtomicBool::new(false));
        let (feeds, sim, finished, host) = (ios.feeds.clone(), ios.sim.clone(), done.clone(), ios.f.host.clone());
        let unlink = std::thread::spawn(move || {
            let env = Env::fake(feeds, || Err("unused".into()), true, |_, _| None);
            super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back"], &Value::Null).expect("unlink");
            finished.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!done.load(Ordering::SeqCst), "an unlink waits for the link in progress");
        drop(guard);
        unlink.join().expect("unlink thread");
        assert!(done.load(Ordering::SeqCst));
    }

    #[test]
    fn a_link_prunes_old_staged_shims_but_keeps_one_launchd_still_inserts() {
        let ios = Ios::new("prune", true);
        let simee = ios.sim.target.lock().expect("target").data_dir.join("simee");
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session| run(s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"})).expect("link");
        link(&mut s);
        let first = ios.staged();
        // Another simee process inserted a build of its own since (its hooks library): launchd names it.
        let theirs = simee.join("camera-00000000000000aa");
        std::fs::create_dir_all(&theirs).expect("theirs");
        let gone = simee.join("camera-00000000000000bb");
        std::fs::create_dir_all(&gone).expect("old");
        let dyld = format!("{}:{}", first.display(), theirs.join("libsimee-camera-hooks.dylib").display());
        ios.sim.env.lock().expect("env").insert("DYLD_INSERT_LIBRARIES".into(), dyld);
        std::fs::write(&ios.shim, b"shim 2").expect("rebuild");
        link(&mut s);
        assert!(theirs.is_dir(), "a build launchd inserts stays though it isn't this one");
        assert!(!gone.exists(), "a build nothing inserts goes");
        // A launchd that doesn't answer prunes nothing.
        std::fs::create_dir_all(&gone).expect("old");
        std::fs::write(&ios.shim, b"shim 3").expect("rebuild");
        ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:hello"}));
        assert!(gone.is_dir());
    }

    /// A listener on `ios`'s feed socket: a feed some other process (the desktop) serves.
    fn desktop_feed(ios: &Ios) -> std::os::unix::net::UnixListener {
        let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, "back").expect("socket");
        std::os::unix::net::UnixListener::bind(socket).expect("bind")
    }

    #[test]
    fn an_unlink_asks_the_desktop_to_stop_its_feed() {
        let ios = Ios::new("desk-unlink", true);
        let desktop = Stoppable::serving(&ios, "back");
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = asked.clone();
        let env = ios.env(true, false, true).with_peer(move |method, p| {
            log.lock().expect("asked").push(format!("{method} {}", p["device"]));
            desktop.stop();
            Some(Ok(json!({})))
        });
        super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &json!({"facing": "back"})).expect("unlink");
        assert_eq!(*asked.lock().expect("asked"), [format!("camera_unlink {:?}", UDID)]);
    }

    #[test]
    fn an_unlink_the_desktop_cant_answer_refuses_naming_it_and_changes_nothing() {
        let ios = Ios::new("desk-refuse", true);
        let _desktop = desktop_feed(&ios);
        let env = ios.env(true, false, true);
        let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &Value::Null).expect_err("refused");
        assert!(e.contains("the simee desktop serves this device's camera: change it there, or quit it"), "{e}");
        assert!(ios.take_calls().is_empty(), "the shim stays injected: nothing was unlinked");
    }

    /// A stand-in for the desktop: another executable's API server on `path`, answering
    /// `identity` as a different build of the same methods would, and every other call with `ok`.
    /// Returns the methods it was asked.
    fn stand_in_desktop(path: &Path, own_build: bool) -> Arc<Mutex<Vec<String>>> {
        stand_in_server(path, own_build, true)
    }

    /// [`stand_in_desktop`] with this process's environment (`own_env`) or another's (another AVD
    /// home, SDK root).
    fn stand_in_server(path: &Path, own_build: bool, own_env: bool) -> Arc<Mutex<Vec<String>>> {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = asked.clone();
        let build = if own_build { crate::forward::build() } else { "0.0.0+other".to_owned() };
        let env = if own_env { crate::forward::identity()["env"].clone() } else { json!("another-environment") };
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut out = stream.try_clone().expect("clone");
                for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                    let req: Value = serde_json::from_str(&line).expect("request");
                    let method = req["method"].as_str().expect("method").to_owned();
                    log.lock().expect("log").push(format!("{method} {}", req["params"]["forwarded"]));
                    let result = match method.as_str() {
                        "identity" => json!({"build": build, "exe": "another-executable", "env": env, "app": "simee-desktop"}),
                        _ => json!({"stopped": true}),
                    };
                    writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": result})).expect("reply");
                }
            }
        });
        asked
    }

    fn short_socket(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("simee-{name}-{}.sock", std::process::id()))
    }

    #[test]
    fn a_peer_handshake_reaches_another_executable_of_this_build_that_a_strict_one_refuses() {
        let path = short_socket("peer-hs");
        let asked = stand_in_desktop(&path, true);
        let t = std::time::Duration::from_secs(5);
        let e = crate::Client::handshake(&path, t).err().expect("another executable");
        assert!(e.contains("another build or environment"), "{e}");
        let mut client = crate::Client::handshake_peer(&path, t).expect("a peer of this build");
        client.call("camera_unlink", &json!({"device": UDID})).expect("call");
        assert!(asked.lock().expect("asked").iter().any(|m| m.starts_with("camera_unlink")));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_peer_with_another_environment_is_refused() {
        // Another AVD home or SDK root: its feeds and devices aren't this process's.
        let path = short_socket("peer-env");
        let asked = stand_in_server(&path, true, false);
        let e = crate::Client::handshake_peer(&path, std::time::Duration::from_secs(5)).err().expect("another environment");
        assert!(e.contains("another build or environment"), "{e}");
        assert!(super::call_peer(std::slice::from_ref(&path), "camera_unlink", &json!({})).is_none());
        assert!(asked.lock().expect("asked").iter().all(|m| m.starts_with("identity")), "nothing but identity was asked");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_peer_of_another_build_is_refused() {
        let path = short_socket("peer-build");
        stand_in_desktop(&path, false);
        let e = crate::Client::handshake_peer(&path, std::time::Duration::from_secs(5)).err().expect("another build");
        assert!(e.contains("another build or environment"), "{e}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_call_reaches_the_peer_over_the_real_handshake_and_is_marked_forwarded() {
        let path = short_socket("peer-call");
        let asked = stand_in_desktop(&path, true);
        let none = short_socket("peer-none");
        let r = super::call_peer(&[none, path.clone()], "camera_unlink", &json!({"forwarded": true}));
        assert_eq!(r.expect("answered").expect("ok"), json!({"stopped": true}));
        assert_eq!(*asked.lock().expect("asked"), ["identity null", "camera_unlink true"]);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_peer_that_takes_a_call_and_never_answers_is_an_error_not_a_hang() {
        use std::io::{BufRead, Write};
        let path = short_socket("peer-wedged");
        std::fs::remove_file(&path).ok();
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut out = stream.try_clone().expect("clone");
                let mut lines = std::io::BufReader::new(stream).lines();
                // Answers the handshake, then reads the call and never answers it.
                if let Some(Ok(line)) = lines.next() {
                    let req: Value = serde_json::from_str(&line).expect("request");
                    let mut me = crate::forward::identity().clone();
                    me["exe"] = json!("the-desktop");
                    writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": me})).expect("reply");
                }
                let _call = lines.next();
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
        });
        let timeout = std::time::Duration::from_millis(300);
        let e = super::call_socket_within(&path, "camera_unlink", &json!({}), true, timeout).expect("connected").expect_err("no answer");
        assert!(e.contains("didn't answer camera_unlink within") && e.contains("may yet take effect"), "{e}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_peer_is_only_ever_the_desktop_never_simee_serve() {
        // A peer handshake checks no executable: a stale `simee serve` of the same build and
        // environment would take the call.
        assert_eq!(super::peer_sockets(), [crate::desktop_socket()]);
    }

    #[test]
    fn a_process_never_calls_the_socket_it_serves_on() {
        // The desktop unlinking a feed `simee serve` holds must not call its own API, which
        // would wait on the per-device lock the call in progress holds.
        let own = short_socket("peer-own");
        let asked = stand_in_desktop(&own, true);
        crate::forward::note_own_socket(&own);
        assert!(super::call_peer(std::slice::from_ref(&own), "camera_unlink", &Value::Null).is_none());
        assert!(asked.lock().expect("asked").is_empty(), "nothing connected to our own socket");
        std::fs::remove_file(&own).ok();
    }

    #[test]
    fn a_forwarded_unlink_is_not_forwarded_again() {
        let ios = Ios::new("desk-loop", true);
        let _other = desktop_feed(&ios);
        let env = ios.env(true, false, true).with_peer(|_, _| panic!("a forwarded call goes no further"));
        let e =
            super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &json!({"forwarded": true})).expect_err("refused");
        assert!(e.contains("serves this device's camera"), "{e}");
    }

    #[test]
    fn an_unlink_with_no_feed_anywhere_asks_nobody() {
        let ios = Ios::new("desk-none", true);
        let env = ios.env(true, false, true).with_peer(|_, _| panic!("no feed is served: nobody is asked"));
        super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], &Value::Null).expect("unlink");
    }

    /// A listener on camera `facing`'s feed socket of `ios`: a feed another process serves.
    fn foreign_feed(ios: &Ios, facing: &str) -> std::os::unix::net::UnixListener {
        let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, facing).expect("socket");
        std::os::unix::net::UnixListener::bind(socket).expect("bind")
    }

    /// Another process's feed, which its `camera_unlink` stops as a real one does: a fake peer
    /// that answers `ok` and leaves the feed running would be a camera linked there again.
    #[derive(Clone, Default)]
    struct Stoppable(Arc<Mutex<Option<(std::os::unix::net::UnixListener, PathBuf)>>>);

    impl Stoppable {
        fn serving(ios: &Ios, facing: &str) -> Stoppable {
            let s = Stoppable::default();
            s.serve(ios, facing);
            s
        }

        fn serve(&self, ios: &Ios, facing: &str) {
            *self.0.lock().expect("feed") = Some((foreign_feed(ios, facing), PathBuf::from(ios.socket_of(facing))));
        }

        fn stop(&self) {
            if let Some((listener, path)) = self.0.lock().expect("feed").take() {
                drop(listener);
                std::fs::remove_file(path).ok();
            }
        }

        /// Stops the feed and serves it again: an unlink there, then a link.
        fn relink(&self) {
            let mut feed = self.0.lock().expect("feed");
            if let Some((listener, path)) = feed.take() {
                drop(listener);
                std::fs::remove_file(&path).ok();
                *feed = Some((std::os::unix::net::UnixListener::bind(&path).expect("bind"), path));
            }
        }
    }

    /// Writes `ios`'s saved links as a server that served them before would have.
    fn save(ios: &Ios, ini: &str) {
        let dir = ios.sim.target.lock().expect("target").data_dir.join("simee");
        std::fs::create_dir_all(&dir).expect("simee dir");
        std::fs::write(dir.join("cameras.ini"), ini).expect("cameras.ini");
    }

    #[test]
    fn an_unlink_of_both_cameras_across_two_processes_hands_the_other_its_camera_alone() {
        let ios = Ios::new("desk-split", true);
        let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = asked.clone();
        let desktop = Stoppable::default();
        let theirs = desktop.clone();
        let env = ios.env(true, false, true).with_peer(move |_, p| {
            log.lock().expect("asked").push(p.clone());
            theirs.stop();
            Some(Ok(json!({})))
        });
        // This process serves the front camera; the desktop serves the back.
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], "qr:f", &Value::Null).expect("front");
        save(&ios, "back=qr:b\nfront=qr:f\n");
        desktop.serve(&ios, "back");
        ios.take_log();
        let r = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}))
            .expect("unlink");
        let asked = asked.lock().expect("asked").clone();
        assert_eq!(asked, [json!({"facing": "back", "device": UDID, "forwarded": true})], "the desktop unlinks its camera alone");
        assert_eq!(ios.take_log(), ["stop"], "this process stops its own front feed");
        assert_eq!(r["unlinked"], json!(["back", "front"]));
        assert_eq!(ios.saved(), "");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
    }

    #[test]
    fn an_unlink_the_other_process_refuses_leaves_this_feed_and_the_links() {
        let ios = Ios::new("desk-split-refuse", true);
        let env = ios.env(true, false, true).with_peer(|_, _| Some(Err("busy".into())));
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], "qr:f", &Value::Null).expect("front");
        save(&ios, "back=qr:b\nfront=qr:f\n");
        let _desktop = foreign_feed(&ios, "back");
        ios.take_log();
        ios.take_calls();
        let e = super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}))
            .expect_err("refused");
        assert!(e.contains("asking it to unlink failed: busy (nothing was unlinked)"), "{e}");
        assert!(ios.take_log().is_empty(), "the front feed runs on");
        assert_eq!(ios.feeds.source(&super::ios_key(UDID, "front")).as_deref(), Some("qr:f"));
        assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
        assert!(ios.take_calls().is_empty(), "the shim is untouched");
    }

    #[test]
    fn a_forwarded_unlink_naming_a_camera_another_process_serves_refuses_before_stopping_its_own() {
        let ios = Ios::new("desk-split-fwd", true);
        let env = ios.env(true, false, true).with_peer(|_, _| panic!("a forwarded call goes no further"));
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back"], "qr:b", &Value::Null).expect("back");
        save(&ios, "back=qr:b\nfront=qr:f\n");
        let _server = foreign_feed(&ios, "front");
        ios.take_log();
        let p = json!({"facing": "both", "forwarded": true});
        super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["back", "front"], &p).expect_err("refused");
        assert!(ios.take_log().is_empty(), "the back feed runs on");
        assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
    }

    /// A feed that listens on its socket as a real one does, so another process sees it served.
    struct ListeningFeed {
        path: PathBuf,
        source: Mutex<String>,
        _listener: std::os::unix::net::UnixListener,
    }

    impl LiveFeed for ListeningFeed {
        fn source(&self) -> String {
            self.source.lock().expect("source").clone()
        }
        fn set_source(&self, source: sim_camera::SourceSpec) {
            *self.source.lock().expect("source") = source.to_string();
        }
        fn path(&self) -> PathBuf {
            self.path.clone()
        }
    }

    impl Drop for ListeningFeed {
        fn drop(&mut self) {
            std::fs::remove_file(&self.path).ok();
        }
    }

    /// One simee process's feeds, each listening on its socket.
    fn listening_feeds() -> Arc<Feeds> {
        Arc::new(Feeds::new(|_: &str, path: &Path, source: sim_camera::SourceSpec| {
            let listener = std::os::unix::net::UnixListener::bind(path).map_err(|e| e.to_string())?;
            Ok(Box::new(ListeningFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), _listener: listener })
                as Box<dyn LiveFeed>)
        }))
    }

    /// The other simee server (the desktop): its own feeds, and an API server on `api` that runs
    /// `camera_unlink` as the real one does, taking the device's lock itself.
    fn other_server(ios: &Ios, api: &Path, feeds: Arc<Feeds>) {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(api).expect("bind");
        let (host, sim, shim) = (ios.f.host.clone(), ios.sim.clone(), ios.shim.clone());
        std::thread::spawn(move || {
            let env =
                Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None).with_peer(|_, _| panic!("a forwarded call goes no further"));
            for stream in listener.incoming().flatten() {
                let mut out = stream.try_clone().expect("clone");
                for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                    let req: Value = serde_json::from_str(&line).expect("request");
                    let p = &req["params"];
                    let reply = match req["method"].as_str().expect("method") {
                        "identity" => {
                            let mut me = crate::forward::identity().clone();
                            me["exe"] = json!("the-desktop");
                            Ok(me)
                        }
                        "camera_unlink" => {
                            let facings = super::facings(p["facing"].as_str()).expect("facing");
                            let device = p["device"].as_str().expect("device");
                            super::ios_unlink(&host, &mut sim.clone(), &env, device, &facings, p)
                        }
                        other => Err(format!("unexpected {other}")),
                    };
                    let line = match reply {
                        Ok(result) => json!({"id": req["id"], "ok": true, "result": result}),
                        Err(e) => json!({"id": req["id"], "ok": false, "error": e}),
                    };
                    writeln!(out, "{line}").expect("reply");
                }
            }
        });
    }

    #[test]
    fn an_unlink_across_two_real_lock_holders_finishes() {
        // #1393: this process serves the front camera, another server the back; unlinking both
        // here hands the back to that server over its socket, and that server's unlink takes the
        // device's lock. Holding the lock across the handoff would wait for ever.
        let ios = Ios::new("two-holders", true);
        let api = short_socket("two-holders");
        std::fs::remove_file(&api).ok();
        let (mine, theirs) = (listening_feeds(), listening_feeds());
        let shim = ios.shim.clone();
        let env_of = |feeds: &Arc<Feeds>, peer: Option<PathBuf>| {
            let shim = shim.clone();
            let env = Env::fake(feeds.clone(), move || Ok(shim.clone()), true, |_, _| None);
            match peer {
                Some(api) => env.with_peer(move |method, p| super::call_peer(std::slice::from_ref(&api), method, p)),
                None => env,
            }
        };
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env_of(&mine, None), UDID, &["front"], "qr:f", &Value::Null)
            .expect("front, here");
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &env_of(&theirs, None), UDID, &["back"], "qr:b", &Value::Null)
            .expect("back, there");
        assert_eq!(ios.saved(), "back=qr:b\nfront=qr:f\n");
        other_server(&ios, &api, theirs.clone());

        let (done, finished) = std::sync::mpsc::channel();
        let (host, sim, feeds, peer) = (ios.f.host.clone(), ios.sim.clone(), mine.clone(), api.clone());
        let shim = ios.shim.clone();
        std::thread::spawn(move || {
            let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None)
                .with_peer(move |method, p| super::call_peer(std::slice::from_ref(&peer), method, p));
            let r = super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}));
            done.send(r).ok();
        });
        let r = finished
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the unlink finishes: neither process waits on the lock the other holds");
        std::fs::remove_file(&api).ok();
        let r = r.expect("unlink");
        assert_eq!(r["unlinked"], json!(["back", "front"]));
        assert_eq!(theirs.source(&super::ios_key(UDID, "back")), None, "the other server stopped its back feed");
        assert_eq!(mine.source(&super::ios_key(UDID, "front")), None, "this process stopped its front feed");
        assert_eq!(ios.saved(), "");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
    }

    /// A server's environment with `feeds` and the shim at `shim`.
    fn serving_env(feeds: &Arc<Feeds>, shim: &Path) -> Env {
        let shim = shim.to_owned();
        Env::fake(feeds.clone(), move || Ok(shim.clone()), true, |_, _| None)
    }

    #[test]
    fn a_camera_the_other_server_links_during_the_hand_off_is_handed_over_too() {
        // #1408: the unlink hands the back camera to the other server; before this process takes
        // the device's lock, that server links the front camera (its link takes and releases the
        // lock in that window). Unlinking it here would leave its feed running with no saved link:
        // the unlink sees it under the lock, lets the lock go and hands the front over too.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ios = Ios::new("relink-race", true);
        let api = short_socket("relink-race");
        std::fs::remove_file(&api).ok();
        let (mine, theirs) = (listening_feeds(), listening_feeds());
        let shim = ios.shim.clone();
        super::ios_link(&ios.f.host, &mut ios.sim.clone(), &serving_env(&theirs, &shim), UDID, &["back"], "qr:b", &Value::Null)
            .expect("back, there");
        other_server(&ios, &api, theirs.clone());

        let handoffs = Arc::new(AtomicUsize::new(0));
        let (done, finished) = std::sync::mpsc::channel();
        let (host, sim, feeds, peer, count) = (ios.f.host.clone(), ios.sim.clone(), mine.clone(), api.clone(), handoffs.clone());
        let (link_host, link_sim, link_feeds, link_shim) = (ios.f.host.clone(), ios.sim.clone(), theirs.clone(), shim.clone());
        std::thread::spawn(move || {
            let link_env = serving_env(&link_feeds, &link_shim);
            let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None).with_peer(move |method, p| {
                let r = super::call_peer(std::slice::from_ref(&peer), method, p);
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    // The desktop's link lands between the hand-off and this process's lock.
                    super::ios_link(&link_host, &mut link_sim.clone(), &link_env, UDID, &["front"], "qr:f", &Value::Null)
                        .expect("front, there, meanwhile");
                }
                r
            });
            let r = super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back", "front"], &json!({"facing": "both"}));
            done.send(r).ok();
        });
        let r = finished.recv_timeout(std::time::Duration::from_secs(20)).expect("the unlink finishes");
        std::fs::remove_file(&api).ok();
        let r = r.expect("unlink");
        assert_eq!(handoffs.load(Ordering::SeqCst), 2, "the front camera was handed over on a second try");
        assert_eq!(r["unlinked"], json!(["back", "front"]));
        assert_eq!(theirs.source(&super::ios_key(UDID, "back")), None);
        assert_eq!(theirs.source(&super::ios_key(UDID, "front")), None, "no feed of the other server runs on unlinked");
        assert_eq!(ios.saved(), "");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), None);
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET"), None, "the shim is out");
    }

    #[test]
    fn an_unlink_another_process_keeps_relinking_is_refused_after_a_few_tries() {
        let ios = Ios::new("relink-forever", true);
        save(&ios, "front=qr:f\n");
        let desktop = Stoppable::serving(&ios, "front");
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = tries.clone();
        let env = ios.env(true, false, true).with_peer(move |_, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            desktop.relink();
            Some(Ok(json!({})))
        });
        let e =
            super::ios_unlink(&ios.f.host, &mut ios.sim.clone(), &env, UDID, &["front"], &json!({"facing": "front"})).expect_err("refused");
        assert!(e.contains("the front camera was linked again by another process each of the 3 times"), "{e}");
        assert!(e.contains("this process unlinked nothing"), "{e}");
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), super::UNLINK_TRIES);
        assert_eq!(ios.saved(), "front=qr:f\n", "nothing was unlinked here");
        assert!(ios.take_calls().is_empty(), "the shim is untouched");
    }

    #[test]
    fn a_call_on_its_own_thread_answers_or_stops_waiting_at_its_deadline() {
        // What bounds a forwarded call on Windows, whose pipes have no deadline.
        use std::time::{Duration, Instant};
        assert_eq!(super::within(Duration::from_secs(5), || 7), Ok(7));
        let start = Instant::now();
        let e = super::within(Duration::from_millis(100), || std::thread::sleep(Duration::from_secs(5))).expect_err("no answer");
        assert_eq!(e, "timed out");
        assert!(start.elapsed() < Duration::from_secs(2), "it stops waiting at the deadline: {:?}", start.elapsed());
    }

    /// Set in the child process of [`an_unlink_across_two_real_processes_finishes`]: the device's
    /// data directory and the API socket it serves on, `|`-separated.
    const LOCK_CHILD: &str = "CAMERA_TWO_PROCESS_TEST_CHILD";

    /// The child: another simee server in a process of its own, serving the back camera's feed and
    /// an API whose `camera_unlink` takes the device's lock (across processes, the `flock` alone),
    /// stops that feed and saves it unlinked.
    fn lock_child(spec: &str) {
        use std::io::{BufRead, Write};
        let (data_dir, api) = spec.split_once('|').expect("spec");
        let data_dir = PathBuf::from(data_dir);
        // An orphan never outlives the test for long.
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(60));
            std::process::exit(0)
        });
        let feed_path = super::socket_path(&data_dir, "back").expect("socket");
        let feed = Mutex::new(Some(std::os::unix::net::UnixListener::bind(&feed_path).expect("feed")));
        let listener = std::os::unix::net::UnixListener::bind(api).expect("api");
        println!("lock-child-ready");
        std::io::stdout().flush().ok();
        for stream in listener.incoming().flatten() {
            let mut out = stream.try_clone().expect("clone");
            for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
                let req: Value = serde_json::from_str(&line).expect("request");
                let result = match req["method"].as_str() {
                    Some("identity") => crate::forward::identity().clone(),
                    _ => {
                        let _held = crate::launchd_env::hold(UDID, &data_dir).expect("the lock");
                        drop(feed.lock().expect("feed").take());
                        std::fs::remove_file(&feed_path).ok();
                        sim_android::update_cameras(&data_dir, |saved| saved.retain(|(f, _)| f != "back")).expect("save");
                        json!({})
                    }
                };
                writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": result})).expect("reply");
            }
        }
    }

    #[test]
    fn an_unlink_across_two_real_processes_finishes() {
        // #1393 across processes, where only the device's file lock keeps two servers apart: the
        // other server is a child process whose unlink takes that lock. Holding it across the
        // hand-off would have each process wait on the other until the forward timed out.
        if let Ok(spec) = std::env::var(LOCK_CHILD) {
            return lock_child(&spec);
        }
        use std::io::BufRead;
        let ios = Ios::new("two-procs", true);
        let data_dir = ios.sim.target.lock().expect("target").data_dir.clone();
        save(&ios, "back=qr:b\n");
        let api = short_socket("two-procs");
        std::fs::remove_file(&api).ok();
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "camera::tests::an_unlink_across_two_real_processes_finishes", "--nocapture", "--test-threads=1"])
            .env(LOCK_CHILD, format!("{}|{}", data_dir.display(), api.display()))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("child");
        // Killed and reaped however the test ends, a failed assert included.
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                self.0.kill().ok();
                self.0.wait().ok();
            }
        }
        let mut child = Reap(child);
        let ready = std::io::BufReader::new(child.0.stdout.take().expect("stdout"))
            .lines()
            .map_while(Result::ok)
            .any(|l| l.contains("lock-child-ready"));
        assert!(ready, "the child serves");
        assert!(super::served_elsewhere(&data_dir, "back"), "the back camera's feed is the child's");

        let (done, finished) = std::sync::mpsc::channel();
        let (host, sim, feeds, peer, shim) = (ios.f.host.clone(), ios.sim.clone(), ios.feeds.clone(), api.clone(), ios.shim.clone());
        std::thread::spawn(move || {
            let env = Env::fake(feeds, move || Ok(shim.clone()), true, |_, _| None)
                .with_peer(move |method, p| super::call_peer(std::slice::from_ref(&peer), method, p));
            done.send(super::ios_unlink(&host, &mut sim.clone(), &env, UDID, &["back"], &json!({"facing": "back"}))).ok();
        });
        let r = finished.recv_timeout(std::time::Duration::from_secs(20));
        drop(child);
        std::fs::remove_file(&api).ok();
        let r = r.expect("the unlink finishes: neither process waits on the file lock the other holds").expect("unlink");
        assert_eq!(r["unlinked"], json!(["back"]));
        assert!(!super::served_elsewhere(&data_dir, "back"), "the child stopped its feed");
        assert_eq!(ios.saved(), "");
    }

    #[test]
    fn a_failed_link_of_both_cameras_puts_the_switched_camera_back_and_saves_nothing() {
        let ios = Ios::new("both-rollback", true);
        let mut s = ios.session(ios.env(true, false, true));
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
        ios.take_log();
        // The front camera's feed can't start: its socket path is taken by a directory.
        std::fs::create_dir_all(ios.socket_of("front")).expect("block the front socket");
        let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "both", "source": "qr:new"})).expect_err("front fails");
        assert!(e.contains("the back camera was put back on qr:old"), "{e}");
        assert_eq!(ios.take_log(), ["relink qr:new", "relink qr:old"], "back switched, front failed, back restored");
        assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
        assert_eq!(ios.saved(), "back=qr:old\n", "nothing new was saved");
    }

    #[test]
    fn a_camera_turned_off_keeps_its_feed_when_the_injection_fails() {
        // #1394: the back's feed stopped before the injection, and the rollback never restarted it.
        let ios = Ios::new("off-rollback", true);
        let mut s = ios.session(ios.env(true, false, true));
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "front", "source": "qr:f"})).expect("front");
        ios.take_log();
        ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect_err("inject fails");
        run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "back"})).expect_err("inject fails");
        assert!(ios.take_log().is_empty(), "no feed was stopped");
        assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
        assert_eq!(ios.saved(), "back=qr:old\nfront=qr:f\n");
        // Unlinking both: the shim can't be taken out, so both feeds keep serving.
        run(&mut s, "camera_unlink", json!({"device": UDID})).expect_err("uninject fails");
        assert!(ios.take_log().is_empty(), "no feed was stopped");
        ios.sim.broken.store(false, std::sync::atomic::Ordering::SeqCst);
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "none"})).expect("turned off");
        assert_eq!(ios.take_log(), ["stop"], "stopped once the shim no longer names it");
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET").as_deref(), Some("none"));
    }

    #[test]
    fn a_feed_restarted_for_a_deleted_socket_goes_back_to_its_source_on_a_failure() {
        // #1394: a feed restarted because its socket was deleted was stopped as if new.
        let ios = Ios::new("restart-rollback", true);
        let mut s = ios.session(ios.env(true, false, true));
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:old"})).expect("back");
        std::fs::remove_file(ios.socket()).expect("delete the socket");
        ios.take_log();
        ios.sim.broken.store(true, std::sync::atomic::Ordering::SeqCst);
        let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:new"})).expect_err("inject fails");
        assert!(e.contains("the back camera was put back on qr:old"), "{e}");
        assert_eq!(
            ios.take_log(),
            ["stop".to_owned(), format!("serve qr:new on {}", ios.socket()), "relink qr:old".to_owned()],
            "the stale feed went, a new one started, and it went back to the saved source"
        );
        assert_eq!(ios.feeds.source(&super::ios_key(UDID, "back")).as_deref(), Some("qr:old"));
        assert_eq!(ios.saved(), "back=qr:old\n");
    }

    #[test]
    fn a_link_that_cant_serve_the_other_cameras_saved_link_names_it() {
        // #1394: a one-camera link fails on the other camera's saved link: the error says which.
        let ios = Ios::new("other-named", true);
        save(&ios, "back=qr:a\nfront=qr:b\n");
        let mut s = ios.session(ios.env(true, false, true));
        std::fs::create_dir_all(ios.socket_of("front")).expect("block the front socket");
        let e = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect_err("front fails");
        assert!(e.starts_with("the front camera's saved link (qr:b) couldn't be served again: "), "{e}");
        assert_eq!(ios.take_log(), [format!("serve qr:c on {}", ios.socket()), "stop".to_owned()], "the back's new feed stopped");
        assert_eq!(ios.saved(), "back=qr:a\nfront=qr:b\n");
    }

    #[test]
    fn a_link_serves_every_saved_camera_nobody_serves() {
        // A server restarted under a running device: both links are saved, no feed runs.
        let ios = Ios::new("orphan", true);
        save(&ios, "back=qr:a\nfront=qr:b\n");
        let mut s = ios.session(ios.env(true, false, true));
        let (back, front) = (ios.socket_of("back"), ios.socket_of("front"));
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect("back");
        assert_eq!(ios.take_log(), [format!("serve qr:c on {back}"), format!("serve qr:b on {front}")]);
        assert_eq!(ios.launchd("SIMEE_CAMERA_SOCKET_FRONT"), Some(front.clone()));

        // Unlinking one camera serves the other when nobody does.
        ios.feeds.stop(&super::ios_key(UDID, "front"));
        ios.take_log();
        run(&mut s, "camera_unlink", json!({"device": UDID, "facing": "back"})).expect("unlink back");
        assert_eq!(ios.take_log(), [format!("serve qr:b on {front}"), "stop".to_owned()], "the back stops once the shim drops it");

        // A camera another process serves is left to it.
        let ios = Ios::new("orphan-foreign", true);
        save(&ios, "back=qr:a\nfront=qr:b\n");
        let _desktop = foreign_feed(&ios, "front");
        let mut s = ios.session(ios.env(true, false, true));
        run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "qr:c"})).expect("back");
        assert_eq!(ios.take_log(), [format!("serve qr:c on {}", ios.socket_of("back"))]);
    }

    #[test]
    fn a_feed_another_process_serves_is_reported_as_the_desktops() {
        let ios = Ios::new("desk-busy", true);
        let _desktop = desktop_feed(&ios);
        let socket = super::socket_path(&ios.sim.target.lock().expect("target").data_dir, "back").expect("socket");
        let spec = sim_camera::SourceSpec::parse("qr:hello").expect("spec");
        let e = super::serve_host_feed(&super::ios_key(UDID, "back"), &socket, spec).err().expect("busy");
        assert!(e.contains("the simee desktop serves this device's camera: change it there, or quit it"), "{e}");
    }

    #[test]
    fn stopping_every_feed_removes_each_socket() {
        let feeds = Feeds::new(|_: &str, path: &Path, source: sim_camera::SourceSpec| {
            std::fs::write(path, b"").map_err(|e| e.to_string())?;
            Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: Arc::default() })
                as Box<dyn LiveFeed>)
        });
        let socket = std::env::temp_dir().join(format!("simee-feed-quit-{}.sock", std::process::id()));
        feeds.link(UDID, &socket, sim_camera::SourceSpec::parse("qr:x").expect("spec")).expect("link");
        feeds.stop_all();
        assert_eq!(feeds.source(UDID), None);
        assert!(!crate::shutdown::removes(&socket));
        std::fs::remove_file(&socket).ok();
    }

    #[test]
    fn a_feeds_socket_is_removed_by_a_shutdown_until_the_feed_stops() {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let feed_log = log.clone();
        let feeds = Feeds::new(move |_: &str, path: &Path, source: sim_camera::SourceSpec| {
            std::fs::write(path, b"").map_err(|e| e.to_string())?;
            Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: feed_log.clone() })
                as Box<dyn LiveFeed>)
        });
        let socket = std::env::temp_dir().join(format!("simee-feed-shutdown-{}.sock", std::process::id()));
        let source = sim_camera::SourceSpec::parse("qr:x").expect("spec");
        assert_eq!(feeds.link("u", &socket, source), Ok(super::Linked::Started));
        // FEEDS is a static: a signal's exit never drops the feed, so the shutdown removes its file.
        assert!(crate::shutdown::removes(&socket), "a running feed's socket is the shutdown's to remove");
        assert!(feeds.stop("u"));
        assert!(!crate::shutdown::removes(&socket), "a stopped feed removed its own socket");
        assert!(!socket.exists());
    }

    #[test]
    fn a_stale_feed_is_dropped_outside_the_feeds_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Slow {
            path: PathBuf,
            feeds: Arc<Mutex<Option<Arc<Feeds>>>>,
            free: Arc<AtomicBool>,
        }
        impl LiveFeed for Slow {
            fn source(&self) -> String {
                "qr:x".into()
            }
            fn set_source(&self, _: sim_camera::SourceSpec) {}
            fn path(&self) -> PathBuf {
                self.path.clone()
            }
        }
        impl Drop for Slow {
            fn drop(&mut self) {
                // Its readers are joined here: another device's call must be able to take the lock.
                if let Some(feeds) = self.feeds.lock().expect("feeds").clone() {
                    self.free.store(feeds.live.try_lock().is_ok(), Ordering::SeqCst);
                }
            }
        }
        let cell: Arc<Mutex<Option<Arc<Feeds>>>> = Arc::default();
        let free = Arc::new(AtomicBool::new(false));
        let (c, f) = (cell.clone(), free.clone());
        let feeds = Arc::new(Feeds::new(move |_: &str, path: &Path, _| {
            Ok(Box::new(Slow { path: path.to_owned(), feeds: c.clone(), free: f.clone() }) as Box<dyn LiveFeed>)
        }));
        *cell.lock().expect("cell") = Some(feeds.clone());
        let socket = std::env::temp_dir().join("simee-stale-feed-test.sock");
        let source = || sim_camera::SourceSpec::parse("qr:x").expect("spec");
        assert_eq!(feeds.link("u", &socket, source()), Ok(super::Linked::Started));
        // The socket doesn't exist: the feed is stale and replaced.
        assert_eq!(feeds.link("u", &socket, source()), Ok(super::Linked::Restarted));
        assert!(free.load(Ordering::SeqCst), "the stale feed was dropped under the lock");
        *cell.lock().expect("cell") = None;
    }

    #[test]
    fn the_shim_joins_another_inserted_library_and_leaves_it_behind() {
        use super::LIBRARY;
        let (shim, with) = ("/b/libsimee-camera.dylib", |current: &str, path| sim_core::dyld::with(current, LIBRARY.owned, path));
        assert_eq!(with("", Some(shim)), shim);
        assert_eq!(with(SHAPER, Some(shim)), format!("{SHAPER}:{shim}"));
        // An older build's path is replaced where it was, not added to.
        assert_eq!(with(&format!("/a/libsimee-camera.dylib:{SHAPER}"), Some(shim)), format!("{shim}:{SHAPER}"));
        assert_eq!(with(&format!("{SHAPER}:{shim}"), None), SHAPER);
        assert_eq!(with(shim, None), "");
    }

    // ---- Android cameras on another device's screen: a feed from the server (#325) ----

    impl Ios {
        /// The feed socket of the Android fixture's `facing` camera.
        fn android_socket(&self, facing: &str) -> String {
            self.f.root.join(format!("avd/phone.avd/simee/cam-{facing}.sock")).display().to_string()
        }

        fn console_links(emulator: &FakeEmulator) -> Vec<String> {
            emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect()
        }
    }

    #[test]
    fn an_android_camera_on_another_devices_screen_is_served_a_feed_and_relinked_to_it() {
        let ios = Ios::new("dev-live", false);
        let emulator = ios.f.running();
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session, facing: &str, source: &str| {
            run(s, "camera_link", json!({"device": "phone", "facing": facing, "source": source}))
        };
        for source in ["device:phone", "device:PHONE:0,0,540,960"] {
            let err = link(&mut s, "back", source).expect_err(source);
            assert!(err.contains("feedback loop"), "{source}: {err}");
        }
        assert_eq!((ios.f.saved(), ios.take_log()), (String::new(), Vec::<String>::new()), "nothing saved or served");

        // Another device's screen, cropped: the server serves it on the camera's feed socket, and
        // emu is relinked to that feed (emu never opens the other device itself).
        let r = link(&mut s, "back", "device:tablet:0,0,540,960").expect("another device");
        assert_eq!(r["applied"], "live");
        let back = ios.android_socket("back");
        assert_eq!(ios.take_log(), [format!("serve device:tablet:0,0,540,960 on {back}")]);
        assert_eq!(Ios::console_links(&emulator), [format!("camera link back feed:{back}")]);
        assert_eq!(ios.f.saved(), "back=device:tablet:0,0,540,960\n", "saved as linked: the boot hands emu the feed");
        assert_eq!(
            r["links"][0],
            json!({"device": "phone", "platform": "android", "facing": "back", "source": "device:tablet:0,0,540,960",
                "live": "device:tablet:0,0,540,960", "state": "linked"})
        );

        // Another region: the feed relinks its readers in place.
        link(&mut s, "back", "device:tablet").expect("relink");
        assert_eq!(ios.take_log(), ["relink device:tablet"]);
        // Both cameras: the front one gets a feed of its own.
        link(&mut s, "front", "device:tablet").expect("front");
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front"))]);

        // A server restart: emu still reads the feed, which nobody serves now.
        {
            let fresh = Arc::new(Feeds::new(|_: &str, _: &Path, _| Err("unused".into())));
            let mut restarted = ios.session(Env::fake(fresh, || Err("unused".into()), true, |_, _| None));
            let rows = run(&mut restarted, "camera_links", json!({"device": "phone"})).expect("links");
            assert_eq!(rows[0]["state"], "feed missing", "{rows}");
            assert!(rows[0]["fix"].as_str().expect("fix").contains("link it again"));
        }

        // Back to a plain source: emu is relinked to it, and the feed stops.
        emulator.console.lock().expect("console").clear();
        link(&mut s, "back", "qr:hello").expect("qr");
        assert_eq!(Ios::console_links(&emulator), ["camera link back qr:hello"]);
        assert_eq!(ios.take_log(), ["stop"]);
        run(&mut s, "camera_unlink", json!({"device": "phone", "facing": "front"})).expect("unlink");
        assert_eq!(ios.take_log(), ["stop"], "the front camera's feed too");
        assert_eq!(ios.f.saved(), "back=qr:hello\n");
    }

    /// #1524: a feed switched or restarted for a link whose console relink then fails goes back
    /// to the source it served, as on a simulator (#1513); before, it kept the new source while
    /// the camera's link stayed the old one.
    #[test]
    fn an_android_feed_switched_or_restarted_goes_back_when_the_console_relink_fails() {
        let ios = Ios::new("dev-rollback", false);
        let emulator = ios.f.running();
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        link(&mut s, "device:tablet").expect("linked");
        let back = ios.android_socket("back");
        let key = "android:phone:back";
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {back}")]);
        assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"), "the key the feed is kept under");
        *emulator.camera_link_fails.lock().expect("fails") = Some("back".into());

        // Switched in place, then the console refuses: the feed goes back.
        let err = link(&mut s, "device:tablet:0,0,540,960").expect_err("console fails");
        assert!(err.contains("camera link back") && err.contains("back camera's feed was put back on device:tablet"), "{err}");
        assert_eq!(ios.take_log(), ["relink device:tablet:0,0,540,960", "relink device:tablet"]);
        assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"));

        // Restarted on a deleted socket, then the console refuses: the new feed goes back too,
        // and isn't stopped as if nobody had served the camera.
        std::fs::remove_file(&back).expect("delete the socket");
        let err = link(&mut s, "device:tablet:0,0,540,960").expect_err("console fails");
        assert!(err.contains("back camera's feed was put back on device:tablet"), "{err}");
        assert_eq!(
            ios.take_log(),
            ["stop".to_owned(), format!("serve device:tablet:0,0,540,960 on {back}"), "relink device:tablet".to_owned()]
        );
        assert_eq!(ios.feeds.source(key).as_deref(), Some("device:tablet"));
        assert_eq!(ios.f.saved(), "back=device:tablet\n", "nothing new was saved");

        // A camera served for the first time still stops on a failure.
        *emulator.camera_link_fails.lock().expect("fails") = Some("front".into());
        let err = run(&mut s, "camera_link", json!({"device": "phone", "facing": "front", "source": "device:tablet"})).expect_err("front");
        assert!(!err.contains("put back"), "{err}");
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front")), "stop".to_owned()]);
        assert_eq!(ios.feeds.source("android:phone:front"), None);
    }

    #[test]
    fn outside_the_server_an_android_device_link_goes_to_the_server_or_waits_for_its_boot() {
        let ios = Ios::new("dev-hand", false);
        // Shut down, no server: saved for its boot, which hands the link to a server.
        let mut s = ios.session(ios.env(false, false, true));
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect("saved");
        assert_eq!(r["applied"], "at_boot");
        assert!(r["note"].as_str().expect("note").contains("simee serve"), "{r}");
        assert_eq!(ios.f.saved(), "back=device:tablet\n");
        assert!(ios.take_log().is_empty(), "no feed outside the server");
        // Replacing or removing it from here goes to the server: its feed has to stop.
        let mut s = ios.session(ios.env(false, true, true));
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:x"})).expect("forwarded");
        run(&mut s, "camera_unlink", json!({"device": "phone"})).expect("forwarded");
        let methods: Vec<String> = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded")).into_iter().map(|(m, _)| m).collect();
        assert_eq!(methods, ["camera_link", "camera_unlink"]);
        sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[]).expect("clear");

        let emulator = ios.f.running();
        // A server answers: the whole link is its (it holds the feed).
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "both", "source": "device:tablet"})).expect("forwarded");
        assert_eq!(r, json!({"forwarded": "camera_link"}));
        let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
        assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "both", "source": "device:tablet"}))]);
        assert!(ios.take_log().is_empty() && Ios::console_links(&emulator).is_empty() && ios.f.saved().is_empty());
        // None answers and the device runs: refused, nothing linked or saved.
        let mut s = ios.session(ios.env(false, false, true));
        let err =
            run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect_err("no server");
        assert!(err.contains("start `simee serve`") && err.contains("nothing was linked"), "{err}");
        assert!(Ios::console_links(&emulator).is_empty() && ios.f.saved().is_empty());
    }

    /// #409: a `device:` source is found in the environment's device set whenever its feed opens
    /// (the link outlives the call), so a call on another set can't link one: `device:booted` from
    /// a farm's set would be the default set's booted simulator. A call on the environment's set
    /// links it as before.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_device_source_is_refused_from_a_call_on_another_device_set() {
        let ios = Ios::new("dev-set", false);
        let mut s = ios.session(ios.env(false, false, true));
        s.fake_env_set = Some(None);
        for source in ["device:booted", "device:tablet:0,0,540,960", " device:tablet"] {
            let p = json!({"device": "phone", "facing": "back", "source": source, "set": "/farm/sims"});
            let err = run(&mut s, "camera_link", p).expect_err(source);
            assert!(err.contains("/farm/sims") && err.contains("the default set") && err.contains("SIMEE_IOS_DEVICE_SET"), "{err}");
        }
        let err = run(&mut s, "boot", json!({"device": "phone", "camera_back": "device:booted", "set": "/farm/sims"})).expect_err("boot");
        assert!(err.contains("/farm/sims"), "{err}");
        assert!(ios.f.saved().is_empty() && ios.take_log().is_empty(), "nothing linked or served");
        // Other sources don't name a device: linked from any set.
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "qr:x", "set": "/farm/sims"})).expect("qr");
        // The call's set is the environment's: linked as before.
        s.fake_env_set = Some(Some("/farm/sims".into()));
        let r = run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:tablet"})).expect("same set");
        assert_eq!(r["applied"], "at_boot");
        assert_eq!(ios.f.saved(), "back=device:tablet\n");
    }

    #[test]
    fn a_boot_serves_the_feeds_of_its_saved_device_links_first() {
        let ios = Ios::new("dev-boot", false);
        ios.f.android.device("phone").expect("phone");
        sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[("back".into(), "device:tablet".into())]).expect("save");
        // On the server: served before the boot runs (stopped here by an iOS-only parameter).
        let mut s = ios.session(ios.env(true, false, true));
        let err = run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle is iOS's");
        assert!(err.contains("for iOS devices only"), "{err}");
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("back"))]);
        // Served already: not again.
        run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle");
        assert!(ios.take_log().is_empty());
        // Elsewhere: handed to the server.
        let mut s = ios.session(ios.env(false, true, true));
        run(&mut s, "boot", json!({"device": "phone", "settle": true})).expect_err("settle");
        let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
        assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "back", "source": "device:tablet"}))]);
    }

    #[test]
    fn device_booted_is_resolved_before_the_self_link_check_and_saved_by_udid() {
        let ios = Ios::new("dev-booted", true);
        // The only booted simulator is the target itself.
        ios.f.host.device("booted", &[UDID, "iPhone 17"], Some((1179, 2556)));
        let mut s = ios.session(ios.env(true, false, true));
        let err = run(&mut s, "camera_link", json!({"device": UDID, "facing": "back", "source": "device:booted"})).expect_err("self");
        assert!(err.contains("feedback loop") && err.contains(&format!("device:booted is {UDID}")), "{err}");
        assert!(ios.take_log().is_empty() && ios.saved().is_empty(), "nothing served or saved");
        // Booted being another device: linked, and saved as that device, not as `booted`.
        let ios = Ios::new("dev-booted-other", false);
        ios.f.host.device("booted", &["0000AAAA-1111-4222-8333-444455556666", "iPad"], None);
        let mut s = ios.session(ios.env(true, false, true));
        run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "device:booted:0,0,10,10"})).expect("other");
        assert_eq!(ios.f.saved(), "back=device:0000AAAA-1111-4222-8333-444455556666:0,0,10,10\n");
    }

    /// Two simulators called "My Phone", A allowed and B not: the link saves A's UDID, so B booting
    /// later (the name now finding B) doesn't change which device the feed opens.
    #[test]
    fn a_device_name_is_saved_as_the_udid_it_resolved_to() {
        const A: &str = "0000AAAA-1111-4222-8333-444455556666";
        const B: &str = "0000BBBB-1111-4222-8333-444455556666";
        let ios = Ios::new("dev-name-udid", false);
        ios.f.host.device("My Phone", &[A, "My Phone"], Some((1179, 2556)));
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        link(&mut s, "device:My Phone:0,0,10,10").expect("link");
        assert_eq!(ios.f.saved(), format!("back=device:{A}:0,0,10,10\n"));
        // A shuts down and B boots: the name finds B now, and the saved link still names A.
        ios.f.host.devices.lock().expect("devices").clear();
        ios.f.host.device("My Phone", &[B, "My Phone"], Some((1179, 2556)));
        assert_eq!(ios.f.saved(), format!("back=device:{A}:0,0,10,10\n"));
        // Linking the name again is the new decision, and saves B.
        link(&mut s, "device:My Phone").expect("relink");
        assert_eq!(ios.f.saved(), format!("back=device:{B}\n"));
    }

    /// A link to a simulator saves its UDID, not the written name, so an AVD created later under
    /// that name can't take it over; a link to an AVD saves the AVD's id; a link to a stored name
    /// no device has yet is saved as written and still opens by name.
    #[test]
    fn a_saved_device_link_is_the_identity_not_the_query() {
        let ios = Ios::new("dev-avd-id", false);
        ios.f.host.device("tablet", &["0000AAAA-1111-4222-8333-444455556666", "tablet"], None);
        ios.f.host.device("Pixel_9", &["Pixel_9"], None);
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        link(&mut s, "device:tablet").expect("simulator");
        assert_eq!(ios.f.saved(), "back=device:0000AAAA-1111-4222-8333-444455556666\n");
        link(&mut s, "device:Pixel_9").expect("avd");
        assert_eq!(ios.f.saved(), "back=device:Pixel_9\n");
        link(&mut s, "device:later").expect("not there yet");
        assert_eq!(ios.f.saved(), "back=device:later\n");
    }

    #[test]
    fn a_region_off_the_source_devices_screen_is_refused_when_linked() {
        let ios = Ios::new("dev-region", false);
        ios.f.host.device("tablet", &["tablet"], Some((1080, 2400)));
        let mut s = ios.session(ios.env(true, false, true));
        let link = |s: &mut Session, source: &str| run(s, "camera_link", json!({"device": "phone", "facing": "back", "source": source}));
        let err = link(&mut s, "device:tablet:0,3000,1080,600").expect_err("below the screen");
        assert!(err.contains("outside the 1080x2400 screen"), "{err}");
        assert!(ios.take_log().is_empty() && ios.f.saved().is_empty());
        // Partly off: clipped; a device that isn't there now: saved as written.
        link(&mut s, "device:tablet:0,2000,1080,600").expect("clipped");
        link(&mut s, "device:elsewhere:0,9000,10,10").expect("unknown device");
        assert_eq!(ios.f.saved(), "back=device:elsewhere:0,9000,10,10\n");
    }

    #[test]
    fn the_feed_socket_a_boot_hands_emu_is_the_one_the_server_serves() {
        let short = Path::new("/tmp/avd/Pixel_9.avd");
        let state = emu_avd::state_dir(short);
        for facing in ["back", "front"] {
            let served = sim_camera::feed::socket_path_in(&state, &format!("cam-{facing}.sock")).expect("path");
            assert_eq!(sim_android::camera_feed_socket(short, facing), served);
        }
        let long = Path::new("/Users/someone-with-a-long-name/some/deeply/nested/avd/home/that/goes/on/and/on/Pixel_9_API_36.avd");
        let state = emu_avd::state_dir(long);
        let served = sim_camera::feed::socket_path_in(&state, "cam-back.sock").expect("fallback");
        assert!(!served.starts_with(&state) && served.to_string_lossy().starts_with("/tmp/simee-"), "{}", served.display());
        assert_eq!(sim_android::camera_feed_socket(long, "back"), served);
    }

    #[test]
    fn boot_many_serves_the_feeds_of_its_saved_device_links_first() {
        let ios = Ios::new("dev-many", false);
        sim_android::save_cameras(&ios.f.root.join("avd/phone.avd"), &[("front".into(), "device:tablet".into())]).expect("save");
        let mut s = ios.session(ios.env(true, false, true));
        // Stopped by an iOS-only parameter after the feeds are served, as `boot` is.
        let err = run(&mut s, "boot_many", json!({"devices": ["phone"], "settle": true})).expect_err("settle is iOS's");
        assert!(err.contains("for iOS devices only"), "{err}");
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("front"))]);
        // Elsewhere: handed to the server, like `boot`'s.
        let mut s = ios.session(ios.env(false, true, true));
        run(&mut s, "boot_many", json!({"devices": ["phone"], "settle": true})).expect_err("settle");
        let forwarded = std::mem::take(&mut *ios.forwarded.lock().expect("forwarded"));
        assert_eq!(forwarded, [("camera_link".to_owned(), json!({"device": "phone", "facing": "front", "source": "device:tablet"}))]);
    }

    /// A server that starts while B runs, its emu reading the feed of a saved `device:` link (the
    /// last server stopped, or B was booted by `boot_many` elsewhere): its first camera call serves
    /// that feed again, once, and only for the camera emu reads it on.
    #[test]
    fn a_new_server_serves_the_feeds_running_devices_read() {
        let ios = Ios::new("dev-resume", false);
        let avd = ios.f.root.join("avd/phone.avd");
        sim_android::save_cameras(&avd, &[("back".into(), "device:tablet".into()), ("front".into(), "device:tablet".into())])
            .expect("save");
        let emulator = ios.f.running();
        // emu reads the back camera's feed; the front one was relinked from emu's own console.
        *emulator.cameras.lock().expect("cameras") =
            vec![("back".into(), format!("feed:{}", ios.android_socket("back"))), ("front".into(), "qr:x".into())];
        // Not a server: nothing to serve from here.
        let mut s = ios.session(ios.env(false, false, true));
        run(&mut s, "camera_sources", json!({})).expect("sources");
        assert!(ios.take_log().is_empty());
        let mut s = ios.session(ios.env(true, false, true));
        let rows = run(&mut s, "camera_links", json!({"device": "phone"})).expect("links");
        assert_eq!(ios.take_log(), [format!("serve device:tablet on {}", ios.android_socket("back"))]);
        assert_eq!(rows[0]["state"], "linked", "{rows}");
        run(&mut s, "camera_sources", json!({})).expect("sources");
        assert!(ios.take_log().is_empty(), "once per server");
    }

    /// `feed:` is simee's own plumbing (what a boot hands emu for a `device:` link): linking it by
    /// hand is refused, so nothing saves a link the next boot would drop.
    #[test]
    fn a_feed_source_is_refused_when_linked_by_hand() {
        let f = Fixture::new("feed-refused");
        let mut s = f.session();
        let err =
            run(&mut s, "camera_link", json!({"device": "phone", "facing": "back", "source": "feed:/tmp/x.sock"})).expect_err("feed:");
        assert!(err.contains("feed:") && err.contains("device:"), "{err}");
        assert_eq!(f.saved(), "", "nothing saved");
    }
}
