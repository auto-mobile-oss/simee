//! `device_diagnose` (#6422) and the losses it tells of: what [`sim_guest::device_diagnose`] needs, read from the
//! device, its runtime and the host, and the simulators simee booted that went away without being asked to
//! ([`sim_core::sim_runs`]), each an incident. Nothing here changes a device.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::boot_watch::{Seen, Stage};
use sim_core::broker::incident::{Detection, Open, RecoveryPolicy, RuntimeThen};
use sim_core::broker::incident_store::IncidentDir;
use sim_core::device::DeviceState;
use sim_core::device_lease_store::now_ms;
use sim_core::device_stuck::bounded;
use sim_core::sim_runs::{DIR, Run, Runs};
use sim_coresim::Device;
use sim_guest::device_diagnose as core;

use super::{DeviceLog, LogSource, Session};
use crate::params::err;

/// How long a sick device gets to answer for its log.
const LOG: Duration = Duration::from_secs(30);

/// How long ago a loss still says something about the device now.
const RECENT_MS: u64 = 24 * 3_600_000;

fn runs() -> Option<Runs> {
    // This crate's own tests name devices that are the user's.
    if cfg!(test) { None } else { sim_core::state_dir::state_dir().map(|d| Runs::new(d.join(DIR))) }
}

/// `d` has booted, by this call.
pub(super) fn booted(d: &Device) {
    let run = Run { udid: d.udid(), runtime: d.info().runtime_id, root: d.runtime_root().ok(), booted_at_ms: now_ms() };
    // Best effort: a run that can't be written is one whose loss isn't reported.
    let _ = runs().map(|r| r.booted(&run));
}

/// simee is about to stop `udid`: its end is no loss.
pub(super) fn stopping(udid: &str) {
    let _ = runs().map(|r| r.end(udid));
}

/// Reports each of `devices` that simee booted and that is off although simee didn't stop it.
pub(super) fn sweep<'a>(incidents: Option<IncidentDir>, devices: impl IntoIterator<Item = &'a Device>) {
    let Some(runs) = runs().filter(Runs::any) else { return };
    let Some(incidents) = incidents else { return };
    for d in devices {
        let udid = d.udid();
        // The file first, then the state: a boot writes the file once the device is on.
        let Some(run) = runs.get(&udid) else { continue };
        if d.state() != DeviceState::Shutdown || !runs.end(&udid) {
            continue;
        }
        // Everything stops with the Mac.
        if host_up_since_ms().is_some_and(|up| up > run.booted_at_ms) {
            continue;
        }
        if let Err(e) = incidents.open(lost(&run), None, now_ms()) {
            eprintln!("{} went away, and its incident can't be written: {e}", d.info().name);
        }
    }
}

fn lost(run: &Run) -> Open {
    let root_there = run.root.as_ref().map(|r| Path::new(r).exists());
    Open {
        device: run.udid.clone(),
        avd_name: None,
        detection: Detection::DiscoveryMiss,
        process_exit: None,
        output_tail: None,
        output_unavailable: None,
        last_adb_state: None,
        last_frame: None,
        session: None,
        policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
        runtime: Some(RuntimeThen { identifier: run.runtime.clone(), root: run.root.clone(), root_there }),
    }
}

/// When this Mac started, in Unix ms (`{ sec = 1767200000, usec = 5 } Wed Dec 31 …`).
fn host_up_since_ms() -> Option<u64> {
    let mut cmd = Command::new("/usr/sbin/sysctl");
    cmd.args(["-n", "kern.boottime"]);
    up_since(&crate::bounded::stdout(cmd, crate::bounded::PROBE)?)
}

fn up_since(text: &str) -> Option<u64> {
    let secs = text.split("sec = ").nth(1)?.split(',').next()?;
    secs.trim().parse::<u64>().ok()?.checked_mul(1000)
}

/// `device_diagnose`.
pub(super) fn call(s: &mut Session, p: &Value, incidents: Option<IncidentDir>) -> Result<Value, String> {
    let d = s.device(p)?;
    let info = d.info();
    sweep(incidents.clone(), [&d]);
    let on = matches!(info.state, DeviceState::Booted | DeviceState::Booting);
    let facts = core::Facts {
        udid: info.udid.clone(),
        state: match info.state {
            DeviceState::Shutdown => core::State::Shutdown,
            _ if on => core::State::On,
            _ => core::State::Other,
        },
        boot: on.then(|| boot(&d)),
        runtime: runtime(s, &d)?,
        crashes: if info.state == DeviceState::Booted { crashes(&d) } else { Err("the device isn't booted".into()) },
        host: host(),
        lost: incidents.and_then(|i| last_loss(&i, &info.udid)),
    };
    let findings = core::findings(&facts);
    let worst = core::worst(&findings);
    Ok(json!({"device": info.udid, "name": info.name, "state": info.state, "status": worst, "findings": findings}))
}

