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
//! - A hold or a backoff verdict, or a farm already at its ceiling, boots nothing. A boot the
//!   host refuses as a whole counts against no member; a device that fails to boot is retried
//!   on later passes and quarantined after `quarantine_after` failures in a row. A quarantined
//!   member keeps its slot against `max` and is left alone.
//! - `pool_run` takes the pool's pass lock (`try_lock`): a second caller answers busy. A device
//!   leased by another owner is never booted, parked or shut down by the runner.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::pool::{Action, Liveness, Member, MemberState, Platform, Verdict, plan};
use sim_core::broker::pool_state::{Book, PoolConfig, valid_name};
use sim_core::hostfs::Unlocking;

use crate::methods::Session;
use crate::params::str_param;

pub(crate) const METHODS: &[&str] = &["pools", "pool_run", "pool_set", "pool_delete"];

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
    pub booted: Vec<String>,
    /// Devices whose boot failed this pass, with the reason.
    pub failed: Vec<Value>,
    pub quarantined: Vec<String>,
    /// Members dropped: shut down, retired or replaced.
    pub removed: Vec<String>,
    /// Calls that failed without a member to blame, or that left a member as it was.
    pub errors: Vec<String>,
}

/// Brings the book in line with what `devices` lists.
fn refresh(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, now: u64, pass: &mut Pass) {
    let listing = match t.call("devices", &json!({"platform": platform_name(config.platform), "brief": true})) {
        Ok(v) => v,
        Err(e) => {
            pass.errors.push(format!("devices: {e}"));
            return;
        }
    };
    let listed = |id: &str| listing.as_array().into_iter().flatten().find(|d| d["udid"] == id).and_then(|d| d["state"].as_str());
    for r in &mut book.members {
        let m = &mut r.member;
        if matches!(m.state, MemberState::Creating | MemberState::Quarantined | MemberState::Destroying) {
            continue;
        }
        match listed(&m.id) {
            Some("Booted") => {
                m.lost = false;
                m.liveness = Liveness::Assignable;
                if m.state == MemberState::Warming {
                    m.state = MemberState::Idle;
                    m.idle_since_s = now;
                }
            }
            Some("Booting") => m.lost = false,
            _ => m.lost = true,
        }
    }
}

/// Boots every member still `Creating` in one `boot_many`; a device that fails counts toward its
/// quarantine.
fn boot_creating(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, now: u64, pass: &mut Pass) {
    let creating: Vec<String> =
        book.members.iter().filter(|r| r.member.state == MemberState::Creating).map(|r| r.member.id.clone()).collect();
    // A device someone leased since it was added stays `Creating`, unbooted, until the lease ends.
    let mut ids = Vec::new();
    for id in creating {
        match leased_by_other(t, &config.pool.name, &id) {
            None => ids.push(id),
            Some(holder) => pass.errors.push(format!("{id} is leased by {holder}: not booted")),
        }
    }
    if ids.is_empty() {
        return;
    }
    let params =
        json!({"devices": ids, "admission": "refuse", "platform": platform_name(config.platform), "owner": owner_name(&config.pool.name)});
    let result = match t.call("boot_many", &params) {
        Ok(v) => v,
        Err(e) => {
            // The host or the farm refused the whole call: nobody's fault, try again next pass.
            pass.errors.push(format!("boot_many: {e}"));
            return;
        }
    };
    for id in ids {
        let entry = result["devices"].as_array().into_iter().flatten().find(|d| d["device"] == id.as_str());
        match entry.and_then(|d| d["error"].as_str()) {
            None if entry.is_some() => {
                if let Some(r) = book.get_mut(&id) {
                    r.failures = 0;
                    r.member.state = MemberState::Idle;
                    r.member.idle_since_s = now;
                    r.member.lost = false;
                }
                pass.booted.push(id);
            }
            None => pass.errors.push(format!("boot_many: no answer for {id}")),
            Some(e) => {
                pass.failed.push(json!({"device": id, "error": e}));
                if book.boot_failed(&id, config.quarantine_after) {
                    pass.quarantined.push(id);
                }
            }
        }
    }
}

