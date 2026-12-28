//! Parked devices' ledgers, the sweeper, and what a call does to a parked device (#653): the part
//! of `park` and `unpark` that isn't the simulator's. The pure logic is `sim_core::park`; the iOS
//! backend (`ios/park.rs`) gives it the host's processes ([`Tree`]) and the device's readiness.
//!
//! A ledger is `<simee state>/parked/<UDID>.json` ([`crate::state_dir`]), written under the file's
//! lock, so any simee process (the CLI, a server, the next server) can unpark what another
//! parked. While any ledger exists, a long-running process (`simee serve`, `simee mcp`) runs a
//! sweeper that stops the jobs `launchd_sim` starts in parked devices, every [`SWEEP_EVERY`].
//!
//! In one process, a `park` never freezes a call in flight: every call that needs its device's
//! processes running boards [`BOARD`] for its duration, a park is refused while one on its device
//! is aboard, and a call that boards while a park runs waits for it, then unparks.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::park::{self, Before, Ledger, MAX_PASSES, PARKED_DIR, Proc, Unparked, ledger_file};
use sim_core::platform::Platform;

/// How often the sweeper stops new descendants of parked devices: `launchd_sim` started 2 jobs in
/// 60 minutes on iOS 27.2 (#474's research), each running until the next sweep.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// Passes a sweep makes: one finds the new jobs, the next none.
const SWEEP_PASSES: usize = 3;
/// The longest a call waits for a park in this process to finish before it goes ahead (a park's
/// passes take milliseconds; this bounds a stuck one).
const PARK_WAIT: Duration = Duration::from_secs(60);

/// Passes a park makes checking calls aboard outside the board's lock before it checks what
/// boarded meanwhile under it ([`Board::begin_park`]).
const UNLOCKED_PASSES: usize = 3;

/// Where ledgers live: `<simee state>/parked`.
pub(crate) fn default_dir() -> Result<PathBuf, String> {
    crate::state_dir()
        .map(|d| d.join(PARKED_DIR))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

/// The ledgers in one directory.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    dir: PathBuf,
}

impl Store {
    pub(crate) fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// The store under simee's state directory.
    pub(crate) fn default_store() -> Result<Store, String> {
        default_dir().map(Store::at)
    }

    fn file(udid: &str) -> Result<String, String> {
        ledger_file(udid).ok_or_else(|| format!("`{udid}` is not a UDID"))
    }

    /// Holds `udid`'s ledger for this caller: a park, a sweep and an unpark of one device never
    /// interleave.
    pub(crate) fn lock(&self, udid: &str) -> Result<sim_android::StateLock, String> {
        sim_android::StateLock::take(&self.dir, &Store::file(udid)?)
    }

    /// `udid`'s ledger, `None` when it isn't parked. A file that can't be parsed is an error: it
    /// may name stopped processes, so it is never dropped silently.
    pub(crate) fn read(&self, udid: &str) -> Result<Option<Ledger>, String> {
        let path = self.dir.join(Store::file(udid)?);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Saves `ledger` (take its [`Store::lock`] first).
    pub(crate) fn write(&self, ledger: &Ledger) -> Result<(), String> {
        let text = serde_json::to_string(ledger).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        sim_android::write_state_file(&self.dir, &Store::file(&ledger.udid)?, Some(&text))
    }

    /// Removes `udid`'s ledger (take its [`Store::lock`] first).
    pub(crate) fn remove(&self, udid: &str) -> Result<(), String> {
        sim_android::write_state_file(&self.dir, &Store::file(udid)?, None)
    }

    /// The UDIDs with a ledger.
    pub(crate) fn udids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_owned))
            .filter(|udid| ledger_file(udid).is_some())
            .collect();
        out.sort();
        out
    }

    /// Whether any device has a ledger: one directory read, the check every device method and
    /// `devices` make first (no directory, the usual case, is one failed `open`).
    pub(crate) fn any(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return false };
        entries.flatten().any(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).is_some_and(|u| ledger_file(u).is_some()))
    }

    #[cfg(test)]
    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Whether any device is parked, by its ledger (iOS) or its record (Android, `android_park`).
pub(crate) fn any_parked() -> bool {
    Store::default_store().is_ok_and(|s| s.any()) || crate::android_park::any_parked()
}

/// The host's processes as parking needs them: the table and signals ([`park::Host`]), and where
/// a device's tree starts. libproc on macOS (`ios/park.rs`), a fake table in the tests.
pub(crate) trait Tree: park::Host {
    /// The device's running `launchd_sim` (found by its name and a command line that names
    /// `udid`), with its start time; `None` when the device isn't running.
    fn root(&mut self, udid: &str) -> Option<Proc>;

    /// Whether `p` is still the device's running `launchd_sim`: its start time, name and command
    /// line. What a sweep checks before it trusts a ledger's root.
    fn is_root(&mut self, udid: &str, p: Proc) -> bool {
        self.root(udid) == Some(p)
    }
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn ms(since: Instant) -> f64 {
    crate::settle::round(since.elapsed().as_secs_f64() * 1000.0)
}

/// `boot_many`'s `park_spare` (iOS and Android): how many of the devices, counted from the end of
/// the list, to park once they settle (at most all of them).
pub(crate) fn park_spare(p: &Value, devices: usize) -> Result<usize, String> {
    match p.get("park_spare") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => match v.as_u64() {
            Some(n) if n as usize <= devices => Ok(n as usize),
            Some(n) => Err(format!("park_spare is {n}, more than the {devices} devices given")),
            None => Err(format!("park_spare must be a whole number of devices, not {v}")),
        },
    }
}

/// Parks (with `park`) the last `n` of `results`' devices that booted and settled, putting each
/// park's result (`parked`) or why it failed (`park_error`) in its entry; returns how many parked.
///
/// A spare parks as soon as it settles, deliberately, not after the post-boot deferred burst
/// (about 10 minutes after boot): `boot_many` returns with its spares at about 0 CPU, and the
/// burst lands in the first lease's unpark, whose readiness wait absorbs it (docs/farm.md
/// "Parking spares" says so, and how to park later instead).
pub(crate) fn park_spares(results: &mut [Value], n: usize, mut park: impl FnMut(&str) -> Result<Value, String>) -> usize {
    let first = results.len().saturating_sub(n);
    let mut parked = 0;
    for r in &mut results[first..] {
        if r["settled"] != json!(true) {
            let why = if r.get("error").is_some() { "didn't boot, so not parked" } else { "not settled, so not parked" };
            r["park_error"] = json!(why);
            continue;
        }
        let Some(udid) = r["device"].as_str().map(str::to_owned) else { continue };
        match park(&udid) {
            Ok(done) => {
                r["parked"] = done;
                parked += 1;
            }
            Err(e) => r["park_error"] = json!(e),
        }
    }
    parked
}

