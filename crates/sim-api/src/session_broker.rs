//! `session_open`, `session_close`, `session_heartbeat` and `sessions` (#3434): the broker's sessions over its pure
//! parts (`sim_core::broker`: the requirement model, receipts, crash recovery) and the method
//! table (`devices`, `farm_status`, `boot`, `reset`, `device_lease` through [`Methods`]), so tests
//! run a fake table and no device.
//!
//! - `session_open` reads `requirements` ([`Requirement`], or AutoMobile's schemaVersion 1 form), lists `devices`, and takes the lease
//!   of the first matching device nobody holds: a booted one is a `reuse`; a shut-down one is
//!   booted (a `create`) when the host's verdict from `farm_status` admits it. A second open of
//!   one requirement skips the device the first holds. With every match held, or the host on hold
//!   or backoff, it is refused with a retryable code (`device_cap`, `host_hold`, `host_backoff`;
//!   `device_undoing` when a match is only held by the undo of a canceled call, #6214).
//!   When nothing matches at all, or every match is held and the host has a [`place`] for one more
//!   (#5918), one is created (`sim_core::broker::requirement::provision`), tagged `created_by:
//!   broker`; `create: "never"` leaves that out. Any device without a `reset` baseline has one recorded before
//!   anything is put on it (#5570), and the receipt's `reset_baseline` says so, or why it has none.
//! - The session exists once its device is ready (`prepare`): booted, answering, the requirement's
//!   `apps` on it, all inside one deadline (`timeout_s`). An open that passes it is refused
//!   (`not_ready`) and gives the device back as it found it.
//! - `session_close` resets the device (`reset` `apply`) under the session's own lease, removes the
//!   apps the open installed, then releases the lease. A reset that fails, or that says `clean:
//!   false`, still releases; the receipt says `pending`, the close `clean: false` and why
//!   ([`ended`]). Closing a session that ended answers how it ended.
//! - A session is a line of `<state dir>/broker/sessions.jsonl`, rewritten atomically under a
//!   file lock, with its [`SessionReceipt`] (closed sessions stay as receipts until retention
//!   prunes them). Every call first runs [`recover`]: the store's open sessions and the devices
//!   `devices` lists go through `sim_core::broker::recovery::decide`. A live device is reattached
//!   (its lease taken again if the table lost it); a missing one fails its session; one whose time
//!   is up is closed.
//! - A session lasts while it is used (#5119, `sim_core::broker::liveness`): it is released 2 minutes
//!   after its last call ends, or about 10 s after its client's last `session_heartbeat`, never
//!   during a call. A call in the session is one that carries its `owner`: [`enter`] notes it, in the
//!   files of [`live`], and [`watch`] scans for sessions whose time is up. A one-shot CLI
//!   (`one_shot`) sends no heartbeat, and may ask for a longer idle window (`idle_s`).
//!
//! - With `provider: "<name>"`, `session_open` leases a hosted device through a provider named in
//!   `<state dir>/broker/providers.json` (#4122, `sim_core::broker::provider`) instead of matching
//!   a local one: reserve, `adb connect`, then the lease on the adb address. The reservation is in
//!   the session's record, so a restart can still check its health and release it. A device the
//!   provider reports lost fails the session; however the session ends, it is released. No
//!   `provider` and no file: nothing here runs.
//!
//! - A pool's idle device goes before any other match, and its pool has it back at the close, before the
//!   lease is released ([`crate::pool_runner`], #2466).
//! - With `request_id`, an exact retry gets the session the first call opened ([`request`], #5478).
//! - `session_watch` is the feed of what happened to the sessions ([`feed`], #5461).
//! - `admission: "wait"` queues instead of refusing with a capacity code ([`queue`], #5455), and the
//!   requirement's `state` is restored before the session is returned ([`state`]).
//!
//! Not yet: there is no catalog or defaults source, so a
//! requirement matches the device rows as `devices` lists them (hardware by device type, never by the
//! device's name or id, `os` against the release of the row's runtime).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::admission::Code;
use sim_core::broker::artifacts;
use sim_core::broker::liveness::{HEARTBEAT_MS, Lapse, MAX_ONE_SHOT_IDLE_MS, Rules, Seen, lapse};
use sim_core::broker::pool::{Platform as PoolPlatform, Verdict};
use sim_core::broker::provider::{Health, Providers, Reservation};
use sim_core::broker::receipt::{
    Acquisition, AcquisitionOutcome, Admission, Baseline, BaselineKind, BootProfile, DEFAULT_RETENTION_DAYS, ProfileFrom, Release,
    RevertCounts, SessionReceipt,
};
use sim_core::broker::recovery::{self, Action, DeviceRow, LeaseRow, LeaseState, Liveness, ReleaseOutcome};
use sim_core::broker::requirement::{self, Archetype, Hardware, Requirement, from_automobile_v1};
use sim_core::broker::session_feed::{self, Kind, Noted};
use sim_core::device::{DeviceInfo, DeviceState, RuntimeInfo};
use sim_core::error_detail::coded;
use sim_core::form_factor::FormFactor;
use sim_core::platform::{AndroidOs, Platform, SubPlatform};

use crate::in_set::InSet;
use crate::methods::Session;
use crate::params::str_param;

use asked::{Asked, Pick};
use ended::Reason;
pub(crate) use live::Lease;
use live::{Ending, InCall, Live};
use prepare::{Deadline, Fail, Ready, Target};
use queue::{Halt, Turn};
use request::{Request, Underway};
pub(crate) use state::goldens;

pub(crate) const METHODS: &[&str] = &[
    "requirement_resolve",
    "session_open",
    "session_close",
    "session_heartbeat",
    "session_token",
    "session_status",
    "session_watch",
    "sessions",
];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

const NO_STATE: &str = "no state directory for the broker: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR";
/// The longest `timeout_s`, and the longest a device lease can be asked for.
const MAX_S: u64 = 3600;
/// What the owner of a session's lease starts with; its id follows.
pub(crate) const OWNER: &str = "session:";
/// The answer to a `ttl_s`, which sessions had before #5119.
const NO_TTL: &str = "a session has no `ttl_s`: it lasts while it is used. It is released 120 s after its last call ends, or about 10 s \
                      after its client's last `session_heartbeat`, by default; `idle_s` and `owner_gone_s` ask for less, and only a \
                      one-shot CLI session can ask for a longer `idle_s` (`one_shot`, up to 3600). Nothing was done";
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
    /// How often its client was told to heartbeat.
    #[serde(default = "default_heartbeat_s")]
    heartbeat_s: u64,
    /// What releases it when nobody closes it.
    #[serde(default = "before_rules")]
    rules: Rules,
    receipt: SessionReceipt,
    /// Set when a provider hosts the device (#4122); absent in every record written before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<Remote>,
    /// The iOS device set its device is in (#6070); absent for the default set, on Android, and in every
    /// record written before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_set: Option<String>,
    /// The artifact directory `session_open` named (#4283); absent without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifacts: Option<artifacts::Config>,
    /// What `artifacts.capture` started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<capture::Started>,
    /// `session_open` made the device (#2465).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    created: bool,
    /// The apps `session_open` put on the device that weren't there: the session's end removes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    installed: Vec<String>,
    /// Why it ended: `session_close`, `idle_timeout`, `owner_lapsed` or `device_lost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    close_reason: Option<String>,
    /// The `request_id` that opened it (#5478).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<Request>,
    /// Its answer to system alerts ([`alerts`], #5512), as `system_alert_policy` says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system_alert_policy: Option<Value>,
    /// What happened to it (#5461), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    log: Vec<Noted>,
    /// An event for [`Store::update`] to note that no change of `state` says.
    #[serde(skip)]
    note: Option<Kind>,
    /// What its end left: the fields a `session_close` answers beside the session's own (#5467).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<Value>,
}

fn default_heartbeat_s() -> u64 {
    HEARTBEAT_MS / 1000
}

