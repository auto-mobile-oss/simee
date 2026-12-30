//! The pool runner (#3435): carries out `sim_core::broker::pool::plan`'s actions through the
//! method table, and `pools`, the read of each pool's members and what the policy plans next.
//!
//! - A pool is a file, `<state dir>/broker/pools/<name>.json` ([`PoolConfig`]); its members are
//!   kept in `<state dir>/broker/pool-members/<name>.json` ([`Book`]). `pool_set` (#2466) writes
//!   the first, atomically, and `pool_delete` removes both once no member is assigned.
//! - [`run_pass`] is one pass: it refreshes the members from `devices`, reads the host verdict
//!   and the farm's ceiling from `farm_status`, asks the policy for actions and carries them
//!   out through [`Methods`] (`boot_many` with `admission: "refuse"`, `park`, `unpark`,
//!   `shutdown`). It takes `now` as an argument and never sleeps, so tests drive it with an
//!   explicit clock and a fake table.
//! - A pool with `requirements` creates a device (`create`, tagged [`CREATED_BY`]) when no
//!   candidate is free, records its baseline after the first boot, and deletes it when the member
//!   goes. The book says which devices those are ([`Record::created`]); a candidate is a device
//!   someone made, and the pool only boots it and shuts it down.
//! - A session's lease is what makes a member `assigned`: a pass sees it whether or not the broker
//!   called [`assign`], and one whose lease ended without a [`release`] is treated as left dirty.
//!   [`settle`] then runs the disposition ladder's steps: `erase` for `baseline`, `delete` for
//!   `destroy`.
//! - A hold or a backoff verdict, or a farm already at its ceiling, boots nothing. A boot the
//!   host refuses as a whole is tried device by device, so a farm cap with room for some boots
//!   those, and counts against no member. A device that fails to boot or that stops by itself is
//!   booted again on a later pass, and quarantined after `quarantine_after` failures with neither a
//!   clean session nor [`FAILURE_WINDOW_S`] of uptime between them. A quarantined member keeps its
//!   slot against `max` and is left alone.
//! - `pool_run` takes the pool's pass lock (`try_lock`): a second caller answers busy. A device
//!   leased by another owner is never booted, parked or shut down by the runner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::disposition::{Ladder, Outcome, Rung, Step};
use sim_core::broker::pool::{Action, Liveness, Member, MemberState, Platform, Verdict, plan};
use sim_core::broker::pool_state::{Book, PoolConfig, Record, release_step, valid_name};
use sim_core::broker::requirement::{self, Requirement};
use sim_core::hostfs::Unlocking;

use crate::in_set::{InSet, other_set};
use crate::methods::Session;
use crate::params::str_param;

pub(crate) const METHODS: &[&str] = &["pools", "pool_run", "pool_set", "pool_drain", "pool_delete"];

/// `create`'s `created_by` for a device a pool makes: `reclaim {created_by: "pool"}` finds them.
const CREATED_BY: &str = "pool";
/// An idle member up this long has its failures forgotten: AutoMobile's restart window.
const FAILURE_WINDOW_S: u64 = sim_core::broker::restart_budget::DEFAULT_WINDOW_MS / 1000;
/// The lease a pool holds while it erases or deletes a member.
const LEASE_S: u64 = 900;

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

const NO_STATE: &str = "no state directory for the pools: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR";

/// The host's verdict for a pool's platform, and how many more devices the farm's ceiling lets in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Host {
    pub verdict: Verdict,
    /// Why the verdict is a hold the host didn't give: the ceiling, or an unreadable farm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// Devices the farm's ceiling still admits; `None` without a ceiling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<usize>,
}

fn platform_name(p: Platform) -> &'static str {
    match p {
        Platform::Android => "android",
        Platform::Ios => "ios",
    }
}

/// Reads `farm_status`: the platform's headroom verdict, held when the ceiling is reached.
pub(crate) fn host(t: &mut dyn Methods, platform: Platform) -> Host {
    let status = match t.call("farm_status", &json!({})) {
        Ok(v) => v,
        Err(e) => return Host { verdict: Verdict::Hold, held_by: Some(format!("farm_status: {e}")), room: None },
    };
    host_of(&status, platform)
}

/// [`host`] of a `farm_status` answer.
pub(crate) fn host_of(status: &Value, platform: Platform) -> Host {
    let room = status["ceiling"].as_u64().map(|c| (c as usize).saturating_sub(status["running"].as_u64().unwrap_or(0) as usize));
    if room == Some(0) {
        let c = status["ceiling"].as_u64().unwrap_or(0);
        return Host { verdict: Verdict::Hold, held_by: Some(format!("farm_ceiling: {c} devices run, the ceiling")), room };
    }
    let verdict = status["headroom"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|h| h["platform"] == platform_name(platform))
        .and_then(|h| serde_json::from_value::<Verdict>(h["verdict"].clone()).ok());
    match verdict {
        Some(verdict) => Host { verdict, held_by: None, room },
        None => Host { verdict: Verdict::Hold, held_by: Some(format!("farm_status has no {} headroom", platform_name(platform))), room },
    }
}

/// What one pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Pass {
    pub pool: String,
    pub verdict: Option<Verdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// What the policy asked for.
    pub actions: Vec<Action>,
    /// Devices made for the pool this pass.
    pub created: Vec<String>,
    pub booted: Vec<String>,
    /// Devices whose boot failed this pass, with the reason.
    pub failed: Vec<Value>,
    pub quarantined: Vec<String>,
    /// Members dropped: shut down, retired or replaced.
    pub removed: Vec<String>,
    /// Calls that failed without a member to blame, or that left a member as it was.
    pub errors: Vec<String>,
}

/// Brings the book in line with what `devices` lists and who holds each member's lease.
/// A member in the namespace's other iOS device set (`state`'s) is looked for there (#6070).
fn refresh(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, now: u64, state: &Path, pass: &mut Pass) {
    let mut list = || t.call("devices", &json!({"platform": platform_name(config.platform), "brief": true}));
    let listed = match config.platform {
        Platform::Ios => crate::methods::listed_in(&crate::default_device_set(), list),
        Platform::Android => list(),
    };
    let listing = match listed {
        Ok(v) => v,
        Err(e) => {
            pass.errors.push(format!("devices: {e}"));
            return;
        }
    };
    let ids: Vec<String> = book.members.iter().map(|r| r.member.id.clone()).collect();
    let state_in = |listing: &Value, id: &str| {
        let row = listing.as_array().into_iter().flatten().find(|d| d["udid"] == id);
        row.and_then(|d| d["state"].as_str()).map(str::to_owned)
    };
    let mut others: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for id in ids {
        let mut listed = state_in(&listing, &id);
        if listed.is_none()
            && config.platform == Platform::Ios
            && let Some(set) = other_set(state, &id)
        {
            let other = others.entry(set).or_insert_with_key(|set| {
                let answer = t.call("devices", &json!({"platform": "ios", "brief": true, "set": set}));
                answer.map_err(|e| pass.errors.push(format!("devices in {set}: {e}"))).ok()
            });
            // Its set can't be read: nothing says how the member is.
            let Some(other) = other else { continue };
            listed = state_in(other, &id);
        }
        refresh_member(t, config, book, &id, listed.as_deref(), now, pass);
    }
}

fn refresh_member(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, id: &str, listed: Option<&str>, now: u64, pass: &mut Pass) {
    let Some(r) = book.get_mut(id) else { return };
    match (r.member.state, listed) {
        (MemberState::Quarantined, _) => return,
        // Deleted outside the pool, or by a delete that answered with an error.
        (MemberState::Destroying, None) => return drop_record(book, id, pass),
        (MemberState::Creating, None) if r.created => return drop_record(book, id, pass),
        (MemberState::Destroying, Some(_)) => {
            if let Err(e) = drop_member(t, &config.pool.name, book, id) {
                pass.errors.push(e);
            } else {
                pass.removed.push(id.to_owned());
            }
            return;
        }
        (MemberState::Creating, _) => {}
        (state, Some("Booted")) => {
            r.member.lost = false;
            r.member.liveness = Liveness::Assignable;
            if state == MemberState::Warming {
                r.member.state = MemberState::Idle;
                r.member.idle_since_s = now;
            } else if state == MemberState::Idle && now.saturating_sub(r.member.idle_since_s) >= FAILURE_WINDOW_S {
                r.failures = 0;
            }
        }
        (_, Some("Booting")) => r.member.lost = false,
        // It stopped by itself: booted again, and counted, so one that keeps stopping is left alone.
        (MemberState::Idle | MemberState::Warming, Some(_)) => {
            r.member.state = MemberState::Creating;
            r.member.parked = false;
            if book.failed(id, config.quarantine_after) {
                pass.quarantined.push(id.to_owned());
                return;
            }
        }
        _ => r.member.lost = true,
    }
    let Some((state, lost)) = book.get_mut(id).map(|r| (r.member.state, r.member.lost)) else { return };
    let held = match holder(t, id) {
        Ok(h) => h.filter(|h| *h != owner_name(&config.pool.name)),
        // A device the host no longer has: nobody holds it.
        Err(_) if lost => None,
        Err(_) => return,
    };
    match (state, held) {
        (MemberState::Creating | MemberState::Warming | MemberState::Idle, Some(h)) if h.starts_with(SESSION) => {
            book.assign(id);
        }
        (MemberState::Assigned | MemberState::Resetting, None) if lost => book.idle(id, now),
        (MemberState::Assigned | MemberState::Resetting, None) => {
            // The session ended without a word: what it left is unknown.
            let pool = &config.pool.name;
            let done = claimed(t, pool, id, |t, owner| settle(t, config, book, id, Outcome::Dirty, owner, now));
            if let Err(e) = done {
                pass.errors.push(e);
            }
            if book.get_mut(id).is_some_and(|r| r.member.state == MemberState::Quarantined) {
                pass.quarantined.push(id.to_owned());
            }
        }
        _ => {}
    }
}

fn drop_record(book: &mut Book, id: &str, pass: &mut Pass) {
    book.remove(id);
    pass.removed.push(id.to_owned());
}

/// Runs `f` under the pool's own lease on `id`, so no session takes the device halfway through an
/// erase or a delete.
fn claimed<R>(t: &mut dyn Methods, pool: &str, id: &str, f: impl FnOnce(&mut dyn Methods, &str) -> Result<R, String>) -> Result<R, String> {
    let owner = owner_name(pool);
    let lease = |action: &str| json!({"device": id, "action": action, "owner": owner, "ttl_s": LEASE_S, "persist": true});
    t.call("device_lease", &lease("acquire")).map_err(|e| format!("lease {id}: {e}"))?;
    let done = f(t, &owner);
    // A deleted device has no lease left to release.
    let _ = t.call("device_lease", &lease("release"));
    done
}

