//! `park` and `unpark` on iOS (#653): a settled simulator's `launchd_sim` descendants stopped
//! with SIGSTOP and continued with SIGCONT, through libproc and `kill(2)`. The pass loop, the
//! same-process checks and the ledger's shape are `sim_core::park`'s; the ledgers, the sweeper,
//! the in-flight board and what a call does first are `crate::park`'s, over [`Kernel`].

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::park::{self, Proc, Row, Signal, SignalError};
use sim_core::platform::Platform;

use super::{Session, Settled, wait_settled};
use crate::params::{err, opt_bool};
use crate::park::{BOARD, Flight, NO_SWEEPER, PROBES, Prior, Store, Tree, ms};
use crate::settle::{Rule, not_settled, round};

/// The host's processes, read through libproc and signaled with `kill(2)`.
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

impl Tree for Kernel {
    fn root(&mut self, udid: &str) -> Option<Proc> {
        let pid = sim_coresim::procs::launchd_sim(udid)?;
        sim_coresim::procs::park_row(pid).map(|r| Proc { pid, start: r.start })
    }

    /// One process's checks, not a scan of the host's (the sweeper's every 5 s): the start time,
    /// the name `launchd_sim`, and a command line that names the device.
    fn is_root(&mut self, udid: &str, p: Proc) -> bool {
        let needle = format!("/{udid}/");
        sim_coresim::procs::park_row(p.pid).is_some_and(|r| r.start == p.start)
            && sim_coresim::procs::is_launchd_sim(p.pid)
            && sim_coresim::procs::args(p.pid).is_some_and(|a| a.windows(needle.len()).any(|w| w == needle.as_bytes()))
    }
}

/// How long `park` waits for a device to be settled before it refuses one that isn't.
const SETTLE_CHECK: Duration = Duration::from_secs(30);
/// `unpark`'s `ready_timeout_s` default, and the readiness wait of a method that unparks first.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// After the in-device answer, the device is ready once its tree's foreground CPU stays under
/// this (percent of a core) for [`READY_WINDOW`]: the resume burst (deferred timers firing at
/// once, 8-10 CPU-s in the first 10 s after a 10- to 60-minute park) is over, so a launch gets
/// the host. Looser than settle's 10 %: it says the device can serve, not that it is idle.
const READY_CPU_PCT: f64 = 25.0;
const READY_WINDOW: Duration = Duration::from_secs(2);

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

/// Whether the call in flight `f` is on the device `udid`: the device it found, else the one it
/// names by its UDID, else by looking its name up in its own device set. One that doesn't resolve
/// to a simulator (an AVD's name) isn't.
fn names(s: &mut Session, f: &Flight, udid: &str) -> bool {
    f.is_on(Platform::Ios, udid, |f| named(s, f, udid))
}

fn named(s: &mut Session, f: &Flight, udid: &str) -> bool {
    if sim_core::device::is_udid(&f.query) {
        return f.query.eq_ignore_ascii_case(udid);
    }
    let set = s.set();
    s.use_set(Ok(f.set.clone()));
    // Not `Session::udid`: it would say this thread's own call had found that device.
    let named = s.ctx().is_ok_and(|c| c.resolve(&f.query).is_ok_and(|(_, info)| info.udid.eq_ignore_ascii_case(udid)));
    s.use_set(set);
    named
}

/// `park`: refuses a device that isn't booted, or (without `force`) one that doesn't settle
/// within [`SETTLE_CHECK`], or one a call in this process is using (busy), then stops its tree.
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
    let mut r = park_now(s, &info.udid).map_err(|e| if e.starts_with("busy") { format!("{} is {e}", info.name) } else { e })?;
    if let Some(at) = checked {
        r["settle_check_s"] = json!(round(at));
    }
    Ok(r)
}

/// Stops the tree of the booted device `udid` (no settle check: `boot_many`'s spares have just
/// settled) unless a call in this process is using it ("busy: ..."). Starts the sweeper where one
/// runs, else says in `note` that nothing sweeps.
pub(super) fn park_now(s: &mut Session, udid: &str) -> Result<Value, String> {
    let store = Store::default_store()?;
    let _parking = BOARD.begin_park(|f| names(s, f, udid))?;
    let mut r = crate::park::park_device(&mut Kernel, &store, udid)?;
    if crate::park::sweeps() {
        crate::park::start_sweeper();
    } else {
        r["note"] = json!(NO_SWEEPER);
    }
    Ok(r)
}