/// One pass over a pool: refresh, plan, carry out, boot what was added. `waiting` is the sessions
/// waiting for a member; `now` is seconds on the caller's clock.
pub(crate) fn run_pass(t: &mut dyn Methods, config: &PoolConfig, book: &mut Book, waiting: u32, now: u64) -> Pass {
    let mut pass = Pass { pool: config.pool.name.clone(), ..Pass::default() };
    refresh(t, config, book, now, &mut pass);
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
            Action::Shutdown { id, .. } | Action::Retire { id, .. } => match t.call("shutdown", &json!({"device": id, "owner": owner})) {
                Ok(_) => {
                    book.remove(id);
                    pass.removed.push(id.clone());
                }
                Err(e) => {
                    // A device the host no longer has needs no shutdown; any other failure is retried.
                    let gone = matches!(action, Action::Retire { reason: sim_core::broker::pool::RetireReason::Stale, .. });
                    if gone {
                        book.remove(id);
                        pass.removed.push(id.clone());
                    }
                    pass.errors.push(format!("shutdown {id}: {e}"));
                }
            },
            Action::Replace { id } => {
                book.remove(id);
                pass.removed.push(id.clone());
                add_next(t, book, config, &mut room, &mut pass);
            }
            Action::Boot { count } => {
                for _ in 0..*count {
                    add_next(t, book, config, &mut room, &mut pass);
                }
            }
        }
    }
    pass.actions = actions;
    // Members still `Creating` (new, or a boot that failed before) are booted only while the host admits.
    if host.verdict == Verdict::Admit {
        boot_creating(t, config, book, now, &mut pass);
    }
    pass
}

/// The holder of `id`'s lease when it isn't this pool's. A lease that can't be read counts as held
/// by someone: the runner never boots or claims a device it can't show is free.
fn leased_by_other(t: &mut dyn Methods, pool: &str, id: &str) -> Option<String> {
    match t.call("device_lease", &json!({"device": id, "action": "status"})) {
        Ok(v) if v["held"] == true => {
            let owner = v["holder"]["owner"].as_str().unwrap_or("another holder");
            (owner != owner_name(pool)).then(|| owner.to_owned())
        }
        Ok(_) => None,
        Err(e) => Some(format!("lease unreadable: {e}")),
    }
}

/// The owner the pool's calls carry.
fn owner_name(pool: &str) -> String {
    format!("pool:{pool}")
}