/// The rules of a session opened before they were recorded: its client doesn't heartbeat, and had
/// an hour.
fn before_rules() -> Rules {
    Rules { one_shot: true, idle_ms: MAX_ONE_SHOT_IDLE_MS, ..Rules::HEARTBEAT }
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

/// When the session's open was over.
fn opened_ms(r: &Record) -> u64 {
    r.receipt.acquisition.as_ref().map_or(0, |a| a.completed_at_ms.unwrap_or(a.started_at_ms))
}

/// Puts the session on the incident its device's loss left (#2469). One that can't be written is only logged.
fn note_lost(store: &Store, r: &Record, now_ms: u64) {
    use sim_core::broker::incident::{SessionSnapshot, SessionState};
    use sim_core::broker::incident_store::{DIR, IncidentDir};
    let (seen, opened) = (store.seen(r), opened_ms(r));
    let snapshot = SessionSnapshot {
        session: r.session.clone(),
        state: SessionState::Released,
        last_heartbeat_ms: seen.heartbeat_ms,
        has_received_heartbeat: seen.heartbeat_ms > opened,
        heartbeat_timeout_ms: r.rules.owner_gone_ms,
    };
    let dir = IncidentDir::new(store.state.join(DIR));
    if let Err(e) = crate::device_incidents::session_lost(&dir, &r.device, snapshot, opened, now_ms) {
        sim_core::serve_log::warn("sim_api", &format!("simee: the incident of session {} can't be written: {e}", r.session));
    }
}

/// The devices open sessions have, each with its session.
pub(crate) fn open_devices(state: &Path) -> Result<Vec<(String, String)>, String> {
    let open = Store::new(state).read()?.into_iter().filter(|r| r.state == State::Open);
    Ok(open.map(|r| (r.device, r.session)).collect())
}

/// How many sessions the store in `state` has on record in each state.
pub(crate) fn counts(state: &Path) -> Result<[(&'static str, usize); 3], String> {
    let records = Store::new(state).read()?;
    let n = |s: State| records.iter().filter(|r| r.state == s).count();
    Ok([("open", n(State::Open)), ("closed", n(State::Closed)), ("failed", n(State::Failed))])
}

/// The sessions file, under a lock for each change.
struct Store {
    state: PathBuf,
    path: PathBuf,
    live: Live,
}

impl Store {
    fn new(state: &Path) -> Store {
        Store { state: state.to_owned(), path: state.join("broker").join("sessions.jsonl"), live: Live::new(state) }
    }

    /// What was last seen of an open session: with no files (it is older than they are), its open.
    fn seen(&self, r: &Record) -> Seen {
        self.live.seen(&r.session).unwrap_or_else(|| {
            let opened = opened_ms(r);
            Seen { call_ms: opened, heartbeat_ms: opened }
        })
    }

    /// The date and size of the sessions file, to tell whether it changed; none without one.
    fn stamp(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(&self.path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Reads the records, applies `f` and writes them back, all under the file lock. A session that
    /// opened or ended meanwhile has the event in its log (#5461).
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
        let before: BTreeMap<String, State> = records.iter().map(|r| (r.session.clone(), r.state)).collect();
        let mut last = records.iter().flat_map(|r| &r.log).map(|e| e.seq).max().unwrap_or(0);
        let out = f(&mut records);
        for r in &mut records {
            let event = match before.get(&r.session) {
                None => Some(Kind::Opened),
                Some(was) if *was != r.state => Some(match (r.state, r.close_reason.as_deref()) {
                    (State::Failed, _) => Kind::DeviceLost,
                    (_, Some("session_close")) => Kind::Closed,
                    _ => Kind::Lapsed,
                }),
                Some(_) => r.note.take(),
            };
            if let Some(event) = event {
                last = session_feed::next_seq(last, unix_now_ms());
                r.log.push(Noted { seq: last, event });
            }
        }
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

/// The refusal of an open that found only a device the undo of a canceled call has, from the undo's own `text`. It
/// ends as [`refuse`]'s retryable ones do: the JUnit runners released before `device_undoing` wait by that.
fn undone_soon(text: &str) -> String {
    format!("{text} (retryable, retry_after_ms {})", sim_core::error_detail::UNDO_RETRY_AFTER_MS)
}

/// A device as `devices` lists it.
struct Listed {
    id: String,
    booted: bool,
    row: Value,
}

impl Listed {
    fn new(row: &Value) -> Option<Listed> {
        Some(Listed { id: row["udid"].as_str()?.to_owned(), booted: row["state"] == "Booted", row: row.clone() })
    }
}

fn list_devices(t: &mut dyn Methods, platform: Platform) -> Result<Vec<Listed>, String> {
    let platform = match platform {
        Platform::Android => "android",
        Platform::Ios => "ios",
    };
    let mut list = || t.call("devices", &json!({"platform": platform, "brief": true}));
    let v = if platform == "ios" { crate::methods::listed_in(&crate::default_device_set(), list) } else { list() };
    let v = v.map_err(|e| format!("devices: {e}"))?;
    Ok(v.as_array().into_iter().flatten().filter_map(Listed::new).collect())
}

/// Whether `d` is one of `goldens`: a session never gets one, only its clones.
fn is_golden(d: &Listed, goldens: &[Value]) -> bool {
    goldens.iter().any(|g| g["udid"] == d.id.as_str())
}

/// The devices open sessions have.
fn in_sessions(records: &[Record]) -> Vec<&str> {
    records.iter().filter(|r| r.state == State::Open).map(|r| r.device.as_str()).collect()
}

/// The booted devices of one platform and form factor, and what a `session_open` finds of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Booted {
    pub booted: usize,
    pub held: usize,
    /// How many opens in a row would each get one without a boot.
    pub reusable: usize,
}

/// Counts `rows` (`devices`') as [`attempt`] picks from them: `leased` says whether anyone holds a
/// device. A provider's hosted devices aren't this host's.
pub(crate) fn booted(
    state: Option<&Path>,
    rows: &[Value],
    goldens: &[Value],
    (platform, form_factor): (Platform, FormFactor),
    leased: impl Fn(&str) -> bool,
) -> Booted {
    let records = state.map(|s| Store::new(s).read().unwrap_or_default()).unwrap_or_default();
    let in_sessions = in_sessions(&records);
    let out_of_service = state.map(|s| crate::pool_runner::out_of_service(s, pool_platform(platform))).unwrap_or_default();
    let want = Requirement { form_factor: Some(form_factor), ..Requirement::new(platform) };
    let mut n = Booted::default();
    for d in rows.iter().filter(|r| r["remote"] != true).filter_map(Listed::new) {
        if !d.booted || !satisfies(&want, &d, &[]) {
            continue;
        }
        let held = leased(&d.id) || in_sessions.contains(&d.id.as_str());
        n.booted += 1;
        n.held += usize::from(held);
        n.reusable += usize::from(!held && !is_golden(&d, goldens) && !out_of_service.contains(&d.id));
    }
    n
}

/// This host's chip and macOS; the Xcode is the caller's to read. The chip is the machine's, also for
/// an x86_64 build under Rosetta.
pub(crate) fn push_host() -> requirement::Host {
    let m = sim_host::machine();
    requirement::Host { apple_silicon: m.chip == Some(sim_core::support::Chip::AppleSilicon), macos: m.macos, xcode: None }
}

/// Whether iOS simulators on this host get real pushes (`capabilities: ["real_push"]`).
pub(crate) fn ios_push() -> bool {
    push_host().simulators_get_push()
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
            if !text("device_type_id").is_some_and(|v| v.eq_ignore_ascii_case(name)) {
                return false;
            }
        }
        Some(Hardware::Family(name)) => {
            if text("device_type_id").and_then(|v| requirement::find_family(req.platform, v, name)).is_none() {
                return false;
            }
        }
        Some(Hardware::Archetype(a)) if text("form_factor") != Some(a.0.as_str()) => return false,
        Some(Hardware::Archetype(_)) => {}
    }
    if !req.capabilities.is_empty() && !text("runtime_id").is_some_and(|r| req.capable(r, ios_push())) {
        return false;
    }
    let Some(os) = &req.os else { return true };
    if let Some(ok) = text("runtime_id").and_then(requirement::api_of).and_then(|api| os.matches_api(api)) {
        return ok;
    }
    match text("os_version") {
        Some(v) => os.matches(v),
        None => runtimes
            .iter()
            .find(|r| Some(r.identifier.as_str()) == text("runtime_id"))
            .is_some_and(|r| requirement::runtime_satisfies(os, r)),
    }
}

/// Reads `requirements`: simee's own form, or AutoMobile's `SessionDeviceRequirement`, which names its
/// `schemaVersion`.
fn requirement_of(wire: &Value) -> Result<Requirement, String> {
    if wire.get("schemaVersion").is_some() { from_automobile_v1(wire) } else { Requirement::from_json(wire) }
        .map_err(|r| refuse(r.code.into(), &r.message))
}

/// Refuses `apps` and `state` no device could meet.
fn check(req: &Requirement) -> Result<(), String> {
    prepare::check_apps(req)?;
    if req.state.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(refuse(Code::InvalidRequirement, "state must name a baseline: a `device_snapshot`, or on iOS a golden"));
    }
    Ok(())
}

/// Makes the namespace's own device set ([`sim_core::namespace::device_set`]) when an iOS open finds it is the
/// environment's `set` and nothing has made it (#5505). Any other missing set stays refused: only
/// `create` makes a set somebody named, so a mistyped one fails (#409).
fn make_own_set(state: &Path, set: Option<&str>, p: &Value) -> Result<(), String> {
    let Some(set) = set.filter(|set| lacks_own_set(state, set, p)) else { return Ok(()) };
    std::fs::create_dir_all(set).map_err(|e| format!("the device set {set}: {e}"))
}

/// Whether an iOS requirement is asked of the namespace's own device set before anything made it.
fn lacks_own_set(state: &Path, set: &str, p: &Value) -> bool {
    let ios = p.get("requirements").is_some_and(|w| requirement_of(w).is_ok_and(|r| r.platform == Platform::Ios));
    ios && is_own_set(state, set) && !Path::new(set).is_dir()
}

/// Whether `set`, as a call resolves it, is one a namespace with this state directory derives, now or
/// in an older simee.
pub(crate) fn is_own_set(state: &Path, set: &str) -> bool {
    use sim_core::namespace::{DEVICE_SET, OLD_DEVICE_SET};
    let resolved = |name| crate::params::device_set_with(&json!({"set": state.join(name).to_str()?}), None).ok().flatten();
    [DEVICE_SET, OLD_DEVICE_SET].into_iter().any(|name| resolved(name).as_deref() == Some(set))
}

/// The profile key receipts group by: the requirement as the device must be, without its apps.
fn profile_key(req: &Requirement) -> String {
    let mut r = req.clone();
    r.apps.clear();
    serde_json::to_string(&r).unwrap_or_default()
}

fn owner_of(session: &str) -> String {
    format!("{OWNER}{session}")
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
    let asked = &Asked::read(p)?;
    // The directory is checked before anything is leased: a bad one opens nothing.
    if let Some(c) = &asked.artifacts {
        std::fs::create_dir_all(&c.dir).map_err(|e| refuse(Code::InvalidRequirement, format!("can't create {}: {e}", c.dir.display())))?;
    }
    let Some(request) = &asked.request else { return open_new(t, state, providers, p, asked, clock) };
    let limit_s = p.get("timeout_s").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_S).min(MAX_S);
    let underway = Underway::take(state, request, &Deadline { clock, at_ms: clock() + limit_s * 1000, limit_s })?;
    if let Some(opened) = opened_before(t, &Store::new(state), providers, asked, request, clock)? {
        return Ok(opened);
    }
    if let Some(refusal) = &underway.failed {
        return Err(refusal.clone());
    }
    if asked.reissue {
        return Err(coded("session_not_found", "no session was opened with this request_id"));
    }
    let result = open_new(t, state, providers, p, asked, clock);
    underway.over(&result);
    result
}

