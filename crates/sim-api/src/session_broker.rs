//! `session_open`, `session_close` and `sessions` (#3434): the broker's sessions over its pure
//! parts (`sim_core::broker`: the requirement model, receipts, crash recovery) and the method
//! table (`devices`, `farm_status`, `boot`, `reset`, `device_lease` through [`Methods`]), so tests
//! run a fake table and no device.
//!
//! - `session_open` reads `requirements` ([`Requirement`], or AutoMobile's schemaVersion 1 form), lists `devices`, and takes the lease
//!   of the first matching device nobody holds: a booted one is a `reuse`; a shut-down one is
//!   booted (a `create`) when the host's verdict from `farm_status` admits it. A second open of
//!   one requirement skips the device the first holds. With every match held, or the host on hold
//!   or backoff, it is refused with a retryable code (`device_cap`, `host_hold`, `host_backoff`).
//!   When nothing matches at all, one is created (`sim_core::broker::requirement::provision`),
//!   tagged `created_by: broker`, its `reset` baseline recorded before anything is put on it.
//! - The session exists once its device is ready (`prepare`): booted, answering, the requirement's
//!   `apps` on it, all inside one deadline (`timeout_s`). An open that passes it is refused
//!   (`not_ready`) and gives the device back as it found it.
//! - `session_close` resets the device (`reset` `apply`) under the session's own lease, removes the
//!   apps the open installed, then releases the lease. A reset that fails, or that says `clean:
//!   false`, still releases; the receipt says `pending` and the close `clean: false`.
//! - A session is a line of `<state dir>/broker/sessions.jsonl`, rewritten atomically under a
//!   file lock, with its [`SessionReceipt`] (closed sessions stay as receipts until retention
//!   prunes them). Every call first runs [`recover`]: the store's open sessions and the devices
//!   `devices` lists go through `sim_core::broker::recovery::decide`. A live device is reattached
//!   (its lease taken again if the table lost it); a missing one fails its session; a lapsed
//!   lease closes it.
//!
//! - With `provider: "<name>"`, `session_open` leases a hosted device through a provider named in
//!   `<state dir>/broker/providers.json` (#4122, `sim_core::broker::provider`) instead of matching
//!   a local one: reserve, `adb connect`, then the lease on the adb address. The reservation is in
//!   the session's record, so a restart can still check its health and release it. A device the
//!   provider reports lost fails the session; `session_close` and a lapsed lease release it. No
//!   `provider` and no file: nothing here runs.
//!
//! Not yet: `state` of a requirement is recorded and not restored; `admission: wait` queues
//! nothing (a refusal says when to retry); there is no catalog or defaults source, so a
//! requirement matches the device rows as `devices` lists them (hardware by device type or name,
//! `os` against the release of the row's runtime).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::artifacts;
use sim_core::broker::pool::{Platform as PoolPlatform, Verdict};
use sim_core::broker::provider::{Health, Providers, Reservation};
use sim_core::broker::receipt::{
    Acquisition, AcquisitionOutcome, Admission, DEFAULT_RETENTION_DAYS, Release, RevertCounts, SessionReceipt,
};
use sim_core::broker::recovery::{self, Action, DeviceRow, LeaseRow, LeaseState, Liveness, ReleaseOutcome};
use sim_core::broker::requirement::{self, Archetype, Hardware, Requirement, from_automobile_v1};
use sim_core::device::{DeviceInfo, DeviceState, RuntimeInfo};
use sim_core::form_factor::FormFactor;
use sim_core::platform::{AndroidOs, Platform, SubPlatform};

use crate::methods::Session;
use crate::params::str_param;

use prepare::{Deadline, Fail, Ready, Target};

pub(crate) const METHODS: &[&str] = &["session_open", "session_close", "sessions"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

const NO_STATE: &str = "no state directory for the broker: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR";
/// How long a session's lease lasts when `ttl_s` isn't given: the longest `device_lease` allows.
const DEFAULT_TTL_S: u64 = 3600;
/// The longest `ttl_s` and `timeout_s`.
const MAX_S: u64 = 3600;
/// How long an open may take when `timeout_s` isn't given.
const DEFAULT_TIMEOUT_S: u64 = 600;
const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Open,
    Closed,
    /// Ended by recovery: its device was lost.
    Failed,
}

/// One line of the store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    session: String,
    /// The owner its lease carries.
    owner: String,
    device: String,
    platform: Platform,
    requirement: Requirement,
    state: State,
    /// When the lease lapses, milliseconds since the Unix epoch.
    expires_at_ms: u64,
    receipt: SessionReceipt,
    /// Set when a provider hosts the device (#4122); absent in every record written before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<Remote>,
    /// The artifact directory `session_open` named (#4283); absent without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifacts: Option<artifacts::Config>,
    /// `session_open` made the device (#2465).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    created: bool,
    /// The apps `session_open` put on the device that weren't there: the session's end removes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    installed: Vec<String>,
}