fn boot(d: &Device) -> core::Boot {
    let mut seen = Seen::at(Stage::BootRequested);
    seen.observe(&super::boot_look(d));
    let ready = seen.ready();
    let progress = d.boot_progress().filter(|_| !ready);
    core::Boot {
        stage: seen.stage.phase(),
        waits_for: progress.and_then(|(status, _)| core::waits_for(status)),
        for_s: progress.map(|(_, elapsed)| elapsed.as_secs()),
        ready,
    }
}

fn runtime(s: &mut Session, d: &Device) -> Result<core::Runtime, String> {
    let info = d.info();
    let root = d.runtime_root().ok().or_else(|| runs()?.get(&info.udid)?.root);
    let root_there = root.as_ref().map(|r| Path::new(r).exists());
    let listed = super::explained(s.host_ctx()?.runtimes().map_err(err)?, true).into_iter().find(|r| r.identifier == info.runtime_id);
    Ok(match listed {
        Some(r) => {
            core::Runtime { name: r.name, build: Some(r.build), available: r.available, why: r.availability_error, root, root_there }
        }
        None => core::Runtime {
            name: info.runtime_id,
            why: Some("it isn't installed, or its image isn't mounted".into()),
            root,
            root_there,
            ..core::Runtime::default()
        },
    })
}

fn crashes(d: &Device) -> Result<Vec<core::Crash>, String> {
    let device = d.sendable();
    let read = move || {
        sim_coresim::autoreleasepool(|| {
            let last = format!("{}s", core::WINDOW_S);
            DeviceLog(&device.into_device()).show(&last, Some(sim_guest::crash_drain::IOS_PREDICATE))
        })
    };
    let lines = bounded(LOG, read).unwrap_or_else(|| Err(format!("its log didn't answer in {} s", LOG.as_secs())))?;
    Ok(core::crashes(&lines))
}

fn host() -> core::Host {
    let report = sim_host::global().report(sim_host::Thresholds::default());
    let verdict = serde_json::to_value(report.verdict.verdict).ok().and_then(|v| v.as_str().map(str::to_owned));
    core::Host { verdict: verdict.unwrap_or_default(), reasons: report.verdict.reasons }
}

/// The device's last loss, when it was lately, and what was found then.
fn last_loss(incidents: &IncidentDir, udid: &str) -> Option<(u64, String)> {
    let last = incidents.list(Some(udid), Some(1)).ok()?.into_iter().next()?;
    if now_ms().saturating_sub(last.observed_at_ms) > RECENT_MS {
        return None;
    }
    let found = match last.runtime?.root_there {
        Some(false) => "its runtime's image was no longer mounted",
        _ => "its runtime was there; it ended by itself, or something outside simee stopped it",
    };
    Some((last.observed_at_ms, found.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_says_whether_the_runtime_was_there() {
        let run = |root: Option<&str>| Run { udid: "U".into(), runtime: "iOS-27-2".into(), root: root.map(str::to_owned), booted_at_ms: 1 };
        let there = |root| lost(&run(root)).runtime.and_then(|r| r.root_there);
        assert_eq!((there(Some("/")), there(Some("/no/such/runtime")), there(None)), (Some(true), Some(false), None));
        assert_eq!(up_since("{ sec = 1767200000, usec = 5 } Wed Dec 31 16:53:20 2025\n"), Some(1_767_200_000_000));
        assert_eq!(up_since("sysctl: unknown oid"), None);
    }

    #[test]
    fn the_last_loss_counts_for_a_day() {
        let dir = sim_core::scratch::Scratch::new("diagnose-loss");
        let incidents = IncidentDir::new(dir.join("incidents"));
        let gone = Run { udid: "U".into(), runtime: "r".into(), root: Some("/no/such/runtime".into()), booted_at_ms: 1 };
        incidents.open(lost(&gone), None, now_ms() - RECENT_MS - 1000).expect("open");
        assert_eq!(last_loss(&incidents, "U"), None);
        incidents.open(lost(&gone), None, now_ms()).expect("open");
        assert!(last_loss(&incidents, "U").expect("lately").1.contains("no longer mounted"));
        assert_eq!(last_loss(&incidents, "another"), None);
    }
}