/// Stops the tree of the booted device `udid`, recording it in its ledger (a ledger of an earlier
/// boot is replaced). A park that fails after stopping anything continues what it stopped
/// (`sim_core::park::park`) and leaves no ledger that names nothing.
pub(crate) fn park_device<T: Tree>(t: &mut T, store: &Store, udid: &str) -> Result<Value, String> {
    let root = t.root(udid).ok_or_else(|| format!("no launchd_sim for {udid}; is the device booted?"))?;
    let started = Instant::now();
    let _lock = store.lock(udid)?;
    let mut ledger = match store.read(udid)? {
        Some(l) if l.root == root => l,
        _ => Ledger::new(udid, root, now_s()),
    };
    let parked = match park::park(t, &mut ledger, MAX_PASSES, |l| store.write(l)) {
        Ok(parked) => parked,
        Err(e) => {
            if ledger.stopped.is_empty() {
                let _ = store.remove(udid);
            }
            return Err(format!("{udid} wasn't parked: {e}"));
        }
    };
    let stop_ms = ms(started);
    if ledger.stopped.is_empty() {
        store.remove(udid)?;
        let why = if parked.errors.is_empty() { "its launchd_sim runs no processes".to_owned() } else { parked.errors.join("; ") };
        return Err(format!("nothing of {udid} was stopped: {why}"));
    }
    let mut r = json!({"device": udid, "stopped": parked.stopped, "procs": ledger.stopped.len(), "passes": parked.passes,
        "gone": parked.gone, "stop_ms": stop_ms});
    if !parked.errors.is_empty() {
        r["errors"] = json!(parked.errors);
    }
    Ok(r)
}

/// Continues `udid`'s tree and removes its ledger: the ledger's processes when its root is the
/// device's running `launchd_sim`, then any descendant of that `launchd_sim` still stopped (a lost
/// ledger, or one of an earlier boot). A ledger whose root isn't the device's `launchd_sim` (the
/// device rebooted, or the file isn't this device's) is never trusted: `stale_record` says so,
/// and only the running tree is continued. `parked` says whether there was anything to continue.
pub(crate) fn unpark_device<T: Tree>(t: &mut T, store: &Store, udid: &str) -> Result<Value, String> {
    let lock = store.lock(udid)?;
    let ledger = store.read(udid)?;
    let current = t.root(udid);
    let started = Instant::now();
    let trusted = ledger.as_ref().filter(|l| current == Some(l.root));
    let mut u = trusted.map(|l| park::unpark(t, l)).unwrap_or_default();
    if let Some(root) = current {
        // What the ledger's pass left stopped (or everything, with no ledger to trust).
        let strays: Unparked = park::unpark(t, &Ledger::new(udid, root, 0));
        u.continued += strays.continued;
        u.recovered += strays.recovered;
        u.errors.extend(strays.errors);
    }
    let cont_ms = ms(started);
    if ledger.is_some() {
        store.remove(udid)?;
    }
    drop(lock);
    let mut r = json!({"device": udid, "parked": trusted.is_some() || u.recovered > 0, "continued": u.continued,
        "recovered": u.recovered, "gone": u.gone, "skipped": u.skipped, "cont_ms": cont_ms,
        "parked_s": trusted.map(|l| now_s().saturating_sub(l.since_s))});
    if ledger.is_some() && trusted.is_none() {
        r["stale_record"] = json!(true);
    }
    if !u.errors.is_empty() {
        r["errors"] = json!(u.errors);
    }
    Ok(r)
}

/// One sweep of `udid`'s ledger: stops what its `launchd_sim` started since. A ledger whose root
/// isn't the device's running `launchd_sim` any more (the device shut down or rebooted, or the
/// file names another process) is removed, and nothing is signaled.
pub(crate) fn sweep_device<T: Tree>(t: &mut T, store: &Store, udid: &str) -> Result<(), String> {
    let _lock = store.lock(udid)?;
    let Some(mut ledger) = store.read(udid)? else { return Ok(()) };
    if !t.is_root(udid, ledger.root) {
        return store.remove(udid);
    }
    park::park(t, &mut ledger, SWEEP_PASSES, |l| store.write(l)).map(drop)
}

/// How many of `udid`'s running tree are still in state T: readiness requires none.
pub(crate) fn still_stopped<T: Tree>(t: &mut T, udid: &str) -> usize {
    t.root(udid).map_or(0, |root| park::state(&t.table(), root.pid).stopped)
}

/// What a call did about its device being parked, before it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Prior {
    /// Not parked, or a method that never looks.
    Untouched,
    /// Parked, and left so: the method answers from the host (`sim_core::park::Before::Answer`),
    /// and its result says `parked: true`.
    Parked,
    /// Parked, and continued first; `wait`: the method waits for readiness.
    Unparked { wait: bool },
    /// [`Prior::Unparked`], and the unpark didn't finish cleanly (a clock not stepped, a readiness
    /// wait that ran out): the calling method's result carries `warning`.
    UnparkedWith { wait: bool, warning: String },
}

/// Why a call that mustn't unpark (`passive`: an MCP resource read or subscription, the server's
/// own lookups) is refused on a parked device.
fn parked_refusal(udid: &str, method: &str) -> String {
    format!(
        "{udid} is parked, and `{method}` needs it running: this read never unparks a device (an MCP resource or subscription leaves \
         it parked). Call the `{method}` tool, or `unpark` it first"
    )
}

/// Before `method` runs on `udid`: what `sim_core::park::before` says, for a device with a ledger.
/// A method that reaches the device continues it first, unless the call is `passive`, which is
/// refused instead. The caller waits for readiness ([`Prior::Unparked`]'s `wait`). A read the host
/// answers says `parked` only while the ledger's root is still the device's running `launchd_sim`:
/// a stale ledger (the device shut down or rebooted outside simee, with no sweeper to drop it) is
/// removed instead, and nothing is signaled.
///
/// A call that would wake a parked device is first put to `refuse`, which says whether its
/// parameters alone refuse it (`crate::refuse_early`): a refused call leaves the device parked, its
/// ledger as it was, and says nothing of an unpark (#4541).
pub(crate) fn before_call<T: Tree>(
    t: &mut T,
    store: &Store,
    udid: &str,
    method: &str,
    passive: bool,
    refuse: &dyn Fn() -> Result<(), String>,
) -> Result<Prior, String> {
    let before = park::before(method);
    if before == Before::Nothing {
        return Ok(Prior::Untouched);
    }
    let ledger = match store.read(udid) {
        Ok(None) => return Ok(Prior::Untouched),
        Ok(Some(l)) => Some(l),
        Err(_) => None,
    };
    match before {
        Before::Answer => match ledger {
            Some(l) if !t.is_root(udid, l.root) => {
                drop_stale(t, store, udid);
                Ok(Prior::Untouched)
            }
            _ => Ok(Prior::Parked),
        },
        _ if passive => Err(parked_refusal(udid, method)),
        _ => {
            refuse()?;
            unpark_device(t, store, udid).map_err(|e| format!("{udid} is parked and couldn't be unparked for `{method}`: {e}"))?;
            Ok(Prior::Unparked { wait: before == Before::Ready })
        }
    }
}