/// Stops and deletes a device the pool created.
fn destroy(t: &mut dyn Methods, id: &str, owner: &str) -> Result<(), String> {
    let p = json!({"device": id, "owner": owner});
    // It may be off already; a stop that matters fails the delete too.
    let _ = t.call("shutdown", &p);
    t.call("delete", &p).map(drop).map_err(|e| format!("delete {id}: {e}"))
}

/// Lets a member go: one the pool created is deleted, a candidate shut down. A created device that
/// couldn't be deleted stays in the book as `destroying`, and each pass tries again.
fn drop_member(t: &mut dyn Methods, pool: &str, book: &mut Book, id: &str) -> Result<(), String> {
    let Some((created, state)) = book.get_mut(id).map(|r| (r.created, r.member.state)) else { return Ok(()) };
    if created {
        if let Err(e) = claimed(t, pool, id, |t, owner| destroy(t, id, owner)) {
            if let Some(r) = book.get_mut(id) {
                r.member.state = MemberState::Destroying;
            }
            return Err(e);
        }
    } else if state != MemberState::Creating {
        t.call("shutdown", &json!({"device": id, "owner": owner_name(pool)})).map_err(|e| format!("shutdown {id}: {e}"))?;
    }
    book.remove(id);
    Ok(())
}

/// Runs what is left of the disposition ladder on a member a session gave back with `outcome`, as
/// `owner`, who holds its lease: ready again, erased and to be booted, deleted, or quarantined.
/// The error is what went wrong on the way; the book has where it ended.
fn settle(
    t: &mut dyn Methods,
    config: &PoolConfig,
    book: &mut Book,
    id: &str,
    outcome: Outcome,
    owner: &str,
    now: u64,
) -> Result<(), String> {
    let (mut ladder, mut errors) = (None::<Ladder>, Vec::new());
    while let Some(r) = book.get_mut(id) {
        match release_step(config, r, outcome, ladder, now) {
            Step::Run(rung) => {
                let done = if rung == Rung::Destroy {
                    destroy(t, id, owner)
                } else {
                    let p = json!({"device": id, "owner": owner});
                    let _ = t.call("shutdown", &p);
                    t.call("erase", &p).map(drop).map_err(|e| format!("erase {id}: {e}"))
                };
                match done {
                    Ok(()) if rung == Rung::Destroy => book.remove(id),
                    Ok(()) => {
                        r.member.state = MemberState::Creating;
                        r.member.parked = false;
                        r.baseline = false;
                        break;
                    }
                    Err(e) => {
                        errors.push(e);
                        ladder = Some(ladder.unwrap_or_default().record(rung, Outcome::Failed));
                    }
                }
            }
            Step::Quarantine(_) => {
                r.member.state = MemberState::Quarantined;
                break;
            }
            Step::Done { .. } | Step::Defer(_) => {
                if outcome == Outcome::Clean {
                    r.failures = 0;
                }
                book.idle(id, now);
                if outcome == Outcome::Failed {
                    book.failed(id, config.quarantine_after);
                }
                break;
            }
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

/// Boots every member still `Creating` in one `boot_many` for each device set they are in; a device that fails counts toward its
/// quarantine.
fn boot_creating(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, now: u64, state: &Path, pass: &mut Pass) {
    let creating: Vec<String> =
        book.members.iter().filter(|r| r.member.state == MemberState::Creating).map(|r| r.member.id.clone()).collect();
    // A device someone leased since it was added stays `Creating`, unbooted, until the lease ends.
    let mut sets: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for id in creating {
        match leased_by_other(t, &config.pool.name, &id) {
            None => sets.entry(other_set(state, &id)).or_default().push(id),
            Some(holder) => pass.errors.push(format!("{id} is leased by {holder}: not booted")),
        }
    }
    let mut boot = |ids: &[String]| {
        let owner = owner_name(&config.pool.name);
        t.call("boot_many", &json!({"devices": ids, "admission": "refuse", "platform": platform_name(config.platform), "owner": owner}))
    };
    let mut answers = Vec::new();
    for ids in sets.into_values() {
        match boot(&ids) {
            Ok(v) => answers.push((ids, v)),
            // The host or the farm refused the whole call: nobody's fault. Those it has room for boot
            // one by one, the rest on a later pass.
            Err(e) => {
                pass.errors.push(format!("boot_many: {e}"));
                if ids.len() > 1 {
                    for id in ids {
                        let Ok(v) = boot(std::slice::from_ref(&id)) else { break };
                        answers.push((vec![id], v));
                    }
                }
            }
        }
    }
    for (id, result) in answers.iter().flat_map(|(ids, v)| ids.iter().map(move |id| (id, v))) {
        let entry = result["devices"].as_array().into_iter().flatten().find(|d| d["device"] == id.as_str());
        match entry.and_then(|d| d["error"].as_str()) {
            None if entry.is_some() => {
                book.idle(id, now);
                if let Some(r) = book.get_mut(id) {
                    r.member.lost = false;
                }
                pass.booted.push(id.clone());
            }
            None => pass.errors.push(format!("boot_many: no answer for {id}")),
            Some(e) => {
                pass.failed.push(json!({"device": id, "error": e}));
                if book.failed(id, config.quarantine_after) {
                    pass.quarantined.push(id.clone());
                }
            }
        }
    }
}

/// Records the state of each device the pool created once it is up, before any session has it:
/// what a session's close resets it to.
fn capture_baselines(t: &mut dyn Methods, pool: &str, book: &mut Book, pass: &mut Pass) {
    for r in book.members.iter_mut().filter(|r| r.created && !r.baseline && r.member.state == MemberState::Idle && !r.member.lost) {
        match t.call("reset", &json!({"device": r.member.id, "action": "capture", "owner": owner_name(pool)})) {
            // Not taken again: a session may have had the device by then, and its files would pass for the device's own.
            Ok(v) => {
                if let Some(e) = v["files_error"].as_str() {
                    pass.errors.push(format!("the baseline of {} has no files, so a reset leaves those sessions add: {e}", r.member.id));
                }
                r.baseline = true;
            }
            Err(e) => pass.errors.push(format!("recording the baseline of {}: {e}", r.member.id)),
        }
    }
}

/// One pass over a pool: refresh, plan, carry out, boot what was added. `waiting` is the sessions
/// waiting for a member; `now` is seconds on the caller's clock. `save` keeps the book each time a
/// member was added: a pass killed while it boots must not leave a device no book names (#2466).
fn run_pass(
    t: &mut dyn Methods,
    config: &PoolConfig,
    book: &mut Book,
    waiting: u32,
    now: u64,
    state: &Path,
    save: &dyn Fn(&Book) -> Result<(), String>,
) -> Pass {
    let t: &mut dyn Methods = &mut InSet::by_device(t, state);
    let mut pass = Pass { pool: config.pool.name.clone(), ..Pass::default() };
    refresh(t, config, book, now, state, &mut pass);
    let host = host(t, config.platform);
    pass.verdict = Some(host.verdict);
    pass.held_by = host.held_by.clone();
    let actions = plan(&config.pool, &book.snapshot(), host.verdict, waiting, now);
    let mut room = host.room.unwrap_or(usize::MAX);
    let owner = owner_name(&config.pool.name);
    for action in &actions {
        // A member someone else leased is theirs for now: leave it be.
        if let Action::Park { id } | Action::Unpark { id } | Action::Shutdown { id, .. } | Action::Retire { id, .. } = action
            && let Some(holder) = leased_by_other(t, &config.pool.name, id)
        {
            pass.errors.push(format!("{id} is leased by {holder}: left alone"));
            continue;
        }
        match action {
            Action::Park { id } => match t.call("park", &json!({"device": id, "owner": owner})) {
                Ok(_) => {
                    if let Some(r) = book.get_mut(id) {
                        r.member.parked = true;
                    }
                }
                Err(e) => pass.errors.push(format!("park {id}: {e}")),
            },
            Action::Unpark { id } => match t.call("unpark", &json!({"device": id, "owner": owner})) {
                Ok(_) => {
                    if let Some(r) = book.get_mut(id) {
                        r.member.parked = false;
                    }
                }
                Err(e) => pass.errors.push(format!("unpark {id}: {e}")),
            },
            Action::Shutdown { id, .. } | Action::Retire { id, .. } => {
                // A device the host no longer has needs no shutdown; any other failure is retried.
                let gone = matches!(action, Action::Retire { reason: sim_core::broker::pool::RetireReason::Stale, .. });
                match drop_member(t, &config.pool.name, book, id) {
                    Ok(()) => pass.removed.push(id.clone()),
                    Err(e) => {
                        if gone {
                            drop_record(book, id, &mut pass);
                        }
                        pass.errors.push(e);
                    }
                }
            }
            Action::Replace { id } => {
                book.remove(id);
                pass.removed.push(id.clone());
                add_next(t, book, config, &mut room, &mut pass);
                pass.errors.extend(save(book).err());
            }
            Action::Boot { count } => {
                for _ in 0..*count {
                    add_next(t, book, config, &mut room, &mut pass);
                    pass.errors.extend(save(book).err());
                }
            }
        }
    }
    pass.actions = actions;
    // Members still `Creating` (new, or a boot that failed before) are booted only while the host admits.
    if host.verdict == Verdict::Admit && !config.pool.draining {
        boot_creating(t, config, book, now, state, &mut pass);
    }
    capture_baselines(t, &config.pool.name, book, &mut pass);
    pass
}

/// Who holds `id`'s lease.
fn holder(t: &mut dyn Methods, id: &str) -> Result<Option<String>, String> {
    let v = t.call("device_lease", &json!({"device": id, "action": "status"}))?;
    Ok((v["held"] == true).then(|| v["holder"]["owner"].as_str().unwrap_or("another holder").to_owned()))
}

/// The holder of `id`'s lease when it isn't this pool's. A lease that can't be read counts as held
/// by someone: the runner never boots or claims a device it can't show is free.
fn leased_by_other(t: &mut dyn Methods, pool: &str, id: &str) -> Option<String> {
    match holder(t, id) {
        Ok(h) => h.filter(|h| *h != owner_name(pool)),
        Err(e) => Some(format!("lease unreadable: {e}")),
    }
}

/// What a broker session's lease owner starts with.
const SESSION: &str = "session:";

/// The owner the pool's calls carry.
fn owner_name(pool: &str) -> String {
    format!("pool:{pool}")
}

/// Creates a device that meets `req` for the pool; its id.
fn create(t: &mut dyn Methods, pool: &str, req: &Requirement) -> Result<String, String> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    fn rows<T: serde::de::DeserializeOwned>(t: &mut dyn Methods, method: &str, req: &Requirement) -> Result<Vec<T>, String> {
        let v = t.call(method, &json!({"platform": req.platform})).map_err(|e| format!("{method}: {e}"))?;
        serde_json::from_value(v).map_err(|e| format!("{method}: {e}"))
    }
    let (runtimes, types) = (rows(t, "runtimes", req)?, rows(t, "device_types", req)?);
    let plan = requirement::provision(req, &runtimes, &types, sim_core::form_factor::host_abi(), crate::session_broker::ios_push())
        .map_err(|r| r.message)?;
    let name = format!("pool-{pool}-{:x}-{:x}-{}", unix_now(), std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let mut p = json!({"name": name, "platform": req.platform, "form_factor": plan.form_factor, "created_by": CREATED_BY});
    let (hardware, runtime) = match req.platform {
        sim_core::platform::Platform::Ios => ("device_type", "runtime"),
        sim_core::platform::Platform::Android => ("device", "system_image"),
    };
    if let Some(h) = plan.hardware {
        p[hardware] = json!(h);
    }
    p[runtime] = json!(plan.runtime);
    let made = t.call("create", &p).map_err(|e| format!("create: {e}"))?;
    made["udid"].as_str().map(str::to_owned).ok_or_else(|| format!("create returned no device: {made}"))
}

/// Adds the next candidate no one leases as a member to boot, else a device created to the pool's
/// `requirements`, while the ceiling has room. A candidate leased by another owner is skipped, so
/// the pool holds rather than boots it.
fn add_next(t: &mut dyn Methods, book: &mut Book, config: &PoolConfig, room: &mut usize, pass: &mut Pass) {
    if *room == 0 {
        return;
    }
    let free: Vec<String> = book.free_candidates(config).into_iter().map(str::to_owned).collect();
    if free.is_empty() && config.requirements.is_none() {
        pass.errors.push(format!("pool `{}` has no candidate left to boot", config.pool.name));
        return;
    }
    for c in free {
        match leased_by_other(t, &config.pool.name, &c) {
            None => {
                book.add(&c, config.platform);
                *room = room.saturating_sub(1);
                return;
            }
            Some(holder) => pass.errors.push(format!("{c} is leased by {holder}: not booted")),
        }
    }
    match config.requirements.as_ref().map(|req| create(t, &config.pool.name, req)) {
        Some(Ok(id)) => {
            book.add(&id, config.platform);
            if let Some(r) = book.get_mut(&id) {
                r.created = true;
            }
            *room = room.saturating_sub(1);
            pass.created.push(id);
        }
        Some(Err(e)) => pass.errors.push(e),
        None => {}
    }
}

fn pools_dir(state: &Path) -> PathBuf {
    state.join("broker").join("pools")
}

fn book_path(state: &Path, name: &str) -> PathBuf {
    state.join("broker").join("pool-members").join(format!("{name}.json"))
}

/// The pool's pass lock: `<state dir>/broker/pool-members/<name>.lock`, never deleted. A second
/// caller is told the pool is busy instead of waiting. Released when the guard drops, on every path.
fn lock_pool(state: &Path, name: &str) -> Result<Unlocking, String> {
    let path = book_path(state, name).with_extension("lock");
    let dir = path.parent().ok_or("no directory for the pool's lock")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("can't open {}: {e}", path.display()))?;
    // Released by `Unlocking`'s drop, not left to the close: a child another thread forked holds a
    // copy of the open file until it execs, and would keep the lock held for that long (#4637).
    let f = Unlocking(f);
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!("pool `{name}` is busy: another pool_run holds {}", path.display())),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("can't lock {}: {e}", path.display())),
    }
}

