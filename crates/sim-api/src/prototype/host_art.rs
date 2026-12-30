//! `prototype` with `device: host-art` (#5769): the spec stamped into an app of its own (`prototype_stamp`), which runs
//! as a process of this host's ART (`host_app`) and stays, so that a patch reaches the running app and it keeps its
//! state. The app's agent takes the same requests as on a device ([`super::link`]); what the host checks, keeps and
//! answers is the same code too.
//!
//! A process belongs to one stamped app for its whole life. `show` always starts a new one: what a patch can't change
//! needs that, and the state of the one before goes with it. At most [`MOST`] run at once, and one that no call was
//! about for [`IDLE`] is ended. The app's end of the socket closes when this process ends, however it does, and the app
//! ends by that; one that doesn't is ended by the next `show` ([`left`]).
//!
//! The app is always confined, with no network and no file outside its folder; the socket it is started with is the one
//! way in, and it can't open another.

use std::cell::Cell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use emu_hostart::app;
use sim_android::host::Native;
use sim_core::host_app::{self, StoodIn};

use super::*;
use crate::host_app::Staying;
use crate::host_test::WorkDir;
use crate::left;

/// What `device` names it by.
pub(crate) const DEVICE: &str = "host-art";
/// How many apps run at once: one takes 80 to 170 MB.
const MOST: usize = 2;
/// How long an app stays that no call is about.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// The longest an app stays at all.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an app may take to start, and to answer a request.
const START: Duration = Duration::from_secs(60);
const ANSWER: Duration = Duration::from_secs(10);
/// How long a landed patch waits for the screen to come to rest: the app says so within 1.5 s though it never does.
const SCREEN: Duration = Duration::from_secs(4);
/// How long an app whose connection closed has to end: what the process left says more than the closed connection does.
const LAST_WORDS: Duration = Duration::from_secs(3);

const NO_STOCK: &str = "prototype on host-art has no stock path: no stock tool runs an app on a host's ART";

pub(crate) fn is_named(p: &Value) -> bool {
    str_param(p, "device") == Some(DEVICE)
}

/// What a running app and the calls about it share.
struct Use {
    stop: AtomicBool,
    /// How many calls are about it now.
    calls: AtomicUsize,
    last: Mutex<Instant>,
}

impl Use {
    fn idle(&self) -> Duration {
        if self.calls.load(Ordering::SeqCst) > 0 { Duration::ZERO } else { lock(&self.last).elapsed() }
    }
}

/// A call about an app: it isn't idle meanwhile.
struct Busy(Arc<Use>);