/// The session `request` opened, for a client that asks again (#5478). None when there is none; one
/// that ended is refused, since its device is somebody else's by now.
fn opened_before(
    t: &mut dyn Methods,
    store: &Store,
    providers: &mut dyn Providers,
    asked: &Asked,
    request: &Request,
    clock: &dyn Fn() -> u64,
) -> Result<Option<Value>, String> {
    let find = || store.read().map(|rs| rs.into_iter().find(|r| r.request.as_ref().is_some_and(|q| q.key == request.key)));
    let Some(record) = find()? else { return Ok(None) };
    if !asked.reissue && record.request.as_ref().is_some_and(|q| q.params != request.params) {
        return Err(Request::conflict());
    }
    // Its time may be up, or its device gone.
    recover(t, store, providers, clock())?;
    let Some(record) = find()? else { return Ok(None) };
    // The client is there: its idle window starts again, as after any call.
    let call = if record.state == State::Open { store.live.enter(&record.session, clock, &crate::lease::keep_session)? } else { None };
    if call.is_none() {
        let why = record.close_reason.as_ref().map(|w| format!(" ({w})")).unwrap_or_default();
        return Err(coded(
            "session_ended",
            format!("session `{}` of this request_id was released{why}: open another with a new request_id", record.session),
        ));
    }
    watch::start();
    let mut out = record_json(&record);
    out["replayed"] = json!(true);
    Ok(Some(out))
}

/// A new session, and what its artifacts capture.
fn open_new(
    t: &mut dyn Methods,
    state: &Path,
    providers: &mut dyn Providers,
    p: &Value,
    asked: &Asked,
    clock: &dyn Fn() -> u64,
) -> Result<Value, String> {
    let mut out = open_session(t, state, providers, p, asked, clock)?;
    let Some(c) = asked.artifacts.as_ref().filter(|c| !c.capture.is_empty()) else { return Ok(out) };
    let session = out["session"].as_str().unwrap_or_default().to_owned();
    let store = Store::new(state);
    if let Some(r) = store.read()?.into_iter().find(|r| r.session == session) {
        let started = match r.remote {
            None => capture::start(t, &r.device, r.platform, &r.owner, &c.capture, clock()),
            Some(_) => capture::Started::nothing("a provider's device has no capture"),
        };
        if !started.warnings.is_empty() {
            out["artifacts"]["warnings"] = json!(started.warnings);
        }
        store.update(|rs| {
            if let Some(r) = rs.iter_mut().find(|r| r.session == session) {
                r.capture = Some(started);
            }
        })?;
    }
    Ok(out)
}

fn open_session(
    t: &mut dyn Methods,
    state: &Path,
    providers: &mut dyn Providers,
    p: &Value,
    asked: &Asked,
    clock: &dyn Fn() -> u64,
) -> Result<Value, String> {
    let store = &Store::new(state);
    let now_ms = clock();
    recover(t, store, providers, now_ms)?;
    if p.get("mcp").is_some_and(|m| !m.is_null()) {
        return Err(refuse(
            Code::InvalidRequirement,
            "`mcp` asks for a session-scoped MCP endpoint, which this server has no listener for: open the session through `simee serve --mcp-http ADDR` or `simee mcp --http`",
        ));
    }
    let wire = p
        .get("requirements")
        .filter(|v| !v.is_null())
        .ok_or("missing `requirements`: session_open needs {platform, form_factor?, hardware?, os?}")?;
    let req = requirement_of(wire)?;
    let seconds = |key: &str, default: u64| match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|t| (1..=MAX_S).contains(t))
            .ok_or_else(|| refuse(Code::InvalidRequirement, format!("{key} must be 1-{MAX_S}"))),
    };
    if p.get("ttl_s").is_some_and(|v| !v.is_null()) {
        return Err(refuse(Code::InvalidRequirement, NO_TTL));
    }
    let limit_s = seconds("timeout_s", DEFAULT_TIMEOUT_S)?;
    check(&req)?;
    if asked.profile.is_some() && req.platform != Platform::Ios {
        return Err(refuse(
            Code::InvalidRequirement,
            "`profile` names launchd jobs an iOS simulator boots without, and Android has none: leave it out",
        ));
    }
    let deadline = &Deadline { clock, at_ms: now_ms + limit_s * 1000, limit_s };
    // The lease outlasts the open, whose end sets it to the session's own ([`Lease`]).
    let opening_ttl_s = (limit_s + 60).min(MAX_S);
    if let Some(name) = str_param(p, "provider") {
        if req.state.is_some() {
            return Err(refuse(Code::StateUnavailable, "a provider's device has no snapshot or golden here to restore `state` from"));
        }
        if str_param(p, "admission") == Some("wait") {
            return Err(refuse(Code::InvalidRequirement, "`admission: wait` queues for this host's devices, and a provider's aren't"));
        }
        return open_remote(t, store, providers, name, &req, (asked, opening_ttl_s), now_ms, deadline);
    }
    let mut turn = Turn::join(state, p, &req)?;
    let session = new_session_id(now_ms);
    let owner = owner_of(&session);
    let opening = Opening {
        store,
        req: &req,
        session: &session,
        owner: &owner,
        asked,
        lease_ttl_s: opening_ttl_s,
        started_at_ms: now_ms,
        deadline,
        remote: None,
        within: Within::of(p),
        make: makes(p)?,
    };
    let mut tried = Vec::new();
    loop {
        let looked_ms = sim_host::farm::now_ms();
        let (code, why, devices, another) = match attempt(t, &opening, &mut turn, &mut tried) {
            Ok(opened) => return Ok(opened),
            Err(Halt::Refused(refusal)) => return Err(refusal),
            Err(Halt::Busy { code, why, devices, another }) => (code, why, devices, another),
        };
        if !turn.waits() {
            return Err(refuse(code, why));
        }
        turn.waiting(code, devices, another.then_some(looked_ms));
        crate::progress::call_progress(&format!("waiting for a device: {why}"));
        std::thread::sleep(queue::LOOK_AGAIN.min(std::time::Duration::from_millis(deadline.left_ms())));
        if crate::progress::call_canceled() {
            return Err(refuse(Code::NotReady, "canceled"));
        }
        if deadline.left_ms() == 0 {
            return Err(queue::timed_out(code, &why, limit_s));
        }
        // What ended meanwhile frees its device.
        recover(t, store, providers, deadline.now())?;
    }
}