fn load_config(state: &Path, name: &str) -> Result<PoolConfig, String> {
    let path = pools_dir(state).join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("pool `{name}`: can't read {}: {e}", path.display()))?;
    PoolConfig::parse(name, &text)
}

fn load_book(state: &Path, name: &str) -> Result<Book, String> {
    let path = book_path(state, name);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("pool `{name}`: {} is unreadable: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Book::default()),
        Err(e) => Err(format!("pool `{name}`: can't read {}: {e}", path.display())),
    }
}

/// How many members of each pool are idle (warm, leased to the pool, waiting for a session), from
/// the books alone. A pool whose book can't be read is left out.
pub(crate) fn warm(state: &Path) -> Vec<(String, usize)> {
    let idle = |b: Book| b.members.iter().filter(|r| r.member.state == MemberState::Idle && !r.member.lost).count();
    let pools = names(state, None).unwrap_or_default();
    pools.into_iter().filter_map(|n| load_book(state, &n).ok().map(|b| (n, idle(b)))).collect()
}

/// Writes `text` to `path` through a temp file beside it and a rename, so a reader sees the old
/// file or the new one, never half of it.
fn write_atomic(path: &Path, text: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = path.with_extension(format!("json.{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
        std::fs::remove_file(&tmp).ok();
        format!("can't write {}: {e}", path.display())
    })
}

fn save_book(state: &Path, name: &str, book: &Book) -> Result<(), String> {
    write_atomic(&book_path(state, name), &serde_json::to_vec_pretty(book).map_err(|e| e.to_string())?)
}

/// The names of the pools with a file, sorted; or just `only`.
fn names(state: &Path, only: Option<&str>) -> Result<Vec<String>, String> {
    if let Some(n) = only {
        if !valid_name(n) {
            return Err(format!("`{n}` isn't a pool name"));
        }
        return Ok(vec![n.to_owned()]);
    }
    let mut out: Vec<String> = match std::fs::read_dir(pools_dir(state)) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_owned))
            .filter(|n| valid_name(n))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("can't read {}: {e}", pools_dir(state).display())),
    };
    out.sort();
    Ok(out)
}

fn member_json(r: &Record) -> Value {
    let mut v = serde_json::to_value(&r.member).unwrap_or(Value::Null);
    v["failures"] = json!(r.failures);
    v["created"] = json!(r.created);
    v
}

/// `pools`: each pool's settings, members and states, the host verdict and what the policy plans next.
pub(crate) fn pools(t: &mut dyn Methods, state: &Path, only: Option<&str>, now: u64) -> Result<Value, String> {
    let mut out = Vec::new();
    for name in names(state, only)? {
        let path = pools_dir(state).join(format!("{name}.json"));
        if only.is_some() && !path.exists() && !book_path(state, &name).exists() {
            return Err(format!("{}{name}` ({} doesn't exist)", crate::NO_POOL, path.display()));
        }
        let entry = load_config(state, &name).and_then(|mut config| {
            let book = load_book(state, &name)?;
            config.pool.draining = book.draining;
            let host = host(t, config.platform);
            let next = plan(&config.pool, &book.snapshot(), host.verdict, 0, now);
            Ok(json!({
                "name": name, "platform": config.platform, "warm_min": config.pool.warm_min, "max": config.pool.max,
                "idle_ttl_s": config.pool.idle_ttl_s, "max_uses": config.pool.max_uses, "park": config.pool.park,
                "quarantine_after": config.quarantine_after, "candidates": config.candidates,
                "verdict": host.verdict, "held_by": host.held_by,
                "requirements": config.requirements, "reset": config.reset.name(), "draining": book.draining,
                "members": book.members.iter().map(member_json).collect::<Vec<_>>(),
                "next": next,
            }))
        });
        out.push(entry.unwrap_or_else(|e| json!({"name": name, "error": e})));
    }
    if let Some(n) = only
        && out.iter().all(|p| p.get("error").is_some())
        && let Some(e) = out.first().and_then(|p| p["error"].as_str())
    {
        return Err(format!("{e} (pool `{n}`)"));
    }
    Ok(json!({"pools": out}))
}

/// `pool_run`: one pass over each pool (or `name`), its book saved after.
pub(crate) fn run(t: &mut dyn Methods, state: &Path, only: Option<&str>, now: u64) -> Result<Value, String> {
    let mut out = Vec::new();
    for name in names(state, only)? {
        let pass = load_config(state, &name).and_then(|mut config| {
            // One pass per pool at a time, across processes: held until `_held` drops.
            let _held = lock_pool(state, &name)?;
            let mut book = load_book(state, &name)?;
            config.pool.draining = book.draining;
            let pass = run_pass(t, &config, &mut book, 0, now, state, &|b| save_book(state, &name, b));
            save_book(state, &name, &book)?;
            Ok(pass)
        });
        match pass {
            Ok(p) => out.push(serde_json::to_value(p).map_err(|e| e.to_string())?),
            Err(e) if only.is_some() => return Err(e),
            Err(e) => out.push(json!({"pool": name, "error": e})),
        }
    }
    Ok(json!({"passes": out}))
}

/// `pool_set`: checks the pool's settings and writes `<state dir>/broker/pools/<name>.json`,
/// replacing the pool's file; its members stay as the book has them, and a drained pool runs again.
/// Refused when `requirements` changes while the pool has devices created to the old ones.
pub(crate) fn set(state: &Path, name: &str, settings: &Value) -> Result<Value, String> {
    let (config, text) = PoolConfig::render(name, settings)?;
    let path = pools_dir(state).join(format!("{name}.json"));
    // Not while a `pool_run` or `pool_delete` works on the pool.
    let _held = lock_pool(state, name)?;
    let created = !path.exists();
    let mut book = load_book(state, name).unwrap_or_default();
    if book.members.iter().any(|r| r.created) && load_config(state, name).is_ok_and(|old| old.requirements != config.requirements) {
        return Err(format!("pool `{name}` has devices created to its old requirements: `pool_drain` it first"));
    }
    write_atomic(&path, text.as_bytes())?;
    if book.draining {
        book.draining = false;
        save_book(state, name, &book)?;
    }
    Ok(json!({"name": name, "created": created, "path": path.display().to_string(), "pool": config.to_json()}))
}

/// `pool_drain`: lets every member no session holds go and keeps the pool from booting until
/// `pool_set` sets it again. A member in use goes on the first pass after its session ends.
pub(crate) fn drain(t: &mut dyn Methods, state: &Path, name: &str, confirm: bool, now: u64) -> Result<Value, String> {
    if !valid_name(name) {
        return Err(format!("`{name}` isn't a pool name"));
    }
    if !confirm {
        return Err(format!(
            "missing parameter `confirm`: pool_drain shuts down pool `{name}`'s members and deletes those it created: pass confirm: true"
        ));
    }
    let mut config = load_config(state, name)?;
    let _held = lock_pool(state, name)?;
    let mut book = load_book(state, name)?;
    (config.pool.draining, book.draining) = (true, true);
    save_book(state, name, &book)?;
    let pass = run_pass(t, &config, &mut book, 0, now, state, &|b| save_book(state, name, b));
    save_book(state, name, &book)?;
    let left = |of: fn(MemberState) -> bool| -> Vec<&str> {
        book.members.iter().filter(|r| of(r.member.state)).map(|r| r.member.id.as_str()).collect()
    };
    Ok(json!({
        "name": name, "draining": true, "drained": pass.removed,
        "assigned": left(|s| s == MemberState::Assigned),
        "quarantined": left(|s| s == MemberState::Quarantined),
        "cleanup_pending": left(|s| !matches!(s, MemberState::Assigned | MemberState::Quarantined)),
        "errors": pass.errors,
    }))
}