/// The provider and reservation behind a hosted device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Remote {
    provider: String,
    reservation: Reservation,
    /// Whether the last health check found the device (false when its provider isn't configured
    /// and nothing could check): the `available` of its `devices` row.
    #[serde(default = "yes")]
    available: bool,
}

fn yes() -> bool {
    true
}

/// The sessions file, under a lock for each change.
struct Store {
    path: PathBuf,
}

impl Store {
    fn new(state: &Path) -> Store {
        Store { path: state.join("broker").join("sessions.jsonl") }
    }

    /// Reads the records, applies `f` and writes them back, all under the file lock.
    fn update<T>(&self, f: impl FnOnce(&mut Vec<Record>) -> T) -> Result<T, String> {
        let dir = self.path.parent().ok_or("no directory for the sessions")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        let lock_path = self.path.with_extension("lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("can't open {}: {e}", lock_path.display()))?;
        lock.lock().map_err(|e| format!("can't lock {}: {e}", lock_path.display()))?;
        let mut records = self.read()?;
        let out = f(&mut records);
        let mut text = String::new();
        for r in &records {
            text.push_str(&serde_json::to_string(r).map_err(|e| e.to_string())?);
            text.push('\n');
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp = self.path.with_extension(format!("jsonl.{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, &self.path))
            .map_err(|e| format!("can't write {}: {e}", self.path.display()))?;
        Ok(out)
    }

    fn read(&self) -> Result<Vec<Record>, String> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("can't read {}: {e}", self.path.display())),
        };
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .enumerate()
            .map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("{} line {}: {e}", self.path.display(), i + 1)))
            .collect()
    }
}

/// A refusal as the error text of a call: the code first, then what to do, and when to retry.
fn refuse(code: Code, message: impl std::fmt::Display) -> String {
    match code.retry_after_ms() {
        Some(ms) => format!("{}: {message} (retryable, retry_after_ms {ms})", code.as_str()),
        None => format!("{}: {message}", code.as_str()),
    }
}

/// A device as `devices` lists it.
struct Listed {
    id: String,
    booted: bool,
    row: Value,
}

fn list_devices(t: &mut dyn Methods, platform: Platform) -> Result<Vec<Listed>, String> {
    let platform = match platform {
        Platform::Android => "android",
        Platform::Ios => "ios",
    };
    let v = t.call("devices", &json!({"platform": platform})).map_err(|e| format!("devices: {e}"))?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let id = d["udid"].as_str()?.to_owned();
            Some(Listed { booted: d["state"] == "Booted", id, row: d.clone() })
        })
        .collect())
}

/// Whether a listed device satisfies the requirement. A field the row doesn't carry never does.
/// The release comes from the row's `os_version`, else from its runtime in `runtimes`.
fn satisfies(req: &Requirement, d: &Listed, runtimes: &[RuntimeInfo]) -> bool {
    let row = &d.row;
    if row["available"] == false {
        return false;
    }
    let text = |k: &str| row[k].as_str();
    if let Some(p) = text("platform")
        && serde_json::to_value(req.platform).ok().as_ref().and_then(Value::as_str).is_some_and(|want| !want.eq_ignore_ascii_case(p))
    {
        return false;
    }
    if let Some(ff) = req.form_factor
        && text("form_factor") != Some(ff.as_str())
    {
        return false;
    }
    if let Some(sub) = req.sub_platform
        && text("sub_platform") != Some(sub.as_str())
    {
        return false;
    }
    match &req.hardware {
        None => {}
        Some(Hardware::Exact(name)) => {
            let hit = |k: &str| text(k).is_some_and(|v| v.eq_ignore_ascii_case(name));
            if !(hit("device_type_id") || hit("name") || hit("udid")) {
                return false;
            }
        }
        Some(Hardware::Archetype(a)) if text("form_factor") != Some(a.0.as_str()) => return false,
        Some(Hardware::Archetype(_)) => {}
    }
    match (&req.os, text("os_version")) {
        (None, _) => true,
        (Some(os), Some(v)) => os.matches(v),
        (Some(os), None) => runtimes
            .iter()
            .find(|r| Some(r.identifier.as_str()) == text("runtime_id"))
            .is_some_and(|r| requirement::runtime_satisfies(os, r)),
    }
}

/// The profile key receipts group by: the requirement as the device must be, without its apps.
fn profile_key(req: &Requirement) -> String {
    let mut r = req.clone();
    r.apps.clear();
    serde_json::to_string(&r).unwrap_or_default()
}

fn owner_of(session: &str) -> String {
    format!("session:{session}")
}

