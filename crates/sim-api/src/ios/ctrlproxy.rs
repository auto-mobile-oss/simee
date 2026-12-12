//! `ctrlproxy` on iOS (#2458): CtrlProxy's XCTest runner (`ondevice/ios/control-proxy`, built by
//! `scripts/ondevice-build.sh ios`) installed, started, read and stopped on a simulator. The pure
//! half (the `.xctestrun`, the runner's environment, `/health`, the record) is
//! `sim_core::ctrlproxy::ios`.
//!
//! Two paths (#2428), which differ in how the apps reach the device and leave it:
//!
//! - native: CoreSimulator's install, installed-app list and terminate.
//! - stock: `simctl install`, `simctl get_app_container` and `simctl terminate`.
//!
//! Both start the runner the one way an XCUITest runs, `xcodebuild test-without-building` (its own
//! process group, output to `<state>/ctrlproxy/<udid>.log`), with the runner's port and device in
//! a per-device copy of the `.xctestrun`, and wait for `/health` on the host's `127.0.0.1:<port>`
//! to name this device. A start keeps a record (`<state>/ctrlproxy/<udid>.json`) that `status` and
//! `stop` read; starts and stops of one device hold `<udid>.lock`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::ctrlproxy::ios::{self as runner, Action, Health, Record};
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::Device;

use super::{Session, simctl_for, simctl_found};
use crate::params::{err, str_param};

/// How long a start waits for `/health` when `timeout_ms` doesn't say: a cold `xcodebuild` and
/// runner launch took about 20 to 60 s on a loaded host.
const START_WAIT: Duration = Duration::from_secs(180);
/// The longest `timeout_ms` a start takes.
const START_MAX: Duration = Duration::from_secs(600);
/// How long a stop gives `xcodebuild` to end after SIGINT before SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long one `simctl` or `xcrun --find` may take.
const TOOL_LIMIT: Duration = Duration::from_secs(60);
/// How long one `/health` probe may take.
const PROBE_LIMIT: Duration = Duration::from_millis(1500);

/// Which path moves the apps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Via {
    Native,
    Stock,
}

/// One call's parameters, read before anything runs.
#[derive(Clone, Debug)]
struct Call {
    action: Action,
    xctestrun: Option<PathBuf>,
    port: Option<u16>,
    timeout: Duration,
    bundle_id: Option<String>,
}

/// What the runner's `.xctestrun` and apps say, for install and start.
#[derive(Clone, Debug)]
struct Build {
    xctestrun: PathBuf,
    runner: runner::Runner,
    host_bundle_id: Option<String>,
}

/// What a path's check hands its act.
struct Ready {
    device: Device,
    call: Call,
    build: Option<Build>,
    xcodebuild: Option<PathBuf>,
}

/// Runs `ctrlproxy` on an iOS device by the path `backend` asks for.
pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "ctrlproxy",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| check(s, p, Via::Native), |_: &mut Session, r: Ready| act(r, Via::Native)),
        (|s: &mut Session| check(s, p, Via::Stock), |_: &mut Session, r: Ready| act(r, Via::Stock)),
    )
}

fn parse(p: &Value) -> Result<Call, String> {
    let action = Action::parse(str_param(p, "action"))?;
    let xctestrun = str_param(p, "xctestrun").map(PathBuf::from);
    if action.needs_xctestrun() && xctestrun.is_none() {
        return Err(format!(
            "`ctrlproxy {{action: {}}}` needs `xctestrun`: the runner's .xctestrun from `scripts/ondevice-build.sh ios` \
             (its `ctrlproxy-iphone-xctestrun` line)",
            str_param(p, "action").unwrap_or_default()
        ));
    }
    let port = match p.get("port").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_u64().and_then(|n| u16::try_from(n).ok()).filter(|n| *n > 0).ok_or("port must be 1 to 65535")?),
    };
    let timeout = match p.get("timeout_ms").filter(|v| !v.is_null()) {
        None => START_WAIT,
        Some(v) => {
            let ms = v.as_u64().filter(|ms| *ms > 0).ok_or("timeout_ms must be a positive whole number")?;
            Duration::from_millis(ms).min(START_MAX)
        }
    };
    let bundle_id = str_param(p, "bundle_id").map(str::to_owned);
    if bundle_id.is_some() && action != Action::Start {
        return Err("`bundle_id` (the app the runner drives) is for `action: start`".into());
    }
    Ok(Call { action, xctestrun, port, timeout, bundle_id })
}

