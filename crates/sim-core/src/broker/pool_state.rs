//! What a pool runner keeps between passes (#3435): a pool's configuration file and its book of
//! members. Pure: the text of a file in, a value out; `sim-api`'s `pool_runner` reads and writes
//! the files and carries out [`super::pool::plan`]'s actions.
//!
//! A pool's file is JSON, written by `pool_set` (#2466) or by hand:
//! `{"platform": "android", "candidates": ["Pixel_A", "Pixel_B"], "warm_min": 2, "max": 3,
//! "idle_ttl_s": 1800, "max_uses": 20, "park": true, "quarantine_after": 3}`. Only `platform`
//! is required. `candidates` are devices that exist already, which the pool may boot and hold; with
//! `requirements` (`session_open`'s: form factor, hardware, os) it also creates devices once no
//! candidate is free, and only those does it reset or delete ([`Record::created`]). `reset` is the
//! rung of the disposition ladder a member it created starts at after a session. `idle_ttl_s` and `quarantine_after` read as [`positive_seconds`] does:
//! a typo (`0`, `-5`, `30abc`) falls back to the default.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::disposition::{self, Ladder, Outcome, Rung, Step};
use super::pool::{DEFAULT_IDLE_TTL_S, DEFAULT_MAX_USES, Member, MemberState, Platform, Pool, positive_seconds};
use super::requirement::Requirement;

/// Default `quarantine_after`: consecutive failures before a member is left alone.
pub const DEFAULT_QUARANTINE_AFTER: u32 = 3;
/// Default `reset`: what closing a session does already (`reset` with `apply`).
pub const DEFAULT_RESET: Rung = Rung::CleanApps;

/// The longest pool name.
const MAX_NAME: usize = 48;

/// Whether `name` is usable as a pool's name and its files': lowercase letters, digits, `_`, `-`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A pool's settings as its file gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolConfig {
    pub pool: Pool,
    pub platform: Platform,
    /// The devices the pool may boot and hold, in the order it takes them.
    pub candidates: Vec<String>,
    /// Consecutive failures of one member before it is quarantined.
    pub quarantine_after: u32,
    /// What the devices the pool creates are; without it the pool creates none.
    pub requirements: Option<Requirement>,
    /// Where the disposition ladder starts for a created member a session gives back.
    pub reset: Rung,
}

/// A number or a numeric string as the strict seconds parser reads it; `None` when absent.
fn seconds(v: Option<&Value>, fallback: u64) -> Option<u64> {
    match v? {
        Value::Number(n) => Some(n.as_u64().filter(|n| *n > 0).unwrap_or(fallback)),
        Value::String(s) => Some(positive_seconds(s, fallback)),
        _ => Some(fallback),
    }
}

fn count(v: Option<&Value>, what: &str) -> Result<Option<u32>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some).ok_or_else(|| format!("{what} must be a whole number")),
    }
}