fn new_session_id(now_ms: u64) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!("ses_{now_ms:x}_{:x}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

fn lease(t: &mut dyn Methods, device: &str, action: &str, owner: &str, ttl_s: u64) -> Result<Value, String> {
    t.call("device_lease", &json!({"device": device, "action": action, "owner": owner, "ttl_s": ttl_s, "persist": true}))
}

/// Whether `device`'s lease is held by anyone (an unreadable one counts as held).
fn held(t: &mut dyn Methods, device: &str) -> bool {
    t.call("device_lease", &json!({"device": device, "action": "status"})).map_or(true, |v| v["held"] == true)
}

fn pool_platform(p: Platform) -> PoolPlatform {
    match p {
        Platform::Android => PoolPlatform::Android,
        Platform::Ios => PoolPlatform::Ios,
    }
}

/// `session_open`.
pub(crate) fn open(t: &mut dyn Methods, state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    open_with(t, state, &mut host::Configured::load(state), p, now_ms)
}

fn open_with(t: &mut dyn Methods, state: &Path, providers: &mut dyn Providers, p: &Value, now_ms: u64) -> Result<Value, String> {
    let started = std::time::Instant::now();
    open_clocked(t, state, providers, p, &|| now_ms + started.elapsed().as_millis() as u64)
}

/// [`open_with`] on `clock` (milliseconds since the Unix epoch), so a test says how long a step took.
fn open_clocked(
    t: &mut dyn Methods,
    state: &Path,
    providers: &mut dyn Providers,
    p: &Value,
    clock: &dyn Fn() -> u64,
) -> Result<Value, String> {
    // The directory is checked before anything is leased: a bad one opens nothing.
    let config = match p.get("artifacts") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let c = artifacts::Config::from_json(v).map_err(|e| refuse(Code::InvalidRequirement, e))?;
            std::fs::create_dir_all(&c.dir)
                .map_err(|e| refuse(Code::InvalidRequirement, format!("can't create {}: {e}", c.dir.display())))?;
            Some(c)
        }
    };
    let mut out = open_session(t, state, providers, p, clock)?;
    if let Some(c) = config {
        let session = out["session"].as_str().unwrap_or_default().to_owned();
        Store::new(state).update(|rs| rs.iter_mut().find(|r| r.session == session).map(|r| r.artifacts = Some(c.clone())))?;
        out["artifacts"] = json!({"dir": c.dir, "capture": c.capture});
    }
    Ok(out)
}

