//! `park` and `unpark` on iOS (#653): a settled simulator's `launchd_sim` descendants stopped
//! with SIGSTOP and continued with SIGCONT, through libproc and `kill(2)`. The pass loop, the
//! same-process checks and the ledger's shape are `sim_core::park`'s; the ledgers and the
//! sweeper are `crate::park`'s.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::park::{self, Ledger, MAX_PASSES, Proc, Row, Signal, SignalError, Unparked};

use super::{Session, Settled, launchd_sim, wait_settled};
use crate::params::{err, opt_bool};
use crate::park::{NO_SWEEPER, Store};
use crate::settle::{Rule, not_settled, round};

/// The host's processes, read through libproc and signalled with `kill(2)`.
struct Kernel;

impl park::Host for Kernel {
    fn table(&mut self) -> Vec<Row> {
        sim_coresim::procs::park_table()
    }

    fn row(&mut self, pid: i32) -> Option<Row> {
        sim_coresim::procs::park_row(pid)
    }

    fn signal(&mut self, pid: i32, signal: Signal) -> Result<(), SignalError> {
        sim_coresim::procs::park_signal(pid, signal)
    }
}

/// How long `park` waits for a device to be settled before it refuses one that isn't.
const SETTLE_CHECK: Duration = Duration::from_secs(30);
/// Passes a sweep makes: one finds the new jobs, the next none.
const SWEEP_PASSES: usize = 3;
/// `unpark`'s `ready_timeout_s` default, and the readiness wait of a method that unparks first.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// After the in-device answer, the device is ready once its tree's foreground CPU stays under
/// this (percent of a core) for [`READY_WINDOW`]: the resume burst (deferred timers firing at
/// once, 8-10 CPU-s in the first 10 s after a 10- to 60-minute park) is over, so a launch gets
/// the host. Looser than settle's 10 %: it says the device can serve, not that it is idle.
const READY_CPU_PCT: f64 = 25.0;
const READY_WINDOW: Duration = Duration::from_secs(2);

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn ms(since: Instant) -> f64 {
    round(since.elapsed().as_secs_f64() * 1000.0)
}

/// The device's running `launchd_sim`, as a ledger names it.
fn root(udid: &str) -> Result<Proc, String> {
    let pid = launchd_sim(udid)?;
    let row = sim_coresim::procs::park_row(pid).ok_or_else(|| format!("launchd_sim of {udid} exited; is the device booted?"))?;
    Ok(Proc { pid, start: row.start })
}

/// `park`'s `force` (default false).
pub(crate) fn park_options(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "force")?.unwrap_or(false))
}

/// `unpark`'s `ready` (default true) and `ready_timeout_s` (default 30).
pub(crate) fn unpark_options(p: &Value) -> Result<(bool, Duration), String> {
    let timeout = match p.get("ready_timeout_s") {
        None | Some(Value::Null) => READY_TIMEOUT,
        Some(v) => Duration::from_secs(v.as_u64().ok_or_else(|| format!("ready_timeout_s must be whole seconds, not {v}"))?),
    };
    Ok((opt_bool(p, "ready")?.unwrap_or(true), timeout))
}

/// `park`: refuses a device that isn't booted, or (without `force`) one that doesn't settle
/// within [`SETTLE_CHECK`], then stops its tree.
pub(super) fn park(s: &mut Session, p: &Value) -> Result<Value, String> {
    let d = s.device(p)?;
    let info = d.info();
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted: only a booted, settled device parks", info.name));
    }
    let force = park_options(p)?;
    let parked_already = Store::default_store()?.read(&info.udid)?.is_some();
    let mut checked = None;
    if !force && !parked_already {
        let rule = Rule::default();
        let Settled { at, settler } = wait_settled(&info.udid, rule, SETTLE_CHECK, false);
        let Some(at) = at else {
            return Err(format!(
                "{} isn't settled, so parking it would freeze work it is doing: {} (park a settled spare, or pass force: true)",
                info.name,
                not_settled(&settler, rule, SETTLE_CHECK)
            ));
        };
        checked = Some(at);
    }
    let mut r = park_udid(&info.udid)?;
    if let Some(at) = checked {
        r["settle_check_s"] = json!(round(at));
    }
    Ok(r)
}

