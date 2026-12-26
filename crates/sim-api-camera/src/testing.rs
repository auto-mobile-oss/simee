//! Fakes for the camera methods' tests: a host with cameras, an Android device, a simulator with its
//! launchd and feeds, and a [`TestCtx`] to call the methods through, as `simee-api`'s table does.
//! `simee-api`'s own tests of the methods that run under the real table (`boot`) build on them
//! (the `testing` feature).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sim_android::testing::{FakeEmulator, fake_emulator};
use sim_api_core::Methods;
use sim_camera::{Authorization, CameraKind, HostCamera};
use sim_core::platform::Platform;

use super::{Ctx, Env, Feeds, Host, IosHost, IosTarget, LiveFeed, Peer, Process, Session};

/// The process the fakes run in: no server, no sockets of its own, no simulator surfaces. A call
/// to another server is a request line and an answer line, with no handshake.
pub struct TestProcess;

/// The one [`TestProcess`].
pub static PROCESS: TestProcess = TestProcess;

impl Process for TestProcess {
    fn serving(&self) -> bool {
        false
    }

    fn is_desktop(&self) -> bool {
        false
    }

    fn serves_on(&self, _socket: &Path) -> bool {
        false
    }

    fn default_socket(&self) -> PathBuf {
        std::env::temp_dir().join("simee-camera-tests-default.sock")
    }

    fn desktop_socket(&self) -> PathBuf {
        std::env::temp_dir().join("simee-camera-tests-desktop.sock")
    }

    fn connect(&self, socket: &Path, _peer: bool) -> Option<Box<dyn Peer>> {
        let stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
        Some(Box::new(Line(stream)))
    }

    fn surfaces(&self, _udid: &str, _data_dir: &Path) -> Option<Arc<dyn sim_camera::feed::SurfaceLink>> {
        None
    }
}

/// A server's connection: JSON lines, `{id, method, params}` out and `{id, ok, result | error}` back.
struct Line(std::os::unix::net::UnixStream);

impl Peer for Line {
    fn call(self: Box<Self>, method: &str, params: &Value, timeout: std::time::Duration) -> Result<Value, String> {
        use std::io::{BufRead, Write};
        let mut stream = self.0;
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        writeln!(stream, "{}", json!({"id": 1, "method": method, "params": params})).map_err(|e| e.to_string())?;
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line).map_err(|e| e.to_string())?;
        let reply: Value = serde_json::from_str(&line).map_err(|e| format!("{e}: {line:?}"))?;
        if reply["ok"] == json!(true) { Ok(reply["result"].clone()) } else { Err(reply["error"].as_str().unwrap_or("failed").to_owned()) }
    }
}

/// A session of the camera methods outside the table: the camera state, an Android backend, and
/// the same `resolve` rules for the names tests use (an AVD's name, a simulator's UDID).
pub struct TestCtx {
    pub camera: Session,
    pub android: sim_android::Android,
}

impl TestCtx {
    pub fn new(camera: Session, android: sim_android::Android) -> TestCtx {
        TestCtx { camera, android }
    }
}

impl Methods for TestCtx {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        if super::is_method(method) { super::call(self, method, params) } else { Err(format!("unknown method `{method}`")) }
    }

    fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String> {
        let query = sim_api_core::params::str_param(params, "device").unwrap_or("booted");
        if self.android.has_avd(query) {
            Ok((Platform::Android, query.to_owned()))
        } else if sim_core::device::is_udid(query) {
            Ok((Platform::Ios, query.to_owned()))
        } else {
            Err(format!("no device matches `{query}`"))
        }
    }
}