impl PoolConfig {
    /// Parses the file of the pool called `name`.
    pub fn parse(name: &str, text: &str) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("`{name}` isn't a pool name: lowercase letters, digits, `_` and `-`, up to {MAX_NAME}"));
        }
        let v: Value = serde_json::from_str(text).map_err(|e| format!("pool `{name}`: {e}"))?;
        let requirements = match v.get("requirements") {
            None | Some(Value::Null) => None,
            Some(r) => Some(Requirement::from_json(r).map_err(|e| format!("pool `{name}`: {}", e.message))?),
        };
        if requirements.as_ref().is_some_and(|r| !r.apps.is_empty() || r.state.is_some()) {
            return Err(format!("pool `{name}`: requirements takes no `apps` or `state`: a session asks for those"));
        }
        let required = requirements.as_ref().map(|r| match r.platform {
            crate::platform::Platform::Android => Platform::Android,
            crate::platform::Platform::Ios => Platform::Ios,
        });
        let platform = match (v.get("platform").and_then(Value::as_str), required) {
            (Some("android"), None | Some(Platform::Android)) => Platform::Android,
            (Some("ios"), None | Some(Platform::Ios)) => Platform::Ios,
            (None, Some(p)) if v.get("platform").is_none_or(Value::is_null) => p,
            (Some("android" | "ios"), _) => return Err(format!("pool `{name}`: platform and requirements.platform differ")),
            _ => return Err(format!("pool `{name}`: platform must be `android` or `ios`")),
        };
        let reset = match v.get("reset") {
            None | Some(Value::Null) => DEFAULT_RESET,
            Some(r) => r
                .as_str()
                .and_then(Rung::parse)
                .ok_or_else(|| format!("pool `{name}`: reset must be `journal`, `clean_apps`, `baseline` or `destroy`"))?,
        };
        let mut pool = Pool::new(name);
        pool.warm_min = count(v.get("warm_min"), "warm_min")?.unwrap_or(0);
        pool.max = count(v.get("max"), "max")?;
        pool.max_uses = count(v.get("max_uses"), "max_uses")?.unwrap_or(DEFAULT_MAX_USES);
        pool.idle_ttl_s = seconds(v.get("idle_ttl_s"), DEFAULT_IDLE_TTL_S).unwrap_or(DEFAULT_IDLE_TTL_S);
        if let Some(p) = v.get("park") {
            pool.park = p.as_bool().ok_or_else(|| format!("pool `{name}`: park must be true or false"))?;
        }
        let quarantine_after = seconds(v.get("quarantine_after"), u64::from(DEFAULT_QUARANTINE_AFTER))
            .map_or(DEFAULT_QUARANTINE_AFTER, |n| u32::try_from(n).unwrap_or(DEFAULT_QUARANTINE_AFTER));
        let candidates = match v.get("candidates") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|c| {
                    c.as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| format!("pool `{name}`: candidates are device names"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(format!("pool `{name}`: candidates is a list of device names")),
        };
        Ok(PoolConfig { pool, platform, candidates, quarantine_after, requirements, reset })
    }
}

/// The parameters `pool_set` takes besides the name.
const SET_KEYS: &[&str] =
    &["platform", "candidates", "requirements", "warm_min", "max", "idle_ttl_s", "reset", "max_uses", "park", "quarantine_after"];

/// A whole positive number, or digits as AutoMobile's strict seconds parse reads them (`"030"` is
/// 30, `" 1 "` is 1); `parse` would read a typo as the default, a `pool_set` refuses it. `limit`
/// is the largest value the setting holds.
fn strict_positive(v: &Value, what: &str, limit: u64) -> Result<(), String> {
    let n = match v {
        Value::Null => return Ok(()),
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => positive_seconds(s, 0),
        _ => 0,
    };
    if n == 0 || n > limit { Err(format!("{what} must be a whole number from 1 to {limit}")) } else { Ok(()) }
}

impl PoolConfig {
    /// The file's content for `pool_set`'s parameters: checked as [`PoolConfig::parse`] reads the
    /// file (and the name by [`valid_name`]), stricter where `parse` falls back to a default
    /// (`idle_ttl_s` and `quarantine_after` must be whole numbers above 0, `max` at least
    /// `warm_min`, no unknown parameter, no candidate twice), and written in full with every
    /// default filled in, so the file says what the pool does.
    pub fn render(name: &str, params: &Value) -> Result<(Self, String), String> {
        let fields = params.as_object().ok_or("the pool's settings are an object")?;
        if let Some(k) = fields.keys().find(|k| !SET_KEYS.contains(&k.as_str())) {
            return Err(format!("pool `{name}`: unknown setting `{k}` (settings: {})", SET_KEYS.join(", ")));
        }
        for (k, limit) in [("idle_ttl_s", u64::MAX), ("quarantine_after", u64::from(u32::MAX))] {
            if let Some(v) = fields.get(k) {
                strict_positive(v, k, limit).map_err(|e| format!("pool `{name}`: {e}"))?;
            }
        }
        let config = Self::parse(name, &params.to_string())?;
        if let Some(max) = config.pool.max
            && max < config.pool.warm_min
        {
            return Err(format!("pool `{name}`: max ({max}) is below warm_min ({})", config.pool.warm_min));
        }
        if let Some(dup) = config.candidates.iter().enumerate().find(|(i, c)| config.candidates[..*i].contains(c)).map(|(_, c)| c) {
            return Err(format!("pool `{name}`: candidate `{dup}` is listed twice"));
        }
        let text = serde_json::to_string_pretty(&config.to_json()).map_err(|e| e.to_string())?;
        Ok((config, text))
    }

