//! `shutdown_all` (#5618): every running device this host's simee looks after, shut down at once within
//! a time limit, and a line for each that says what became of it. What a cloud host runs when it is told
//! it will be taken away, and a service manager when it stops.
//!
//! A device someone holds (a lease, an open session) and one the stock emulator runs are left running and
//! named, unless `force`. Nothing is ever killed: a device not down at the limit goes on stopping by itself.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;

use crate::lease::Held;
use crate::methods::{Fleet, Session};
use crate::params::{opt_bool, opt_platform};

pub(crate) const METHODS: &[&str] = &["shutdown_all"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How long the devices get by default: a spot instance's notice is two minutes.
const WITHIN_S: u64 = 90;
/// The least they get: past the wait for the guest's files, so that every device is told to stop
/// before the caller goes.
const LEAST_S: u64 = 2 * sim_android::SYNC_WAIT.as_secs();
const MOST_S: u64 = 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    platform: Platform,
    id: String,
    name: String,
}

impl Target {
    fn row(&self, state: &str) -> Value {
        json!({"udid": self.id, "name": self.name, "platform": self.platform.as_str(), "state": state})
    }
}

/// What stops a device, from a thread of its own. A fake in tests.
trait Stopper: Send + Sync + 'static {
    fn shut_down(&self, device: &Target, params: &Value) -> Result<Value, String>;
    /// Whether the device's emulator has ended its machine and is writing the disks out.
    fn writing(&self, device: &Target) -> bool;
}

struct Host {
    fleet: Arc<Fleet>,
    /// The caller may stop devices others hold.
    force: bool,
    /// The simulators' device set, when the call names one.
    set: Option<Value>,
}

impl Stopper for Host {
    fn shut_down(&self, device: &Target, params: &Value) -> Result<Value, String> {
        let mut params = params.clone();
        if let (Platform::Ios, Some(set)) = (device.platform, &self.set) {
            params["set"] = set.clone();
        }
        let mut s = self.fleet.session();
        let mut run = || crate::methods::call(&mut s, "shutdown", &params);
        // Without `force` the call meets the lease gate itself: a lease taken since the list still holds.
        // With it, a device a canceled call is shutting down is shut down here too: both want it off.
        if self.force { crate::lease::trusted(run) } else { run() }
    }

    fn writing(&self, device: &Target) -> bool {
        device.platform == Platform::Android && self.fleet.android().device(&device.id).is_ok_and(|d| d.writing_out())
    }
}

/// The running devices among `rows` (`devices`'), each with why it is left running, if it is. A phone on
/// a cable and a provider's hosted device aren't this host's to stop, and aren't listed.
fn sort(rows: &[Value], held: &Held, sessions: &[(String, String)], force: bool) -> Vec<(Target, Option<String>)> {
    let running = |r: &&Value| matches!(r["state"].as_str(), Some("Booted" | "Booting")) && r["physical"] != true && r["remote"] != true;
    rows.iter()
        .filter(running)
        .filter_map(|r| {
            let id = r["udid"].as_str()?;
            let platform = Platform::parse(r["platform"].as_str()?)?;
            let target = Target { platform, id: id.to_owned(), name: r["name"].as_str().unwrap_or(id).to_owned() };
            let session = sessions.iter().find(|(d, _)| d.eq_ignore_ascii_case(id)).map(|(_, s)| s);
            let why = match (session, held.owner(&r["platform"], id)) {
                _ if force => None,
                (Some(session), _) => Some(format!("session {session} has it")),
                (None, Err(())) => Some("who holds it can't be read".to_owned()),
                (None, Ok(Some(owner))) => Some(format!("leased by {owner}")),
                (None, Ok(None)) if r["runner"] == "stock" => Some("the stock emulator runs it".to_owned()),
                (None, Ok(None)) => None,
            };
            Some((target, why))
        })
        .collect()
}