impl Ctx for TestCtx {
    fn process(&self) -> &'static dyn Process {
        &PROCESS
    }

    fn android(&mut self) -> &sim_android::Android {
        &self.android
    }

    fn call_device_set(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn environment_device_set(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn camera(&mut self) -> &mut Session {
        &mut self.camera
    }

    fn camera_and_ios(&mut self) -> (&mut Session, Box<dyn IosHost + '_>) {
        (&mut self.camera, Box::new(NoSims))
    }
}

/// Calls `method` as the table would.
pub fn run(s: &mut TestCtx, method: &str, p: Value) -> Result<Value, String> {
    s.call(method, &p)
}

/// A host whose cameras, permission and source devices (by the name a `device:` id gives) the
/// test sets.
#[derive(Clone)]
pub struct FakeHost {
    pub cameras: Arc<Mutex<Vec<HostCamera>>>,
    pub permission: Arc<Mutex<Authorization>>,
    pub devices: Arc<Mutex<Vec<(String, super::SourceDevice)>>>,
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
    pub fn device(&self, query: &str, names: &[&str], screen: Option<(u32, u32)>) {
        let d = super::SourceDevice { names: names.iter().map(|n| (*n).to_owned()).collect(), screen };
        self.devices.lock().expect("devices").push((query.to_owned(), d));
    }
}

pub fn camera(id: &str, name: &str, is_virtual: bool) -> HostCamera {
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

pub fn host() -> FakeHost {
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

pub struct Fixture {
    pub root: sim_core::scratch::Scratch,
    pub android: sim_android::Android,
    pub host: FakeHost,
}

impl Fixture {
    pub fn new(tag: &str) -> Fixture {
        let root = sim_core::scratch::Scratch::short(&format!("sa-cam-{tag}"));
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
    pub fn session(&self) -> TestCtx {
        TestCtx::new(self.camera_session(&PROCESS), self.android.clone())
    }

    /// The camera state of [`Fixture::session`], for a session of `simee-api`'s own, running in `process`.
    pub fn camera_session(&self, process: &'static dyn Process) -> Session {
        let env = Env::fake(
            Feeds::host(process),
            || Err("no iOS camera shim in these tests".into()),
            process.serving(),
            |_: &str, _: &Value| None,
        );
        Session { host: Some(Box::new(self.host.clone())), ios: Some(Box::new(NoSims)), env: Some(env) }
    }

    pub fn running(&self) -> FakeEmulator {
        fake_emulator(&self.android, "phone")
    }

    pub fn saved(&self) -> String {
        std::fs::read_to_string(self.root.join("avd/phone.avd/simee/cameras.ini")).unwrap_or_default()
    }
}

pub const UDID: &str = "0053A2F9-1FD0-4409-BCF1-6D32F934C172";
pub const SHAPER: &str = "/opt/netshape/libsimee-netshape.dylib";

/// One simulator: its state, and the environment its launchd holds; every launchctl call.
/// A host with no simulators.
pub struct NoSims;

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
pub struct FakeIos {
    pub target: Arc<Mutex<IosTarget>>,
    pub env: Arc<Mutex<HashMap<String, String>>>,
    pub calls: Arc<Mutex<Vec<String>>>,
    /// Every launchctl dies in dyld (an inserted library that can't load), whatever it is asked.
    pub broken: Arc<std::sync::atomic::AtomicBool>,
    /// `unsetenv` and `setenv` do nothing.
    pub sticky: Arc<std::sync::atomic::AtomicBool>,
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
pub struct FakeFeed {
    pub path: PathBuf,
    pub source: Mutex<String>,
    pub log: Arc<Mutex<Vec<String>>>,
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

pub type Forwarded = Arc<Mutex<Vec<(String, Value)>>>;

pub struct Ios {
    pub f: Fixture,
    pub sim: FakeIos,
    pub feeds: Arc<Feeds>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub shim: PathBuf,
    pub forwarded: Forwarded,
}

impl Ios {
    pub fn new(tag: &str, booted: bool) -> Ios {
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
        let feeds = Arc::new(Feeds::new(move |_: &str, path: &Path, _: Option<&Path>, source: sim_camera::SourceSpec| {
            std::fs::write(path, b"").map_err(|e| e.to_string())?;
            feed_log.lock().expect("log").push(format!("serve {source} on {}", path.display()));
            Ok(Box::new(FakeFeed { path: path.to_owned(), source: Mutex::new(source.to_string()), log: feed_log.clone() })
                as Box<dyn LiveFeed>)
        }));
        Ios { f, sim, feeds, log, shim, forwarded: Arc::default() }
    }

    pub fn socket(&self) -> String {
        self.socket_of("back")
    }

    /// Camera `facing`'s feed socket.
    pub fn socket_of(&self, facing: &str) -> String {
        let name = if facing == "front" { "cam-front.sock" } else { "cam.sock" };
        self.sim.target.lock().expect("target").data_dir.join(name).display().to_string()
    }

    /// The environment: serving or not, a server that answers or none, the shim built or not.
    pub fn env(&self, serving: bool, server: bool, shim: bool) -> Env {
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

    pub fn session(&self, env: Env) -> TestCtx {
        TestCtx::new(self.camera_session(env), self.f.android.clone())
    }

    /// The camera state of [`Ios::session`], for a session of `simee-api`'s own.
    pub fn camera_session(&self, env: Env) -> Session {
        Session { host: Some(Box::new(self.f.host.clone())), ios: Some(Box::new(self.sim.clone())), env: Some(env) }
    }

    pub fn saved(&self) -> String {
        let dir = self.sim.target.lock().expect("target").data_dir.clone();
        std::fs::read_to_string(dir.join("simee/cameras.ini")).unwrap_or_default()
    }

    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().expect("log"))
    }

    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.sim.calls.lock().expect("calls"))
    }

    /// The copy of the shim the device inserts: stable, in the device's data directory.
    pub fn staged(&self) -> PathBuf {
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

    pub fn launchd(&self, key: &str) -> Option<String> {
        self.sim.env.lock().expect("env").get(key).cloned()
    }
}

impl Ios {
    /// The feed socket of the Android fixture's `facing` camera.
    pub fn android_socket(&self, facing: &str) -> String {
        self.f.root.join(format!("avd/phone.avd/simee/cam-{facing}.sock")).display().to_string()
    }

    pub fn console_links(emulator: &FakeEmulator) -> Vec<String> {
        emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("camera link")).cloned().collect()
    }
}

/// A socket path in a directory of its own (it goes with the guard), short enough to bind.
pub fn short_socket(name: &str) -> (sim_core::scratch::Scratch, PathBuf) {
    let dir = sim_core::scratch::Scratch::short(&format!("simee-{name}"));
    let socket = dir.join("api.sock");
    (dir, socket)
}