impl Busy {
    fn new(of: &Arc<Use>) -> Busy {
        of.calls.fetch_add(1, Ordering::SeqCst);
        Busy(of.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *lock(&self.0.last) = Instant::now();
        self.0.calls.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Running {
    used: Arc<Use>,
    /// Ends with why the app did, unless it was asked to.
    thread: JoinHandle<Option<String>>,
}

impl Running {
    /// Ends the app, and returns when its process is gone.
    fn end(self) {
        self.used.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.join();
    }

    /// Why an app that no longer answers ended; one that still runs is ended.
    fn lost(self) -> String {
        let end = Instant::now() + LAST_WORDS;
        while !self.thread.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !self.thread.is_finished() {
            self.end();
            return "its connection was lost, so it was ended".into();
        }
        self.why()
    }

    /// Why a finished app ended.
    fn why(self) -> String {
        self.thread.join().unwrap_or_else(|_| Some("its thread failed".into())).unwrap_or_else(|| "it was ended".into())
    }
}

/// The running apps by their prototype's id, and why the last one of an id ended by itself.
#[derive(Default)]
struct Apps {
    running: HashMap<String, Running>,
    ended: HashMap<String, String>,
}

impl Apps {
    /// Takes the ones out that have ended.
    fn reap(&mut self) {
        let gone: Vec<String> = self.running.iter().filter(|(_, r)| r.thread.is_finished()).map(|(id, _)| id.clone()).collect();
        for id in gone {
            if let Some(app) = self.running.remove(&id) {
                self.ended.insert(id, app.why());
            }
        }
    }

    /// Takes out `id`'s app, and the ones unused the longest until there is room for one more.
    fn make_room(&mut self, id: &str) -> (Option<Running>, Vec<(String, Running)>) {
        self.reap();
        let same = self.running.remove(id);
        let mut others = Vec::new();
        while self.running.len() >= MOST {
            let Some(oldest) = self.running.iter().max_by_key(|(_, r)| r.used.idle()).map(|(id, _)| id.clone()) else { break };
            self.ended.insert(oldest.clone(), format!("it made room for \"{id}\": at most {MOST} run at once"));
            others.extend(self.running.remove(&oldest).map(|r| (oldest, r)));
        }
        (same, others)
    }
}

static APPS: LazyLock<Mutex<Apps>> = LazyLock::new(Mutex::default);

/// The records of one prototype's app: each is a device of its own to the code all devices share.
fn key(id: &str) -> String {
    format!("{DEVICE}:{id}")
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    let plan = parse(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(NO_STOCK.into());
    }
    check(&plan)?;
    crate::backend::run(
        "prototype",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Ok(plan), |_: &mut (), plan: Plan| act(&APPS, &How { stamp: &stamp, start: &start }, plan, p)),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, String>(NO_STOCK.into())),
    )
}

/// Refuses what an app of its own has no way to do.
fn check(plan: &Plan) -> Result<(), String> {
    match plan.action {
        Action::Show if !plan.backends.is_empty() => {
            Err("prototype: `mock_backends` isn't for host-art: its app has no network and no way to this process's backends".into())
        }
        Action::Show | Action::Patch | Action::Dismiss | Action::Status | Action::Inspect | Action::AwaitEvent => Ok(()),
        other => Err(format!(
            "prototype: `{}` isn't for host-art, which takes show, patch, dismiss, status, inspect and await_event: use a device that shows \
             prototypes with CtrlProxy",
            action_name(other)
        )),
    }
}

/// The parts that a test puts others in the place of.
struct How<'a> {
    /// Makes the call's app, at the path.
    stamp: &'a dyn Fn(&Value, &Path) -> Result<(), String>,
    start: Start<'a>,
}

/// Starts an app: what it needs is ready when this returns, and it runs on the thread that is given back.
type Start<'a> = &'a dyn Fn(Stamped, Arc<Use>) -> Result<(JoinHandle<Option<String>>, Vec<StoodIn>), String>;

/// An app to start.
struct Stamped {
    apk: PathBuf,
    /// Where it is: the running app may read it at any time.
    folder: WorkDir,
    /// Its end of the socket, and what it is greeted with there.
    socket: File,
    token: String,
}

fn start(app: Stamped, used: Arc<Use>) -> Result<(JoinHandle<Option<String>>, Vec<StoodIn>), String> {
    start_with(&[], app, used)
}

/// Starts an app that does `steps` before it takes a patch.
fn start_with(steps: &[&str], app: Stamped, used: Arc<Use>) -> Result<(JoinHandle<Option<String>>, Vec<StoodIn>), String> {
    if let Some(records) = left::records("prototype-apps") {
        left::end(&records, &Native, &left::kill_group);
    }
    let with = Staying::prepare(&app.apk, steps)?;
    let libraries = with.libraries().to_vec();
    Ok((run(with, app, used)?, libraries))
}