/// `pool_delete`: shuts down the pool's idle members, deletes the devices it created and removes
/// its config and book. Refused without `confirm: true`, and while any member is assigned (nothing
/// is shut down then). The pass lock is held throughout, so a `pool_run` can't boot into the pool being deleted; the lock
/// file stays. A shutdown that fails stops the delete with the files kept, to try again.
pub(crate) fn delete(t: &mut dyn Methods, state: &Path, name: &str, confirm: bool) -> Result<Value, String> {
    if !valid_name(name) {
        return Err(format!("`{name}` isn't a pool name"));
    }
    if !confirm {
        return Err(format!("pool_delete removes pool `{name}` and shuts down its idle members: pass confirm: true"));
    }
    let t: &mut dyn Methods = &mut InSet::by_device(t, state);
    let config_path = pools_dir(state).join(format!("{name}.json"));
    // A book alone (its config already gone) is a pool left half deleted: deleting finishes it.
    if !config_path.exists() && !book_path(state, name).exists() {
        return Err(format!("{}{name}` ({} doesn't exist)", crate::NO_POOL, config_path.display()));
    }
    let _held = lock_pool(state, name)?;
    let mut book = load_book(state, name)?;
    let assigned: Vec<&str> =
        book.members.iter().filter(|r| r.member.state == MemberState::Assigned).map(|r| r.member.id.as_str()).collect();
    if !assigned.is_empty() {
        return Err(format!("pool `{name}` still has assigned members ({}): close their sessions first", assigned.join(", ")));
    }
    // A lease another owner holds (a session's) on any member refuses the delete before anything drains.
    // A lost member's device is gone from the host, so its lease can't be read and nobody holds it.
    for r in book.members.iter().filter(|r| !r.member.lost) {
        if let Some(holder) = leased_by_other(t, name, &r.member.id) {
            if let Some(undoing) = crate::lease::undoing_by(&r.member.id, &holder) {
                return Err(format!("{undoing}; nothing shut down, pool `{name}` kept"));
            }
            let said = format!("{} is leased by {holder}: nothing shut down, pool `{name}` kept", r.member.id);
            return Err(sim_core::error_detail::coded("device_owned_by_other", said));
        }
    }
    let drain: Vec<(String, bool)> = book
        .members
        .iter()
        .filter(|r| (r.created || matches!(r.member.state, MemberState::Idle | MemberState::Warming)) && !r.member.lost)
        .map(|r| (r.member.id.clone(), r.created))
        .collect();
    let (mut shut_down, mut deleted) = (Vec::new(), Vec::new());
    for (id, created) in drain {
        if let Err(e) = drop_member(t, name, &mut book, &id) {
            save_book(state, name, &book)?;
            return Err(format!("{e} (pool `{name}` kept)"));
        }
        if created { deleted.push(id) } else { shut_down.push(id) }
    }
    let mut removed = Vec::new();
    for path in [config_path, book_path(state, name)] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push(path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("can't remove {}: {e}", path.display())),
        }
    }
    Ok(json!({"name": name, "shut_down": shut_down, "deleted": deleted, "removed": removed}))
}

/// The idle members of the pools on `platform`, the longest idle first: a session takes a match
/// among these before any other device, under every host verdict.
pub(crate) fn idle_members(state: &Path, platform: Platform) -> Vec<String> {
    let mut idle: Vec<Member> = names(state, None)
        .unwrap_or_default()
        .iter()
        .filter_map(|name| load_book(state, name).ok())
        .filter(|book| !book.draining)
        .flat_map(|book| book.members)
        .map(|r| r.member)
        .filter(|m| m.platform == platform && m.state == MemberState::Idle && !m.lost)
        .collect();
    idle.sort_by(|a, b| a.idle_since_s.cmp(&b.idle_since_s).then_with(|| a.id.cmp(&b.id)));
    idle.into_iter().map(|m| m.id).collect()
}

/// The members on `platform` that no session may have: quarantined ones, and those being deleted.
pub(crate) fn out_of_service(state: &Path, platform: Platform) -> Vec<String> {
    names(state, None)
        .unwrap_or_default()
        .iter()
        .filter_map(|name| load_book(state, name).ok())
        .flat_map(|book| book.members)
        .map(|r| r.member)
        .filter(|m| m.platform == platform && matches!(m.state, MemberState::Quarantined | MemberState::Destroying))
        .map(|m| m.id)
        .collect()
}