fn open_session(
    t: &mut dyn Methods,
    state: &Path,
    providers: &mut dyn Providers,
    p: &Value,
    clock: &dyn Fn() -> u64,
) -> Result<Value, String> {
    let store = &Store::new(state);
    let now_ms = clock();
    recover(t, store, providers, now_ms)?;
    if p.get("mcp").is_some_and(|m| !m.is_null()) {
        return Err(refuse(
            Code::InvalidRequirement,
            "`mcp` asks for a session-scoped MCP endpoint, which only `simee mcp --http` serves: open the session through its tool",
        ));
    }
    let wire = p.get("requirements").ok_or("missing `requirements`: session_open needs {platform, form_factor?, hardware?, os?}")?;
    // AutoMobile's `SessionDeviceRequirement` names its `schemaVersion`; simee's own form doesn't.
    let req = if wire.get("schemaVersion").is_some() { from_automobile_v1(wire) } else { Requirement::from_json(wire) }
        .map_err(|r| refuse(r.code.into(), &r.message))?;
    let seconds = |key: &str, default: u64| match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|t| (1..=MAX_S).contains(t))
            .ok_or_else(|| refuse(Code::InvalidRequirement, format!("{key} must be 1-{MAX_S}"))),
    };
    let ttl_s = seconds("ttl_s", DEFAULT_TTL_S)?;
    let limit_s = seconds("timeout_s", DEFAULT_TIMEOUT_S)?;
    prepare::check_apps(&req)?;
    let deadline = &Deadline { clock, at_ms: now_ms + limit_s * 1000, limit_s };
    // The lease outlasts the open, whose end sets it to `ttl_s`.
    let opening_ttl_s = (limit_s + 60).max(ttl_s).min(MAX_S);
    if let Some(name) = str_param(p, "provider") {
        return open_remote(t, store, providers, name, &req, ttl_s, now_ms, deadline);
    }
    let devices = list_devices(t, req.platform)?;
    let open_devices: Vec<String> = store.read()?.into_iter().filter(|r| r.state == State::Open).map(|r| r.device).collect();
    // The rows name a runtime, not its release: that is read only when the requirement asks for one.
    let runtimes = if req.os.is_some() { prepare::runtimes(t, req.platform)? } else { Vec::new() };
    let mut want = req.clone();
    if !devices.iter().any(|d| satisfies(&want, d, &runtimes))
        && let Some(Hardware::Exact(name)) = &req.hardware
        && let Some(ty) = prepare::device_types(t, req.platform)?
            .into_iter()
            .find(|ty| [&ty.identifier, &ty.name, &ty.model].iter().any(|n| n.eq_ignore_ascii_case(name)))
    {
        // `iPhone 17` or `iPhone18,3`: the rows have the type's identifier. Android's plain `phone`
        // and `tablet` leave no name in the device they make: any of that form factor is one, or
        // each open would create another.
        want.hardware = match ty.form_factor {
            Some(f) if ty.identifier == f.as_str() => Some(Hardware::Archetype(Archetype(f))),
            _ => Some(Hardware::Exact(ty.identifier)),
        };
    }
    let mut candidates: Vec<&Listed> = devices.iter().filter(|d| satisfies(&want, d, &runtimes)).collect();
    let none_matches = candidates.is_empty();
    candidates.retain(|d| !open_devices.contains(&d.id));
    // Booted devices first: a reuse costs no boot.
    candidates.sort_by_key(|d| !d.booted);
    let session = new_session_id(now_ms);
    let owner = owner_of(&session);
    let opening = Opening { store, req: &req, session: &session, ttl_s, started_at_ms: now_ms, deadline, remote: None };
    let mut verdict = Verdict::Admit;
    let mut reasons = Vec::new();
    let mut missing_app = None;
    if none_matches {
        let host = crate::pool_runner::host(t, pool_platform(req.platform));
        if host.verdict != Verdict::Admit {
            return Err(host_refusal(host.verdict, &host.held_by.into_iter().collect::<Vec<_>>()));
        }
        let started = deadline.now();
        let made = prepare::create(t, &want, &session)?;
        let create_ms = deadline.now().saturating_sub(started);
        let target = target_of(&made, &req, &owner, true);
        if lease(t, &made.id, "acquire", &owner, opening_ttl_s).is_err() {
            return Err(refuse(Code::DeviceCap, format!("{} was created for this session and another took it first", made.id)));
        }
        let mut ready = prepare::Ready::default();
        ready.phases.create_ms = Some(create_ms);
        let done = if satisfies(&want, &made, &runtimes) {
            prepare::prepare(t, &target, &req.apps, deadline, &mut ready)
        } else {
            Err(Fail::Device(format!("`create` made a device that doesn't meet the requirement: {}", made.row)))
        };
        return match done {
            Ok(()) => commit(t, &opening, &target, ready),
            Err(fail) => {
                let left = prepare::give_back(t, &target, &ready.installed);
                Err(fail_refusal(fail, deadline, &left))
            }
        };
    }
    for d in candidates {
        if crate::progress::call_canceled() {
            return Err(refuse(Code::NotReady, "canceled"));
        }
        if held(t, &d.id) {
            continue;
        }
        if !d.booted {
            let host = crate::pool_runner::host(t, pool_platform(req.platform));
            verdict = host.verdict;
            if verdict != Verdict::Admit {
                reasons.extend(host.held_by);
                continue;
            }
        }
        if lease(t, &d.id, "acquire", &owner, opening_ttl_s).is_err() {
            continue;
        }
        let target = target_of(d, &req, &owner, false);
        let mut ready = prepare::Ready::default();
        match prepare::prepare(t, &target, &req.apps, deadline, &mut ready) {
            Ok(()) => return commit(t, &opening, &target, ready),
            Err(fail) => {
                let left = prepare::give_back(t, &target, &ready.installed);
                match fail {
                    Fail::Device(why) => reasons.push(format!("{}: {why}", d.id)),
                    Fail::MissingApp(app) => {
                        reasons.push(format!("{} doesn't have {app}", d.id));
                        missing_app = Some(app);
                    }
                    fail => return Err(fail_refusal(fail, deadline, &left)),
                }
                reasons.extend(left);
            }
        }
    }
    if verdict != Verdict::Admit {
        return Err(host_refusal(verdict, &reasons));
    }
    if let Some(app) = missing_app {
        return Err(fail_refusal(Fail::MissingApp(app), deadline, &reasons));
    }
    Err(refuse(Code::DeviceCap, format!("every matching device is held{}", join_reasons(&reasons))))
}

fn host_refusal(verdict: Verdict, reasons: &[String]) -> String {
    let code = if verdict == Verdict::Backoff { Code::HostBackoff } else { Code::HostHold };
    refuse(code, format!("the host verdict is {verdict:?}{}", join_reasons(reasons)))
}

/// The refusal of an open that ends on `fail`; `notes` are what an undo left and other devices' reasons.
fn fail_refusal(fail: Fail, deadline: &Deadline<'_>, notes: &[String]) -> String {
    let notes = join_reasons(notes);
    match fail {
        Fail::Late(step) => format!("{}{notes}", deadline.refusal(&step)),
        Fail::Device(why) => refuse(Code::NotReady, format!("{why}{notes}")),
        Fail::MissingApp(app) => refuse(
            Code::AppUnavailable,
            format!("{app} isn't installed on a matching device: name the app's file (an absolute path) in `apps` to install it{notes}"),
        ),
        Fail::Install(why) => refuse(Code::AppUnavailable, format!("install {why}{notes}")),
    }
}