fn run(with: Staying, app: Stamped, used: Arc<Use>) -> Result<JoinHandle<Option<String>>, String> {
    std::thread::Builder::new()
        .name("prototype-app".into())
        .spawn(move || {
            let over = || used.stop.load(Ordering::SeqCst) || used.idle() > IDLE;
            let record = Mutex::new(None);
            let started = |pid| {
                *lock(&record) =
                    left::records("prototype-apps").and_then(|to| left::record(&to, &Native, pid, &[with.folder(), &app.folder.0]));
            };
            let ended = with.run(app::Live { socket: &app.socket, token: &app.token }, LONGEST, &started, &over);
            drop(record);
            drop(app.folder);
            if !used.stop.load(Ordering::SeqCst) && used.idle() > IDLE {
                return Some(format!("no call was about it for {} minutes", IDLE.as_secs() / 60));
            }
            match ended {
                // Its agent gave up, or the app itself ended the process.
                Ok(None) if !used.stop.load(Ordering::SeqCst) => Some("it ended by itself".into()),
                ended => ended.unwrap_or_else(Some),
            }
        })
        .map_err(|e| e.to_string())
}

/// Two connected sockets: this process's and the app's.
#[cfg(unix)]
fn pair() -> std::io::Result<(File, File)> {
    use std::os::fd::OwnedFd;
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    Ok((File::from(OwnedFd::from(ours)), File::from(OwnedFd::from(theirs))))
}

#[cfg(not(unix))]
fn pair() -> std::io::Result<(File, File)> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "simee has no socket pair on this system yet"))
}

fn act(apps: &Mutex<Apps>, how: &How<'_>, plan: Plan, p: &Value) -> Result<Value, String> {
    match plan.action {
        Action::Show => show_app(apps, how, plan, p),
        Action::Patch => patch_app(apps, &plan),
        Action::Dismiss => dismiss_apps(apps, plan.id.as_deref()),
        Action::Status => status_of_apps(apps, plan),
        Action::Inspect => {
            let mut there = Vec::new();
            for id in ids(apps) {
                let mut answer = on_app(apps, &id, &plan)?;
                there.extend(answer["prototypes"].as_array_mut().into_iter().flat_map(std::mem::take));
            }
            Ok(json!({"prototypes": there}))
        }
        _ => on_app(apps, plan.id.as_deref().unwrap_or_default(), &plan),
    }
}

fn ids(apps: &Mutex<Apps>) -> BTreeSet<String> {
    let mut apps = lock(apps);
    apps.reap();
    apps.running.keys().cloned().collect()
}

/// Why `id`'s app ended, when its connection is lost: it has no other, so one that still runs is ended.
fn why_ended(apps: &Mutex<Apps>, id: &str) -> Option<String> {
    let lost = lock(apps).running.remove(id);
    if let Some(lost) = lost {
        let why = lost.lost();
        lock(apps).ended.insert(id.into(), why);
    }
    lock(apps).ended.get(id).cloned()
}

/// A call about `id`'s app, as about a device that shows it. An app that has ended is not started again: its state is gone.
fn on_app(apps: &Mutex<Apps>, id: &str, plan: &Plan) -> Result<Value, String> {
    let used = {
        let mut apps = lock(apps);
        apps.reap();
        apps.running.get(id).map(|r| Busy::new(&r.used))
    };
    let gone = || {
        let why = why_ended(apps, id).map(|e| format!(" ({e})")).unwrap_or_default();
        format!(
            "prototype: no app on host ART shows \"{id}\"{why}. `show` starts one, with the spec's own state. It runs in the server that \
             started it: keep one with `simee serve` or `simee mcp`"
        )
    };
    if used.is_none() {
        return Err(gone());
    }
    let key = key(id);
    let shared = device_state(&key);
    let told = Cell::new(false);
    let mut answer = run_shared(&shared, &key, plan, || {
        told.set(true);
        Err(gone())
    });
    // Lost while the app worked on the call: whether it ran isn't known, but why the app ended is.
    if answer.is_err() && !told.get() && !lock(&shared).clients.contains_key(&key) {
        answer = Err(format!("{}. The call may have run before the app ended", gone()));
    }
    if !lock(apps).running.contains_key(id) {
        let mut state = lock(&shared);
        state.clients.remove(&key);
        state.shown.remove(&key);
    }
    answer
}