/// A device this open had and gave back: it isn't tried again.
struct Tried {
    id: String,
    why: String,
    /// The app it lacked.
    app: Option<String>,
}

/// What there is for a requirement, as `session_open` and `requirement_resolve` both find it.
struct Look {
    /// The requirement with its hardware's name as the device rows have it.
    want: Requirement,
    /// Read only when the requirement asks for a release.
    runtimes: Vec<RuntimeInfo>,
    /// The devices that satisfy it, held or not.
    matches: Vec<Listed>,
    /// The golden its `state` names.
    golden: Option<Baseline>,
    golden_form_factor: Option<FormFactor>,
    /// The profile that golden was built with, or the refusal when this simee doesn't have it.
    golden_profile: Option<Result<BootProfile, String>>,
    /// The devices sessions made.
    made: BTreeSet<String>,
    /// How each match can be put at its `state`.
    baselines: BTreeMap<String, Baseline>,
    /// The devices open sessions have.
    open_devices: Vec<String>,
    /// Those that opens under way are making or booting, by id or name.
    in_places: Vec<String>,
}

impl Look {
    /// The profile an open boots a device with: the one it `asked` for, else its golden's when it is a clone
    /// of one. The refusal when that is needed and unknown.
    fn profile(&self, asked: Option<&str>, clone: bool) -> Result<Option<BootProfile>, String> {
        match (asked, &self.golden_profile) {
            (Some(name), _) => Ok(Some(BootProfile { name: name.to_owned(), from: ProfileFrom::Request, error: None })),
            (None, Some(golden)) if clone => golden.clone().map(Some),
            _ => Ok(None),
        }
    }

    /// Whether another session has `d`, or is being given it: no lease says the latter yet.
    fn taken(&self, d: &Listed) -> bool {
        let is = |id: &String| d.id.eq_ignore_ascii_case(id) || d.row["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(id));
        self.open_devices.contains(&d.id) || self.in_places.iter().any(is)
    }
}

fn look(t: &mut dyn Methods, store: &Store, req: &Requirement, within: Within<'_>) -> Result<Look, String> {
    let goldens = match state::goldens(t, req.platform, None) {
        Err(e) if req.state.is_some() => return Err(e),
        listed => listed.unwrap_or_default(),
    };
    let (kept, devices): (Vec<Listed>, Vec<Listed>) =
        list_devices(t, req.platform)?.into_iter().filter(|d| within.may_take(&d.id)).partition(|d| is_golden(d, &goldens));
    // After the devices and before any lease is asked for: a device made for a session is in its open's
    // place before it is listed, and the place lasts until the lease is taken (#5960). A book that can't
    // be read holds nothing: the lease still decides.
    let in_places = crate::places::of_sessions(&crate::places::book(&store.state)).unwrap_or_default();
    let records = store.read()?;
    let open_devices = in_sessions(&records).into_iter().map(str::to_owned).collect();
    // The rows name a runtime, not its release: that is read only when the requirement asks for one.
    let runtimes = if req.os.is_some() { prepare::runtimes(t, req.platform)? } else { Vec::new() };
    let mut want = req.clone();
    if !devices.iter().any(|d| satisfies(&want, d, &runtimes))
        && let Some(Hardware::Exact(name)) = &req.hardware
        && let Some(ty) = requirement::find_type(&prepare::device_types(t, req.platform)?, req.platform, name)
    {
        // `iPhone 17` or `iPhone18,3`: the rows have the type's identifier. Android's plain `phone`
        // and `tablet` leave no name in the device they make: any of that form factor is one, or
        // each open would create another.
        want.hardware = match ty.form_factor {
            Some(f) if ty.identifier == f.as_str() => Some(Hardware::Archetype(Archetype(f))),
            _ => Some(Hardware::Exact(ty.identifier.clone())),
        };
    }
    let out_of_service = crate::pool_runner::out_of_service(&store.state, pool_platform(req.platform));
    let mut matches: Vec<Listed> =
        devices.into_iter().filter(|d| satisfies(&want, d, &runtimes) && !out_of_service.contains(&d.id)).collect();
    // Only a device that can be put at the state the requirement names will do.
    let mut golden = None;
    let mut baselines = BTreeMap::new();
    if let Some(name) = &req.state {
        golden = state::golden(&goldens, name)?
            .filter(|g| kept.iter().any(|d| g.golden.as_ref() == Some(&d.id) && satisfies(&want, d, &runtimes)));
        let mut notes = Vec::new();
        for d in &matches {
            match state::on_device(t, &d.id, name, golden.as_ref(), &records) {
                Ok(baseline) => baselines.extend(baseline.map(|b| (d.id.clone(), b))),
                Err(e) => notes.push(format!("{}: {e}", d.id)),
            }
        }
        matches.retain(|d| baselines.contains_key(&d.id));
        if matches.is_empty() && golden.is_none() {
            return Err(state::unavailable(req, name, &join_reasons(&notes)));
        }
    }
    let golden_form_factor = golden
        .as_ref()
        .and_then(|g| kept.iter().find(|d| g.golden.as_ref() == Some(&d.id)))
        .and_then(|d| d.row["form_factor"].as_str().and_then(FormFactor::parse));
    let golden_profile = golden.as_ref().map(|g| state::golden_profile(&goldens, g));
    let made = state::made(&records);
    Ok(Look { want, runtimes, matches, golden, golden_form_factor, golden_profile, made, baselines, open_devices, in_places })
}

/// The order an open takes devices in: a pool's idle ones, the longest idle first, then the booted
/// ones, since a reuse costs no boot.
fn order(candidates: &mut [&Listed], state: &Path, platform: Platform) {
    let idle = crate::pool_runner::idle_members(state, pool_platform(platform));
    candidates.sort_by_key(|d| (idle.iter().position(|i| *i == d.id).unwrap_or(idle.len()), !d.booted));
}

/// `create`: whether the open may make a device. It may, unless it says `never`.
fn makes(p: &Value) -> Result<bool, String> {
    match p.get("create") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::String(s)) if s == "auto" => Ok(true),
        Some(Value::String(s)) if s == "never" => Ok(false),
        Some(other) => Err(refuse(Code::InvalidRequirement, format!("create is auto or never, not {other}"))),
    }
}

/// The refusal of an open with no match that has to make a device and may not.
fn may_make(within: Within<'_>, make: bool) -> Result<(), String> {
    if !make {
        return Err(refuse(Code::UnsupportedHardware, "no device meets the requirement, and `create: never` makes none"));
    }
    within.may_make()
}

/// What to make for a requirement whose matches are all held (#5918): a clone of the `golden` its
/// state names, or a new device. The error is why waiting for one of the held is all there is.
enum Another {
    Clone(String),
    New(requirement::Provision),
}

/// What to make when nothing matches at all.
fn first_of(t: &mut dyn Methods, look: &Look) -> Result<Another, String> {
    match look.golden.as_ref().and_then(|g| g.golden.clone()) {
        Some(golden) => Ok(Another::Clone(golden)),
        None => Ok(Another::New(prepare::plan(t, &look.want)?)),
    }
}

fn another(t: &mut dyn Methods, look: &Look, within: Within<'_>, make: bool) -> Result<Another, String> {
    let not = |why: &str| Err(format!("no other is made: {why}"));
    if !make {
        return not("`create` is never");
    }
    if within.may_make().is_err() {
        return not("this client may not make one");
    }
    if let Some(golden) = look.golden.as_ref().and_then(|g| g.golden.clone()) {
        return Ok(Another::Clone(golden));
    }
    if look.want.state.is_some() {
        return not("only a device that has the state will do");
    }
    if let Some(app) = look.want.apps.iter().find(|a| !prepare::is_file(a)) {
        return not(&format!("a new device may not have {app}"));
    }
    match prepare::plan(t, &look.want) {
        Ok(plan) => Ok(Another::New(plan)),
        Err(e) => not(&e),
    }
}

impl Another {
    fn form_factor(&self, look: &Look) -> Option<FormFactor> {
        match self {
            Another::Clone(_) => look.golden_form_factor.or(look.want.form_factor),
            Another::New(plan) => Some(plan.form_factor),
        }
    }
}

/// Why [`make`] gave no session.
struct NotMade {
    refusal: String,
    /// Another device may still do: the open isn't over.
    device: bool,
}