/// A path's check: a booted device, the parameters, the build's files read (nothing reaches the
/// device), `simctl` for stock, and for a start the default device set and `xcodebuild`.
fn check(s: &mut Session, p: &Value, via: Via) -> Result<Ready, String> {
    let device = s.device(p)?;
    let call = parse(p)?;
    if via == Via::Stock {
        simctl_found()?;
    }
    if device.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", device.info().name));
    }
    let build = call.xctestrun.as_deref().map(read_build).transpose()?;
    let xcodebuild = if call.action == Action::Start {
        in_default_set(&device)?;
        Some(find_xcodebuild()?)
    } else {
        None
    };
    Ok(Ready { device, call, build, xcodebuild })
}

fn read_build(xctestrun: &Path) -> Result<Build, String> {
    let xctestrun = std::path::absolute(xctestrun).map_err(|e| format!("{}: {e}", xctestrun.display()))?;
    let xml = std::fs::read_to_string(&xctestrun).map_err(|e| format!("{}: {e}", xctestrun.display()))?;
    let dir = xctestrun.parent().ok_or("the .xctestrun has no directory")?;
    let runner = runner::runner(&xml, dir)?;
    for app in std::iter::once(&runner.runner_app).chain(&runner.host_app) {
        if !app.join("Info.plist").is_file() {
            return Err(format!("{} isn't built (run scripts/ondevice-build.sh ios)", app.display()));
        }
    }
    let host_bundle_id = runner.host_app.as_deref().map(bundle_id).transpose()?;
    Ok(Build { xctestrun, runner, host_bundle_id })
}

/// An app's `CFBundleIdentifier`.
fn bundle_id(app: &Path) -> Result<String, String> {
    let plist = std::fs::read(app.join("Info.plist")).map_err(|e| format!("{}/Info.plist: {e}", app.display()))?;
    let info = crate::app_info::info_plist(&plist).map_err(|e| format!("{}/Info.plist: {e}", app.display()))?;
    info["CFBundleIdentifier"].as_str().map(str::to_owned).ok_or_else(|| format!("{}/Info.plist has no CFBundleIdentifier", app.display()))
}