fn target_of<'a>(d: &'a Listed, req: &Requirement, owner: &'a str, created: bool) -> Target<'a> {
    let form_factor = d.row["form_factor"].as_str().and_then(FormFactor::parse);
    Target { id: &d.id, platform: req.platform, form_factor, owner, booted: d.booted, created }
}

/// What [`commit`] needs of the open besides its device.
struct Opening<'a> {
    store: &'a Store,
    req: &'a Requirement,
    session: &'a str,
    ttl_s: u64,
    started_at_ms: u64,
    deadline: &'a Deadline<'a>,
    remote: Option<Remote>,
}

/// Stores the session of a device made ready. Its lease runs `ttl_s` from here, not from the call.
fn commit(t: &mut dyn Methods, open: &Opening<'_>, target: &Target<'_>, mut ready: Ready) -> Result<Value, String> {
    if let Err(e) = lease(t, target.id, "renew", target.owner, open.ttl_s) {
        let left = prepare::give_back(t, target, &ready.installed);
        return Err(refuse(Code::DeviceCap, format!("{} was taken while it was made ready: {e}{}", target.id, join_reasons(&left))));
    }
    let done = open.deadline.now();
    ready.phases.total_ms = Some(done.saturating_sub(open.started_at_ms));
    let reused = target.booted && open.remote.is_none();
    let record = Record {
        session: open.session.to_owned(),
        owner: target.owner.to_owned(),
        device: target.id.to_owned(),
        platform: target.platform,
        requirement: open.req.clone(),
        state: State::Open,
        expires_at_ms: done + open.ttl_s * 1000,
        receipt: SessionReceipt {
            session: open.session.to_owned(),
            profile: profile_key(open.req),
            acquisition: Some(Acquisition {
                admission: if reused { Admission::Reuse } else { Admission::Create },
                verdict: Some("admit".into()),
                reasons: Vec::new(),
                outcome: AcquisitionOutcome::Ready,
                started_at_ms: open.started_at_ms,
                completed_at_ms: Some(done),
                phases: ready.phases,
            }),
            release: None,
        },
        remote: open.remote.clone(),
        artifacts: None,
        created: target.created,
        installed: ready.installed,
    };
    open.store.update(|rs| rs.push(record.clone()))?;
    Ok(record_json(&record))
}

/// `session_open` with a provider: reserve a hosted device, connect adb to it and lease its address.
#[allow(clippy::too_many_arguments)]
fn open_remote(
    t: &mut dyn Methods,
    store: &Store,
    providers: &mut dyn Providers,
    name: &str,
    req: &Requirement,
    ttl_s: u64,
    now_ms: u64,
    deadline: &Deadline<'_>,
) -> Result<Value, String> {
    if req.platform != Platform::Android {
        return Err(refuse(Code::InvalidRequirement, "a provider hosts Android devices only"));
    }
    let provider = providers.get(name).ok_or_else(|| {
        refuse(Code::InvalidRequirement, format!("provider `{name}` isn't configured: name it in <state dir>/broker/providers.json"))
    })?;
    let session = new_session_id(now_ms);
    let owner = owner_of(&session);
    let started = std::time::Instant::now();
    let reservation = provider.reserve(&session).map_err(|e| refuse(Code::MissingRuntime, format!("provider `{name}` reserve: {e}")))?;
    // One fixed address is one device: a second session on it would share the first's.
    if store.read()?.iter().any(|r| r.state == State::Open && r.device == reservation.address) {
        return Err(refuse(Code::DeviceCap, format!("{} is already leased to an open session", reservation.address)));
    }
    if let Err(e) = provider.connect(&reservation) {
        let _ = provider.release(&reservation);
        return Err(refuse(Code::MissingRuntime, format!("provider `{name}` connect: {e}")));
    }
    if let Err(e) = lease(t, &reservation.address, "acquire", &owner, ttl_s) {
        let _ = provider.release(&reservation);
        return Err(refuse(Code::DeviceCap, format!("{}: {e}", reservation.address)));
    }
    let mut ready = Ready::default();
    ready.phases.boot_ms = Some(started.elapsed().as_millis() as u64);
    let address = reservation.address.clone();
    let target = Target { id: &address, platform: req.platform, form_factor: req.form_factor, owner: &owner, booted: true, created: false };
    let opened = match prepare::prepare(t, &target, &req.apps, deadline, &mut ready) {
        Ok(()) => {
            let remote = Some(Remote { provider: name.to_owned(), reservation: reservation.clone(), available: true });
            commit(t, &Opening { store, req, session: &session, ttl_s, started_at_ms: now_ms, deadline, remote }, &target, ready)
        }
        Err(fail) => Err(fail_refusal(fail, deadline, &prepare::give_back(t, &target, &ready.installed))),
    };
    if opened.is_err() {
        let _ = provider.release(&reservation);
    }
    opened
}