/// Makes `what` in the host's `place`, and a session on it.
fn make(
    t: &mut dyn Methods,
    open: &Opening<'_>,
    turn: &mut Turn,
    look: &Look,
    what: Another,
    mut place: crate::places::Place,
) -> Result<Value, NotMade> {
    let deadline = open.deadline;
    let failed = |refusal: String| NotMade { refusal, device: deadline.left_ms() > 0 && !crate::progress::call_canceled() };
    // Before the clone is made: a golden whose profile this simee doesn't have gives none.
    let profile = look
        .profile(open.asked.profile.as_deref(), matches!(what, Another::Clone(_)))
        .map_err(|refusal| NotMade { refusal, device: false })?;
    let mut ready = Ready { profile, ..Ready::default() };
    ready.phases.admission_wait_ms = turn.waits().then(|| deadline.now().saturating_sub(open.started_at_ms));
    turn.took(None, true);
    let started = deadline.now();
    // Before the device is there: whoever lists it finds it taken.
    place.is_for(open.session);
    let made = match &what {
        Another::Clone(golden) => state::clone(t, golden, open.session).map_err(failed)?,
        Another::New(plan) => prepare::create(t, open.req.platform, plan, open.session).map_err(failed)?,
    };
    place.is_for(&made.id);
    ready.baseline = look.golden.clone();
    ready.phases.create_ms = Some(deadline.now().saturating_sub(started));
    let target = target_of(&made, open, true);
    if lease(t, &made.id, "acquire", open.owner, open.lease_ttl_s).is_err() {
        return Err(failed(refuse(Code::DeviceCap, format!("{} was created for this session and another took it first", made.id))));
    }
    let done = if satisfies(&look.want, &made, &look.runtimes) {
        prepare::prepare(t, &target, &open.req.apps, deadline, &mut ready)
    } else {
        Err(Fail::Device(format!("`create` made a device that doesn't meet the requirement: {}", made.row)))
    };
    match done {
        Ok(()) => commit(t, open, &target, ready).map_err(|refusal| NotMade { refusal, device: false }),
        Err(fail) => {
            let left = prepare::give_back(t, &target, &ready.installed, matches!(fail, Fail::Device(_)));
            // An app file that doesn't install won't on the next device either.
            let again = !matches!(fail, Fail::Late(_) | Fail::Install(_));
            let not = failed(fail_refusal(fail, deadline, &left));
            Err(NotMade { device: not.device && again, ..not })
        }
    }
}

/// One look for a device: the session, or why there is none now.
fn attempt(t: &mut dyn Methods, open: &Opening<'_>, turn: &mut Turn, tried: &mut Vec<Tried>) -> Result<Value, Halt> {
    let (req, deadline, owner) = (open.req, open.deadline, open.owner);
    let ahead = turn.ahead()?;
    if ahead.choosing {
        return Err(Halt::Busy {
            code: Code::DeviceCap,
            why: "a session ahead is choosing its device".into(),
            devices: Vec::new(),
            another: false,
        });
    }
    // A place for one more boot, behind the boots queued ahead.
    let place = |t: &mut dyn Methods, form_factor: Option<FormFactor>, device: Option<&str>| match &ahead.boots {
        Some(why) => Err(place::Held { verdict: Verdict::Hold, by: Some(why.clone()) }),
        None => place::take(t, &open.store.state, place::Kind { platform: req.platform, form_factor }, device),
    };
    let wait_ms = |turn: &Turn| turn.waits().then(|| deadline.now().saturating_sub(open.started_at_ms));
    let mut look = look(t, open.store, req, open.within)?;
    if look.matches.is_empty() {
        may_make(open.within, open.make)?;
        let what = first_of(t, &look)?;
        let place = place(t, what.form_factor(&look), None)
            .map_err(|held| host_busy(held.verdict, &held.by.into_iter().collect::<Vec<_>>(), Vec::new()))?;
        return Ok(make(t, open, turn, &look, what, place).map_err(|not| not.refusal)?);
    }
    let mut baselines = std::mem::take(&mut look.baselines);
    let matches = &look.matches;
    let mut candidates: Vec<&Listed> =
        matches.iter().filter(|d| !look.taken(d) && !ahead.devices.contains(&d.id) && !tried.iter().any(|x| x.id == d.id)).collect();
    order(&mut candidates, &open.store.state, req.platform);
    let mut verdict = Verdict::Admit;
    let mut reasons: Vec<String> = tried.iter().map(|x| x.why.clone()).collect();
    // The refusal of a match that the undo of a canceled call has: it is free in seconds.
    let mut undoing = None;
    for d in candidates {
        if crate::progress::call_canceled() {
            return Err(refuse(Code::NotReady, "canceled").into());
        }
        if held(t, &d.id) {
            undoing = undoing.or_else(|| crate::undo::refuse(req.platform, &d.id).err());
            continue;
        }
        let mut booting = None;
        let mut profile = None;
        if !d.booted {
            let clone = baselines.get(&d.id).is_some_and(|b| b.kind == BaselineKind::Golden);
            profile = look.profile(open.asked.profile.as_deref(), clone)?;
            match place(t, d.row["form_factor"].as_str().and_then(FormFactor::parse), Some(&d.id)) {
                Ok(place) => booting = Some(place),
                Err(held) => {
                    verdict = held.verdict;
                    reasons.extend(held.by);
                    continue;
                }
            }
        }
        if lease(t, &d.id, "acquire", owner, open.lease_ttl_s).is_err() {
            undoing = undoing.or_else(|| crate::undo::refuse(req.platform, &d.id).err());
            continue;
        }
        // Its pool counts the use and unparks it. One a busy pool misses is marked by the pool's next pass.
        if let Err(e) = crate::pool_runner::assign(t, &open.store.state, &d.id, owner) {
            reasons.push(e);
        }
        let target = Target { ours: look.made.contains(&d.id), ..target_of(d, open, false) };
        let mut ready = Ready { baseline: baselines.remove(&d.id), profile, ..Ready::default() };
        ready.phases.admission_wait_ms = wait_ms(turn);
        turn.took(Some(&d.id), !d.booted);
        match prepare::prepare(t, &target, &req.apps, deadline, &mut ready) {
            Ok(()) => return Ok(commit(t, open, &target, ready)?),
            Err(fail) => {
                // Nothing of this open's is left to shut down where its boot undid itself.
                let target = prepare::Target { booted: target.booted || ready.boot_undone, ..target };
                let left = prepare::give_back(t, &target, &ready.installed, matches!(fail, Fail::Device(_)));
                let (why, app) = match fail {
                    Fail::Device(why) => (format!("{}: {why}", d.id), None),
                    Fail::MissingApp(app) => (format!("{} doesn't have {app}", d.id), Some(app)),
                    fail => return Err(fail_refusal(fail, deadline, &left).into()),
                };
                reasons.push(why.clone());
                reasons.extend(left);
                tried.push(Tried { id: d.id.clone(), why, app });
            }
        }
        drop(booting);
    }
    // Others hold every match: another is made if the host has room (#5918), else they are waited for.
    let mut room_only = false;
    if verdict == Verdict::Admit && tried.is_empty() {
        match another(t, &look, open.within, open.make) {
            // One ahead that waits for the same devices has the next one made.
            Ok(_) if matches.iter().any(|d| ahead.another.contains(&d.id)) => {
                room_only = true;
                reasons.push("no other is made: a session ahead waits for the host's room to make one".into());
            }
            Ok(what) => match place(t, what.form_factor(&look), None) {
                Ok(place) => match make(t, open, turn, &look, what, place) {
                    Ok(opened) => return Ok(opened),
                    Err(NotMade { refusal, device: false }) => return Err(refusal.into()),
                    Err(NotMade { refusal, .. }) => {
                        // The held ones may still do, and this isn't tried again: the entry names no device.
                        let why = format!("another was made and given up: {refusal}");
                        reasons.push(why.clone());
                        tried.push(Tried { id: String::new(), why, app: None });
                    }
                },
                Err(held) => {
                    room_only = true;
                    reasons.push(no_room(held));
                }
            },
            Err(why) => reasons.push(why),
        }
    }
    // The canceled call's own retry, maybe (#6214). One that waits just goes on waiting, and says so if its time ends.
    if !turn.waits()
        && verdict == Verdict::Admit
        && tried.is_empty()
        && let Some(text) = &undoing
    {
        return Err(undone_soon(text).into());
    }
    reasons.extend(undoing);
    // Those a wait may still get.
    let left: Vec<String> = matches.iter().map(|d| d.id.clone()).filter(|id| !tried.iter().any(|x| x.id == *id)).collect();
    if verdict != Verdict::Admit {
        return Err(host_busy(verdict, &reasons, left));
    }
    let waits = turn.waits() && !left.is_empty();
    if !waits && let Some(app) = tried.iter().rev().find_map(|x| x.app.clone()) {
        return Err(fail_refusal(Fail::MissingApp(app), deadline, &reasons).into());
    }
    let why = format!("every matching device is held{}", join_reasons(&reasons));
    if turn.waits() && !waits {
        return Err(refuse(Code::DeviceCap, why).into());
    }
    Err(Halt::Busy { code: Code::DeviceCap, why, devices: left, another: room_only })
}