/// Whether a read the host answers (`info`) must leave `udid` alone because it is parked, from its
/// ledger alone (#4188): one file read, never the device. A ledger that can't be read counts, as
/// in [`before_call`] (it may name stopped processes); a stale one [`before_call`] has dropped by
/// then.
pub(crate) fn parked_by_ledger(store: &Store, udid: &str) -> bool {
    !matches!(store.read(udid), Ok(None))
}

/// Removes `udid`'s ledger when, under its lock, its root still isn't the device's running
/// `launchd_sim` (what a sweep does; a park that replaced it meanwhile is kept). Best effort: a
/// ledger that can't be removed now is the next sweep's or unpark's.
fn drop_stale<T: Tree>(t: &mut T, store: &Store, udid: &str) {
    let Ok(_lock) = store.lock(udid) else { return };
    if let Ok(Some(l)) = store.read(udid)
        && !t.is_root(udid, l.root)
    {
        let _ = store.remove(udid);
    }
}

/// A call in flight on a device, as it named it: looked up when a park asks, unless the call has
/// found its device by then ([`found`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flight {
    pub method: String,
    /// The `device` parameter (`booted` when it gave none).
    pub query: String,
    /// The call's iOS device set (`None`: the default set).
    pub set: Option<String>,
    /// The call's `platform` parameter: a device of the other platform isn't its.
    pub platform: Option<Platform>,
    /// The AVD home the call looks its device up in: `booted` there is no device of another home.
    pub avd_home: PathBuf,
    /// The device the call found, by platform and exact id. What `query` names can change while the
    /// call runs (`booted` is another device, or several, once a second one boots); this can't.
    pub device: Option<(Platform, String)>,
}

impl Flight {
    /// Whether the call is on the device `id` of `platform`: the one it found, else what `named`
    /// says of its query.
    pub(crate) fn is_on(&self, platform: Platform, id: &str, named: impl FnOnce(&Flight) -> bool) -> bool {
        if self.platform.is_some_and(|p| p != platform) {
            return false;
        }
        match &self.device {
            Some((p, found)) => *p == platform && found.eq_ignore_ascii_case(id),
            None => named(self),
        }
    }
}

thread_local! {
    /// This thread's calls aboard [`BOARD`], outermost first (a call may make others): their ids
    /// and queries.
    static ABOARD_HERE: RefCell<Vec<(u64, String)>> = const { RefCell::new(Vec::new()) };
}

/// The call this thread is running looked `query` up and found the device `id`: a park from now on
/// goes by that, not by what `query` names by then. Nothing for any other query (a second device
/// the call looks up), or once the call's device is known.
pub(crate) fn found(platform: Platform, query: &str, id: &str) {
    let Some(call) = ABOARD_HERE.with_borrow(|a| a.last().filter(|(_, q)| q == query).map(|(call, _)| *call)) else { return };
    if let Some(f) = BOARD.lock().aboard.get_mut(&call) {
        f.device.get_or_insert_with(|| (platform, id.to_owned()));
    }
}

#[derive(Default)]
struct Flights {
    next: u64,
    aboard: BTreeMap<u64, Flight>,
    /// Parks running now.
    parking: usize,
}

/// The calls in flight in this process that need their device running, and the parks running:
/// what keeps a `park` from freezing a call midway.
pub(crate) struct Board {
    flights: Mutex<Flights>,
    changed: Condvar,
}

/// This process's board.
pub(crate) static BOARD: Board = Board::new();

impl Board {
    pub(crate) const fn new() -> Board {
        Board { flights: Mutex::new(Flights { next: 0, aboard: BTreeMap::new(), parking: 0 }), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Flights> {
        self.flights.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a call in flight until the guard drops. While a park runs, waits (up to `wait`) for
    /// it to finish first, so the call then finds the device's ledger and unparks it.
    pub(crate) fn board(&self, flight: Flight, wait: Duration) -> Boarded<'_> {
        let deadline = Instant::now() + wait;
        let mut f = self.lock();
        while f.parking > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            f = self.changed.wait_timeout(f, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        f.next += 1;
        let id = f.next;
        f.aboard.insert(id, flight);
        Boarded { board: self, id }
    }

    /// Starts a park, unless a call that `names` the device is in flight: then `Err` says which
    /// ("busy: ..."). Calls that board meanwhile wait until the guard drops. `names` (which may
    /// resolve a device name, a listing) runs outside the board's lock, so boarding never stalls
    /// on it; the park starts only once every call aboard has been checked under the lock, so no
    /// call can board between the check and the park.
    pub(crate) fn begin_park(&self, mut names: impl FnMut(&Flight) -> bool) -> Result<Parking<'_>, String> {
        let mut checked: BTreeMap<u64, bool> = BTreeMap::new();
        let mut f = self.lock();
        for _ in 0..UNLOCKED_PASSES {
            let unchecked: Vec<(u64, Flight)> =
                f.aboard.iter().filter(|(id, _)| !checked.contains_key(id)).map(|(id, fl)| (*id, fl.clone())).collect();
            if unchecked.is_empty() {
                break;
            }
            drop(f);
            for (id, fl) in unchecked {
                checked.insert(id, names(&fl));
            }
            f = self.lock();
        }
        // Calls still boarding after those passes (a busy server) are checked under the lock, so
        // a park never chases them indefinitely.
        let late: Vec<u64> = f.aboard.keys().filter(|id| !checked.contains_key(id)).copied().collect();
        for id in late {
            checked.insert(id, names(&f.aboard[&id]));
        }
        let mut busy: Vec<&str> =
            f.aboard.iter().filter(|(id, _)| checked.get(id) == Some(&true)).map(|(_, fl)| fl.method.as_str()).collect();
        if !busy.is_empty() {
            busy.sort_unstable();
            busy.dedup();
            return Err(format!(
                "busy: {} running on it in this process, and parking would freeze {}; park it once {} done",
                busy.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", "),
                if busy.len() == 1 { "it" } else { "them" },
                if busy.len() == 1 { "it is" } else { "they are" },
            ));
        }
        f.parking += 1;
        Ok(Parking { board: self })
    }

    #[cfg(test)]
    fn aboard(&self) -> usize {
        self.lock().aboard.len()
    }

    /// Whether a call of `method` on `query` is aboard.
    #[cfg(test)]
    pub(crate) fn flying(&self, method: &str, query: &str) -> bool {
        self.lock().aboard.values().any(|f| f.method == method && f.query == query)
    }
}

/// A call aboard [`Board`]: it leaves when dropped.
pub(crate) struct Boarded<'a> {
    board: &'a Board,
    id: u64,
}