fn join_reasons(reasons: &[String]) -> String {
    if reasons.is_empty() { String::new() } else { format!(" ({})", reasons.join("; ")) }
}

fn record_json(r: &Record) -> Value {
    let mut out = json!({
        "session": r.session, "state": r.state, "device": r.device, "platform": r.platform, "owner": r.owner,
        "requirement": r.requirement, "lease": {"owner": r.owner, "expires_at_ms": r.expires_at_ms},
        "admission": r.receipt.acquisition.as_ref().map(|a| a.admission), "receipt": r.receipt,
    });
    if r.created {
        out["created"] = json!(true);
    }
    if !r.installed.is_empty() {
        out["installed"] = json!(r.installed);
    }
    if let Some(remote) = &r.remote {
        out["remote"] = json!({"provider": remote.provider, "address": remote.reservation.address, "reservation": remote.reservation.id});
    }
    out
}

/// The hosted devices open sessions hold, as `devices` rows: every `DeviceInfo` field, plus `remote`
/// and `provider`, so a client can tell them from local ones (#4122). The form factor and
/// sub-platform are the requirement's (a phone when it names none). Empty without a hosted session.
pub(crate) fn remote_device_rows(state: &Path) -> Vec<Value> {
    let Ok(records) = Store::new(state).read() else { return Vec::new() };
    records
        .iter()
        .filter(|r| r.state == State::Open)
        .filter_map(|r| {
            let remote = r.remote.as_ref()?;
            let info = DeviceInfo {
                udid: r.device.clone(),
                name: r.device.clone(),
                state: DeviceState::Booted,
                runtime_id: "remote".into(),
                device_type_id: "remote".into(),
                available: remote.available,
                platform: r.platform,
                form_factor: Some(r.requirement.form_factor.unwrap_or(FormFactor::Phone)),
                sub_platform: Some(r.requirement.sub_platform.unwrap_or(SubPlatform::Android(AndroidOs::Mobile))),
                runner: None,
                physical: false,
            };
            let mut row = serde_json::to_value(info).ok()?;
            row["remote"] = json!(true);
            row["provider"] = json!(remote.provider);
            row["session"] = json!(r.session);
            Some(row)
        })
        .collect()
}

/// Resets the device under the session's lease, releases the lease and marks the record closed.
fn finish(
    t: &mut dyn Methods,
    store: &Store,
    providers: &mut dyn Providers,
    session: &str,
    now_ms: u64,
    outcome: &str,
) -> Result<Value, String> {
    let record =
        store.read()?.into_iter().find(|r| r.session == session).ok_or_else(|| format!("no session `{session}`: `sessions` lists them"))?;
    if record.state != State::Open {
        return Err(format!("session `{session}` is already {}", serde_json::to_value(record.state).unwrap_or_default()));
    }
    // Before the reset, which a recorder would slow or outlive (#668).
    if record.remote.is_none() {
        crate::trace::end_device(&record.device);
    }
    // A hosted device isn't reset: giving it back to its provider is the disposition.
    let reset = match &record.remote {
        Some(_) => Ok(Value::Null),
        None => t.call("reset", &json!({"device": record.device, "action": "apply", "owner": record.owner})),
    };
    // The apps the open put there: a reset without a baseline, or one whose baseline is later than
    // them, leaves them behind.
    let apps_left = prepare::remove_apps(t, &record.device, &record.owner, &record.installed);
    // `reset` ran and says what it couldn't put back.
    let unclean = reset.as_ref().ok().filter(|r| r["clean"] == false).map(|r| json!({"missing": r["missing"], "failed": r["failed"]}));
    let released = lease(t, &record.device, "release", &record.owner, 1).is_ok();
    let (release_outcome, fallback_reason) = match (&record.remote, &reset) {
        (Some(remote), _) => match release_remote(providers, remote) {
            Ok(()) => ("clean".to_owned(), None),
            Err(e) => ("pending".to_owned(), Some(e)),
        },
        (None, Ok(_)) if unclean.is_some() || !apps_left.is_empty() => {
            let mut why: Vec<String> = unclean.iter().map(|u| format!("reset left the device unclean: {u}")).collect();
            why.extend(apps_left.iter().map(|e| format!("uninstall {e}")));
            ("pending".to_owned(), Some(why.join("; ")))
        }
        (None, Ok(_)) => ("clean".to_owned(), None),
        (None, Err(e)) => ("pending".to_owned(), Some(format!("reset: {e}"))),
    };
    let clean = release_outcome == "clean";
    let receipt = Release {
        disposition: if record.remote.is_some() { "provider_release" } else { "baseline" }.into(),
        outcome: release_outcome,
        revert: RevertCounts::default(),
        phases: Default::default(),
        total_ms: Some(0),
        retired: false,
        fallback_reason,
        started_at_ms: now_ms,
        completed_at_ms: Some(now_ms),
    };
    let closed = store.update(|rs| {
        let r = rs.iter_mut().find(|r| r.session == session)?;
        r.state = State::Closed;
        r.receipt.release = Some(receipt);
        Some(r.clone())
    })?;
    let closed = closed.ok_or_else(|| format!("session `{session}` vanished from the store"))?;
    let mut out = record_json(&closed);
    if let Some(c) = &closed.artifacts {
        out["artifacts"] = match artifacts::build(
            &c.dir,
            session,
            &closed.device,
            record.receipt.acquisition.as_ref().map_or(0, |a| a.started_at_ms),
            now_ms,
            Vec::new(),
        )
        .and_then(|m| artifacts::write(&c.dir, &m).map(|path| (m, path)))
        {
            Ok((m, path)) => json!({"dir": c.dir, "manifest": path, "files": m.files.len()}),
            Err(e) => json!({"dir": c.dir, "error": e}),
        };
    }
    out["released"] = json!(released);
    out["reset"] = json!(record.remote.is_none() && reset.is_ok());
    out["clean"] = json!(clean);
    if let Some(unclean) = unclean {
        out["reset_left"] = unclean;
    }
    out["close_reason"] = json!(outcome);
    if let Err(e) = reset {
        out["reset_error"] = json!(e);
    }
    Ok(out)
}