/// `xcodebuild -destination id=` finds only the default device set's simulators.
fn in_default_set(d: &Device) -> Result<(), String> {
    let data = d.data_path();
    let set = Path::new(&data).parent().and_then(Path::parent).map(Path::to_path_buf);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let default = home.map(|h| h.join("Library/Developer/CoreSimulator/Devices"));
    match (set, default) {
        (Some(set), Some(default)) if same_dir(&set, &default) => Ok(()),
        (Some(set), _) => Err(format!(
            "{} is in the device set {}: `xcodebuild` runs tests only on the default set's simulators",
            d.info().name,
            set.display()
        )),
        _ => Ok(()),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// The selected Xcode's `xcodebuild`, run directly so the pid simee keeps is its own.
fn find_xcodebuild() -> Result<PathBuf, String> {
    let mut find = sim_apple_tooling::xcode_host::xcrun();
    find.args(["--find", "xcodebuild"]);
    let out = crate::memtools::run_command(find, "xcrun", TOOL_LIMIT)?;
    let path = out.stdout.trim();
    if out.code != Some(0) || path.is_empty() {
        return Err(format!("no xcodebuild: select a full Xcode (DEVELOPER_DIR or `xcode-select -s`); xcrun said: {}", out.stderr.trim()));
    }
    Ok(PathBuf::from(path))
}

fn act(r: Ready, via: Via) -> Result<Value, String> {
    match r.call.action {
        Action::Install => {
            let build = r.build.as_ref().ok_or("no .xctestrun")?;
            let installed = install(&r.device, via, build, false)?;
            Ok(json!({"installed": installed, "runner_bundle_id": build.runner.runner_bundle_id, "host_bundle_id": build.host_bundle_id}))
        }
        Action::Start => start(&r, via),
        Action::Status => status(&r, via),
        Action::Stop => stop(&r, via),
    }
}

/// Installs the runner and its host app (all of them, or with `only_missing` the ones the device
/// lacks); answers the bundle ids installed.
fn install(d: &Device, via: Via, build: &Build, only_missing: bool) -> Result<Vec<String>, String> {
    let mut apps = vec![(build.runner.runner_app.clone(), build.runner.runner_bundle_id.clone())];
    if let (Some(app), Some(id)) = (&build.runner.host_app, &build.host_bundle_id) {
        apps.insert(0, (app.clone(), id.clone()));
    }
    let mut done = Vec::new();
    for (app, id) in apps {
        if only_missing && is_installed(d, via, &id)? {
            continue;
        }
        match via {
            Via::Native => d.install(&app.to_string_lossy()).map_err(err)?,
            Via::Stock => {
                let mut c = simctl_for(d);
                c.arg("install").arg(&d.info().udid).arg(&app);
                tool(c, "simctl install")?;
            }
        }
        done.push(id);
    }
    Ok(done)
}

fn is_installed(d: &Device, via: Via, id: &str) -> Result<bool, String> {
    match via {
        Via::Native => Ok(d.installed_apps().map_err(err)?.iter().any(|a| a == id)),
        Via::Stock => {
            let mut c = simctl_for(d);
            c.args(["get_app_container", &d.info().udid, id]);
            Ok(crate::memtools::run_command(c, "simctl get_app_container", TOOL_LIMIT)?.code == Some(0))
        }
    }
}

fn terminate(d: &Device, via: Via, id: &str) {
    // An app that isn't running is nothing to stop.
    match via {
        Via::Native => {
            let _ = d.terminate(id);
        }
        Via::Stock => {
            let mut c = simctl_for(d);
            c.args(["terminate", &d.info().udid, id]);
            let _ = crate::memtools::run_command(c, "simctl terminate", TOOL_LIMIT);
        }
    }
}

/// Runs a host tool within [`TOOL_LIMIT`]; its error names the tool and what it said.
fn tool(c: Command, name: &str) -> Result<String, String> {
    let out = crate::memtools::run_command(c, name, TOOL_LIMIT)?;
    if out.code != Some(0) {
        return Err(format!("{name}: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// How long a call waits for another call on the same device to let go of it. Starts and stops
/// hold a device only for their own steps (an install, a spawn, a stop's grace), never for a start's
/// wait for `/health`.
const DEVICE_WAIT: Duration = Duration::from_secs(60);
/// How long a start waits for the host-wide port reservation (held only for a pick and a spawn).
const PORTS_WAIT: Duration = Duration::from_secs(60);

/// Where the runners' records, locks and logs live: `<state>/ctrlproxy/`.
struct Files {
    dir: PathBuf,
    udid: String,
}

impl Files {
    fn new(udid: &str) -> Result<Files, String> {
        let state = sim_core::state_dir::state_dir().ok_or("no state directory: set SIMEE_STATE_DIR or HOME")?;
        let dir = state.join("ctrlproxy");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Files { dir, udid: udid.to_owned() })
    }

    fn path(&self, ext: &str) -> PathBuf {
        self.dir.join(format!("{}.{ext}", self.udid))
    }

    /// This device's lock, held until the file is dropped; waits up to [`DEVICE_WAIT`].
    fn lock(&self) -> Result<File, String> {
        lock_file(&self.path("lock"), DEVICE_WAIT, "another ctrlproxy call on this device")
    }

    /// The host-wide port reservation (`ports.lock`), held from a start's pick of a port until its
    /// record names it; waits up to [`PORTS_WAIT`].
    fn ports_lock(&self) -> Result<File, String> {
        lock_file(&self.dir.join("ports.lock"), PORTS_WAIT, "another device's ctrlproxy start")
    }

    fn record(&self) -> Option<Record> {
        Record::parse(&std::fs::read_to_string(self.path("json")).ok()?)
    }

    /// The other devices' records.
    fn others(&self) -> Vec<Record> {
        let own = format!("{}.json", self.udid);
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".json") && n != own))
            .filter_map(|e| Record::parse(&std::fs::read_to_string(e.path()).ok()?))
            .collect()
    }

    fn save(&self, r: &Record) -> Result<(), String> {
        let path = self.path("json");
        let tmp = self.path("json.tmp");
        std::fs::write(&tmp, r.to_json()).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Forgets a runner: its record and its `.xctestrun` copy.
    fn forget(&self, r: &Record) {
        let _ = std::fs::remove_file(&r.xctestrun);
        let _ = std::fs::remove_file(self.path("json"));
    }

    /// Whether the record on file is still `pid`'s (a stop since has removed or replaced it).
    fn still(&self, pid: u32) -> bool {
        self.record().is_some_and(|r| r.pid == pid)
    }
}

/// Takes `path`'s exclusive lock, trying until `wait` has passed; `who` names what holds it.
fn lock_file(path: &Path, wait: Duration, who: &str) -> Result<File, String> {
    let f = OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(format!("{who} held {} for {} s; try again", path.display(), wait.as_secs()));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Whether `rec`'s `xcodebuild` still runs: its pid leads its own group, runs `xcodebuild` with
/// the record's `.xctestrun` copy, and started when the record says
/// ([`runner::is_recorded_process`]). A pid reused since (after a restart or a reboot) is not it.
fn alive(rec: &Record) -> bool {
    let Some(raw) = i32::try_from(rec.pid).ok().and_then(rustix::process::Pid::from_raw) else { return false };
    if rustix::process::test_kill_process(raw).is_err() {
        return false;
    }
    let mut ps = Command::new("/bin/ps");
    ps.args(["-ww", "-o", "pgid=,etime=,args=", "-p", &rec.pid.to_string()]);
    crate::memtools::run_command(ps, "ps", Duration::from_secs(10))
        .is_ok_and(|o| runner::is_recorded_process(o.stdout.lines().next().unwrap_or_default(), rec, now_ms()))
}

/// Asks the runner on `port` for `/health`; `None` when nothing answers like a runner.
fn probe(port: u16) -> Option<Health> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_LIMIT).ok()?;
    stream.set_read_timeout(Some(PROBE_LIMIT)).ok()?;
    stream.set_write_timeout(Some(PROBE_LIMIT)).ok()?;
    stream.write_all(runner::HEALTH_REQUEST.as_bytes()).ok()?;
    let mut buf = Vec::new();
    // The runner closes after its answer; a timeout keeps what came.
    let _ = stream.take(64 * 1024).read_to_end(&mut buf);
    runner::health(&String::from_utf8_lossy(&buf)).ok()
}

/// Whether nothing holds `port` on the host's loopback (nothing listens, and it can be bound).
fn port_free(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err() && TcpListener::bind(addr).is_ok()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)
}

fn ws_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}{}", sim_core::ctrlproxy::PATH)
}