impl Drop for Boarded<'_> {
    fn drop(&mut self) {
        self.board.lock().aboard.remove(&self.id);
        self.board.changed.notify_all();
    }
}

/// A call aboard [`BOARD`] that this thread runs, so [`found`] can say which device it is on.
pub(crate) struct Call {
    boarded: Boarded<'static>,
}

/// [`Board::board`] on [`BOARD`], for the call this thread is about to run.
pub(crate) fn board_call(method: &str, query: &str, set: Option<String>, platform: Option<Platform>, avd_home: &Path) -> Call {
    let flight = Flight { method: method.to_owned(), query: query.to_owned(), set, platform, avd_home: avd_home.to_owned(), device: None };
    let boarded = BOARD.board(flight, PARK_WAIT);
    ABOARD_HERE.with_borrow_mut(|a| a.push((boarded.id, query.to_owned())));
    Call { boarded }
}

impl Drop for Call {
    fn drop(&mut self) {
        ABOARD_HERE.with_borrow_mut(|a| a.retain(|(id, _)| *id != self.boarded.id));
    }
}

/// A park running ([`Board::begin_park`]): calls wait for it until dropped.
pub(crate) struct Parking<'a> {
    board: &'a Board,
}

impl Drop for Parking<'_> {
    fn drop(&mut self) {
        let mut f = self.board.lock();
        f.parking = f.parking.saturating_sub(1);
        drop(f);
        self.board.changed.notify_all();
    }
}

/// One readiness probe: a call that blocks until the device answers inside, on a thread of its
/// own.
#[derive(Default)]
struct Probe {
    done: Mutex<Option<Result<(), String>>>,
    finished: Condvar,
}

/// The readiness probes running, one per device at most. The probe (an in-device call) can't be
/// canceled, so a wait that times out leaves it running; the next wait on that device joins it
/// instead of starting another, so a device that never answers holds one thread, not one per
/// call.
pub(crate) struct Probes {
    running: Mutex<BTreeMap<String, Arc<Probe>>>,
}

/// This process's probes.
pub(crate) static PROBES: Probes = Probes::new();

impl Probes {
    pub(crate) const fn new() -> Probes {
        Probes { running: Mutex::new(BTreeMap::new()) }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Probe>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits up to `timeout` for `key`'s probe: the one running, else `probe` started now on a
    /// thread of its own. Its result, or `Err` when the wait timed out (the probe goes on).
    pub(crate) fn wait(
        &'static self,
        key: &str,
        timeout: Duration,
        probe: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let running = {
            let mut map = self.lock();
            match map.get(key) {
                Some(p) => p.clone(),
                None => {
                    let p = Arc::new(Probe::default());
                    let (mine, owner) = (p.clone(), key.to_owned());
                    let spawned = std::thread::Builder::new().name("simee-unpark-ready".into()).spawn(move || {
                        let result = probe();
                        *mine.done.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                        mine.finished.notify_all();
                        let mut map = self.lock();
                        if map.get(&owner).is_some_and(|p| Arc::ptr_eq(p, &mine)) {
                            map.remove(&owner);
                        }
                    });
                    spawned.map_err(|e| e.to_string())?;
                    map.insert(key.to_owned(), p.clone());
                    p
                }
            }
        };
        let done = running.done.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, _) = running.finished.wait_timeout_while(done, timeout, |d| d.is_none()).unwrap_or_else(PoisonError::into_inner);
        match &*done {
            Some(result) => result.clone(),
            None => Err(format!("no answer within {} s (the probe goes on, and the next readiness check joins it)", timeout.as_secs())),
        }
    }

    #[cfg(test)]
    fn running(&self, key: &str) -> bool {
        self.lock().contains_key(key)
    }

    /// What holds `key`'s probe: the map and its thread, and one more for each wait on it.
    #[cfg(test)]
    fn holders(&self, key: &str) -> usize {
        self.lock().get(key).map_or(0, Arc::strong_count)
    }
}

/// Set by a long-running front end other than `simee serve` (`simee mcp`): this process outlives
/// each call, so it sweeps too.
static SWEEPS: AtomicBool = AtomicBool::new(false);
/// A sweeper thread is running in this process.
static SWEEPING: AtomicBool = AtomicBool::new(false);

/// Whether this process outlives its calls and so keeps parked devices stopped (`simee serve`,
/// `simee mcp`): a park made elsewhere (a CLI command) gets its own passes only.
pub(crate) fn sweeps() -> bool {
    crate::serving() || SWEEPS.load(Ordering::Relaxed)
}

/// This process keeps parked devices stopped while it runs (`simee mcp` calls it; `simee serve`
/// does so on its own), starting now if any device is parked.
pub fn sweep_parked() {
    SWEEPS.store(true, Ordering::Relaxed);
    start_sweeper();
}

/// Starts the sweeper unless it runs or nothing is parked; it ends when the last ledger is gone.
pub(crate) fn start_sweeper() {
    let Ok(store) = Store::default_store() else { return };
    let _ = spawn_sweeper(store, SWEEP_EVERY, &SWEEPING, crate::ios::sweep_parked);
}

/// [`start_sweeper`] over any store, pace and sweep (the tests' fake table): a thread that sweeps
/// every ledger of `store` each `every`, while `running` says one runs, and ends when the store
/// has no ledger left. `None` when one is running already or nothing is parked.
pub(crate) fn spawn_sweeper(
    store: Store,
    every: Duration,
    running: &'static AtomicBool,
    mut sweep: impl FnMut(&Store, &str) -> Result<(), String> + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    if !store.any() || running.swap(true, Ordering::AcqRel) {
        return None;
    }
    let spawned = std::thread::Builder::new().name("simee-park-sweeper".into()).spawn(move || {
        loop {
            std::thread::sleep(every);
            if !store.any() {
                running.store(false, Ordering::Release);
                // A park between the check and the flag would find a sweeper running: look again.
                if !store.any() || running.swap(true, Ordering::AcqRel) {
                    return;
                }
            }
            for udid in store.udids() {
                if let Err(e) = sweep(&store, &udid) {
                    // Stdout is `simee mcp`'s protocol: say it on stderr.
                    sim_core::serve_log::warn("sim_api", &format!("simee: sweeping parked {udid}: {e}"));
                }
            }
        }
    });
    match spawned {
        Ok(handle) => Some(handle),
        Err(_) => {
            running.store(false, Ordering::Release);
            None
        }
    }
}