    /// The settings as the file holds them; `max` is left out when the pool has none.
    pub fn to_json(&self) -> Value {
        let mut v = serde_json::json!({
            "platform": self.platform,
            "candidates": self.candidates,
            "warm_min": self.pool.warm_min,
            "idle_ttl_s": self.pool.idle_ttl_s,
            "max_uses": self.pool.max_uses,
            "park": self.pool.park,
            "quarantine_after": self.quarantine_after,
            "reset": self.reset.name(),
        });
        if let Some(r) = &self.requirements {
            v["requirements"] = serde_json::json!(r);
        }
        if let Some(max) = self.pool.max {
            v["max"] = max.into();
        }
        v
    }
}

/// One member as the book keeps it: the policy's view, its failures in a row (a boot, a crash or a
/// session it failed; a pass that finds it up clears them) and whose device it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(flatten)]
    pub member: Member,
    #[serde(default)]
    pub failures: u32,
    /// The pool created the device, so it may erase and delete it.
    #[serde(default)]
    pub created: bool,
    /// The created device's state after its first boot is recorded (`reset` with `capture`).
    #[serde(default)]
    pub baseline: bool,
}

/// The ladder's next step for a member a session gave back, `ladder` being the rungs run here.
/// The session's own `reset` was its `clean_apps` rung and ended with `outcome`. A device the pool
/// didn't create never goes further ([`disposition`]).
pub fn release_step(config: &PoolConfig, member: &Record, outcome: Outcome, ladder: Option<Ladder>, now_s: u64) -> Step {
    let s = disposition::Snapshot {
        dirty: outcome != Outcome::Clean,
        unreverted: Vec::new(),
        created_by: member.created.then(|| format!("broker:{}", config.pool.name)),
        booted: true,
        forced: false,
        start: config.reset,
        // `max_uses` retires the member on the next pass instead ([`super::pool::plan`]).
        max_uses: None,
        uses: member.member.uses,
        baseline_failures: 0,
        now_ms: now_s.saturating_mul(1000),
    };
    if let Some(ladder) = ladder {
        return disposition::next(&s, &ladder);
    }
    match disposition::next(&s, &Ladder::default()) {
        Step::Run(Rung::Journal | Rung::CleanApps) => disposition::next(&s, &Ladder::default().record(Rung::CleanApps, outcome)),
        step => step,
    }
}

/// A pool's members, kept in `<state dir>/broker/pool-members/<name>.json` between passes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    pub members: Vec<Record>,
    /// `pool_drain` ran: the pool boots nothing until `pool_set` sets it again.
    #[serde(default)]
    pub draining: bool,
}