/// Shuts `devices` down at once, each on its own thread, and says what became of each by `within`.
fn stop<S: Stopper>(stopper: &Arc<S>, devices: Vec<Target>, sync: bool, within: Duration, said: &mut dyn FnMut(&Value)) -> Vec<Value> {
    let started = Instant::now();
    let (tx, rx) = mpsc::channel();
    let mut rows: Vec<Option<Value>> = vec![None; devices.len()];
    for (i, d) in devices.iter().cloned().enumerate() {
        let (tx, stopper) = (tx.clone(), stopper.clone());
        let mut params = json!({"device": d.id, "platform": d.platform.as_str()});
        if !sync && d.platform == Platform::Android {
            params["sync"] = json!(false);
        }
        // Not joined: one that isn't down at the limit is left to finish.
        let ran = std::thread::Builder::new().name("simee-shutdown".into()).spawn(move || {
            let _ = tx.send((i, stopper.shut_down(&d, &params)));
        });
        if let Err(e) = ran {
            let mut row = devices[i].row("failed");
            row["error"] = json!(format!("no thread to stop it on: {e}"));
            rows[i] = Some(row);
        }
    }
    drop(tx);
    while let Ok((i, done)) = rx.recv_timeout(within.saturating_sub(started.elapsed())) {
        let row = match done {
            Ok(answer) => {
                let mut row = devices[i].row("stopped");
                row["ms"] = json!(started.elapsed().as_millis() as u64);
                for key in ["synced", "sync_error"] {
                    if !answer[key].is_null() {
                        row[key] = answer[key].clone();
                    }
                }
                row
            }
            Err(e) => {
                let mut row = devices[i].row("failed");
                row["error"] = json!(e);
                row
            }
        };
        said(&row);
        rows[i] = Some(row);
    }
    let unfinished = |d: &Target| {
        let mut row = d.row("stopping");
        row["writing"] = json!(stopper.writing(d));
        said(&row);
        row
    };
    let mut unfinished = unfinished;
    rows.into_iter().zip(&devices).map(|(row, d)| row.unwrap_or_else(|| unfinished(d))).collect()
}

fn within(p: &Value) -> Result<Duration, String> {
    match p.get("within_s") {
        None | Some(Value::Null) => Ok(WITHIN_S),
        Some(v) => v
            .as_u64()
            .filter(|s| (LEAST_S..=MOST_S).contains(s))
            .ok_or_else(|| format!("`within_s` is whole seconds from {LEAST_S} to {MOST_S}, not {v}")),
    }
    .map(Duration::from_secs)
}

/// Whether `on` is the environment's set, the one its namespace derives, and nothing has made it: it has
/// no simulators to stop. The CLI sends the environment's set with every call, so a `set` parameter
/// doesn't mean that somebody named one; its path does.
pub(crate) fn lacks_own_set(s: &Session, on: &Result<Option<String>, String>) -> bool {
    #[cfg(test)]
    let state = s.fake_state_dir.clone();
    #[cfg(not(test))]
    let state = crate::state_dir();
    let (Some(state), Ok(Some(set))) = (state, on) else { return false };
    *on == crate::methods::environment_set(s) && crate::session_broker::is_own_set(&state, set) && !std::path::Path::new(set).is_dir()
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (within, force) = (within(p)?, opt_bool(p, "force")?.unwrap_or(false));
    let (sync, platform) = (opt_bool(p, "sync")?.unwrap_or(true), opt_platform(p)?);
    let mut ask = json!({"brief": true});
    if let Some(platform) = platform {
        ask["platform"] = json!(platform.as_str());
    }
    let set = p.get("set").filter(|v| !v.is_null()).cloned();
    if let Some(set) = &set {
        ask["set"] = set.clone();
    }
    // Another set that isn't there is mistyped or on a volume that isn't mounted: its devices may well run.
    let on = crate::methods::device_set(s, p);
    let rows = if platform == Some(Platform::Android) || lacks_own_set(s, &on) {
        crate::methods::call(s, "devices", &ask)?
    } else {
        crate::methods::listed_in(&on, || crate::methods::call(s, "devices", &ask))?
    };
    let sessions = match crate::state_dir() {
        Some(state) => crate::session_broker::open_devices(&state)?,
        None => Vec::new(),
    };
    let sorted = sort(rows.as_array().map(Vec::as_slice).unwrap_or_default(), &crate::lease::all_held(), &sessions, force);
    let (mut devices, mut left) = (Vec::new(), Vec::new());
    for (target, why) in sorted {
        match why {
            None => devices.push(target),
            Some(why) => {
                let mut row = target.row("left");
                row["reason"] = json!(why);
                left.push(row);
            }
        }
    }
    let host = Arc::new(Host { fleet: Fleet::of(s), force, set });
    let mut said = |row: &Value| {
        crate::progress::call_progress(&format!(
            "{}: {}",
            row["name"].as_str().unwrap_or_default(),
            row["state"].as_str().unwrap_or_default()
        ));
    };
    let mut out = stop(&host, devices, sync, within, &mut said);
    let count = |rows: &[Value], state: &str| rows.iter().filter(|r| r["state"] == state).count();
    let (stopped, stopping, failed) = (count(&out, "stopped"), count(&out, "stopping"), count(&out, "failed"));
    let kept = left.len();
    out.append(&mut left);
    Ok(json!({
        "devices": out, "stopped": stopped, "left": kept, "stopping": stopping, "failed": failed,
        "within_s": within.as_secs(), "ok": stopping + failed == 0,
    }))
}

#[cfg(test)]
#[path = "shutdown_all_tests.rs"]
mod tests;