/// The note a park made where nothing sweeps carries.
pub(crate) const NO_SWEEPER: &str = "parked with one park's passes: no `simee serve` (or `simee mcp`) runs the sweeper here, so a job \
                                     launchd_sim starts while parked runs until the next park or unpark; park through a server to keep it stopped";

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::park::{Row, Signal, SignalError, Start};
    use std::collections::HashSet;

    #[test]
    fn park_spare_counts_from_the_end_and_never_past_the_list() {
        assert_eq!(park_spare(&json!({}), 3), Ok(0));
        assert_eq!(park_spare(&json!({"park_spare": 2}), 3), Ok(2));
        assert_eq!(park_spare(&json!({"park_spare": 3}), 3), Ok(3));
        assert!(park_spare(&json!({"park_spare": 4}), 3).expect_err("too many").contains("more than the 3 devices"));
        assert!(park_spare(&json!({"park_spare": "two"}), 3).is_err());
        let mut results = vec![
            json!({"device": "A", "settled": true}),
            json!({"device": "B", "error": "boot failed"}),
            json!({"device": "C", "settled": false}),
        ];
        // Neither of the last two can park: one didn't boot, one didn't settle (nothing signaled).
        let mut asked = Vec::new();
        assert_eq!(
            park_spares(&mut results, 2, |u| {
                asked.push(u.to_owned());
                Ok(json!({}))
            }),
            0
        );
        assert!(asked.is_empty());
        assert_eq!(results[1]["park_error"], "didn't boot, so not parked");
        assert_eq!(results[2]["park_error"], "not settled, so not parked");
        assert!(results[0].get("park_error").is_none() && results[0].get("parked").is_none(), "the first isn't a spare");
        // Settled spares park, each with its result or its refusal (a call in flight on it).
        let mut results = vec![json!({"device": "A", "settled": true}), json!({"device": "B", "settled": true})];
        let parked =
            park_spares(&mut results, 2, |u| if u == "A" { Ok(json!({"stopped": 3})) } else { Err("busy: `launch` running on it".into()) });
        assert_eq!(parked, 1);
        assert_eq!((&results[0]["parked"]["stopped"], &results[1]["park_error"]), (&json!(3), &json!("busy: `launch` running on it")));
    }

    const UDID: &str = "8D3A5C4E-1B2F-4C6D-9E8F-0A1B2C3D4E5F";
    const ROOT: i32 = 100;

    fn start(pid: i32) -> Start {
        Start { s: 1_700_000_000 + pid as u64, us: 3 }
    }

    fn row(pid: i32, ppid: i32) -> Row {
        Row { pid, ppid, start: start(pid), stopped: false }
    }

    /// The host's processes: launchd, the device's launchd_sim (which `root` finds for [`UDID`]),
    /// a tree under it, and a host process outside it.
    struct Fake {
        rows: Vec<Row>,
        sent: Vec<(i32, Signal)>,
        /// What the launchd_sim lookup finds for [`UDID`].
        root: Option<Proc>,
        /// Pids whose SIGCONT fails (EPERM).
        refuse_cont: Vec<i32>,
    }

    impl Fake {
        fn device() -> Fake {
            Fake {
                rows: vec![row(1, 0), row(ROOT, 1), row(101, ROOT), row(102, ROOT), row(103, 101), row(300, 1)],
                sent: Vec::new(),
                root: Some(Proc { pid: ROOT, start: start(ROOT) }),
                refuse_cont: Vec::new(),
            }
        }

        fn stopped(&self) -> Vec<i32> {
            let mut v: Vec<i32> = self.rows.iter().filter(|r| r.stopped).map(|r| r.pid).collect();
            v.sort();
            v
        }
    }

    impl park::Host for Fake {
        fn table(&mut self) -> Vec<Row> {
            self.rows.clone()
        }

        fn row(&mut self, pid: i32) -> Option<Row> {
            self.rows.iter().find(|r| r.pid == pid).copied()
        }

        fn signal(&mut self, pid: i32, signal: Signal) -> Result<(), SignalError> {
            self.sent.push((pid, signal));
            if signal == Signal::Cont && self.refuse_cont.contains(&pid) {
                return Err(SignalError::Other("Operation not permitted".into()));
            }
            let r = self.rows.iter_mut().find(|r| r.pid == pid).ok_or(SignalError::Gone)?;
            r.stopped = signal == Signal::Stop;
            Ok(())
        }
    }

    impl Tree for Fake {
        fn root(&mut self, udid: &str) -> Option<Proc> {
            if udid == UDID { self.root } else { None }
        }
    }

    /// A store of its own, removed on drop.
    struct Scratch(sim_core::scratch::Scratch);

    impl Scratch {
        fn new(tag: &str) -> (Scratch, Store) {
            let dir = sim_core::scratch::Scratch::new(&format!("simee-park-{tag}"));
            let store = Store::at(dir.join(PARKED_DIR));
            (Scratch(dir), store)
        }
    }

    #[test]
    fn a_ledger_is_written_read_listed_and_removed() {
        let (_scratch, store) = Scratch::new("store");
        assert!(!store.any() && store.udids().is_empty(), "no directory yet");
        assert_eq!(store.read(UDID), Ok(None));
        let mut ledger = Ledger::new(UDID, Proc { pid: 10, start: Start { s: 1, us: 2 } }, 3);
        ledger.stopped.push(Proc { pid: 11, start: Start { s: 4, us: 5 } });
        {
            let _lock = store.lock(UDID).expect("lock");
            store.write(&ledger).expect("write");
        }
        assert!(store.any());
        assert_eq!(store.udids(), [UDID]);
        assert_eq!(store.read(&UDID.to_ascii_lowercase()), Ok(Some(ledger)));
        // A lock file, a temporary file and a stranger are never ledgers.
        std::fs::write(store.dir().join("notes.json"), "{}").expect("stranger");
        std::fs::write(store.dir().join(format!("{UDID}.json.lock")), "").expect("lock file");
        store.remove(UDID).expect("remove");
        assert!(!store.any() && store.udids().is_empty());
        store.remove(UDID).expect("removing twice is fine");
    }

    #[test]
    fn a_damaged_ledger_is_an_error_and_a_name_is_refused() {
        let (scratch, _) = Scratch::new("damaged");
        let store = Store::at(&scratch.0);
        std::fs::create_dir_all(&scratch.0).expect("dir");
        std::fs::write(scratch.0.join(format!("{UDID}.json")), "{not json").expect("write");
        assert!(store.read(UDID).is_err(), "never dropped silently");
        assert!(store.read("../../etc/passwd").is_err());
        assert!(store.lock("booted").is_err());
    }

    #[test]
    fn a_device_call_unparks_a_device_with_a_ledger_and_a_read_leaves_it_parked() {
        let (_scratch, store) = Scratch::new("before");
        let mut host = Fake::device();
        // No ledger: nothing is signaled, whatever the method.
        for m in ["launch", "info", "shutdown"] {
            assert_eq!(before_call(&mut host, &store, UDID, m, false, &|| Ok(())), Ok(Prior::Untouched), "{m}");
        }
        assert!(host.sent.is_empty());

        let parked = park_device(&mut host, &store, UDID).expect("park");
        assert_eq!((parked["stopped"].as_u64(), parked["procs"].as_u64()), (Some(3), Some(3)));
        assert_eq!(host.stopped(), [101, 102, 103]);
        host.sent.clear();

        // Reads answered from the host, and methods that never look, leave it parked.
        for m in ["info", "processes", "screen", "screenshot", "thumbnail"] {
            assert_eq!(before_call(&mut host, &store, UDID, m, false, &|| Ok(())), Ok(Prior::Parked), "{m}");
        }
        for m in ["devices", "stream_stop", "stream_status", "audio_capture_stop", "park", "unpark"] {
            assert_eq!(before_call(&mut host, &store, UDID, m, false, &|| Ok(())), Ok(Prior::Untouched), "{m}");
        }
        // A call that mustn't unpark (an MCP resource) is refused for what needs the device.
        for m in ["apps", "logs", "prefs_read", "launch"] {
            let err = before_call(&mut host, &store, UDID, m, true, &|| Ok(())).expect_err(m);
            assert!(err.contains("is parked") && err.contains(&format!("`{m}`")), "{err}");
        }
        assert_eq!(before_call(&mut host, &store, UDID, "info", true, &|| Ok(())), Ok(Prior::Parked));
        assert!(host.sent.is_empty(), "nothing was signaled: {:?}", host.sent);
        assert!(store.read(UDID).expect("read").is_some(), "still parked");

        // A device method continues the tree, removes the ledger and waits for readiness.
        assert_eq!(before_call(&mut host, &store, UDID, "launch", false, &|| Ok(())), Ok(Prior::Unparked { wait: true }));
        assert!(host.stopped().is_empty());
        assert!(host.sent.iter().all(|(p, s)| *s == Signal::Cont && [101, 102, 103].contains(p)));
        assert_eq!(store.read(UDID), Ok(None));
        assert_eq!(before_call(&mut host, &store, UDID, "launch", false, &|| Ok(())), Ok(Prior::Untouched), "once");

        // A shutdown continues without waiting.
        park_device(&mut host, &store, UDID).expect("park again");
        assert_eq!(before_call(&mut host, &store, UDID, "shutdown", false, &|| Ok(())), Ok(Prior::Unparked { wait: false }));
        assert!(host.stopped().is_empty());
    }

    /// Calls simee refuses for their parameters, one per kind of method: input, apps, settings.
    fn refused_calls() -> Vec<(&'static str, Value)> {
        vec![
            ("tap", json!({"x": 1})),
            ("type", json!({"text": "a", "mode": "keys"})),
            ("select", json!({"extent": "galaxy"})),
            ("key", json!({"usage": 4, "hold_ms": 5})),
            ("swipe", json!({"x1": 1, "y1": 1, "x2": 2, "y2": 2, "edge": "left", "display": "carplay"})),
            ("pinch", json!({"display": "carplay"})),
            ("launch", json!({"bundle_id": "dev.x", "activity": ".Main"})),
            ("uninstall", json!({})),
            ("open_url", json!({"url": "https://x.test", "route": "moon"})),
            ("location", json!({"latitude": 91, "longitude": 0})),
            ("status_bar", json!({"battery_level": 101})),
            ("exec", json!({"root": true, "program": "/bin/ls"})),
        ]
    }

    #[test]
    fn a_call_its_parameters_refuse_leaves_a_parked_device_parked() {
        use sim_core::platform::Platform;
        let (_scratch, store) = Scratch::new("refused");
        let mut host = Fake::device();
        park_device(&mut host, &store, UDID).expect("park");
        host.sent.clear();
        let ledger = store.read(UDID).expect("read").expect("ledger");
        for (method, p) in refused_calls() {
            let refusal = crate::refuse_early::refuse(Platform::Ios, method, &p).expect_err(method);
            let got = before_call(&mut host, &store, UDID, method, false, &|| crate::refuse_early::refuse(Platform::Ios, method, &p))
                .expect_err(method);
            assert_eq!(got, refusal, "{method}: the handler's own words, not a note about the park");
            assert!(!got.contains("unpark"), "{method}: {got}");
            assert!(host.sent.is_empty(), "{method}: nothing was signaled: {:?}", host.sent);
            assert_eq!(host.stopped(), [101, 102, 103], "{method}: still stopped");
            assert_eq!(store.read(UDID), Ok(Some(ledger.clone())), "{method}: the ledger as it was");
        }
        // The passive refusal keeps its words, and a read the host answers never asks.
        let err = before_call(&mut host, &store, UDID, "tap", true, &|| Err("not asked".into())).expect_err("passive");
        assert!(err.contains("is parked") && err.contains("`tap`"), "{err}");
        assert_eq!(before_call(&mut host, &store, UDID, "info", false, &|| Err("not asked".into())), Ok(Prior::Parked));
        assert_eq!(before_call(&mut host, &store, UDID, "devices", false, &|| Err("not asked".into())), Ok(Prior::Untouched));
        assert!(host.sent.is_empty());
        // A good call unparks as before; so does one the device itself would refuse.
        let good = json!({"x": 10, "y": 20});
        assert_eq!(
            before_call(&mut host, &store, UDID, "tap", false, &|| crate::refuse_early::refuse(Platform::Ios, "tap", &good)),
            Ok(Prior::Unparked { wait: true })
        );
        assert!(host.stopped().is_empty());
        assert_eq!(store.read(UDID), Ok(None));
    }

    #[test]
    fn a_device_that_is_not_parked_is_never_asked_and_a_refusal_that_needs_the_device_unparks_first() {
        use sim_core::platform::Platform;
        let (_scratch, store) = Scratch::new("not-parked");
        let mut host = Fake::device();
        // No ledger: the refusal isn't consulted, the method refuses on its own, as it always did.
        for (method, p) in refused_calls() {
            let asked = std::cell::Cell::new(false);
            let r = before_call(&mut host, &store, UDID, method, false, &|| {
                asked.set(true);
                crate::refuse_early::refuse(Platform::Ios, method, &p)
            });
            assert_eq!(r, Ok(Prior::Untouched), "{method}");
            assert!(!asked.get(), "{method}: a device that isn't parked pays nothing for the check");
        }
        // A tap off the screen is the device's to refuse: parameters alone don't, so it unparks first.
        park_device(&mut host, &store, UDID).expect("park");
        let off = json!({"x": 100000, "y": 100000});
        assert_eq!(crate::refuse_early::refuse(Platform::Ios, "tap", &off), Ok(()));
        assert_eq!(
            before_call(&mut host, &store, UDID, "tap", false, &|| crate::refuse_early::refuse(Platform::Ios, "tap", &off)),
            Ok(Prior::Unparked { wait: true })
        );
    }

    #[test]
    fn a_park_after_a_refused_call_proceeds_and_a_refused_call_is_aboard_until_it_ends() {
        use sim_core::platform::Platform;
        let board = Board::new();
        let (_scratch, store) = Scratch::new("race");
        let mut host = Fake::device();
        park_device(&mut host, &store, UDID).expect("park");
        let flight = Flight { method: "tap".into(), query: UDID.into(), ..Flight::default() };
        let p = json!({"x": 1});
        let boarded = board.board(flight, PARK_WAIT);
        // A park of that device is refused while the refused call is in flight: it never freezes it.
        assert!(board.begin_park(|f| f.query == UDID).err().expect("busy").starts_with("busy: `tap` running on it"));
        let refused = before_call(&mut host, &store, UDID, "tap", false, &|| crate::refuse_early::refuse(Platform::Ios, "tap", &p));
        assert!(refused.expect_err("refused").contains("`y`"));
        drop(boarded);
        // The call is gone and left the device parked, so there is nothing to park again but the
        // park itself may go ahead.
        let parking = board.begin_park(|f| f.query == UDID).expect("the call is over");
        assert_eq!(store.read(UDID).map(|l| l.is_some()), Ok(true));
        drop(parking);
    }

    #[test]
    fn readiness_sees_a_process_left_stopped() {
        let (_scratch, store) = Scratch::new("stopped-left");
        let mut host = Fake::device();
        park_device(&mut host, &store, UDID).expect("park");
        assert_eq!(still_stopped(&mut host, UDID), 3);
        host.refuse_cont.push(102);
        let u = unpark_device(&mut host, &store, UDID).expect("unpark");
        assert!(u["errors"].as_array().is_some_and(|e| !e.is_empty()), "{u}");
        assert_eq!(still_stopped(&mut host, UDID), 1, "a failed SIGCONT leaves the tree in T: not ready");
        host.refuse_cont.clear();
        unpark_device(&mut host, &store, UDID).expect("again: the stray is recovered");
        assert_eq!(still_stopped(&mut host, UDID), 0);
    }

    #[test]
    fn a_ledger_whose_root_isnt_the_devices_launchd_sim_is_never_trusted() {
        let (_scratch, store) = Scratch::new("forged");
        let mut host = Fake::device();
        // A record naming the host process 300 as the root, with its real start time.
        let mut forged = Ledger::new(UDID, Proc { pid: 300, start: start(300) }, 1);
        host.rows.push(row(301, 300));
        forged.stopped.push(Proc { pid: 301, start: start(301) });
        host.rows.iter_mut().find(|r| r.pid == 301).expect("301").stopped = true;
        {
            let _lock = store.lock(UDID).expect("lock");
            store.write(&forged).expect("write");
        }
        // The sweep drops it and stops nothing new under 300.
        host.rows.push(row(302, 300));
        sweep_device(&mut host, &store, UDID).expect("sweep");
        assert!(host.sent.is_empty(), "{:?}", host.sent);
        assert_eq!(store.read(UDID), Ok(None));
        // An unpark of such a record continues only the device's own tree.
        {
            let _lock = store.lock(UDID).expect("lock");
            store.write(&forged).expect("write");
        }
        let u = unpark_device(&mut host, &store, UDID).expect("unpark");
        assert_eq!((u["stale_record"].as_bool(), u["parked"].as_bool()), (Some(true), Some(false)), "{u}");
        assert!(!host.sent.iter().any(|(p, _)| *p == 301), "outside the device's tree");
        assert_eq!(store.read(UDID), Ok(None));
    }

    #[test]
    fn a_read_on_a_device_whose_ledger_is_stale_doesnt_say_parked() {
        let (_scratch, store) = Scratch::new("stale-read");
        let mut host = Fake::device();
        park_device(&mut host, &store, UDID).expect("park");
        host.sent.clear();
        // Shut down outside simee, with no server to sweep: no launchd_sim, the ledger left.
        host.root = None;
        assert_eq!(before_call(&mut host, &store, UDID, "info", false, &|| Ok(())), Ok(Prior::Untouched));
        assert_eq!(store.read(UDID), Ok(None), "the stale ledger is dropped");
        // Booted again: a new launchd_sim, and the earlier boot's ledger still names the old one.
        park_device(&mut Fake::device(), &store, UDID).expect("park");
        host.root = Some(Proc { pid: 300, start: start(300) });
        assert_eq!(before_call(&mut host, &store, UDID, "screenshot", true, &|| Ok(())), Ok(Prior::Untouched));
        assert_eq!(store.read(UDID), Ok(None));
        assert!(host.sent.is_empty(), "nothing was signaled: {:?}", host.sent);
    }

    /// `info` on a parked device (#4188): left parked, and its input status answered from the
    /// ledger without the in-device read (a stopped `notifyd` never answers it).
    #[test]
    fn info_on_a_parked_device_never_reads_inside_it() {
        use sim_core::dtuhidd::{info_status, status};
        let (_scratch, store) = Scratch::new("info");
        let mut host = Fake::device();
        // Unparked: the flag is read as before.
        assert!(!parked_by_ledger(&store, UDID));
        assert_eq!(before_call(&mut host, &store, UDID, "info", false, &|| Ok(())), Ok(Prior::Untouched));
        let mut reads = 0;
        let unparked = info_status(true, parked_by_ledger(&store, UDID), || {
            reads += 1;
            Some(false)
        });
        assert_eq!((unparked, reads), (Some(status(Some(false))), 1));

        park_device(&mut host, &store, UDID).expect("park");
        host.sent.clear();
        assert_eq!(before_call(&mut host, &store, UDID, "info", false, &|| Ok(())), Ok(Prior::Parked));
        assert!(parked_by_ledger(&store, UDID));
        let parked = info_status(true, parked_by_ledger(&store, UDID), || panic!("info reached a parked device"));
        assert_eq!(parked, Some(status(None)));
        assert!(host.sent.is_empty(), "still parked: {:?}", host.sent);

        // A ledger that can't be read still counts as parked.
        std::fs::write(store.dir().join(format!("{UDID}.json")), "{not json").expect("damage");
        assert!(parked_by_ledger(&store, UDID));
    }

    #[test]
    fn a_park_checks_calls_outside_the_boards_lock() {
        let board = Board::new();
        let call = |q: &str| Flight { method: "launch".into(), query: q.into(), ..Flight::default() };
        let other = board.board(call("another"), PARK_WAIT);
        // Checking a call boards another (it would deadlock under the lock); the park still sees
        // the call that boarded during its check, and it names the device.
        let mut late = Vec::new();
        let err = board
            .begin_park(|f| {
                if late.is_empty() {
                    late.push(board.board(call(UDID), PARK_WAIT));
                }
                f.query == UDID
            })
            .err()
            .expect("busy");
        assert!(err.starts_with("busy: `launch` running on it"), "{err}");
        drop(late);
        drop(other);
        assert_eq!(board.aboard(), 0);
    }

    #[test]
    fn a_park_that_fails_leaves_no_ledger_and_nothing_stopped() {
        let (scratch, store) = Scratch::new("park-fails");
        let mut host = Fake::device();
        host.root = None;
        assert!(park_device(&mut host, &store, UDID).expect_err("not booted").contains("no launchd_sim"));
        // The store can't be written: nothing is signaled.
        let mut host = Fake::device();
        std::fs::create_dir_all(&scratch.0).expect("dir");
        std::fs::write(scratch.0.join(PARKED_DIR), "a file, not a directory").expect("block");
        assert!(park_device(&mut host, &store, UDID).is_err());
        assert!(host.sent.is_empty() && host.stopped().is_empty());
    }

    #[test]
    fn a_park_is_refused_while_a_call_on_its_device_is_in_flight() {
        let board = Board::new();
        let call = |q: &str| Flight { method: "launch".into(), query: q.into(), ..Flight::default() };
        let names_mine = |f: &Flight| f.query == UDID;
        let launch = board.board(call(UDID), PARK_WAIT);
        let other = board.board(call("another"), PARK_WAIT);
        let err = board.begin_park(names_mine).err().expect("busy");
        assert!(err.starts_with("busy: `launch` running on it"), "{err}");
        drop(launch);
        assert_eq!(board.aboard(), 1);
        let parking = board.begin_park(names_mine).expect("nothing of its device in flight");
        drop(other);
        // A call that boards while the park runs waits for it.
        let boarded = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let _f = board.board(call(UDID), PARK_WAIT);
                boarded.store(true, Ordering::SeqCst);
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!boarded.load(Ordering::SeqCst), "waits while the park runs");
            drop(parking);
            waiter.join().expect("waiter");
            assert!(boarded.load(Ordering::SeqCst));
        });
        // The wait is bounded: a stuck park holds a call up to `wait`, then lets it go.
        let _stuck = board.begin_park(|_| false).expect("park");
        let t = Instant::now();
        drop(board.board(call(UDID), Duration::from_millis(50)));
        assert!(t.elapsed() >= Duration::from_millis(50) && t.elapsed() < Duration::from_secs(5));
        assert_eq!(board.aboard(), 0);
    }

    #[test]
    fn a_timed_out_readiness_probe_is_joined_by_the_next_wait() {
        static PROBES_T: Probes = Probes::new();
        static STARTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let blocked = move || {
            STARTED.fetch_add(1, Ordering::SeqCst);
            gate.recv().map_err(|e| e.to_string())
        };
        let err = PROBES_T.wait(UDID, Duration::from_millis(30), blocked).expect_err("timed out");
        assert!(err.contains("no answer within"), "{err}");
        assert!(PROBES_T.running(UDID), "the probe goes on");
        // The next wait joins it: its own probe never starts.
        let second = std::thread::spawn(|| {
            PROBES_T.wait(UDID, Duration::from_secs(10), || {
                STARTED.fetch_add(100, Ordering::SeqCst);
                Ok(())
            })
        });
        // Released once the second wait holds the probe (the map and its thread, then the wait),
        // however late the host schedules its thread.
        let t = Instant::now();
        while PROBES_T.holders(UDID) < 3 {
            assert!(t.elapsed() < Duration::from_secs(20), "the second wait joined the probe");
            std::thread::sleep(Duration::from_millis(1));
        }
        release.send(()).expect("release");
        assert_eq!(second.join().expect("second"), Ok(()));
        assert_eq!(STARTED.load(Ordering::SeqCst), 1, "one probe, one thread");
        // Once it ends it is gone, and a later wait starts a fresh one.
        let t = Instant::now();
        while PROBES_T.running(UDID) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!PROBES_T.running(UDID));
        assert_eq!(PROBES_T.wait(UDID, Duration::from_secs(5), || Err("no bridge".into())), Err("no bridge".into()));
    }

    #[test]
    fn the_sweeper_stops_new_jobs_and_ends_with_the_last_ledger() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (_scratch, store) = Scratch::new("sweeper");
        let host = Arc::new(Mutex::new(Fake::device()));
        let lock = |h: &Arc<Mutex<Fake>>| h.lock().unwrap_or_else(PoisonError::into_inner).stopped();
        assert!(spawn_sweeper(store.clone(), Duration::from_millis(10), &RUNNING, |_, _| Ok(())).is_none(), "nothing parked");
        park_device(&mut *host.lock().expect("host"), &store, UDID).expect("park");
        let swept = host.clone();
        let handle = spawn_sweeper(store.clone(), Duration::from_millis(10), &RUNNING, move |store, udid| {
            sweep_device(&mut *swept.lock().unwrap_or_else(PoisonError::into_inner), store, udid)
        })
        .expect("a sweeper");
        assert!(spawn_sweeper(store.clone(), Duration::from_millis(10), &RUNNING, |_, _| Ok(())).is_none(), "one at a time");
        // launchd_sim starts a job in the parked device: the next sweep stops it, and records it.
        host.lock().expect("host").rows.push(row(104, ROOT));
        let t = Instant::now();
        while !lock(&host).contains(&104) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(lock(&host), [101, 102, 103, 104]);
        assert!(store.read(UDID).expect("read").expect("ledger").has(Proc { pid: 104, start: start(104) }));
        let signaled: HashSet<i32> = host.lock().expect("host").sent.iter().map(|(p, _)| *p).collect();
        assert!(!signaled.contains(&ROOT) && !signaled.contains(&300) && !signaled.contains(&1));
        // Unparked: the ledger goes, and the sweeper with it.
        unpark_device(&mut *host.lock().expect("host"), &store, UDID).expect("unpark");
        let t = Instant::now();
        while !handle.is_finished() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(handle.is_finished(), "the sweeper ended");
        handle.join().expect("sweeper");
        assert!(!RUNNING.load(Ordering::SeqCst));
        assert!(lock(&host).is_empty());
    }
}