/// The answer for a runner serving on `port`.
fn running(port: u16, pid: Option<u32>, health: &Health, build: &Build, installed: Vec<String>, adopted: bool) -> Value {
    json!({
        "running": true,
        "port": port,
        "ws_url": ws_url(port),
        "pid": pid,
        "device_id": health.device_id,
        "runner_bundle_id": build.runner.runner_bundle_id,
        "host_bundle_id": build.host_bundle_id,
        "installed": installed,
        "adopted": adopted,
    })
}

/// Picks a port and starts on it under the host-wide port reservation, so two devices starting
/// at once never pick one port: the ports other devices' live records name are skipped (`live`
/// says which are), and `start_at` runs and saves this device's record before the reservation is
/// let go. The record is the reservation from then on; the runner's wait for `/health` holds no lock.
fn reserve<T>(
    files: &Files,
    requested: Option<u16>,
    free: impl FnMut(u16) -> bool,
    live: impl Fn(&Record) -> bool,
    start_at: impl FnOnce(u16) -> Result<(Record, T), String>,
) -> Result<(Record, T), String> {
    let _ports = files.ports_lock()?;
    let taken: Vec<u16> = files.others().iter().filter(|r| live(r)).map(|r| r.port).collect();
    let port = runner::pick_port(requested, &taken, free)?;
    let (rec, started) = start_at(port)?;
    Ok((rec, started))
}