/// The pool `device` is a member of, its lock held: waits up to `wait` for a pass in progress.
fn pool_of(state: &Path, device: &str, wait: Duration) -> Result<Option<(String, Unlocking, Book)>, String> {
    let holds = |name: &String| load_book(state, name).is_ok_and(|b| b.members.iter().any(|r| r.member.id == device));
    let Some(name) = names(state, None)?.into_iter().find(holds) else { return Ok(None) };
    let until = Instant::now() + wait;
    loop {
        match lock_pool(state, &name) {
            Ok(held) => {
                let book = load_book(state, &name)?;
                return Ok(Some((name, held, book)));
            }
            Err(e) if Instant::now() >= until => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// A session took `device` and holds its lease as `owner`: a pool member is marked `assigned`, its
/// use counted, and unparked. Whether a pool has it. A busy pool is an error the session can pass
/// over: the next pass sees the lease and marks the member itself.
pub(crate) fn assign(t: &mut dyn Methods, state: &Path, device: &str, owner: &str) -> Result<bool, String> {
    let Some((name, _held, mut book)) = pool_of(state, device, Duration::from_secs(1))? else { return Ok(false) };
    if !book.assign(device) {
        return Ok(false);
    }
    let parked = book.get_mut(device).is_some_and(|r| std::mem::take(&mut r.member.parked));
    save_book(state, &name, &book)?;
    if parked {
        t.call("unpark", &json!({"device": device, "owner": owner})).map_err(|e| format!("unpark {device}: {e}"))?;
    }
    Ok(true)
}

/// A session is done with `device`, whose lease it still holds as `owner`: the pool puts the member
/// back in line, erases, deletes or quarantines it. `outcome` is how the session's own `reset`
/// ended: `Clean`, `Dirty` when it failed or left something, `Failed` when the device itself didn't
/// work. Whether a pool has it. Call it before the lease is released, so nobody takes the device
/// halfway through.
pub(crate) fn release(t: &mut dyn Methods, state: &Path, device: &str, owner: &str, outcome: Outcome, now: u64) -> Result<bool, String> {
    // A clean device can wait for the next pass; one that isn't must not look idle until then.
    let wait = Duration::from_secs(if outcome == Outcome::Clean { 1 } else { 60 });
    let Some((name, _held, mut book)) = pool_of(state, device, wait)? else { return Ok(false) };
    // An `assign` a busy pool missed.
    book.assign(device);
    let Some(r) = book.get_mut(device).filter(|r| r.member.state == MemberState::Assigned) else { return Ok(false) };
    r.member.state = MemberState::Resetting;
    let config = load_config(state, &name)?;
    save_book(state, &name, &book)?;
    let done = settle(t, &config, &mut book, device, outcome, owner, now);
    save_book(state, &name, &book)?;
    done.map(|()| true)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let state = crate::state_dir().ok_or(NO_STATE)?;
    let name = str_param(p, "name");
    match method {
        "pools" => pools(s, &state, name, unix_now()),
        "pool_run" => run(s, &state, name, unix_now()),
        "pool_set" => {
            let name = name.ok_or("missing parameter `name`")?;
            if ["platform", "requirements"].iter().all(|k| p.get(k).is_none_or(Value::is_null)) {
                return Err("bad_request: a pool needs its `platform` (`android` or `ios`), or `requirements` that name it".to_owned());
            }
            let mut settings = p.clone();
            if let Some(fields) = settings.as_object_mut() {
                // The name, and the `set` and `owner` the front ends add to every call (a device
                // set and a lease owner, not pool settings); anything else unknown is the caller's mistake and `render` says so.
                for injected in ["name", "set", "owner"] {
                    fields.remove(injected);
                }
            }
            set(&state, name, &settings)
        }
        "pool_drain" => {
            let name = name.ok_or("missing parameter `name`")?;
            drain(s, &state, name, p["confirm"] == true, unix_now())
        }
        "pool_delete" => {
            let name = name.ok_or("missing parameter `name`")?;
            let confirm =
                p.get("confirm").and_then(Value::as_bool).ok_or("missing parameter `confirm`: pass `confirm: true` to delete the pool")?;
            delete(s, &state, name, confirm)
        }
        other => Err(format!("unknown pool method `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use sim_core::broker::pool::{Action, ShutdownReason};
    use sim_core::platform::Platform as DevicePlatform;

    use super::*;

    /// A pass whose book is kept nowhere.
    fn run_pass(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, waiting: u32, now: u64) -> Pass {
        super::run_pass(t, config, book, waiting, now, Path::new("/nonexistent"), &|_| Ok(()))
    }

    /// A table with a few devices, a farm and a log of the calls it was made.
    struct Fake {
        /// Device id to state, as `devices` lists them.
        devices: BTreeMap<String, &'static str>,
        /// Devices whose boot fails.
        broken: BTreeSet<String>,
        /// Device id to the owner of its lease.
        leases: BTreeMap<String, String>,
        /// Devices whose lease status errors, as for one the host no longer has.
        lease_errors: BTreeSet<String>,
        /// Devices `create` made: a shutdown leaves them listed, a delete doesn't.
        made: BTreeSet<String>,
        /// Methods that fail.
        failing: BTreeSet<&'static str>,
        /// The method the process dies in.
        dies_in: Option<&'static str>,
        /// The most devices one `boot_many` is admitted for.
        admits: usize,
        verdict: &'static str,
        ceiling: Option<u64>,
        calls: Vec<(String, Value)>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                devices: BTreeMap::new(),
                broken: BTreeSet::new(),
                leases: BTreeMap::new(),
                lease_errors: BTreeSet::new(),
                made: BTreeSet::new(),
                failing: BTreeSet::new(),
                dies_in: None,
                admits: usize::MAX,
                verdict: "admit",
                ceiling: None,
                calls: Vec::new(),
            }
        }

        fn called(&self, method: &str) -> Vec<&Value> {
            self.calls.iter().filter(|(m, _)| m == method).map(|(_, p)| p).collect()
        }
    }

    impl Methods for Fake {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
            self.calls.push((method.to_owned(), params.clone()));
            assert!(self.dies_in != Some(method), "died in {method}");
            if self.failing.contains(method) {
                return Err("it failed".to_owned());
            }
            match method {
                "devices" => Ok(Value::Array(self.devices.iter().map(|(id, st)| json!({"udid": id, "state": st})).collect())),
                "farm_status" => Ok(json!({"ceiling": self.ceiling, "running": self.devices.values().filter(|s| **s == "Booted").count(),
                    "headroom": [{"platform": "android", "verdict": self.verdict}, {"platform": "ios", "verdict": self.verdict}]})),
                "boot_many" => {
                    if params["devices"].as_array().is_some_and(|d| d.len() > self.admits) {
                        return Err("held: over the cap".to_owned());
                    }
                    let mut out = Vec::new();
                    for d in params["devices"].as_array().expect("devices") {
                        let id = d.as_str().expect("id").to_owned();
                        if self.broken.contains(&id) {
                            out.push(json!({"device": id, "error": "no boot"}));
                        } else {
                            self.devices.insert(id.clone(), "Booted");
                            out.push(json!({"device": id, "boot_s": 1.0}));
                        }
                    }
                    Ok(json!({"devices": out}))
                }
                "shutdown" => {
                    let id = params["device"].as_str().expect("device");
                    if self.made.contains(id) {
                        self.devices.insert(id.to_owned(), "Shutdown");
                    } else {
                        self.devices.remove(id);
                    }
                    Ok(Value::Null)
                }
                "delete" => {
                    self.devices.remove(params["device"].as_str().expect("device"));
                    Ok(Value::Null)
                }
                "reset" if self.failing.contains("reset files") => Ok(json!({"files": null, "files_error": "no /sdcard"})),
                "erase" | "reset" => Ok(json!({})),
                "runtimes" => Ok(json!([{"identifier": "system-images;android-36;google_apis;arm64-v8a", "name": "Android 36",
                    "version": "36", "build": "1", "available": true, "platform": "android"}])),
                "device_types" => Ok(json!([{"identifier": "phone", "name": "Phone", "model": "", "product_family": "Android",
                    "screen_width": 1.0, "screen_height": 1.0, "screen_scale": 1.0, "platform": "android", "form_factor": "phone"}])),
                "create" => {
                    let id = format!("new{}", self.made.len() + 1);
                    self.made.insert(id.clone());
                    self.devices.insert(id.clone(), "Shutdown");
                    Ok(json!({"udid": id, "state": "Shutdown"}))
                }
                "device_lease" => {
                    let id = params["device"].as_str().expect("device").to_owned();
                    if self.lease_errors.contains(&id) {
                        return Err("no such device".to_owned());
                    }
                    let owner = params["owner"].as_str().unwrap_or("");
                    match params["action"].as_str() {
                        Some("acquire") if self.leases.get(&id).is_some_and(|h| h != owner) => {
                            return Err("device_owned_by_other".to_owned());
                        }
                        Some("acquire") => drop(self.leases.insert(id.clone(), owner.to_owned())),
                        Some("release") => drop(self.leases.remove(&id)),
                        _ => {}
                    }
                    let holder = self.leases.get(&id);
                    Ok(json!({"held": holder.is_some(), "holder": holder.map(|o| json!({"owner": o}))}))
                }
                "park" | "unpark" => Ok(json!({})),
                other => Err(format!("unknown method `{other}`")),
            }
        }

        fn resolve(&mut self, _: &Value) -> Result<(DevicePlatform, String), String> {
            Err("not needed".to_owned())
        }
    }

    fn config(text: &str) -> PoolConfig {
        PoolConfig::parse("p", text).expect("config")
    }

    fn states(book: &Book) -> Vec<(String, MemberState)> {
        book.members.iter().map(|r| (r.member.id.clone(), r.member.state)).collect()
    }

    const THREE: &str =
        r#"{"platform":"android","warm_min":2,"max":3,"idle_ttl_s":100,"candidates":["a","b","c","d"],"quarantine_after":2}"#;

    #[test]
    fn pool_runner_boots_to_the_warm_minimum() {
        let (mut t, c, mut book) = (Fake::new(), config(THREE), Book::default());
        let pass = run_pass(&mut t, &c, &mut book, 0, 1000);
        assert_eq!(pass.booted, ["a", "b"]);
        assert_eq!(t.called("boot_many").len(), 1);
        assert_eq!(t.called("boot_many")[0]["admission"], "refuse");
        assert_eq!(states(&book), [("a".into(), MemberState::Idle), ("b".into(), MemberState::Idle)]);
        // Nothing more to do on the next pass.
        let pass = run_pass(&mut t, &c, &mut book, 0, 1010);
        assert!(pass.actions.is_empty() && pass.booted.is_empty(), "{pass:?}");
        assert_eq!(t.called("boot_many").len(), 1);
    }

    #[test]
    fn pool_runner_holds_the_maximum() {
        let c = config(r#"{"platform":"android","warm_min":5,"max":2,"candidates":["a","b","c","d"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.booted, ["a", "b"]);
        run_pass(&mut t, &c, &mut book, 0, 5);
        assert_eq!(book.members.len(), 2);
        assert_eq!(t.called("boot_many").len(), 1);
    }

    #[test]
    fn pool_runner_reaps_an_idle_member_after_its_timeout() {
        let c = config(r#"{"platform":"android","warm_min":1,"idle_ttl_s":100,"candidates":["a","b"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        run_pass(&mut t, &c, &mut book, 0, 0);
        // A second member joins the pool, as a session's release would leave it.
        t.devices.insert("b".into(), "Booted");
        book.add("b", Platform::Android);
        book.get_mut("b").expect("b").member.state = MemberState::Idle;
        book.get_mut("b").expect("b").member.idle_since_s = 10;
        let early = run_pass(&mut t, &c, &mut book, 0, 90);
        assert!(early.removed.is_empty(), "not idle long enough: {early:?}");
        let late = run_pass(&mut t, &c, &mut book, 0, 120);
        assert_eq!(late.actions, [Action::Shutdown { id: "a".into(), reason: ShutdownReason::Idle }]);
        assert_eq!(late.removed, ["a"]);
        assert_eq!(t.called("shutdown").len(), 1);
        assert_eq!(states(&book), [("b".into(), MemberState::Idle)], "down to the warm minimum, no further");
        assert!(!t.devices.contains_key("a"));
    }

    #[test]
    fn pool_runner_replaces_a_member_the_fake_reports_gone() {
        let c = config(r#"{"platform":"android","warm_min":2,"candidates":["a","b","c"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        run_pass(&mut t, &c, &mut book, 0, 0);
        t.devices.remove("a");
        let pass = run_pass(&mut t, &c, &mut book, 0, 10);
        assert_eq!(pass.actions, [Action::Replace { id: "a".into() }]);
        assert_eq!(book.members.len(), 2);
        assert!(book.members.iter().all(|r| r.member.state == MemberState::Idle && !r.member.lost), "{:?}", book.members);
        assert_eq!(t.devices.len(), 2);
    }

    #[test]
    fn pool_runner_quarantines_a_member_that_keeps_failing() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.broken.insert("a".into());
        let first = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(first.booted, ["b"]);
        assert_eq!(first.failed.len(), 1);
        assert!(first.quarantined.is_empty());
        let second = run_pass(&mut t, &c, &mut book, 0, 5);
        assert_eq!(second.quarantined, ["a"]);
        assert_eq!(book.get_mut("a").expect("a").member.state, MemberState::Quarantined);
        // Left alone: no more boot of it, and it holds its slot of the maximum (3: a, b and one more).
        let third = run_pass(&mut t, &c, &mut book, 0, 10);
        assert!(third.failed.is_empty(), "{third:?}");
        let booted: Vec<_> = t.called("boot_many").iter().flat_map(|p| p["devices"].as_array().cloned().unwrap_or_default()).collect();
        assert_eq!(booted.iter().filter(|d| *d == "a").count(), 2, "tried twice, then left alone");
        assert_eq!(book.members.len(), 3, "a is quarantined, b is warm and c replaced a toward the warm minimum");
    }

    #[test]
    fn pool_runner_a_farm_ceiling_hold_stops_boots() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.ceiling = Some(1);
        t.devices.insert("other".into(), "Booted");
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.verdict, Some(Verdict::Hold));
        assert!(pass.held_by.as_deref().is_some_and(|h| h.starts_with("farm_ceiling")), "{pass:?}");
        assert!(t.called("boot_many").is_empty());
        assert!(book.members.is_empty());
    }

    #[test]
    fn pool_runner_never_boots_a_device_another_owner_leases() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.leases.insert("a".into(), "someone".into());
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.booted, ["b", "c"], "a is skipped, the next candidate takes its place");
        assert!(pass.errors.iter().any(|e| e.contains("a is leased by someone")), "{pass:?}");
        assert!(!t.devices.contains_key("a"));
        // Only a is on offer: the pool holds instead of booting it.
        let one = config(r#"{"platform":"android","warm_min":1,"candidates":["a"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.leases.insert("a".into(), "someone".into());
        run_pass(&mut t, &one, &mut book, 0, 0);
        assert!(t.called("boot_many").is_empty() && book.members.is_empty());
        // A lease the pool holds itself doesn't stop it, and its calls carry its owner.
        t.leases.insert("a".into(), "pool:p".into());
        let pass = run_pass(&mut t, &one, &mut book, 0, 1);
        assert_eq!(pass.booted, ["a"]);
        assert_eq!(t.called("boot_many")[0]["owner"], "pool:p");
    }

    #[test]
    fn pool_runner_leaves_a_leased_member_alone() {
        let c = config(r#"{"platform":"android","warm_min":0,"idle_ttl_s":10,"candidates":["a"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.devices.insert("a".into(), "Booted");
        book.add("a", Platform::Android);
        book.get_mut("a").expect("a").member.state = MemberState::Idle;
        t.leases.insert("a".into(), "someone".into());
        run_pass(&mut t, &c, &mut book, 0, 100);
        assert!(t.called("shutdown").is_empty() && book.members.len() == 1);
        t.leases.clear();
        run_pass(&mut t, &c, &mut book, 0, 101);
        assert_eq!(t.called("shutdown").len(), 1);
    }

    /// A pool that creates its devices, warmed to one, idle since `now` 0.
    fn made(settings: &str) -> (Fake, PoolConfig, Book) {
        let (mut t, mut book) = (Fake::new(), Book::default());
        let c = config(&format!(r#"{{"requirements":{{"platform":"android","form_factor":"phone"}},"warm_min":1{settings}}}"#));
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!((pass.created.as_slice(), pass.booted.as_slice()), (&["new1".to_owned()][..], &["new1".to_owned()][..]), "{pass:?}");
        (t, c, book)
    }

    #[test]
    fn a_pool_creates_devices_to_its_requirements_when_no_candidate_is_free() {
        let (t, c, book) = made("");
        let p = t.called("create")[0];
        assert_eq!((p["created_by"].as_str(), p["form_factor"].as_str()), (Some("pool"), Some("phone")));
        assert!(p["name"].as_str().is_some_and(|n| n.starts_with("pool-p-")), "{p}");
        assert!(p["system_image"].as_str().is_some_and(|i| i.contains("android-36")), "{p}");
        // Its first state is recorded once, before a session has it.
        assert_eq!(t.called("reset"), [&json!({"device": "new1", "action": "capture", "owner": "pool:p"})]);
        assert!(book.members[0].created && book.members[0].baseline);
        let (mut t, mut book) = (t, book);
        run_pass(&mut t, &c, &mut book, 0, 5);
        assert_eq!((t.called("create").len(), t.called("reset").len()), (1, 1));

        // One whose files couldn't be read is said once, and not taken again after a session had the device.
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.failing.insert("reset files");
        let one = config(r#"{"requirements":{"platform":"android","form_factor":"phone"},"warm_min":1}"#);
        let pass = run_pass(&mut t, &one, &mut book, 0, 0);
        assert!(pass.errors.iter().any(|e| e.contains("no /sdcard")) && book.members[0].baseline, "{pass:?}");
        run_pass(&mut t, &one, &mut book, 0, 5);
        assert_eq!(t.called("reset").len(), 1);

        // Candidates first.
        let c = config(r#"{"requirements":{"platform":"android"},"warm_min":2,"candidates":["a"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.booted, ["a", "new1"]);
        assert_eq!(t.called("reset").len(), 1, "a candidate's state is nobody's baseline");
        // A create that fails is said, and tried again on the next pass.
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.failing.insert("create");
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert!(pass.booted == ["a"] && pass.errors.iter().any(|e| e.starts_with("create:")), "{pass:?}");
    }

    #[test]
    fn a_reaped_or_worn_member_is_deleted_if_the_pool_made_it() {
        let (mut t, _, mut book) = made("");
        let c = config(r#"{"requirements":{"platform":"android"},"idle_ttl_s":100}"#);
        run_pass(&mut t, &c, &mut book, 0, 50);
        assert_eq!(book.members.len(), 1);
        t.failing.insert("delete");
        let pass = run_pass(&mut t, &c, &mut book, 0, 100);
        assert!(pass.removed.is_empty() && pass.errors.iter().any(|e| e.contains("delete new1")), "{pass:?}");
        assert_eq!(states(&book), [("new1".into(), MemberState::Destroying)]);
        // The next pass finishes it, and leaves no lease.
        t.failing.clear();
        let pass = run_pass(&mut t, &c, &mut book, 0, 101);
        assert_eq!(pass.removed, ["new1"]);
        assert!(book.members.is_empty() && t.devices.is_empty() && t.leases.is_empty());

        let (mut t, c, mut book) = made(r#","max_uses":2"#);
        book.get_mut("new1").expect("member").member.uses = 2;
        let pass = run_pass(&mut t, &c, &mut book, 0, 1);
        assert_eq!((pass.removed, pass.booted), (vec!["new1".to_owned()], vec!["new2".to_owned()]), "worn out and replaced");
        assert!(!t.devices.contains_key("new1"));
    }

    #[test]
    fn a_member_that_keeps_stopping_is_quarantined() {
        let c = config(r#"{"platform":"android","warm_min":1,"max":1,"candidates":["a"],"quarantine_after":3}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        run_pass(&mut t, &c, &mut book, 0, 0);
        for now in [10, 20] {
            t.devices.insert("a".into(), "Shutdown");
            let pass = run_pass(&mut t, &c, &mut book, 0, now);
            assert_eq!(pass.booted, ["a"], "booted again");
        }
        // Up for the window: the count starts over.
        run_pass(&mut t, &c, &mut book, 0, 20 + FAILURE_WINDOW_S);
        assert_eq!(book.members[0].failures, 0);
        for (now, quarantined) in [(2000, false), (2001, false), (2002, true)] {
            t.devices.insert("a".into(), "Shutdown");
            let pass = run_pass(&mut t, &c, &mut book, 0, now);
            assert_eq!(!pass.quarantined.is_empty(), quarantined, "{now}: {pass:?}");
        }
        assert_eq!(states(&book), [("a".into(), MemberState::Quarantined)]);
    }

    #[test]
    fn boots_over_a_cap_are_tried_one_by_one() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.admits = 1;
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.booted, ["a", "b"], "each fits on its own");
        assert!(book.members.iter().all(|r| r.failures == 0), "{:?}", book.members);
    }

    #[test]
    fn a_pass_sees_a_session_take_and_leave_a_member() {
        let (mut t, c, mut book) = made(r#","max":1"#);
        t.leases.insert("new1".into(), "session:s1".into());
        let pass = run_pass(&mut t, &c, &mut book, 0, 10_000);
        assert!(pass.actions.is_empty(), "in use: {pass:?}");
        assert_eq!((book.members[0].member.state, book.members[0].member.uses), (MemberState::Assigned, 1));
        // The lease ended and nobody said how: erased under the pool's lease and booted again.
        t.leases.clear();
        let pass = run_pass(&mut t, &c, &mut book, 0, 10_010);
        assert_eq!(t.called("erase"), [&json!({"device": "new1", "owner": "pool:p"})]);
        assert_eq!(pass.booted, ["new1"]);
        assert_eq!(t.called("reset").len(), 2, "a new baseline after the erase");
        assert!(t.leases.is_empty());

        // A candidate is only put back in line, and one that vanished in use is replaced.
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        run_pass(&mut t, &c, &mut book, 0, 0);
        t.leases.extend([("a".into(), "session:s1".into()), ("b".into(), "session:s2".into())]);
        run_pass(&mut t, &c, &mut book, 0, 1);
        t.leases.clear();
        t.devices.remove("b");
        let pass = run_pass(&mut t, &c, &mut book, 0, 2);
        assert!(pass.actions.contains(&Action::Replace { id: "b".into() }), "{pass:?}");
        assert!(t.called("erase").is_empty() && book.get_mut("a").expect("a").member.state == MemberState::Idle);
    }

    /// The pool `p` on disk with one created member, up and idle.
    fn stored(tag: &str, settings: Value) -> (sim_core::scratch::Scratch, Fake) {
        let (dir, mut t) = (scratch(tag), Fake::new());
        let mut p = json!({"requirements": {"platform": "android"}, "warm_min": 1});
        p.as_object_mut().expect("object").extend(settings.as_object().expect("object").clone());
        set(&dir, "p", &p).expect("set");
        run(&mut t, &dir, Some("p"), 0).expect("run");
        (dir, t)
    }

    fn state_of(dir: &Path, id: &str) -> Option<MemberState> {
        load_book(dir, "p").expect("book").get_mut(id).map(|r| r.member.state)
    }

    #[test]
    fn a_session_takes_an_idle_member_and_gives_it_back_clean() {
        let (dir, mut t) = stored("assign", json!({}));
        assert_eq!(idle_members(&dir, Platform::Android), ["new1"]);
        assert!(idle_members(&dir, Platform::Ios).is_empty());
        assert!(!assign(&mut t, &dir, "other", "session:s").expect("assign"), "no pool's");
        // Parked under backoff: the session gets it running.
        let mut book = load_book(&dir, "p").expect("book");
        book.members[0].member.parked = true;
        save_book(&dir, "p", &book).expect("save");
        assert!(assign(&mut t, &dir, "new1", "session:s").expect("assign"));
        assert_eq!(t.called("unpark"), [&json!({"device": "new1", "owner": "session:s"})]);
        assert_eq!(state_of(&dir, "new1"), Some(MemberState::Assigned));
        assert!(idle_members(&dir, Platform::Android).is_empty());
        assert!(!assign(&mut t, &dir, "new1", "session:x").expect("assign"), "taken");
        assert!(release(&mut t, &dir, "new1", "session:s", Outcome::Clean, 50).expect("release"));
        let m = load_book(&dir, "p").expect("book").members.remove(0).member;
        assert_eq!((m.state, m.uses, m.idle_since_s, m.parked), (MemberState::Idle, 1, 50, false));
        assert!(t.called("erase").is_empty() && t.called("delete").is_empty());
        assert!(!release(&mut t, &dir, "other", "session:s", Outcome::Dirty, 50).expect("release"));
    }

    #[test]
    fn a_dirty_member_is_erased_then_quarantined_when_it_cant_be() {
        let (dir, mut t) = stored("dirty", json!({}));
        assert!(assign(&mut t, &dir, "new1", "session:s").expect("assign"));
        assert!(release(&mut t, &dir, "new1", "session:s", Outcome::Dirty, 50).expect("release"));
        assert_eq!(t.called("erase"), [&json!({"device": "new1", "owner": "session:s"})]);
        assert_eq!(state_of(&dir, "new1"), Some(MemberState::Creating), "booted by the next pass");
        assert_eq!(run(&mut t, &dir, Some("p"), 51).expect("run")["passes"][0]["booted"], json!(["new1"]));

        t.failing.insert("erase");
        assert!(assign(&mut t, &dir, "new1", "session:s").expect("assign"));
        let err = release(&mut t, &dir, "new1", "session:s", Outcome::Dirty, 60).expect_err("says what failed");
        assert!(err.contains("erase new1"), "{err}");
        assert_eq!(t.called("erase").len(), 3, "twice, never a third time");
        assert_eq!(state_of(&dir, "new1"), Some(MemberState::Quarantined));
        // The pool makes another in its place.
        assert_eq!(run(&mut t, &dir, Some("p"), 61).expect("run")["passes"][0]["created"], json!(["new2"]));
    }

    #[test]
    fn reset_destroy_makes_a_new_device_for_every_session() {
        let (dir, mut t) = stored("destroy", json!({"reset": "destroy"}));
        assert!(assign(&mut t, &dir, "new1", "session:s").expect("assign"));
        assert!(release(&mut t, &dir, "new1", "session:s", Outcome::Clean, 50).expect("release"));
        assert_eq!((state_of(&dir, "new1"), t.devices.contains_key("new1")), (None, false));
        assert_eq!(run(&mut t, &dir, Some("p"), 51).expect("run")["passes"][0]["booted"], json!(["new2"]));
    }

    #[test]
    fn a_candidate_that_fails_its_sessions_is_quarantined_and_never_erased() {
        let dir = scratch("cand-fail");
        set(&dir, "p", &json!({"platform": "android", "warm_min": 1, "candidates": ["a"], "reset": "destroy", "quarantine_after": 2}))
            .expect("set");
        let mut t = Fake::new();
        run(&mut t, &dir, Some("p"), 0).expect("run");
        for want in [MemberState::Idle, MemberState::Quarantined] {
            assert!(release(&mut t, &dir, "a", "session:s", Outcome::Failed, 5).expect("release"));
            assert_eq!(state_of(&dir, "a"), Some(want));
        }
        assert!(t.called("erase").is_empty() && t.called("delete").is_empty() && t.called("shutdown").is_empty());
    }

    #[cfg(unix)]
    /// A host with two device sets: the one a call naming none uses, and `set`.
    struct TwoSets {
        mine: Fake,
        other: Fake,
        set: String,
    }

    #[cfg(unix)]
    impl Methods for TwoSets {
        fn call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
            if p["set"] == self.set.as_str() { self.other.call(method, p) } else { self.mine.call(method, p) }
        }
        fn resolve(&mut self, p: &Value) -> Result<(DevicePlatform, String), String> {
            self.mine.resolve(p)
        }
    }

    /// #6070: a member an older simee made in `ios-set` was lost to a command that lists `ios-set.noindex`.
    #[cfg(unix)] // A device set is named by a path from `/`.
    #[test]
    fn a_member_in_the_namespaces_other_set_is_not_lost_and_is_looked_after_there() {
        const OLD: &str = "607060A0-0000-4000-8000-000000000001";
        let dir = scratch("other-set");
        let device = dir.join("ios-set").join(OLD);
        std::fs::create_dir_all(&device).expect("device");
        std::fs::write(device.join("device.plist"), "").expect("plist");
        let set_dir = crate::in_set::other_set(&dir, OLD).expect("the other set");
        set(&dir, "p", &json!({"platform": "ios", "warm_min": 1, "candidates": [OLD, "b"]})).expect("set");
        let mut t = TwoSets { mine: Fake::new(), other: Fake::new(), set: set_dir };
        for (state, booted) in [("Shutdown", json!([OLD])), ("Booted", json!([])), ("Shutdown", json!([OLD]))] {
            t.other.devices.insert(OLD.into(), state);
            let pass = run(&mut t, &dir, Some("p"), 5).expect("run")["passes"][0].clone();
            assert_eq!((&pass["booted"], &pass["errors"]), (&booted, &json!([])), "{pass}");
            let member = &pools(&mut t, &dir, Some("p"), 6).expect("pools")["pools"][0]["members"];
            assert_eq!((&member[0]["id"], &member[0]["state"], &member[1]), (&json!(OLD), &json!("idle"), &Value::Null), "{member}");
        }
        assert!(t.mine.called("boot_many").is_empty() && t.mine.devices.is_empty(), "no second device");
        delete(&mut t, &dir, "p", true).expect("deleted");
        assert_eq!((t.other.called("shutdown").len(), t.mine.called("shutdown").len()), (1, 0));
    }

    #[test]
    fn pool_drain_empties_the_pool_and_pool_set_starts_it_again() {
        let (dir, mut t) = stored("drain", json!({"warm_min": 2}));
        assert!(drain(&mut t, &dir, "p", false, 5).expect_err("unconfirmed").contains("confirm"));
        t.leases.insert("new2".into(), "session:s".into());
        let out = drain(&mut t, &dir, "p", true, 5).expect("drain");
        assert_eq!((&out["drained"], &out["assigned"], &out["cleanup_pending"]), (&json!(["new1"]), &json!(["new2"]), &json!([])), "{out}");
        assert_eq!(pools(&mut t, &dir, Some("p"), 6).expect("pools")["pools"][0]["draining"], true);
        assert!(run(&mut t, &dir, Some("p"), 6).expect("run")["passes"][0]["booted"].as_array().is_some_and(Vec::is_empty));
        // Its session ends: gone on the next pass.
        assert!(release(&mut t, &dir, "new2", "session:s", Outcome::Clean, 7).expect("release"));
        t.leases.clear();
        assert_eq!(run(&mut t, &dir, Some("p"), 8).expect("run")["passes"][0]["removed"], json!(["new2"]));
        assert!(t.devices.is_empty());
        set(&dir, "p", &json!({"requirements": {"platform": "android"}, "warm_min": 1})).expect("set");
        assert_eq!(run(&mut t, &dir, Some("p"), 9).expect("run")["passes"][0]["booted"], json!(["new3"]));
        // A delete that fails is said to be pending.
        t.failing.insert("delete");
        let out = drain(&mut t, &dir, "p", true, 10).expect("drain");
        assert_eq!((&out["drained"], &out["cleanup_pending"]), (&json!([]), &json!(["new3"])), "{out}");
    }

    /// #2466: `pool_run` killed while its devices booted left them on the host, in no pool's book.
    #[test]
    fn a_pass_that_dies_while_booting_leaves_no_device_the_pool_forgot() {
        for (tag, delete_only) in [("dies-drain", false), ("dies-delete", true)] {
            let (dir, mut t) = (scratch(tag), Fake::new());
            set(&dir, "p", &json!({"requirements": {"platform": "android"}, "warm_min": 2})).expect("set");
            t.dies_in = Some("boot_many");
            let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut t, &dir, Some("p"), 0)));
            assert!(died.is_err() && t.devices.len() == 2, "{:?}", t.devices);
            t.dies_in = None;
            if delete_only {
                assert_eq!(delete(&mut t, &dir, "p", true).expect("delete")["deleted"], json!(["new1", "new2"]));
            } else {
                assert_eq!(drain(&mut t, &dir, "p", true, 1).expect("drain")["drained"], json!(["new1", "new2"]));
            }
            assert!(t.devices.is_empty(), "{:?}", t.devices);
        }
    }

    #[test]
    fn new_requirements_wait_for_a_drain_and_a_delete_takes_the_created_devices() {
        let (dir, mut t) = stored("reqs", json!({}));
        let tablet = json!({"requirements": {"platform": "android", "form_factor": "tablet"}});
        assert!(set(&dir, "p", &tablet).expect_err("old devices").contains("pool_drain"));
        let mut book = load_book(&dir, "p").expect("book");
        book.members[0].member.state = MemberState::Quarantined;
        save_book(&dir, "p", &book).expect("save");
        let out = delete(&mut t, &dir, "p", true).expect("deleted");
        assert_eq!((&out["deleted"], &out["shut_down"]), (&json!(["new1"]), &json!([])));
        assert!(t.devices.is_empty(), "a quarantined device the pool made goes with it");
        set(&dir, "p", &tablet).expect("a new pool");
    }

    #[test]
    fn pool_runner_overlapping_runs_answer_busy() {
        let dir = std::env::temp_dir().join(format!("simee-pools-{}-{}", std::process::id(), line!()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(pools_dir(&dir)).expect("dir");
        std::fs::write(pools_dir(&dir).join("p.json"), THREE).expect("write");
        let held = lock_pool(&dir, "p").expect("first caller");
        let err = run(&mut Fake::new(), &dir, Some("p"), 0).expect_err("second caller");
        assert!(err.contains("is busy"), "{err}");
        // Listed with no name, the busy pool is reported and the call still answers.
        let all = run(&mut Fake::new(), &dir, None, 0).expect("run");
        assert!(all["passes"][0]["error"].as_str().is_some_and(|e| e.contains("is busy")), "{all}");
        drop(held);
        assert_eq!(run(&mut Fake::new(), &dir, Some("p"), 0).expect("free again")["passes"][0]["booted"], json!(["a", "b"]));
        // Two writers never share a temp path.
        save_book(&dir, "p", &Book::default()).expect("one");
        save_book(&dir, "p", &Book::default()).expect("two");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_runner_a_ceiling_with_room_limits_the_boots() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.ceiling = Some(1);
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert_eq!(pass.booted, ["a"], "one more fits under the ceiling");
    }

    #[test]
    fn pool_runner_a_hold_from_the_host_boots_nothing() {
        let c = config(THREE);
        let (mut t, mut book) = (Fake::new(), Book::default());
        t.verdict = "hold";
        let pass = run_pass(&mut t, &c, &mut book, 0, 0);
        assert!(pass.actions.is_empty() && t.called("boot_many").is_empty() && book.members.is_empty(), "{pass:?}");
    }

    #[test]
    fn pool_runner_a_refused_boot_is_nobodys_fault() {
        struct Refuses(Fake);
        impl Methods for Refuses {
            fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
                if method == "boot_many" { Err("held".into()) } else { self.0.call(method, params) }
            }
            fn resolve(&mut self, p: &Value) -> Result<(DevicePlatform, String), String> {
                self.0.resolve(p)
            }
        }
        let c = config(THREE);
        let (mut t, mut book) = (Refuses(Fake::new()), Book::default());
        for now in 0..5 {
            run_pass(&mut t, &c, &mut book, 0, now);
        }
        assert!(book.members.iter().all(|r| r.failures == 0 && r.member.state == MemberState::Creating), "{:?}", book.members);
    }

    #[test]
    fn pool_runner_parks_under_backoff_and_unparks_for_a_waiting_session() {
        let c = config(r#"{"platform":"ios","warm_min":2,"candidates":["a","b","c"]}"#);
        let (mut t, mut book) = (Fake::new(), Book::default());
        run_pass(&mut t, &c, &mut book, 0, 0);
        t.verdict = "backoff";
        run_pass(&mut t, &c, &mut book, 0, 1);
        assert_eq!(t.called("park").len(), 2);
        assert!(book.members.iter().all(|r| r.member.parked));
        t.verdict = "hold";
        run_pass(&mut t, &c, &mut book, 1, 2);
        assert_eq!(t.called("unpark").len(), 1);
        assert_eq!(book.members.iter().filter(|r| r.member.parked).count(), 1);
    }

    #[test]
    fn pools_lists_each_pool_and_its_members() {
        let dir = std::env::temp_dir().join(format!("simee-pools-{}-{}", std::process::id(), line!()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(pools_dir(&dir)).expect("dir");
        std::fs::write(pools_dir(&dir).join("p.json"), THREE).expect("write");
        std::fs::write(pools_dir(&dir).join("bad.json"), "{").expect("write");
        let mut t = Fake::new();
        let first = pools(&mut t, &dir, None, 0).expect("pools");
        assert_eq!(first["pools"][0]["name"], "bad");
        assert!(first["pools"][0]["error"].is_string());
        assert_eq!(first["pools"][1]["name"], "p");
        assert_eq!(first["pools"][1]["members"], json!([]));
        assert_eq!(first["pools"][1]["next"], json!([{"action": "boot", "count": 2}]));
        let ran = run(&mut t, &dir, Some("p"), 100).expect("run");
        assert_eq!(ran["passes"][0]["booted"], json!(["a", "b"]));
        let after = pools(&mut t, &dir, Some("p"), 100).expect("pools");
        let members = after["pools"][0]["members"].as_array().expect("members");
        assert_eq!(
            members.iter().map(|m| (m["id"].as_str().unwrap_or(""), m["state"].as_str().unwrap_or(""))).collect::<Vec<_>>(),
            [("a", "idle"), ("b", "idle")]
        );
        assert_eq!(after["pools"][0]["next"], json!([]));
        assert!(pools(&mut t, &dir, Some("nope"), 0).is_err());
        assert!(pools(&mut t, &dir, Some("../x"), 0).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
    /// `pool_set` through the method table, where the dispatcher adds its own parameters (#4185).
    #[test]
    fn pool_set_through_the_method_table_creates_a_pool_and_reaches_validation() {
        let state = crate::isolate_for_tests();
        let mut s = crate::methods::Session::default();
        let name = format!("tbl{}", std::process::id());
        // The CLI adds `set` (`""` by default) and `--owner` to every call (`with_set`,
        // `with_owner`); they aren't pool settings.
        let set = state.join("set");
        std::fs::create_dir_all(&set).expect("a device set");
        let base =
            json!({"name": name, "set": set, "owner": "ci", "platform": "android", "candidates": ["a", "b"], "warm_min": 1, "max": 2});
        for injected in [json!(""), json!(set)] {
            let mut p = base.clone();
            p["set"] = injected;
            crate::methods::call(&mut s, "pool_set", &p).expect("pool_set");
        }
        let made = crate::methods::call(&mut s, "pool_set", &base).expect("pool_set");
        assert_eq!(made["created"], false, "{made}");
        assert!(pools_dir(&state).join(format!("{name}.json")).is_file());
        let listed = crate::methods::call(&mut s, "pools", &json!({"name": name})).expect("pools");
        assert_eq!(listed["pools"][0]["name"], json!(name), "{listed}");

        let mut with = |k: &str, v: Value| {
            let mut p = base.clone();
            p[k] = v;
            crate::methods::call(&mut s, "pool_set", &p).expect_err(k)
        };
        assert!(with("max", json!(0)).contains("below warm_min"));
        assert!(with("candidates", json!(["a", "a"])).contains("listed twice"));
        assert!(with("bogus", json!(1)).contains("no parameter `bogus`"));
        let bad = json!({"name": "../x", "set": set, "platform": "android", "candidates": ["a"]});
        crate::methods::call(&mut s, "pool_set", &bad).expect_err("bad name");

        crate::methods::call(&mut s, "pool_delete", &json!({"name": name, "confirm": true})).expect("pool_delete");
    }

    /// A directory of the test's own, whatever pid its process has (#4417), gone when it drops.
    fn scratch(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-pool-{tag}"))
    }

    #[test]
    fn pool_set_writes_a_file_pools_and_pool_run_read() {
        let dir = scratch("set");
        let set_it = |v: Value| set(&dir, "p", &v);
        let made = set_it(json!({"platform": "android", "warm_min": 2, "max": 3, "candidates": ["a", "b", "c"]})).expect("set");
        assert_eq!((made["created"].as_bool(), made["pool"]["warm_min"].as_u64()), (Some(true), Some(2)));
        let again = set_it(json!({"platform": "android", "warm_min": 1, "candidates": ["a", "b"]})).expect("set again");
        assert_eq!(again["created"], false, "a second set replaces the file");
        let mut t = Fake::new();
        let listed = pools(&mut t, &dir, Some("p"), 0).expect("pools");
        assert_eq!((listed["pools"][0]["warm_min"].as_u64(), listed["pools"][0]["max"].clone()), (Some(1), Value::Null));
        let ran = run(&mut t, &dir, Some("p"), 10).expect("run");
        assert_eq!(ran["passes"][0]["booted"], json!(["a"]));
        // No temp file is left beside the config.
        let leftovers: Vec<_> = std::fs::read_dir(pools_dir(&dir)).expect("dir").filter_map(Result::ok).collect();
        assert_eq!(leftovers.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_set_refuses_a_bad_pool_and_writes_nothing() {
        let dir = scratch("set-bad");
        for (name, v) in [
            ("p", json!({"platform": "tv"})),
            ("p", json!({"platform": "ios", "idle_ttl_s": 0})),
            ("p", json!({"platform": "ios", "warm_min": 2, "max": 1})),
            ("P", json!({"platform": "ios"})),
            ("../x", json!({"platform": "ios"})),
        ] {
            assert!(set(&dir, name, &v).is_err(), "{name} {v}");
        }
        assert!(!pools_dir(&dir).exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn pool_with_members(dir: &Path, states: &[(&str, MemberState)]) -> Book {
        set(dir, "p", &json!({"platform": "android", "candidates": ["a", "b", "c"]})).expect("set");
        let mut book = Book::default();
        for (id, st) in states {
            book.add(id, Platform::Android);
            book.get_mut(id).expect("member").member.state = *st;
        }
        save_book(dir, "p", &book).expect("book");
        book
    }

    #[test]
    fn pool_delete_refuses_while_a_member_is_assigned() {
        let dir = scratch("del-assigned");
        pool_with_members(&dir, &[("a", MemberState::Idle), ("b", MemberState::Assigned)]);
        let mut t = Fake::new();
        let err = delete(&mut t, &dir, "p", true).expect_err("refused");
        assert!(err.contains("assigned") && err.contains('b'), "{err}");
        assert!(t.called("shutdown").is_empty(), "nothing is drained when the delete is refused");
        assert!(pools_dir(&dir).join("p.json").exists() && book_path(&dir, "p").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_delete_drains_the_idle_members_and_removes_the_files() {
        let dir = scratch("del");
        pool_with_members(&dir, &[("a", MemberState::Idle), ("b", MemberState::Idle), ("c", MemberState::Quarantined)]);
        let mut t = Fake::new();
        let err = delete(&mut t, &dir, "p", false).expect_err("needs confirm");
        assert!(err.contains("confirm"), "{err}");
        assert!(t.calls.is_empty());
        let out = delete(&mut t, &dir, "p", true).expect("deleted");
        assert_eq!(out["shut_down"], json!(["a", "b"]));
        let shut: Vec<_> =
            t.called("shutdown").iter().map(|p| (p["device"].as_str().unwrap_or(""), p["owner"].as_str().unwrap_or(""))).collect();
        assert_eq!(shut, [("a", "pool:p"), ("b", "pool:p")]);
        assert!(!pools_dir(&dir).join("p.json").exists() && !book_path(&dir, "p").exists());
        assert!(book_path(&dir, "p").with_extension("lock").exists(), "the lock file stays");
        assert!(delete(&mut t, &dir, "p", true).is_err(), "already gone");
        assert!(pools(&mut t, &dir, None, 0).expect("pools")["pools"].as_array().expect("list").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_delete_refuses_a_leased_member_before_draining_any() {
        let dir = scratch("del-leased");
        pool_with_members(&dir, &[("a", MemberState::Idle), ("b", MemberState::Idle)]);
        let mut t = Fake::new();
        t.leases.insert("b".into(), "session:s1".into());
        let err = delete(&mut t, &dir, "p", true).expect_err("leased");
        assert!(err.contains("b is leased by session:s1"), "{err}");
        assert!(t.called("shutdown").is_empty(), "a is idle and free, but nothing drains");
        t.leases.insert("b".into(), "simee-undo-7".into());
        let err = delete(&mut t, &dir, "p", true).expect_err("being undone");
        assert!(err.starts_with("device_undoing: b is being shut down") && err.ends_with("pool `p` kept"), "{err}");
        assert!(t.called("shutdown").is_empty());
        assert!(pools_dir(&dir).join("p.json").exists() && load_book(&dir, "p").expect("book").members.len() == 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_delete_finishes_a_pool_whose_config_is_gone_and_pool_set_waits_for_the_lock() {
        let dir = scratch("del-book");
        pool_with_members(&dir, &[("a", MemberState::Idle)]);
        std::fs::remove_file(pools_dir(&dir).join("p.json")).expect("remove config");
        let mut t = Fake::new();
        assert_eq!(delete(&mut t, &dir, "p", true).expect("deleted")["shut_down"], json!(["a"]));
        assert!(!book_path(&dir, "p").exists());
        let held = lock_pool(&dir, "p").expect("lock");
        assert!(set(&dir, "p", &json!({"platform": "ios"})).expect_err("busy").contains("busy"));
        drop(held);
        assert!(set(&dir, "p", &json!({"platform": "ios"})).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_pool_lock_is_released_by_the_guard_though_a_copy_of_the_descriptor_stays_open() {
        let dir = scratch("lock-copy");
        let held = lock_pool(&dir, "p").expect("first caller");
        // What a child another thread forked and hasn't yet exec'd holds: a copy of the open file.
        let child_copy = held.try_clone().expect("dup");
        drop(held);
        let again = lock_pool(&dir, "p").expect("the guard's drop released the lock for every copy");
        // Someone else's hold still answers busy, copy or not.
        assert!(lock_pool(&dir, "p").expect_err("held").contains("is busy"));
        drop(again);
        drop(child_copy);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn the_pool_lock_is_free_at_once_while_other_threads_start_children() {
        let dir = scratch("lock-spawn");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut busy = 0;
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::process::Command::new("/bin/sh").arg("-c").arg(":").status().expect("child");
                    }
                });
            }
            for _ in 0..3000 {
                match lock_pool(&dir, "p") {
                    Ok(held) => drop(held),
                    Err(e) => {
                        assert!(e.contains("is busy"), "{e}");
                        busy += 1;
                    }
                }
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert_eq!(busy, 0, "a pool nobody holds answered busy {busy} times of 3000");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_delete_ignores_a_lost_member_whose_lease_cant_be_read() {
        let dir = scratch("del-lost");
        let mut book = pool_with_members(&dir, &[("a", MemberState::Idle), ("gone", MemberState::Idle)]);
        book.get_mut("gone").expect("gone").member.lost = true;
        save_book(&dir, "p", &book).expect("book");
        let mut t = Fake::new();
        t.lease_errors.insert("gone".into());
        let out = delete(&mut t, &dir, "p", true).expect("deleted");
        assert_eq!(out["shut_down"], json!(["a"]), "the lost device needs no shutdown");
        assert!(!pools_dir(&dir).join("p.json").exists() && !book_path(&dir, "p").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pool_delete_waits_for_a_running_pass_and_for_other_owners_leases() {
        let dir = scratch("del-busy");
        pool_with_members(&dir, &[("a", MemberState::Idle)]);
        let mut t = Fake::new();
        let held = lock_pool(&dir, "p").expect("lock");
        let err = delete(&mut t, &dir, "p", true).expect_err("busy");
        assert!(err.contains("busy"), "{err}");
        drop(held);
        t.leases.insert("a".into(), "session:x".into());
        let err = delete(&mut t, &dir, "p", true).expect_err("leased");
        assert!(err.contains("leased by session:x"), "{err}");
        assert!(t.called("shutdown").is_empty() && pools_dir(&dir).join("p.json").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