/// `prototype_stamp`'s app for the call's spec, at `to`.
fn stamp(p: &Value, to: &Path) -> Result<(), String> {
    let mut asked = json!({"path": to, "overwrite": true});
    for name in ["spec", "assets", "label", "icon"] {
        if let Some(given) = p.get(name) {
            asked[name] = given.clone();
        }
    }
    crate::prototype_stamp::call(&asked).map(|_| ()).map_err(|e| format!("prototype: {e}"))
}

fn show_app(apps: &Mutex<Apps>, how: &How<'_>, plan: Plan, p: &Value) -> Result<Value, String> {
    let spec = plan.spec.ok_or("prototype: `show` needs `spec`")?;
    let id = spec.get("id").and_then(Value::as_str).ok_or("prototype: the spec has no `id`")?.to_owned();
    let key = key(&id);
    let shared = device_state(&key);
    // Held until it is shown: a second call about it waits.
    let mut state = lock(&shared);
    let folder = WorkDir::new(&std::env::temp_dir())?;
    let apk = folder.0.join("app.apk");
    (how.stamp)(p, &apk)?;
    // Only now: a spec that can't be shown leaves what is there.
    let (same, others) = lock(apps).make_room(&id);
    let restarted = same.is_some();
    same.into_iter().for_each(Running::end);
    let made_room: Vec<String> = others
        .into_iter()
        .map(|(id, app)| {
            app.end();
            id
        })
        .collect();
    state.clients.remove(&key);
    state.shown.remove(&key);
    state.events.buffer(&event_key(&key, &id)).start_epoch();

    let failed = |e: std::io::Error| format!("prototype: a socket for the app: {e}");
    let (ours, theirs) = pair().map_err(failed)?;
    let to = ours.try_clone().map_err(failed)?;
    let token = format!("{:016x}{:016x}", now_ms(), std::process::id());
    let used = Arc::new(Use { stop: AtomicBool::new(false), calls: AtomicUsize::new(0), last: Mutex::new(Instant::now()) });
    let busy = Busy::new(&used);
    let (thread, libraries) = (how.start)(Stamped { apk, folder, socket: theirs, token: token.clone() }, used.clone())?;
    let app = Running { used, thread };
    let greeted = link::Agent::over_streams(to, ours, &token, START, ANSWER).and_then(|mut agent| {
        match agent.started(START).map_err(|e| e.to_string())? {
            Some(said) => Ok((agent, said)),
            None => Err(format!("it didn't come to rest within {} s", START.as_secs())),
        }
    });
    let (agent, said) = match greeted {
        Ok(up) => up,
        Err(e) => {
            let end = Instant::now() + LAST_WORDS;
            while !app.thread.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            let why = if app.thread.is_finished() {
                app.thread.join().ok().flatten()
            } else {
                app.end();
                None
            };
            return Err(format!("prototype: the app didn't start on host ART: {}", why.unwrap_or(e)));
        }
    };
    let link = Link::Agent(Box::new(agent));
    let platform = link.shown_on();
    let via = link.via();
    state.clients.insert(key.clone(), link);
    let store = store_key(&key, &id);
    state.revisions.record_show(&store, &spec, Shown { platform: Some(platform), ..Shown::default() }, now_ms());
    state.shown.entry(key.clone()).or_default().insert(id.clone());
    if !state.kept {
        state.kept = true;
        let (shared, key) = (shared.clone(), key.clone());
        std::thread::spawn(move || keep(&shared, &key));
    }
    let revision = state.revisions.revision(&store, None, None).map_err(|e| e.to_string())?.revision;
    {
        let mut apps = lock(apps);
        apps.ended.remove(&id);
        apps.running.insert(id.clone(), app);
    }
    drop(busy);
    let start = host_app::parse(&said.to_string()).started.unwrap_or_default();
    let stood_in: Vec<Value> = libraries.iter().chain(&start.stood_in).map(StoodIn::to_json).collect();
    let mut out = json!({
        "id": id,
        "revision": revision,
        "via": via,
        "restarted": restarted,
        "device": {"package": start.package, "activity": start.activity, "start_ms": start.ms},
        "stood_in": stood_in,
    });
    if !made_room.is_empty() {
        out["ended"] = json!(made_room);
    }
    Ok(out)
}