/// Why no other device is made for a requirement whose matches are held.
fn no_room(held: place::Held) -> String {
    format!("no other is made: the host verdict is {:?}{}", held.verdict, join_reasons(&held.by.into_iter().collect::<Vec<_>>()))
}

/// The host doesn't admit a boot now.
fn host_busy(verdict: Verdict, reasons: &[String], devices: Vec<String>) -> Halt {
    let code = if verdict == Verdict::Backoff { Code::HostBackoff } else { Code::HostHold };
    Halt::Busy { code, why: format!("the host verdict is {verdict:?}{}", join_reasons(reasons)), devices, another: false }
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
        Fail::State(why) => refuse(Code::StateUnavailable, format!("{why}{notes}")),
    }
}

fn target_of<'a>(d: &'a Listed, open: &Opening<'a>, created: bool) -> Target<'a> {
    let form_factor = d.row["form_factor"].as_str().and_then(FormFactor::parse);
    Target {
        id: &d.id,
        platform: open.req.platform,
        form_factor,
        owner: open.owner,
        booted: d.booted,
        created,
        ours: created,
        device_type: d.row["device_type_id"].as_str(),
        api_level: d.row["runtime_id"].as_str().and_then(requirement::api_of),
        pools: Some(&open.store.state),
    }
}

/// What [`commit`] needs of the open besides its device.
struct Opening<'a> {
    store: &'a Store,
    req: &'a Requirement,
    session: &'a str,
    owner: &'a str,
    asked: &'a Asked,
    /// The lease's while the open runs.
    lease_ttl_s: u64,
    started_at_ms: u64,
    deadline: &'a Deadline<'a>,
    remote: Option<Remote>,
    within: Within<'a>,
    /// Whether it may make a device ([`makes`]).
    make: bool,
}

/// The devices a call may take, and whether it may make one ([`crate::WITHIN`]); `None`: any.
#[derive(Clone, Copy)]
struct Within<'a>(Option<&'a Value>);

impl Within<'_> {
    fn of(p: &Value) -> Within<'_> {
        Within(p.get(crate::WITHIN))
    }

    fn may_take(self, id: &str) -> bool {
        self.0.is_none_or(|w| w["devices"].as_array().is_some_and(|ids| ids.iter().any(|d| d == id)))
    }

    /// The refusal of a call that would have to make a device and may not.
    fn may_make(self) -> Result<(), String> {
        if self.0.is_none_or(|w| w["create"] == true) {
            return Ok(());
        }
        Err(refuse(Code::UnsupportedHardware, "no device this client may touch meets the requirement, and it may not make one"))
    }
}

/// Stores the session of a device made ready, unless the open was canceled meanwhile: nobody would know of
/// it (one with a `request_id` is asked for again). Its idle window and its client's first heartbeat run
/// from here, not from the call.
fn commit(t: &mut dyn Methods, open: &Opening<'_>, target: &Target<'_>, mut ready: Ready) -> Result<Value, String> {
    if crate::progress::call_canceled() {
        let left = prepare::give_back(t, target, &ready.installed, false);
        return Err(refuse(Code::NotReady, format!("canceled{}", join_reasons(&left))));
    }
    let held = Lease::new(target.id, target.owner, open.asked.rules);
    if let Err(e) = lease(t, target.id, "renew", target.owner, held.ttl_s()) {
        let left = prepare::give_back(t, target, &ready.installed, false);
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
        rules: open.asked.rules,
        receipt: SessionReceipt {
            session: open.session.to_owned(),
            profile: profile_key(open.req),
            owner: open.asked.owner.clone(),
            label: open.asked.label.clone(),
            acquisition: Some(Acquisition {
                admission: if reused { Admission::Reuse } else { Admission::Create },
                verdict: Some("admit".into()),
                reasons: Vec::new(),
                outcome: AcquisitionOutcome::Ready,
                started_at_ms: open.started_at_ms,
                completed_at_ms: Some(done),
                phases: ready.phases,
                baseline: ready.baseline,
                profile: ready.profile,
                earlier_profiles: ready.earlier_profiles,
                device_type: target.device_type.map(str::to_owned),
                api_level: target.api_level,
                reset_baseline: ready.reset_baseline,
            }),
            release: None,
        },
        remote: open.remote.clone(),
        device_set: if target.platform == Platform::Ios { crate::default_device_set().ok().flatten() } else { None },
        artifacts: open.asked.artifacts.clone(),
        capture: None,
        request: open.asked.request.clone(),
        heartbeat_s: open.asked.heartbeat_s,
        system_alert_policy: open.asked.system_alert_policy.clone(),
        log: Vec::new(),
        note: None,
        created: target.created,
        installed: ready.installed,
        close_reason: None,
        end: None,
    };
    // The files first: a scan that finds the record finds them too.
    let stored = open.store.live.start(open.session, &held, done).and_then(|()| open.store.update(|rs| rs.push(record.clone())));
    if let Err(e) = stored {
        open.store.live.remove(open.session);
        let left = prepare::give_back(t, target, &record.installed, false);
        return Err(format!("{e}{}", join_reasons(&left)));
    }
    watch::start();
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
    (asked, opening_ttl_s): (&Asked, u64),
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
    if let Err(e) = lease(t, &reservation.address, "acquire", &owner, opening_ttl_s) {
        let _ = provider.release(&reservation);
        // A fixed device a canceled call's undo has is free in seconds (#6214).
        if sim_core::error_detail::classify(&e).code == "device_undoing" {
            return Err(undone_soon(&e));
        }
        return Err(refuse(Code::DeviceCap, format!("{}: {e}", reservation.address)));
    }
    let mut ready = Ready::default();
    ready.phases.boot_ms = Some(started.elapsed().as_millis() as u64);
    let address = reservation.address.clone();
    let target = Target {
        id: &address,
        platform: req.platform,
        form_factor: req.form_factor,
        owner: &owner,
        booted: true,
        created: false,
        ours: false,
        device_type: None,
        api_level: None,
        pools: None,
    };
    let opened = match prepare::prepare(t, &target, &req.apps, deadline, &mut ready) {
        Ok(()) => {
            let remote = Some(Remote { provider: name.to_owned(), reservation: reservation.clone(), available: true });
            commit(
                t,
                &Opening {
                    store,
                    req,
                    session: &session,
                    owner: &owner,
                    asked,
                    lease_ttl_s: opening_ttl_s,
                    started_at_ms: now_ms,
                    deadline,
                    remote,
                    within: Within(None),
                    make: false,
                },
                &target,
                ready,
            )
        }
        Err(fail) => Err(fail_refusal(fail, deadline, &prepare::give_back(t, &target, &ready.installed, false))),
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
        "session": r.session, "state": r.state, "device": r.device, "platform": r.platform,
        "owner": r.receipt.owner.as_ref().unwrap_or(&r.owner),
        "requirement": r.requirement, "lease": {"owner": r.owner},
        "liveness": {"one_shot": r.rules.one_shot, "idle_s": r.rules.idle_ms / 1000},
        "admission": r.receipt.acquisition.as_ref().map(|a| a.admission), "receipt": r.receipt,
    });
    if !r.rules.one_shot {
        out["liveness"]["heartbeat_s"] = json!(r.heartbeat_s);
        out["liveness"]["owner_gone_s"] = json!(r.rules.owner_gone_ms / 1000);
    }
    if let Some(label) = &r.receipt.label {
        out["label"] = json!(label);
    }
    if let Some(policy) = &r.system_alert_policy {
        out["system_alert_policy"] = policy.clone();
    }
    if let Some(why) = &r.close_reason {
        out["close_reason"] = json!(why);
    }
    if let Some(c) = &r.artifacts {
        out["artifacts"] = json!({"dir": c.dir, "capture": c.capture});
    }
    for (key, value) in r.end.as_ref().and_then(Value::as_object).into_iter().flatten() {
        out[key] = value.clone();
    }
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

/// Refuses while the undo of a canceled call has the session's device ([`crate::undo`]): nobody may reset it then.
fn undone(r: &Record) -> Result<(), String> {
    if r.remote.is_some() { Ok(()) } else { crate::undo::refuse(r.platform, &r.device) }
}