/// Gives a hosted device back to its provider; a provider no longer configured can't, and says so.
fn release_remote(providers: &mut dyn Providers, remote: &Remote) -> Result<(), String> {
    let p = providers.get(&remote.provider).ok_or_else(|| {
        format!("provider `{}` isn't configured: its reservation {} is still held", remote.provider, remote.reservation.id)
    })?;
    p.release(&remote.reservation).map_err(|e| format!("provider `{}` release: {e}", remote.provider))
}

/// `session_close`.
pub(crate) fn close(t: &mut dyn Methods, state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    close_with(t, state, &mut host::Configured::load(state), p, now_ms)
}

fn close_with(t: &mut dyn Methods, state: &Path, providers: &mut dyn Providers, p: &Value, now_ms: u64) -> Result<Value, String> {
    let session = str_param(p, "session").ok_or("missing `session`: session_close needs the session to close")?;
    let store = Store::new(state);
    recover(t, &store, providers, now_ms)?;
    finish(t, &store, providers, session, now_ms, "session_close")
}

/// `sessions`.
pub(crate) fn list(t: &mut dyn Methods, state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    list_with(t, state, &mut host::Configured::load(state), p, now_ms)
}

fn list_with(t: &mut dyn Methods, state: &Path, providers: &mut dyn Providers, p: &Value, now_ms: u64) -> Result<Value, String> {
    let store = Store::new(state);
    recover(t, &store, providers, now_ms)?;
    let all = p.get("all").and_then(Value::as_bool).unwrap_or(false);
    let sessions: Vec<Value> = store.read()?.iter().filter(|r| all || r.state == State::Open).map(record_json).collect();
    Ok(json!({"sessions": sessions}))
}