/// Stops the tree of the booted device `udid` (no settle check: `boot_many`'s spares have just
/// settled), recording it in its ledger; a ledger of an earlier boot is replaced. Starts the
/// sweeper where one runs, else says in `note` that nothing sweeps.
pub(super) fn park_udid(udid: &str) -> Result<Value, String> {
    let store = Store::default_store()?;
    let root = root(udid)?;
    let t = Instant::now();
    let lock = store.lock(udid)?;
    let mut ledger = match store.read(udid)? {
        Some(l) if l.root == root => l,
        _ => Ledger::new(udid, root, now_s()),
    };
    let parked = park::park(&mut Kernel, &mut ledger, MAX_PASSES, |l| store.write(l))?;
    let stop_ms = ms(t);
    if ledger.stopped.is_empty() {
        store.remove(udid)?;
        drop(lock);
        let why = if parked.errors.is_empty() { "its launchd_sim runs no processes".to_owned() } else { parked.errors.join("; ") };
        return Err(format!("nothing of {udid} was stopped: {why}"));
    }
    drop(lock);
    let mut r = json!({"device": udid, "stopped": parked.stopped, "procs": ledger.stopped.len(), "passes": parked.passes,
        "gone": parked.gone, "stop_ms": stop_ms});
    if !parked.errors.is_empty() {
        r["errors"] = json!(parked.errors);
    }
    if crate::park::sweeps() {
        crate::park::start_sweeper();
    } else {
        r["note"] = json!(NO_SWEEPER);
    }
    Ok(r)
}

/// Continues `udid`'s tree: its ledger's processes, then any descendant of its running
/// `launchd_sim` still stopped (a lost ledger, or one of an earlier boot), and removes the
/// ledger. `parked` says whether there was anything to continue.
pub(super) fn unpark_udid(udid: &str) -> Result<Value, String> {
    let store = Store::default_store()?;
    let lock = store.lock(udid)?;
    let ledger = store.read(udid)?;
    let current = root(udid).ok();
    let t = Instant::now();
    let mut u = ledger.as_ref().map(|l| park::unpark(&mut Kernel, l)).unwrap_or_default();
    if let Some(root) = current.filter(|r| ledger.as_ref().is_none_or(|l| l.root != *r)) {
        let strays: Unparked = park::unpark(&mut Kernel, &Ledger::new(udid, root, 0));
        u.continued += strays.continued;
        u.recovered += strays.recovered;
        u.errors.extend(strays.errors);
    }
    let cont_ms = ms(t);
    if ledger.is_some() {
        store.remove(udid)?;
    }
    drop(lock);
    let mut r = json!({"device": udid, "parked": ledger.is_some() || u.recovered > 0, "continued": u.continued,
        "recovered": u.recovered, "gone": u.gone, "skipped": u.skipped, "cont_ms": cont_ms,
        "parked_s": ledger.map(|l| now_s().saturating_sub(l.since_s))});
    if !u.errors.is_empty() {
        r["errors"] = json!(u.errors);
    }
    Ok(r)
}

/// Readiness after a SIGCONT, which alone isn't (simee's screenshot answers from the host even
/// while the device is stopped; a launch took 5 s after resume against 1 s unparked): an
/// in-device answer first, the app list (installd through the device's CoreSimulatorBridge), on a
/// connection of its own so a device still stopped can't hold this one; then the tree's resume
/// burst over ([`READY_CPU_PCT`] over [`READY_WINDOW`]). Returns (answer_ms, ready_ms).
fn ready(s: &mut Session, udid: &str, timeout: Duration) -> Result<(f64, f64), String> {
    let start = Instant::now();
    let (set, open) = (s.set()?, s.opener());
    let (tx, rx) = std::sync::mpsc::channel();
    let id = udid.to_owned();
    std::thread::Builder::new()
        .name("simee-unpark-ready".into())
        .spawn(move || {
            let answered = sim_coresim::autoreleasepool(|| {
                let ctx = open(set.as_deref())?;
                ctx.device(&id).map_err(err)?.installed_apps().map(drop).map_err(err)
            });
            let _ = tx.send(answered);
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("the device didn't answer: {e}")),
        Err(_) => return Err(format!("the device didn't answer within {} s", timeout.as_secs())),
    }
    let answer_ms = ms(start);
    let rule = Rule { cpu_pct: READY_CPU_PCT, window: READY_WINDOW, foreground: true };
    let left = timeout.saturating_sub(start.elapsed());
    let Settled { at, settler } = wait_settled(udid, rule, left, false);
    at.ok_or_else(|| format!("it answered in {answer_ms} ms but is still busy: {}", not_settled(&settler, rule, left)))?;
    Ok((answer_ms, ms(start)))
}