/// Resets the device under the session's lease, releases the lease and marks the record closed. Of a
/// session that ended already it only says how. `_ending` is the caller's right to: nobody else ends the session meanwhile.
fn finish(
    t: &mut dyn Methods,
    store: &Store,
    providers: &mut dyn Providers,
    session: &str,
    _ending: &Ending,
    now_ms: u64,
    outcome: &str,
) -> Result<Value, String> {
    let record = store.read()?.into_iter().find(|r| r.session == session).ok_or_else(|| no_session(session))?;
    if record.state != State::Open {
        return Ok(ended::again(&record));
    }
    // It can't be reset now, so the session stays open: closed again, or ended by the next look once its time is up.
    undone(&record)?;
    let t: &mut dyn Methods = &mut InSet::one(t, record.device_set.as_deref());
    // Before the reset, which takes the apps and their logs away.
    let captured = match (&record.artifacts, &record.capture) {
        (Some(c), Some(on)) => capture::finish(t, &c.dir, &record, on, outcome == "session_close"),
        _ => capture::Captured::default(),
    };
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
    let (apps_gone, apps_left) = prepare::remove_apps(t, &record.device, &record.owner, &record.installed);
    // `reset` ran and says what it couldn't put back.
    let reason = if record.remote.is_some() { Some(Reason::Remote) } else { Reason::of(&reset, !apps_left.is_empty()) };
    let unclean = reset.as_ref().ok().filter(|r| r["clean"] == false).map(|r| json!({"missing": r["missing"], "failed": r["failed"]}));
    // Its pool takes the device back while the lease holds it: ready again, or erased, deleted or left alone.
    let pooled = match &record.remote {
        Some(_) => Ok(false),
        None => {
            use sim_core::broker::disposition::Outcome;
            let clean = reset.is_ok() && unclean.is_none() && apps_left.is_empty();
            let outcome = if clean { Outcome::Clean } else { Outcome::Dirty };
            crate::pool_runner::release(t, &store.state, &record.device, &record.owner, outcome, now_ms / 1000)
        }
    };
    let released = lease(t, &record.device, "release", &record.owner, 1).is_ok()
        // A device the pool deleted has no lease.
        || (pooled == Ok(true) && lease(t, &record.device, "status", &record.owner, 1).is_err());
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
    let mut end = json!({"released": released, "reset": record.remote.is_none() && reset.is_ok(), "clean": clean});
    if let Some(c) = &record.artifacts {
        end["artifacts"] = manifest(c, &record, captured, now_ms);
    }
    if let Some(reason) = reason {
        end["reset_reason"] = json!(reason.as_str());
    }
    if record.remote.is_none() {
        took_away(&mut end, reset.as_ref().unwrap_or(&Value::Null), apps_gone);
    }
    if let Some(unclean) = unclean {
        end["reset_left"] = unclean;
    }
    if let Err(e) = reset {
        end["reset_error"] = json!(e);
    }
    if let Err(e) = pooled {
        end["pool_error"] = json!(e);
    }
    let closed = store.update(|rs| {
        let r = rs.iter_mut().find(|r| r.session == session)?;
        r.state = State::Closed;
        r.end = Some(end);
        r.close_reason = Some(outcome.to_owned());
        r.receipt.release = Some(receipt);
        Some(r.clone())
    })?;
    store.live.remove(session);
    closed.as_ref().map(record_json).ok_or_else(|| format!("session `{session}` vanished from the store"))
}

/// What the close took off the device, so its caller needn't ask a device that is no longer its own (#5587): the
/// reset's lists, with the apps the open installed that went after it.
fn took_away(end: &mut Value, reset: &Value, apps_gone: Vec<String>) {
    let mut uninstalled: Vec<Value> = reset["uninstalled"].as_array().cloned().unwrap_or_default();
    uninstalled.extend(apps_gone.into_iter().map(Value::from));
    end["uninstalled"] = json!(uninstalled);
    // `files_removed: null`: nothing to compare with (no names in the baseline, or no listing now), so files may be left.
    for list in ["cleared", "failed", "files_removed"] {
        if let Some(value) = reset.get(list) {
            end[list] = value.clone();
        }
    }
}

fn no_session(session: &str) -> String {
    coded("session_not_found", format!("no session `{session}`: `sessions` lists them"))
}

/// Writes the session's `manifest.json`, and says where.
fn manifest(c: &artifacts::Config, r: &Record, captured: capture::Captured, now_ms: u64) -> Value {
    let opened = r.receipt.acquisition.as_ref().map_or(0, |a| a.started_at_ms);
    let written = artifacts::build(&c.dir, &r.session, &r.device, opened, now_ms, captured.incidents).and_then(|mut m| {
        m.warnings = captured.warnings;
        artifacts::write(&c.dir, &m).map(|path| (m, path))
    });
    match written {
        Ok((m, path)) => {
            let mut out = json!({"dir": c.dir, "manifest": path, "files": m.files.len(), "incidents": m.incidents.len()});
            if !m.warnings.is_empty() {
                out["warnings"] = json!(m.warnings);
            }
            out
        }
        Err(e) => json!({"dir": c.dir, "error": e}),
    }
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
    let ending = store.live.end(session);
    finish(t, &store, providers, session, &ending, now_ms, "session_close")
}

/// `session_heartbeat`: the session's client is alive. It doesn't move the idle window.
fn heartbeat(state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    let session = str_param(p, "session").ok_or("missing `session`: session_heartbeat needs the session its client holds")?;
    let store = Store::new(state);
    if !store.live.heartbeat(session, now_ms) {
        let record = store.read()?.into_iter().find(|r| r.session == session);
        match record {
            None => return Err(format!("session_ended: no session `{session}`: `sessions` lists them")),
            Some(r) if r.state != State::Open => {
                let why = r.close_reason.map(|w| format!(" ({w})")).unwrap_or_default();
                return Err(format!("session_ended: session `{session}` was released{why}: open another with `session_open`"));
            }
            // Open, from before sessions had these files: `recover` makes them.
            Some(_) => {}
        }
    }
    watch::start();
    Ok(json!({"session": session}))
}

/// Notes a call that carries a session's `owner`, in flight until the returned value drops. Refused
/// while the session is being released. A heartbeat isn't a call: it leaves the idle window alone.
pub(crate) fn enter(method: &str, p: &Value) -> Result<Option<InCall<'static>>, String> {
    let Some(session) = p.get("owner").and_then(Value::as_str).and_then(|o| o.strip_prefix(OWNER)) else { return Ok(None) };
    if method == "session_heartbeat" {
        return Ok(None);
    }
    let Some(state) = crate::state_dir() else { return Ok(None) };
    let call = Live::new(&state).enter(session, &unix_now_ms, &crate::lease::keep_session)?;
    if call.is_some() {
        watch::start();
    }
    Ok(call)
}

/// After a call that failed: when it carried a session's `owner` and says its device isn't there, the
/// open sessions' devices are looked at, so a lost one ends its session (and the session's token) now
/// and not when its idle window is over, which a client that tries again would keep moving.
pub(crate) fn after_failed(t: &mut dyn Methods, p: &Value, error: &str) {
    if p.get("owner").and_then(Value::as_str).is_some_and(|o| o.starts_with(OWNER))
        && let Some(state) = crate::state_dir()
    {
        look_after(t, &Store::new(&state), error);
    }
}

fn look_after(t: &mut dyn Methods, store: &Store, error: &str) {
    let code = sim_core::error_detail::classify(error).code;
    if matches!(code, "device_lost" | "device_not_booted" | "device_not_found") {
        feed::look(t, store);
    }
}

/// Releases sessions on time in this process from now on (a server's; [`watch`]).
pub(crate) fn watch_sessions() {
    watch::start();
}

/// `session_status` (#5478): one session as it stands, by its id or the `request_id` that opened it.
pub(crate) fn status(t: &mut dyn Methods, state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    let request = Request::read(p)?;
    let wanted = |r: &Record| match (str_param(p, "session"), &request) {
        (Some(session), None) => r.session == session,
        (None, Some(q)) => r.request.as_ref().is_some_and(|had| had.key == q.key),
        _ => false,
    };
    if str_param(p, "session").is_some() == request.is_some() {
        return Err("give one of `session` and `request_id`".into());
    }
    let store = Store::new(state);
    // Read first: an open under way that ends between the two looks is found by the second.
    let opening = request.as_ref().is_some_and(|q| q.opening(state));
    recover(t, &store, &mut host::Configured::load(state), now_ms)?;
    match store.read()?.iter().find(|r| wanted(r)) {
        Some(r) => Ok(record_json(r)),
        None if opening => Ok(json!({"state": "opening"})),
        None => {
            Err(str_param(p, "session")
                .map_or_else(|| coded("session_not_found", "no session was opened with this request_id"), no_session))
        }
    }
}