impl Book {
    /// The members as the policy reads them.
    pub fn snapshot(&self) -> Vec<Member> {
        self.members.iter().map(|r| r.member.clone()).collect()
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Record> {
        self.members.iter_mut().find(|r| r.member.id == id)
    }

    pub fn remove(&mut self, id: &str) {
        self.members.retain(|r| r.member.id != id);
    }

    /// The candidates no member holds, in the order the pool takes them.
    pub fn free_candidates<'a>(&self, config: &'a PoolConfig) -> Vec<&'a str> {
        config.candidates.iter().map(String::as_str).filter(|c| self.members.iter().all(|r| r.member.id != *c)).collect()
    }

    /// A new member, not yet booted.
    pub fn add(&mut self, id: &str, platform: Platform) {
        let member = Member::new(id, MemberState::Creating, platform);
        self.members.push(Record { member, failures: 0, created: false, baseline: false });
    }

    /// A session took `id`, on or still off. Whether it was a member free to take.
    pub fn assign(&mut self, id: &str) -> bool {
        let free = |s| matches!(s, MemberState::Creating | MemberState::Warming | MemberState::Idle);
        let Some(r) = self.get_mut(id).filter(|r| free(r.member.state)) else { return false };
        r.member.state = MemberState::Assigned;
        r.member.uses = r.member.uses.saturating_add(1);
        true
    }

    /// `id` is ready for the next session from `now` on.
    pub fn idle(&mut self, id: &str, now: u64) {
        if let Some(r) = self.get_mut(id) {
            r.member.state = MemberState::Idle;
            r.member.idle_since_s = now;
        }
    }

    /// `id` failed once more. Returns whether this made it quarantined.
    pub fn failed(&mut self, id: &str, quarantine_after: u32) -> bool {
        let Some(r) = self.get_mut(id) else { return false };
        r.failures += 1;
        if r.failures >= quarantine_after.max(1) && r.member.state != MemberState::Quarantined {
            r.member.state = MemberState::Quarantined;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_fields() {
        let c = PoolConfig::parse("p", r#"{"platform":"ios"}"#).expect("parses");
        assert_eq!((c.platform, c.pool.warm_min, c.pool.max, c.pool.idle_ttl_s), (Platform::Ios, 0, None, DEFAULT_IDLE_TTL_S));
        assert_eq!((c.pool.max_uses, c.pool.park, c.quarantine_after), (DEFAULT_MAX_USES, true, DEFAULT_QUARANTINE_AFTER));
        let c = PoolConfig::parse(
            "p",
            r#"{"platform":"android","warm_min":2,"max":3,"idle_ttl_s":"90","park":false,"candidates":["a","b"],"quarantine_after":2}"#,
        )
        .expect("parses");
        assert_eq!((c.pool.warm_min, c.pool.max, c.pool.idle_ttl_s, c.pool.park), (2, Some(3), 90, false));
        assert_eq!((c.candidates.clone(), c.quarantine_after), (vec!["a".to_owned(), "b".to_owned()], 2));
    }

    #[test]
    fn a_typo_in_seconds_falls_back() {
        for bad in [r#""0""#, r#""30abc""#, "0", "-5", "1.5", r#""""#] {
            let c = PoolConfig::parse("p", &format!(r#"{{"platform":"android","idle_ttl_s":{bad}}}"#)).expect("parses");
            assert_eq!(c.pool.idle_ttl_s, DEFAULT_IDLE_TTL_S, "{bad}");
        }
    }

    #[test]
    fn refusals() {
        assert!(PoolConfig::parse("P", r#"{"platform":"ios"}"#).is_err(), "a name that isn't a file name");
        assert!(PoolConfig::parse("p", r#"{"platform":"tv"}"#).is_err());
        assert!(PoolConfig::parse("p", "{").is_err());
        assert!(PoolConfig::parse("p", r#"{"platform":"ios","max":-1}"#).is_err());
        assert!(PoolConfig::parse("p", r#"{"platform":"ios","park":"yes"}"#).is_err());
        assert!(PoolConfig::parse("p", r#"{"platform":"ios","candidates":"a"}"#).is_err());
    }

    #[test]
    fn render_fills_the_defaults_and_round_trips() {
        let (c, text) = PoolConfig::render("p", &serde_json::json!({"platform": "android", "warm_min": 1, "max": 2})).expect("renders");
        assert_eq!(PoolConfig::parse("p", &text).expect("parses"), c);
        let v: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(
            (v["platform"].as_str(), v["idle_ttl_s"].as_u64(), v["park"].as_bool()),
            (Some("android"), Some(DEFAULT_IDLE_TTL_S), Some(true))
        );
        assert_eq!(v["candidates"], serde_json::json!([]));
        let (_, none) = PoolConfig::render("p", &serde_json::json!({"platform": "ios"})).expect("renders");
        assert!(!none.contains("\"max\""), "{none}");
    }

    #[test]
    fn render_reads_seconds_strings_as_the_strict_parse_does() {
        // AutoMobile's timeout rows: plain digits, trimmed; leading zeros are fine.
        for (raw, want) in [("030", 30), (" 1 ", 1), ("120", 120)] {
            let (c, _) = PoolConfig::render("p", &serde_json::json!({"platform": "ios", "idle_ttl_s": raw})).expect(raw);
            assert_eq!(c.pool.idle_ttl_s, want, "{raw}");
        }
    }

    #[test]
    fn render_refuses_what_parse_would_default() {
        let bad = |v: Value| PoolConfig::render("p", &v).expect_err("refused");
        assert!(bad(serde_json::json!({"platform": "ios", "idle_ttl_s": 0})).contains("idle_ttl_s"));
        assert!(bad(serde_json::json!({"platform": "ios", "idle_ttl_s": "30abc"})).contains("idle_ttl_s"));
        assert!(bad(serde_json::json!({"platform": "ios", "quarantine_after": -1})).contains("quarantine_after"));
        assert!(bad(serde_json::json!({"platform": "ios", "quarantine_after": 4_294_967_296_u64})).contains("quarantine_after"));
        for typo in ["1e10", "1.9", "30abc", ""] {
            assert!(bad(serde_json::json!({"platform": "ios", "idle_ttl_s": typo})).contains("idle_ttl_s"), "{typo}");
        }
        assert!(bad(serde_json::json!({"platform": "ios", "warm_min": 3, "max": 2})).contains("below warm_min"));
        assert!(bad(serde_json::json!({"platform": "ios", "candidates": ["a", "b", "a"]})).contains("twice"));
        assert!(bad(serde_json::json!({"platform": "ios", "color": "red"})).contains("unknown setting `color`"));
        assert!(bad(serde_json::json!({"platform": "tv"})).contains("platform"));
        assert!(bad(serde_json::json!({})).contains("platform"));
        assert!(bad(serde_json::json!([])).contains("object"));
        assert!(PoolConfig::render("Bad Name", &serde_json::json!({"platform": "ios"})).is_err());
    }

    #[test]
    fn the_book_quarantines_after_repeated_failures() {
        let mut b = Book::default();
        b.add("a", Platform::Android);
        assert!(!b.failed("a", 2));
        assert!(b.failed("a", 2));
        assert_eq!(b.members[0].member.state, MemberState::Quarantined);
        assert!(!b.failed("a", 2), "already quarantined");
        assert!(!b.failed("nope", 2));
    }

    #[test]
    fn requirements_and_reset_parse_default_and_round_trip() {
        let set = |v: Value| PoolConfig::render("p", &v);
        let (c, text) = set(serde_json::json!({"platform": "ios"})).expect("renders");
        assert_eq!((c.reset, c.requirements), (Rung::CleanApps, None));
        assert!(text.contains(r#""reset": "clean_apps""#) && !text.contains("requirements"), "{text}");
        // The platform comes from the requirements when only they name it.
        let want = serde_json::json!({"platform": "android", "form_factor": "tablet"});
        let (c, text) = set(serde_json::json!({"requirements": want, "reset": "destroy"})).expect("renders");
        assert_eq!((c.platform, c.reset), (Platform::Android, Rung::Destroy));
        assert_eq!(c.to_json()["requirements"], want);
        assert_eq!(PoolConfig::parse("p", &text).expect("parses"), c);

        let bad = |v: Value| set(v).expect_err("refused");
        assert!(bad(serde_json::json!({"platform": "ios", "requirements": want})).contains("differ"));
        assert!(bad(serde_json::json!({"platform": "tv", "requirements": want})).contains("must be"));
        assert!(bad(serde_json::json!({"platform": "ios", "reset": "wipe"})).contains("reset must be"));
        assert!(bad(serde_json::json!({"requirements": {"form_factor": "phone"}})).contains("platform"));
        assert!(bad(serde_json::json!({"requirements": {"platform": "ios", "apps": ["com.x"]}})).contains("apps"));
    }

    #[test]
    fn a_member_is_assigned_once_and_counts_the_use() {
        let mut b = Book::default();
        b.add("a", Platform::Ios);
        b.idle("a", 5);
        assert!(b.assign("a") && !b.assign("a") && !b.assign("nope"));
        b.idle("a", 9);
        assert_eq!((b.members[0].member.uses, b.members[0].member.idle_since_s), (1, 9));
    }

    #[test]
    fn a_release_climbs_the_ladder_only_for_a_device_the_pool_created() {
        let config = |reset: &str| {
            PoolConfig::render("p", &serde_json::json!({"platform": "ios", "reset": reset})).expect("renders").0
        };
        let mut b = Book::default();
        b.add("a", Platform::Ios);
        let mut m = b.members.remove(0);
        let done = |clean| Step::Done { clean, unreverted: vec![] };
        // A device a person made is kept as the session left it, whatever `reset` says.
        for reset in ["journal", "clean_apps", "baseline", "destroy"] {
            let c = config(reset);
            assert_eq!(release_step(&c, &m, Outcome::Clean, None, 0), done(true));
            assert_eq!(release_step(&c, &m, Outcome::Dirty, None, 0), done(false));
            assert_eq!(release_step(&c, &m, Outcome::Failed, None, 0), done(false));
        }
        m.created = true;
        for (reset, outcome, want) in [
            ("journal", Outcome::Clean, done(true)),
            ("clean_apps", Outcome::Clean, done(true)),
            ("clean_apps", Outcome::Dirty, Step::Run(Rung::Baseline)),
            ("clean_apps", Outcome::Failed, Step::Run(Rung::Baseline)),
            ("baseline", Outcome::Clean, Step::Run(Rung::Baseline)),
            ("destroy", Outcome::Clean, Step::Run(Rung::Destroy)),
        ] {
            assert_eq!(release_step(&config(reset), &m, outcome, None, 0), want, "{reset} {outcome:?}");
        }
        // The erase fails twice: quarantined, with the caller's clock on it.
        let c = config("clean_apps");
        let once = Ladder::default().record(Rung::Baseline, Outcome::Failed);
        assert_eq!(release_step(&c, &m, Outcome::Dirty, Some(once), 0), Step::Run(Rung::Baseline));
        let twice = once.record(Rung::Baseline, Outcome::Failed);
        assert!(matches!(release_step(&c, &m, Outcome::Dirty, Some(twice), 7), Step::Quarantine(q) if q.at_ms == 7000));
    }

    #[test]
    fn a_book_of_an_older_simee_reads_with_nothing_created() {
        let old = r#"{"members":[{"id":"a","state":"idle","platform":"ios","uses":2,"idle_since_s":1,"parked":false,"lost":false,"failures":1}]}"#;
        let b: Book = serde_json::from_str(old).expect("parses");
        assert!(!b.draining && !b.members[0].created && b.members[0].member.uses == 2);
    }

    #[test]
    fn candidates_are_taken_in_order_and_once() {
        let c = PoolConfig::parse("p", r#"{"platform":"android","candidates":["a","b"]}"#).expect("parses");
        let mut b = Book::default();
        assert_eq!(b.free_candidates(&c), ["a", "b"]);
        b.add("a", Platform::Android);
        assert_eq!(b.free_candidates(&c), ["b"]);
        b.add("b", Platform::Android);
        assert!(b.free_candidates(&c).is_empty());
        b.remove("a");
        assert_eq!(b.free_candidates(&c), ["a"]);
    }

    #[test]
    fn a_book_round_trips() {
        let mut b = Book::default();
        b.add("a", Platform::Ios);
        b.members[0].failures = 2;
        let text = serde_json::to_string(&b).expect("serializes");
        assert_eq!(serde_json::from_str::<Book>(&text).expect("parses"), b);
    }
}