/// Writes the runner's `.xctestrun` copy, spawns `xcodebuild` on `port` and saves the start's
/// record (`ready: false`). Every failure removes what it made: the copy, and a spawned group.
fn spawn_runner(
    files: &Files,
    build: &Build,
    xcodebuild: &Path,
    udid: &str,
    port: u16,
    bundle_id: Option<&str>,
) -> Result<(Record, Child), String> {
    // The runner's environment travels in a copy of the .xctestrun beside it (__TESTROOT__).
    let xml = std::fs::read_to_string(&build.xctestrun).map_err(|e| format!("{}: {e}", build.xctestrun.display()))?;
    let env = runner::runner_env(port, runner::SERVE_S, udid, bundle_id);
    let copy = build.xctestrun.with_file_name(runner::env_copy_name(udid));
    std::fs::write(&copy, runner::with_env(&xml, &env)?).map_err(|e| format!("{}: {e}", copy.display()))?;
    let log_path = files.path("log");
    let spawned = File::create(&log_path)
        .and_then(|log| Ok((log.try_clone()?, log)))
        .map_err(|e| format!("{}: {e}", log_path.display()))
        .and_then(|(out, errs)| {
            Command::new(xcodebuild)
                .args(runner::xcodebuild_args(&copy.to_string_lossy(), udid))
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::from(out))
                .stderr(Stdio::from(errs))
                .spawn()
                .map_err(|e| format!("xcodebuild: {e}"))
        });
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(&copy);
            return Err(e);
        }
    };
    let rec = Record {
        pid: child.id(),
        port,
        xctestrun: copy.to_string_lossy().into_owned(),
        log: log_path.to_string_lossy().into_owned(),
        runner_bundle_id: build.runner.runner_bundle_id.clone(),
        host_bundle_id: build.host_bundle_id.clone(),
        started_ms: now_ms(),
        ready: false,
    };
    if let Err(e) = files.save(&rec) {
        stop_group(rec.pid);
        let _ = child.wait();
        let _ = std::fs::remove_file(&copy);
        return Err(e);
    }
    Ok((rec, child))
}