/// `sessions`.
pub(crate) fn list(t: &mut dyn Methods, state: &Path, p: &Value, now_ms: u64) -> Result<Value, String> {
    list_with(t, state, &mut host::Configured::load(state), p, now_ms)
}

fn list_with(t: &mut dyn Methods, state: &Path, providers: &mut dyn Providers, p: &Value, now_ms: u64) -> Result<Value, String> {
    let pick = Pick::read(p)?;
    let store = Store::new(state);
    recover(t, &store, providers, now_ms)?;
    let records = store.read()?;
    if let Some(session) = pick.session.as_ref().filter(|s| !records.iter().any(|r| r.session == **s)) {
        return Err(no_session(session));
    }
    Ok(json!({"sessions": records.iter().filter(|r| pick.takes(r)).map(record_json).collect::<Vec<_>>()}))
}

/// The devices of the platforms `open` has local ones on.
fn list_for(t: &mut dyn Methods, open: &[&Record]) -> Result<Vec<Listed>, String> {
    let mut listed = Vec::new();
    for platform in [Platform::Android, Platform::Ios] {
        if open.iter().any(|r| r.platform == platform && r.remote.is_none()) {
            listed.extend(list_devices(t, platform)?);
        }
    }
    Ok(listed)
}

/// Whether the session's device is off because its emulator went away without being stopped: the
/// listing leaves an incident of that (#2469). One that somebody shut down has none, and may boot again.
fn exited(store: &Store, r: &Record, found: Option<&Listed>) -> bool {
    use sim_core::broker::incident_store::{DIR, IncidentDir};
    found.is_some_and(|d| !d.booted)
        && IncidentDir::new(store.state.join(DIR))
            .list(Some(&r.device), Some(1))
            .is_ok_and(|all| all.iter().any(|i| i.observed_at_ms >= opened_ms(r)))
}

/// Whether the session's local device is there: listed, or in an iOS device set this command doesn't
/// list: the session's own (#6070), or the namespace's other one, which an older simee uses (#6026).
fn there(store: &Store, r: &Record, found: Option<&Listed>) -> bool {
    let own = || r.device_set.as_ref().is_some_and(|set| sim_core::namespace::in_set(Path::new(set), &r.device));
    found.is_some() || (r.platform == Platform::Ios && (own() || sim_core::namespace::has_device(&store.state, &r.device)))
}

/// Whether the session's local device is lost.
fn gone(store: &Store, r: &Record, listed: &[Listed]) -> bool {
    let found = listed.iter().find(|d| d.id == r.device);
    !there(store, r, found) || exited(store, r, found)
}

/// Runs the recovery decisions over the store's open sessions and the devices the table lists:
/// reattaches a live device, fails a session whose device is gone, closes one whose time is up and
/// that has no call in flight. Closed sessions past the retention are dropped.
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
    store.live.sweep(&open.iter().map(|r| r.session.as_str()).collect::<Vec<_>>(), now_ms);
    if open.is_empty() {
        return Ok(());
    }
    for r in &open {
        // One opened before sessions had these files.
        if store.live.seen(&r.session).is_none() {
            store.live.start(&r.session, &Lease::new(&r.device, &r.owner, r.rules), store.seen(r).call_ms)?;
        }
    }
    let since = watch::since();
    let lapsed = |r: &Record| lapse(r.rules, store.seen(r), since, now_ms);
    let listed = list_for(t, &open)?;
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
                liveness: Liveness::Session { lapse: lapsed(r) },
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
                    None => (there(store, r, found), found.is_some_and(|d| d.booted)),
                };
                DeviceRow {
                    id: r.device.clone(),
                    exists,
                    booted,
                    exited_unclean: r.remote.is_none() && exited(store, r, found),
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
        let Action::BeginRelease { lease: session, .. } = action else { continue };
        if failed.contains(&session.as_str()) {
            continue;
        }
        // No claim: a call is in flight, or another process ends the session.
        let Some(ending) = store.live.claim(session) else { continue };
        // Looked at again with the claim held: a call may have come and gone, or the session ended.
        let Some(r) = store.read()?.into_iter().find(|r| &r.session == session && r.state == State::Open) else { continue };
        let Some(why) = lapsed(&r) else { continue };
        if undone(&r).is_err() {
            continue;
        }
        let why = match why {
            Lapse::Idle => "idle_timeout",
            Lapse::OwnerGone => "owner_lapsed",
        };
        // It ends as a close would end it.
        finish(t, store, providers, session, &ending, now_ms, why)?;
    }
    for r in store.read()?.iter().filter(|r| r.state == State::Open) {
        let t: &mut dyn Methods = &mut InSet::one(t, r.device_set.as_deref());
        // Reattach: the lease table may have lost the session's lease (a restart of the table). Not
        // for a session whose time is up, which another process may be releasing.
        if lapsed(r).is_some() || held(t, &r.device) {
            continue;
        }
        // Not while it is being closed either: its lease was just released.
        let Some(_paused) = store.live.pause(&r.session) else { continue };
        if store.read()?.iter().any(|now| now.session == r.session && now.state == State::Open) {
            let taken = lease(t, &r.device, "acquire", &r.owner, Lease::new(&r.device, &r.owner, r.rules).ttl_s());
            if taken.is_ok() {
                store.update(|rs| {
                    if let Some(r) = rs.iter_mut().find(|now| now.session == r.session) {
                        r.note = Some(Kind::Recovered);
                    }
                })?;
            }
        }
    }
    Ok(())
}

/// The session's device is gone: its receipt ends as destroyed and the lease, if any, is let go.
fn fail(t: &mut dyn Methods, store: &Store, providers: &mut dyn Providers, session: &str, now_ms: u64) -> Result<(), String> {
    let record = store.update(|rs| {
        let r = rs.iter_mut().find(|r| r.session == session && r.state == State::Open)?;
        r.state = State::Failed;
        r.close_reason = Some("device_lost".into());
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
        r.end = Some(json!({"released": true, "reset": false, "clean": false, "reset_reason": Reason::DeviceGone.as_str()}));
        Some(r.clone())
    })?;
    if let Some(r) = record {
        note_lost(store, &r, now_ms);
        store.live.remove(&r.session);
        let t: &mut dyn Methods = &mut InSet::one(t, r.device_set.as_deref());
        let _ = lease(t, &r.device, "release", &r.owner, 1);
        if let Some(c) = &r.artifacts {
            let left = capture::lost(t, &c.dir, &r, &r.capture.clone().unwrap_or_default(), now_ms);
            let left = manifest(c, &r, left, now_ms);
            store.update(|rs| {
                if let Some(end) = rs.iter_mut().find(|now| now.session == r.session).and_then(|r| r.end.as_mut()) {
                    end["artifacts"] = left;
                }
            })?;
        }
        if let Some(remote) = &r.remote {
            // The hosted device is gone, but its reservation may still cost: give it back.
            let _ = release_remote(providers, remote);
        }
    }
    Ok(())
}

pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let state = crate::state_dir().ok_or(NO_STATE)?;
    match method {
        "session_open" => {
            // An unusable set fails the calls that reach the simulators, with its reason.
            let set = crate::methods::environment_set(s).ok().flatten();
            make_own_set(&state, set.as_deref(), p)?;
            open(s, &state, p, unix_now_ms())
        }
        "requirement_resolve" => {
            let set = crate::methods::environment_set(s).ok().flatten();
            resolve::resolve(s, &state, p, set.is_some_and(|set| lacks_own_set(&state, &set, p)))
        }
        "session_close" => close(s, &state, p, unix_now_ms()),
        "session_heartbeat" => heartbeat(&state, p, unix_now_ms()),
        // The front with the MCP listener answers it (`crate::mcp_front`): here there is none.
        "session_token" if str_param(p, "session").is_none() => {
            Err("missing `session`: session_token needs the session the token is for".into())
        }
        "session_token" => Err(refuse(
            Code::InvalidRequirement,
            "`session_token` is answered by the server whose MCP listener serves the session: `simee serve --mcp-http ADDR` or `simee mcp --http`",
        )),
        "session_status" => status(s, &state, p, unix_now_ms()),
        "session_watch" => feed::call(s, &Store::new(&state), p),
        "sessions" => list(s, &state, p, unix_now_ms()),
        other => Err(format!("unknown session method `{other}`")),
    }
}

pub(crate) mod alerts;
pub(crate) mod asked;
mod capture;
mod ended;
mod feed;
mod host;
mod live;
mod place;
mod prepare;
mod queue;
mod request;
mod resolve;
pub(crate) mod saved;
mod state;
#[cfg(test)]
mod tests;
mod watch;