/// A patch as on any device, and then what the screen shows with it.
fn patch_app(apps: &Mutex<Apps>, plan: &Plan) -> Result<Value, String> {
    let id = plan.id.clone().unwrap_or_default();
    let mut answer = on_app(apps, &id, plan)?;
    let key = key(&id);
    let shared = device_state(&key);
    let mut state = lock(&shared);
    let said = match state.clients.get_mut(&key) {
        Some(Link::Agent(agent)) => span("patch.screen", || agent.screen(SCREEN)).map_err(|e| e.to_string()),
        _ => Err("the connection to the app was lost".into()),
    };
    match said {
        Ok(Some(said)) => {
            answer["screen"] = screen_json(&said);
            if said["stood_in"].as_array().is_some_and(|s| !s.is_empty()) {
                answer["stood_in"] = said["stood_in"].clone();
            }
        }
        Ok(None) => answer["screen"] = Value::Null,
        Err(e) => {
            state.clients.remove(&key);
            state.shown.remove(&key);
            drop(state);
            let why = why_ended(apps, &id).filter(|why| !e.contains(why.as_str())).map(|why| format!(" ({why})")).unwrap_or_default();
            return Err(format!("prototype: the patch landed, and then {e}{why}. `show` starts the app again"));
        }
    }
    Ok(answer)
}

/// What the program around the app said of the screen: its times count from when the request reached the app.
fn screen_json(said: &Value) -> Value {
    let asked = said["asked_ns"].as_u64().unwrap_or_default();
    let since = |name: &str| said[name].as_u64().map(|at| at.saturating_sub(asked) as f64 / 1e6);
    json!({
        "drawn": said["first_ns"].is_u64(),
        "first_frame_ms": since("first_ns"),
        "last_frame_ms": since("last_ns"),
        "settled": said["settled"],
        "texts": said["texts"],
    })
}

fn dismiss_apps(apps: &Mutex<Apps>, id: Option<&str>) -> Result<Value, String> {
    let gone: Vec<(String, Running)> = {
        let mut apps = lock(apps);
        apps.reap();
        let which: Vec<String> = apps.running.keys().filter(|k| id.is_none_or(|id| id == k.as_str())).cloned().collect();
        which.into_iter().filter_map(|k| apps.running.remove(&k).map(|r| (k, r))).collect()
    };
    let mut dismissed = Vec::new();
    for (id, app) in gone {
        app.end();
        lock(apps).ended.insert(id.clone(), "it was dismissed".into());
        let key = key(&id);
        let shared = device_state(&key);
        let mut state = lock(&shared);
        state.clients.remove(&key);
        state.shown.remove(&key);
        state.events.release(&event_key(&key, &id));
        dismissed.push(id);
    }
    dismissed.sort();
    Ok(json!({"dismissed": dismissed}))
}

fn status_of_apps(apps: &Mutex<Apps>, plan: Plan) -> Result<Value, String> {
    let running = ids(apps);
    let asked = plan.id.clone().map_or_else(|| running.iter().cloned().collect(), |id| vec![id]);
    let mut all = Vec::new();
    for id in asked {
        let key = key(&id);
        let mut one = status(&mut lock(&device_state(&key)), &key, Some(&id))?;
        all.extend(one["prototypes"].as_array_mut().into_iter().flat_map(std::mem::take));
    }
    Ok(json!({"device": DEVICE, "connected": !running.is_empty(), "prototypes": all}))
}

#[cfg(all(test, unix))]
#[path = "host_art_tests.rs"]
mod tests;