fn start(r: &Ready, via: Via) -> Result<Value, String> {
    let (d, call) = (&r.device, &r.call);
    let build = r.build.as_ref().ok_or("no .xctestrun")?;
    let xcodebuild = r.xcodebuild.as_ref().ok_or("no xcodebuild")?;
    let udid = d.info().udid.clone();
    let files = Files::new(&udid)?;
    let (rec, mut child, installed) = {
        let _device = files.lock()?;
        if let Some(rec) = files.record() {
            let live = alive(&rec);
            if live && !rec.ready {
                return Err(format!(
                    "a start is in progress on this device (xcodebuild pid {}, port {}): wait for it, or stop it",
                    rec.pid, rec.port
                ));
            }
            // A runner simee started and still serving is kept.
            match live.then(|| probe(rec.port).filter(|h| h.serves(&udid))).flatten() {
                Some(h) if call.port.is_none_or(|p| p == rec.port) => {
                    let mut v = running(rec.port, Some(rec.pid), &h, build, Vec::new(), true);
                    v["log"] = json!(rec.log);
                    return Ok(v);
                }
                Some(_) => return Err(format!("the runner already serves on port {}: stop it first to move it", rec.port)),
                None => stop_record(d, via, &files, &rec),
            }
        }
        // One started some other way (AutoMobile's own) and serving this device on the port asked for.
        if let Some(p) = call.port
            && let Some(h) = probe(p)
        {
            if h.serves(&udid) {
                return Ok(running(p, None, &h, build, Vec::new(), true));
            }
            return Err(format!("port {p} is held by another runner ({})", h.device_id.as_deref().unwrap_or("it names no device")));
        }
        let installed = install(d, via, build, true)?;
        let (rec, child) = reserve(&files, call.port, port_free, alive, |port| {
            if call.port.is_some() && !port_free(port) {
                return Err(format!("port {port} is in use on this host: name another with `port`"));
            }
            spawn_runner(&files, build, xcodebuild, &udid, port, call.bundle_id.as_deref())
        })?;
        (rec, child, installed)
    };
    // The device is let go for the wait: a stop meanwhile ends this start (its record goes).
    let pid = rec.pid;
    let exited = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&exited);
    // Reaped here when it ends while this process lives (a server); a CLI's exit leaves it running.
    std::thread::spawn(move || {
        let _ = child.wait();
        flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let deadline = started + call.timeout;
    let stopped = || format!("stopped while starting (xcodebuild pid {pid})");
    loop {
        if !files.still(pid) {
            return Err(stopped());
        }
        if let Some(h) = probe(rec.port).filter(|h| h.serves(&udid)) {
            let _device = files.lock()?;
            if !files.still(pid) {
                return Err(stopped());
            }
            files.save(&Record { ready: true, ..rec.clone() })?;
            let mut v = running(rec.port, Some(pid), &h, build, installed, false);
            v["waited_ms"] = json!(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            v["log"] = json!(rec.log);
            return Ok(v);
        }
        let ended = exited.load(Ordering::SeqCst);
        if ended || Instant::now() >= deadline {
            let _device = files.lock()?;
            if !files.still(pid) {
                return Err(stopped());
            }
            stop_record(d, via, &files, &rec);
            let tail = runner::log_tail(&std::fs::read_to_string(&rec.log).unwrap_or_default(), 12);
            let why = if ended {
                "xcodebuild ended before the runner answered".to_owned()
            } else {
                format!("the runner didn't answer /health on port {} within {} ms; stopped it", rec.port, call.timeout.as_millis())
            };
            return Err(format!("{why} (log: {}):\n{tail}", rec.log));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn status(r: &Ready, via: Via) -> Result<Value, String> {
    let d = &r.device;
    let udid = d.info().udid.clone();
    let files = Files::new(&udid)?;
    let rec = files.record();
    let runner_id =
        rec.as_ref().map(|r| r.runner_bundle_id.clone()).or_else(|| r.build.as_ref().map(|b| b.runner.runner_bundle_id.clone()));
    let installed = match &runner_id {
        Some(id) => Some(is_installed(d, via, id)?),
        None => None,
    };
    let live = rec.as_ref().filter(|r| alive(r));
    let port = rec.as_ref().map(|r| r.port).or(r.call.port).unwrap_or(runner::FIRST_PORT);
    let health = probe(port).filter(|h| h.serves(&udid));
    Ok(json!({
        "installed": installed,
        "running": health.is_some(),
        "starting": live.is_some_and(|r| !r.ready) && health.is_none(),
        "port": health.as_ref().map(|_| port),
        "ws_url": health.as_ref().map(|_| ws_url(port)),
        "pid": live.map(|r| r.pid),
        "device_id": health.as_ref().and_then(|h| h.device_id.clone()),
        "runner_bundle_id": runner_id,
        "log": rec.as_ref().map(|r| r.log.clone()),
    }))
}

/// Stops the device's runner, a start still waiting for `/health` included (that start then
/// answers that it was stopped).
fn stop(r: &Ready, via: Via) -> Result<Value, String> {
    let d = &r.device;
    let udid = d.info().udid.clone();
    let files = Files::new(&udid)?;
    let _device = files.lock()?;
    if let Some(rec) = files.record() {
        let was = alive(&rec);
        stop_record(d, via, &files, &rec);
        return Ok(json!({"stopped": was, "pid": rec.pid, "port": rec.port, "was_starting": was && !rec.ready}));
    }
    // No record: a runner some other tool started on this device, on the port asked for or the default.
    let port = r.call.port.unwrap_or(runner::FIRST_PORT);
    if let Some(h) = probe(port).filter(|h| h.serves(&udid)) {
        let id =
            r.build.as_ref().map(|b| b.runner.runner_bundle_id.clone()).ok_or_else(|| {
                format!("a runner simee didn't start serves this device on port {port}: give `xctestrun` to name its app")
            })?;
        terminate(d, via, &id);
        return Ok(json!({"stopped": true, "pid": null, "port": port, "device_id": h.device_id}));
    }
    Ok(json!({"stopped": false, "pid": null, "port": null}))
}

/// Stops a recorded runner: `xcodebuild`'s group (SIGINT, then SIGKILL after [`STOP_GRACE`]) when
/// it is still the record's own process, the runner app and its host app; forgets the record.
fn stop_record(d: &Device, via: Via, files: &Files, rec: &Record) {
    if alive(rec) {
        stop_group(rec.pid);
    }
    terminate(d, via, &rec.runner_bundle_id);
    if let Some(host) = &rec.host_bundle_id {
        terminate(d, via, host);
    }
    files.forget(rec);
}

/// SIGINT to `pid`'s process group, SIGKILL if it is still there after [`STOP_GRACE`].
fn stop_group(pid: u32) {
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
    let Some(raw) = i32::try_from(pid).ok().and_then(Pid::from_raw) else { return };
    let _ = kill_process_group(raw, Signal::INT);
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline {
        if test_kill_process(raw).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = kill_process_group(raw, Signal::KILL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_are_checked_before_anything_runs() {
        let c = parse(&json!({"device": "d"})).expect("status");
        assert_eq!((c.action, c.port, c.timeout), (Action::Status, None, START_WAIT));
        let e = parse(&json!({"action": "start"})).expect_err("no xctestrun");
        assert!(e.contains("needs `xctestrun`"), "{e}");
        let e = parse(&json!({"action": "install"})).expect_err("no xctestrun");
        assert!(e.contains("scripts/ondevice-build.sh ios"), "{e}");
        let c = parse(&json!({"action": "start", "xctestrun": "/x.xctestrun", "port": 9000, "timeout_ms": 999_999_999})).expect("start");
        assert_eq!((c.port, c.timeout), (Some(9000), START_MAX), "the wait is capped");
        for bad in [json!({"port": 0}), json!({"port": 70000}), json!({"port": "x"}), json!({"timeout_ms": 0}), json!({"action": "go"})] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        assert!(parse(&json!({"action": "stop", "bundle_id": "a"})).expect_err("start only").contains("action: start"));
        assert!(parse(&json!({"action": "stop", "port": null})).is_ok(), "a null is left out");
    }

    #[test]
    fn ctrlproxy_has_both_paths_on_android_and_ios() {
        assert_eq!(crate::methods::platforms("ctrlproxy"), &[Platform::Android, Platform::Ios]);
        assert_eq!(
            crate::backend::help("ctrlproxy"),
            Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
        );
    }

    /// The paths agree on what they read: only the pid, the time waited and the log differ.
    #[test]
    fn parity_leaves_out_only_what_each_run_makes_anew() {
        let ignored = crate::backend::parity_ignored("ctrlproxy");
        for f in ["pid", "waited_ms", "log", "probe_port"] {
            assert!(ignored.contains(&f), "{f}");
        }
        for f in ["running", "port", "installed", "device_id", "runner_bundle_id", "adopted"] {
            assert!(!ignored.contains(&f), "{f} must agree");
        }
    }

    #[test]
    fn a_runner_is_found_by_its_health_on_the_loopback() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        assert!(!port_free(port), "a listening port is held");
        let server = std::thread::spawn(move || {
            // `port_free`'s connection, then the two probes.
            for _ in 0..3 {
                let (mut s, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let body = format!("{{\"deviceId\":\"ABC\",\"port\":{port},\"status\":\"ok\"}}");
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
        });
        let h = probe(port).expect("health");
        assert!(h.serves("abc") && !h.serves("XYZ"), "{h:?}");
        assert_eq!(h.port, Some(port));
        assert!(probe(port).is_some());
        server.join().expect("server");
        assert!(probe(port).is_none(), "nothing listens any more");
    }

    fn record(pid: u32, port: u16) -> Record {
        Record {
            pid,
            port,
            xctestrun: "/b/simee-ctrlproxy-U.xctestrun".into(),
            log: "/s/U.log".into(),
            runner_bundle_id: "r".into(),
            host_bundle_id: None,
            started_ms: now_ms(),
            ready: false,
        }
    }

    /// A live pid that isn't the record's xcodebuild (this test, pid 1) is no runner, so nothing
    /// signals it.
    #[test]
    fn a_pid_that_isnt_the_records_xcodebuild_is_no_runner() {
        for pid in [std::process::id(), 1, 0, u32::MAX] {
            assert!(!alive(&record(pid, 8765)), "{pid}");
        }
    }

    /// Two devices starting at once (#2458 review): each picks its port while nothing listens yet
    /// (`free` says every port is free, as before either runner binds), and the reservation still
    /// gives them two ports, because the second reads the first's record before it picks.
    #[test]
    fn two_devices_starting_at_once_get_two_ports() {
        let scratch = sim_core::scratch::Scratch::new("simee-ctrlproxy-ports");
        let dir = PathBuf::from(&scratch);
        let start = |udid: &'static str, dir: PathBuf| {
            std::thread::spawn(move || {
                let files = Files { dir, udid: udid.to_owned() };
                let (rec, ()) = reserve(
                    &files,
                    None,
                    |_| true,
                    |_| true,
                    |port| {
                        // A spawn takes a while; the other start runs meanwhile.
                        std::thread::sleep(Duration::from_millis(200));
                        let rec = Record { port, ..record(1, port) };
                        files.save(&rec)?;
                        Ok((rec, ()))
                    },
                )
                .expect("reserved");
                rec.port
            })
        };
        let (a, b) = (start("A", dir.clone()), start("B", dir.clone()));
        let mut ports = [a.join().expect("a"), b.join().expect("b")];
        ports.sort_unstable();
        assert_eq!(ports, [runner::FIRST_PORT, runner::FIRST_PORT + 1]);
        // A dead runner's record holds no port: the next start takes the first one again.
        let files = Files { dir: dir.clone(), udid: "C".into() };
        let (rec, ()) = reserve(&files, None, |_| true, |_| false, |port| Ok((record(1, port), ()))).expect("reserved");
        assert_eq!(rec.port, runner::FIRST_PORT);
        // A port asked for that a live runner of another device has is refused.
        let e = reserve(&files, Some(runner::FIRST_PORT + 1), |_| true, |_| true, |port| Ok((record(1, port), ()))).expect_err("taken");
        assert!(e.contains("another device"), "{e}");
    }

    /// A start no longer holds the device for its wait: a stop takes the lock at once, and the
    /// start sees its record gone.
    #[test]
    fn a_device_lock_is_bounded_and_a_stop_ends_a_waiting_start() {
        let scratch = sim_core::scratch::Scratch::new("simee-ctrlproxy-lock");
        let files = Files { dir: PathBuf::from(&scratch), udid: "U".into() };
        let held = files.lock().expect("lock");
        let e = lock_file(&files.path("lock"), Duration::from_millis(300), "a start").expect_err("held");
        assert!(e.contains("a start held"), "{e}");
        drop(held);
        let rec = record(4242, 8765);
        files.save(&rec).expect("saved");
        assert!(files.still(4242));
        files.forget(&rec);
        assert!(!files.still(4242), "the waiting start sees it was stopped");
    }

    #[test]
    fn the_records_files_are_per_device() {
        let f = Files { dir: PathBuf::from("/s/ctrlproxy"), udid: "U".into() };
        assert_eq!(f.path("json"), PathBuf::from("/s/ctrlproxy/U.json"));
        assert_eq!(f.path("lock"), PathBuf::from("/s/ctrlproxy/U.lock"));
        assert_eq!(ws_url(8765), "ws://127.0.0.1:8765/ws");
    }
}