/// Runs the recovery decisions over the store's open sessions and the devices the table lists:
/// reattaches a live device, fails a session whose device is gone, closes one whose lease lapsed.
/// Closed sessions past the retention are dropped.
fn recover(t: &mut dyn Methods, store: &Store, providers: &mut dyn Providers, now_ms: u64) -> Result<(), String> {
    let keep_ms = u64::from(DEFAULT_RETENTION_DAYS) * DAY_MS;
    let expired = |r: &Record| r.state != State::Open && r.receipt.ended_at_ms().is_some_and(|e| now_ms.saturating_sub(e) >= keep_ms);
    let mut records = store.read()?;
    if records.iter().any(expired) {
        records = store.update(|rs| {
            rs.retain(|r| !expired(r));
            rs.clone()
        })?;
    }
    let open: Vec<&Record> = records.iter().filter(|r| r.state == State::Open).collect();
    if open.is_empty() {
        return Ok(());
    }
    let mut listed = Vec::new();
    for platform in [Platform::Android, Platform::Ios] {
        if open.iter().any(|r| r.platform == platform && r.remote.is_none()) {
            listed.extend(list_devices(t, platform)?);
        }
    }
    // A hosted device is asked of its provider, not listed: a provider that is no longer
    // configured can't say, and its device counts as there (nothing here can release it either).
    let mut unreachable: Vec<&str> = Vec::new();
    let lost: Vec<&str> = open
        .iter()
        .filter_map(|r| {
            let remote = r.remote.as_ref()?;
            let Some(p) = providers.get(&remote.provider) else {
                unreachable.push(r.session.as_str());
                return None;
            };
            matches!(p.health(&remote.reservation), Health::Lost(_)).then_some(r.session.as_str())
        })
        .collect();
    // Each hosted device's `available` follows the last check (the open ones passed it).
    let stale: Vec<(String, bool)> = open
        .iter()
        .filter_map(|r| {
            let up = !unreachable.contains(&r.session.as_str());
            r.remote.as_ref().filter(|m| m.available != up).map(|_| (r.session.clone(), up))
        })
        .collect();
    if !stale.is_empty() {
        store.update(|rs| {
            for (session, up) in &stale {
                if let Some(m) = rs.iter_mut().find(|r| &r.session == session).and_then(|r| r.remote.as_mut()) {
                    m.available = *up;
                }
            }
        })?;
    }
    let snapshot = recovery::Snapshot {
        leases: open
            .iter()
            .map(|r| LeaseRow {
                id: r.session.clone(),
                device: r.device.clone(),
                state: LeaseState::Active,
                liveness: Liveness::Ttl { expires_at: r.expires_at_ms },
                op_holder_alive: false,
                resumes: 0,
                outcome: ReleaseOutcome::SessionClose,
                forced: false,
                rung: None,
                entries: Vec::new(),
            })
            .collect(),
        devices: open
            .iter()
            .map(|r| {
                let found = listed.iter().find(|d| d.id == r.device);
                let (exists, booted) = match &r.remote {
                    Some(_) => (!lost.contains(&r.session.as_str()), !lost.contains(&r.session.as_str())),
                    None => (found.is_some(), found.is_some_and(|d| d.booted)),
                };
                DeviceRow {
                    id: r.device.clone(),
                    exists,
                    booted,
                    exited_unclean: false,
                    broker_created: false,
                    pool: None,
                    session: Some(r.session.clone()),
                }
            })
            .collect(),
        runs: Vec::new(),
    };
    let actions = recovery::decide(&snapshot, now_ms);
    // A lost device ends the session as destroyed, whatever its lease did: fail first, and skip the
    // release (a `reset` of a device that is gone) for those sessions.
    let mut failed = Vec::new();
    for action in &actions {
        if let Action::FailSession { session, .. } = action {
            fail(t, store, providers, session, now_ms)?;
            failed.push(session.as_str());
        }
    }
    for action in &actions {
        if let Action::BeginRelease { lease, .. } = action
            && !failed.contains(&lease.as_str())
        {
            // A lapsed lease: the session ends as a close would end it.
            finish(t, store, providers, lease, now_ms, "owner_lapsed")?;
        }
    }
    let ended = |s: &str| {
        actions.iter().any(|a| {
            matches!(a, Action::FailSession { session, .. } if session == s)
                || matches!(a, Action::BeginRelease { lease, .. } if lease == s)
        })
    };
    for r in open.iter().filter(|r| !ended(&r.session)) {
        // Reattach: the lease table may have lost the session's lease (a restart of the table).
        if !held(t, &r.device) {
            let left = r.expires_at_ms.saturating_sub(now_ms).div_ceil(1000).max(1);
            let _ = lease(t, &r.device, "acquire", &r.owner, left);
        }
    }
    Ok(())
}

/// The session's device is gone: its receipt ends as destroyed and the lease, if any, is let go.
fn fail(t: &mut dyn Methods, store: &Store, providers: &mut dyn Providers, session: &str, now_ms: u64) -> Result<(), String> {
    let record = store.update(|rs| {
        let r = rs.iter_mut().find(|r| r.session == session && r.state == State::Open)?;
        r.state = State::Failed;
        r.receipt.release = Some(Release {
            disposition: "none".into(),
            outcome: "destroyed".into(),
            revert: RevertCounts::default(),
            phases: Default::default(),
            total_ms: Some(0),
            retired: true,
            fallback_reason: Some("device_lost".into()),
            started_at_ms: now_ms,
            completed_at_ms: Some(now_ms),
        });
        Some(r.clone())
    })?;
    if let Some(r) = record {
        let _ = lease(t, &r.device, "release", &r.owner, 1);
        if let Some(remote) = &r.remote {
            // The hosted device is gone, but its reservation may still cost: give it back.
            let _ = release_remote(providers, remote);
        }
    }
    Ok(())
}

fn unix_now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let state = crate::state_dir().ok_or(NO_STATE)?;
    match method {
        "session_open" => open(s, &state, p, unix_now_ms()),
        "session_close" => close(s, &state, p, unix_now_ms()),
        "sessions" => list(s, &state, p, unix_now_ms()),
        other => Err(format!("unknown session method `{other}`")),
    }
}

mod host;
mod prepare;
#[cfg(test)]
mod tests;
