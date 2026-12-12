//! The pool runner (#3435): carries out `sim_core::broker::pool::plan`'s actions through the
//! method table, and `pools`, the read of each pool's members and what the policy plans next.
//!
//! - A pool is a file, `<state dir>/broker/pools/<name>.json` ([`PoolConfig`]); its members are
//!   kept in `<state dir>/broker/pool-members/<name>.json` ([`Book`]). `pool_set` (#2466) will
//!   write the first; until then it is written by hand.
//! - [`run_pass`] is one pass: it refreshes the members from `devices`, reads the host verdict
//!   and the farm's ceiling from `farm_status`, asks the policy for actions and carries them
//!   out through [`Methods`] (`boot_many` with `admission: "refuse"`, `park`, `unpark`,
//!   `shutdown`). It takes `now` as an argument and never sleeps, so tests drive it with an
//!   explicit clock and a fake table.
//! - A hold or a backoff verdict, or a farm already at its ceiling, boots nothing. A boot the
//!   host refuses as a whole counts against no member; a device that fails to boot is retried
//!   on later passes and quarantined after `quarantine_after` failures in a row. A quarantined
//!   member keeps its slot against `max` and is left alone.
//! - Nothing here locks: one process at a time should run passes (the maintainer's job in the
//!   design); `pool_run` is what it calls.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::pool::{Action, Liveness, Member, MemberState, Platform, Verdict, plan};
use sim_core::broker::pool_state::{Book, PoolConfig, valid_name};

use crate::methods::Session;
use crate::params::str_param;

pub(crate) const METHODS: &[&str] = &["pools", "pool_run"];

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
    let listing = match t.call("devices", &json!({"platform": platform_name(config.platform)})) {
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
    let ids: Vec<String> = book.members.iter().filter(|r| r.member.state == MemberState::Creating).map(|r| r.member.id.clone()).collect();
    if ids.is_empty() {
        return;
    }
    let params = json!({"devices": ids, "admission": "refuse", "platform": platform_name(config.platform)});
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
    for action in &actions {
        match action {
            Action::Park { id } => match t.call("park", &json!({"device": id})) {
                Ok(_) => {
                    if let Some(r) = book.get_mut(id) {
                        r.member.parked = true;
                    }
                }
                Err(e) => pass.errors.push(format!("park {id}: {e}")),
            },
            Action::Unpark { id } => match t.call("unpark", &json!({"device": id})) {
                Ok(_) => {
                    if let Some(r) = book.get_mut(id) {
                        r.member.parked = false;
                    }
                }
                Err(e) => pass.errors.push(format!("unpark {id}: {e}")),
            },
            Action::Shutdown { id, .. } | Action::Retire { id, .. } => match t.call("shutdown", &json!({"device": id})) {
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
                add_next(book, config, &mut room, &mut pass);
            }
            Action::Boot { count } => {
                for _ in 0..*count {
                    add_next(book, config, &mut room, &mut pass);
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

/// Adds the next candidate as a member to boot, while the ceiling has room.
fn add_next(book: &mut Book, config: &PoolConfig, room: &mut usize, pass: &mut Pass) {
    if *room == 0 {
        return;
    }
    match book.free_candidate(config) {
        Some(c) => {
            let c = c.to_owned();
            book.add(&c, config.platform);
            *room = room.saturating_sub(1);
        }
        None => pass.errors.push(format!("pool `{}` has no candidate left to boot", config.pool.name)),
    }
}

fn pools_dir(state: &Path) -> PathBuf {
    state.join("broker").join("pools")
}

fn book_path(state: &Path, name: &str) -> PathBuf {
    state.join("broker").join("pool-members").join(format!("{name}.json"))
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

fn save_book(state: &Path, name: &str, book: &Book) -> Result<(), String> {
    let path = book_path(state, name);
    let dir = path.parent().ok_or("no directory for the pool's members")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_vec_pretty(book).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("can't write {}: {e}", path.display()))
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

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let state = crate::state_dir().ok_or(NO_STATE)?;
    let name = str_param(p, "name");
    match method {
        "pools" => pools(s, &state, name, unix_now()),
        "pool_run" => run(s, &state, name, unix_now()),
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
        verdict: &'static str,
        ceiling: Option<u64>,
        calls: Vec<(String, Value)>,
    }

    impl Fake {
        fn new() -> Self {
            Fake { devices: BTreeMap::new(), broken: BTreeSet::new(), verdict: "admit", ceiling: None, calls: Vec::new() }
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
}