/// Adds the next candidate no one leases as a member to boot, while the ceiling has room. A
/// candidate leased by another owner is skipped, so the pool holds rather than boots it.
fn add_next(t: &mut dyn Methods, book: &mut Book, config: &PoolConfig, room: &mut usize, pass: &mut Pass) {
    if *room == 0 {
        return;
    }
    let free: Vec<String> = book.free_candidates(config).into_iter().map(str::to_owned).collect();
    if free.is_empty() {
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

fn member_json(m: &Member, failures: u32) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
    v["failures"] = json!(failures);
    v
}

/// `pools`: each pool's settings, members and states, the host verdict and what the policy plans next.
pub(crate) fn pools(t: &mut dyn Methods, state: &Path, only: Option<&str>, now: u64) -> Result<Value, String> {
    let mut out = Vec::new();
    for name in names(state, only)? {
        let entry = load_config(state, &name).and_then(|config| {
            let book = load_book(state, &name)?;
            let host = host(t, config.platform);
            let next = plan(&config.pool, &book.snapshot(), host.verdict, 0, now);
            Ok(json!({
                "name": name, "platform": config.platform, "warm_min": config.pool.warm_min, "max": config.pool.max,
                "idle_ttl_s": config.pool.idle_ttl_s, "max_uses": config.pool.max_uses, "park": config.pool.park,
                "quarantine_after": config.quarantine_after, "candidates": config.candidates,
                "verdict": host.verdict, "held_by": host.held_by,
                "members": book.members.iter().map(|r| member_json(&r.member, r.failures)).collect::<Vec<_>>(),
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
        let pass = load_config(state, &name).and_then(|config| {
            // One pass per pool at a time, across processes: held until `_held` drops.
            let _held = lock_pool(state, &name)?;
            let mut book = load_book(state, &name)?;
            let pass = run_pass(t, &config, &mut book, 0, now);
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
/// replacing the pool's file; its members stay as the book has them.
pub(crate) fn set(state: &Path, name: &str, settings: &Value) -> Result<Value, String> {
    let (config, text) = PoolConfig::render(name, settings)?;
    let path = pools_dir(state).join(format!("{name}.json"));
    // Not while a `pool_run` or `pool_delete` works on the pool.
    let _held = lock_pool(state, name)?;
    let created = !path.exists();
    write_atomic(&path, text.as_bytes())?;
    Ok(json!({"name": name, "created": created, "path": path.display().to_string(), "pool": config.to_json()}))
}

/// `pool_delete`: shuts down the pool's idle members and removes its config and book. Refused
/// without `confirm: true`, and while any member is assigned (nothing is shut down then). The
/// pass lock is held throughout, so a `pool_run` can't boot into the pool being deleted; the lock
/// file stays. A shutdown that fails stops the delete with the files kept, to try again.
pub(crate) fn delete(t: &mut dyn Methods, state: &Path, name: &str, confirm: bool) -> Result<Value, String> {
    if !valid_name(name) {
        return Err(format!("`{name}` isn't a pool name"));
    }
    if !confirm {
        return Err(format!("pool_delete removes pool `{name}` and shuts down its idle members: pass confirm: true"));
    }
    let config_path = pools_dir(state).join(format!("{name}.json"));
    // A book alone (its config already gone) is a pool left half deleted: deleting finishes it.
    if !config_path.exists() && !book_path(state, name).exists() {
        return Err(format!("no pool `{name}` ({} doesn't exist)", config_path.display()));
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
            let said = format!("{} is leased by {holder}: nothing shut down, pool `{name}` kept", r.member.id);
            return Err(sim_core::error_detail::coded("device_owned_by_other", said));
        }
    }
    let owner = owner_name(name);
    let drain: Vec<String> = book
        .members
        .iter()
        .filter(|r| matches!(r.member.state, MemberState::Idle | MemberState::Warming) && !r.member.lost)
        .map(|r| r.member.id.clone())
        .collect();
    let mut shut_down = Vec::new();
    for id in drain {
        match t.call("shutdown", &json!({"device": id, "owner": owner})) {
            Ok(_) => {
                book.remove(&id);
                shut_down.push(id);
            }
            Err(e) => {
                save_book(state, name, &book)?;
                return Err(format!("shutdown {id}: {e} (pool `{name}` kept)"));
            }
        }
    }
    let mut removed = Vec::new();
    for path in [config_path, book_path(state, name)] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push(path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("can't remove {}: {e}", path.display())),
        }
    }
    Ok(json!({"name": name, "shut_down": shut_down, "removed": removed}))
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
            if p.get("platform").is_none_or(Value::is_null) {
                return Err("missing parameter `platform`: `android` or `ios`".to_owned());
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
            match method {
                "devices" => Ok(Value::Array(self.devices.iter().map(|(id, st)| json!({"udid": id, "state": st})).collect())),
                "farm_status" => Ok(json!({"ceiling": self.ceiling, "running": self.devices.len(),
                    "headroom": [{"platform": "android", "verdict": self.verdict}, {"platform": "ios", "verdict": self.verdict}]})),
                "boot_many" => {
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
                    self.devices.remove(params["device"].as_str().expect("device"));
                    Ok(Value::Null)
                }
                "device_lease" => {
                    if self.lease_errors.contains(params["device"].as_str().expect("device")) {
                        return Err("no such device".to_owned());
                    }
                    let holder = self.leases.get(params["device"].as_str().expect("device"));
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
