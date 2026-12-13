//! What a pool runner keeps between passes (#3435): a pool's configuration file and its book of
//! members. Pure: the text of a file in, a value out; `sim-api`'s `pool_runner` reads and writes
//! the files and carries out [`super::pool::plan`]'s actions.
//!
//! A pool's file is JSON, written by `pool_set` (#2466) or by hand:
//! `{"platform": "android", "candidates": ["Pixel_A", "Pixel_B"], "warm_min": 2, "max": 3,
//! "idle_ttl_s": 1800, "max_uses": 20, "park": true, "quarantine_after": 3}`. Only `platform`
//! is required. `candidates` are the devices the pool may boot and hold; a pool never boots a
//! device it wasn't given. `idle_ttl_s` and `quarantine_after` read as [`positive_seconds`] does:
//! a typo (`0`, `-5`, `30abc`) falls back to the default.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pool::{DEFAULT_IDLE_TTL_S, DEFAULT_MAX_USES, Member, MemberState, Platform, Pool, positive_seconds};

/// Default `quarantine_after`: consecutive failed boots before a member is left alone.
pub const DEFAULT_QUARANTINE_AFTER: u32 = 3;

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
    /// Consecutive failed boots of one member before it is quarantined.
    pub quarantine_after: u32,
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
        let platform = match v.get("platform").and_then(Value::as_str) {
            Some("android") => Platform::Android,
            Some("ios") => Platform::Ios,
            _ => return Err(format!("pool `{name}`: platform must be `android` or `ios`")),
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
        Ok(PoolConfig { pool, platform, candidates, quarantine_after })
    }
}

/// The parameters `pool_set` takes besides the name.
const SET_KEYS: &[&str] = &["platform", "candidates", "warm_min", "max", "idle_ttl_s", "max_uses", "park", "quarantine_after"];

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
        });
        if let Some(max) = self.pool.max {
            v["max"] = max.into();
        }
        v
    }
}

/// One member as the book keeps it: the policy's view and the boots that failed in a row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(flatten)]
    pub member: Member,
    #[serde(default)]
    pub failures: u32,
}

/// A pool's members, kept in `<state dir>/broker/pool-members/<name>.json` between passes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    pub members: Vec<Record>,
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
        self.members.push(Record { member: Member::new(id, MemberState::Creating, platform), failures: 0 });
    }

    /// A boot of `id` failed. Returns whether this made it quarantined.
    pub fn boot_failed(&mut self, id: &str, quarantine_after: u32) -> bool {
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
        assert!(!b.boot_failed("a", 2));
        assert!(b.boot_failed("a", 2));
        assert_eq!(b.members[0].member.state, MemberState::Quarantined);
        assert!(!b.boot_failed("a", 2), "already quarantined");
        assert!(!b.boot_failed("nope", 2));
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