/// Readiness after a SIGCONT, which alone isn't (simee's screenshot answers from the host even
/// while the device is stopped; a launch took 5 s after resume against 1 s unparked): no process
/// of the tree left in state T; an in-device answer, the app list (installd through the device's
/// CoreSimulatorBridge), on a connection of its own so a device still stopped can't hold this one
/// (one probe per device: a wait that times out leaves it to the next, `crate::park::Probes`);
/// then the tree's resume burst over ([`READY_CPU_PCT`] over [`READY_WINDOW`]), and still nothing
/// in T. Returns (answer_ms, ready_ms).
fn ready(s: &mut Session, udid: &str, timeout: Duration) -> Result<(f64, f64), String> {
    let start = Instant::now();
    let left_stopped = |when: &str| match crate::park::still_stopped(&mut Kernel, udid) {
        0 => Ok(()),
        n => Err(format!("{n} of its processes are still stopped {when} (a SIGCONT that failed: `unpark` again)")),
    };
    left_stopped("after the SIGCONT")?;
    let (set, open) = (s.set()?, s.opener());
    let id = udid.to_owned();
    PROBES
        .wait(udid, timeout, move || {
            sim_coresim::autoreleasepool(|| {
                let ctx = open(set.as_deref())?;
                ctx.device(&id).map_err(err)?.installed_apps().map(drop).map_err(err)
            })
        })
        .map_err(|e| format!("the device didn't answer: {e}"))?;
    let answer_ms = ms(start);
    let rule = Rule { cpu_pct: READY_CPU_PCT, window: READY_WINDOW, foreground: true };
    let left = timeout.saturating_sub(start.elapsed());
    let Settled { at, settler } = wait_settled(udid, rule, left, false);
    at.ok_or_else(|| format!("it answered in {answer_ms} ms but is still busy: {}", not_settled(&settler, rule, left)))?;
    left_stopped("once it answered")?;
    Ok((answer_ms, ms(start)))
}

/// `unpark`: continues the device, then (with `ready`, the default) waits up to
/// `ready_timeout_s` for it to be ready. A readiness wait that runs out is reported with the
/// result (`ready: false`, `ready_error`), the device continued all the same.
pub(super) fn unpark(s: &mut Session, p: &Value) -> Result<Value, String> {
    let udid = s.udid(p)?;
    let (wait, timeout) = unpark_options(p)?;
    let mut r = crate::park::unpark_device(&mut Kernel, &Store::default_store()?, &udid)?;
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

/// Before a device method (`crate::park::before_call`): for the device `query` names, when it has
/// a ledger, leaves it parked for a read answered from the host, refuses a `passive` call that
/// needs it, or continues it, waiting for readiness when the method does. `delete` then shuts it
/// down, as it may delete only a device that is off. A device that doesn't resolve is left to
/// the method, which says why.
pub(crate) fn ensure_unparked(
    s: &mut Session,
    query: &str,
    method: &str,
    passive: bool,
    refuse: &dyn Fn() -> Result<(), String>,
) -> Result<Prior, String> {
    let Ok(udid) = s.udid(&json!({"device": query})) else { return Ok(Prior::Untouched) };
    let Ok(store) = Store::default_store() else { return Ok(Prior::Untouched) };
    let prior = crate::park::before_call(&mut Kernel, &store, &udid, method, passive, refuse)?;
    if let Prior::Unparked { wait } = prior {
        if wait {
            // A device that isn't ready yet is still continued: the method waits on it as it
            // would on any busy device.
            let _ = ready(s, &udid, READY_TIMEOUT);
        }
        if method == "delete" {
            let d = s.ctx()?.device(&udid).map_err(err)?;
            if matches!(d.state(), DeviceState::Booted | DeviceState::Booting) {
                crate::ios::shutdown_device(&d).map_err(|e| format!("{udid} was unparked to be deleted, but didn't shut down: {e}"))?;
            }
        }
    }
    Ok(prior)
}

/// One sweep of `udid`'s ledger (`crate::park::sweep_device`): the sweeper's.
pub(crate) fn sweep(store: &Store, udid: &str) -> Result<(), String> {
    crate::park::sweep_device(&mut Kernel, store, udid)
}

/// Whether each of the booted `udids` is parked, by its processes' states (`sim_core::park::
/// State::parked`), and since when (its ledger's park time, when it has one): one read of the
/// host's table for all of them. `devices` asks only when some ledger exists.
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