/// `unpark`: continues the device, then (with `ready`, the default) waits up to
/// `ready_timeout_s` for it to be ready. A readiness wait that runs out is reported with the
/// result (`ready: false`, `ready_error`), the device continued all the same.
pub(super) fn unpark(s: &mut Session, p: &Value) -> Result<Value, String> {
    let udid = s.udid(p)?;
    let (wait, timeout) = unpark_options(p)?;
    let mut r = unpark_udid(&udid)?;
    r["ready_ms"] = Value::Null;
    let booted = s.ctx()?.device(&udid).is_ok_and(|d| d.state() == DeviceState::Booted);
    if wait && booted {
        match ready(s, &udid, timeout) {
            Ok((answer_ms, ready_ms)) => {
                r["ready"] = json!(true);
                r["answer_ms"] = json!(answer_ms);
                r["ready_ms"] = json!(ready_ms);
            }
            Err(e) => {
                r["ready"] = json!(false);
                r["ready_error"] = json!(e);
            }
        }
    }
    Ok(r)
}

/// Before a device method (`sim_core::park::before`): continues the device `query` names when
/// it has a ledger, waiting for readiness when `ready`. `delete` then shuts it down, as it may
/// delete only a device that is off. Ok(true) when it unparked; a device that doesn't resolve is
/// left to the method, which says why.
pub(crate) fn ensure_unparked(s: &mut Session, query: &str, method: &str, wait: bool) -> Result<bool, String> {
    let Ok(udid) = s.udid(&json!({"device": query})) else { return Ok(false) };
    let Ok(store) = Store::default_store() else { return Ok(false) };
    if matches!(store.read(&udid), Ok(None)) {
        return Ok(false);
    }
    unpark_udid(&udid).map_err(|e| format!("{udid} is parked and couldn't be unparked for `{method}`: {e}"))?;
    if wait {
        // A device that isn't ready yet is still continued: the method waits on it as it would on
        // any busy device.
        let _ = ready(s, &udid, READY_TIMEOUT);
    }
    if method == "delete" {
        let d = s.ctx()?.device(&udid).map_err(err)?;
        if matches!(d.state(), DeviceState::Booted | DeviceState::Booting) {
            d.shutdown().map_err(|e| format!("{udid} was unparked to be deleted, but didn't shut down: {e}"))?;
        }
    }
    Ok(true)
}

/// One sweep of `udid`'s ledger: stops what its `launchd_sim` started since. A ledger whose root
/// is gone (the device shut down or rebooted) is removed: its processes went with it.
pub(crate) fn sweep(store: &Store, udid: &str) -> Result<(), String> {
    let _lock = store.lock(udid)?;
    let Some(mut ledger) = store.read(udid)? else { return Ok(()) };
    if sim_coresim::procs::park_row(ledger.root.pid).is_none_or(|r| r.start != ledger.root.start) {
        return store.remove(udid);
    }
    park::park(&mut Kernel, &mut ledger, SWEEP_PASSES, |l| store.write(l)).map(drop)
}

/// Whether each of the booted `udids` is parked, by its processes' states (`sim_core::park::
/// State::parked`), and since when (its ledger's park time, when it has one): one read of the
/// host's table for all of them.
pub(crate) fn parked_states(udids: &[String]) -> std::collections::HashMap<String, (bool, Option<u64>)> {
    let mut out = std::collections::HashMap::new();
    if udids.is_empty() {
        return out;
    }
    let roots: Vec<(i32, Vec<u8>)> = sim_coresim::procs::list()
        .into_iter()
        .filter(|p| p.name() == "launchd_sim")
        .filter_map(|p| sim_coresim::procs::args(p.pid).map(|a| (p.pid, a)))
        .collect();
    let table = sim_coresim::procs::park_table();
    let store = Store::default_store().ok();
    for udid in udids {
        let needle = format!("/{udid}/");
        let Some(&(root, _)) = roots.iter().find(|(_, a)| a.windows(needle.len()).any(|w| w == needle.as_bytes())) else { continue };
        let parked = park::state(&table, root).parked();
        let since = if parked { store.as_ref().and_then(|s| s.read(udid).ok().flatten()).map(|l| l.since_s) } else { None };
        out.insert(udid.clone(), (parked, since));
    }
    out
}
