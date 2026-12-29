//! Mock rules for the inspecting proxy (#708): a rule matches a request by method, host, path,
//! query and headers, and answers it with a canned response (status, headers, a body or a body
//! file) instead of the origin, waits before answering or forwarding it, or rewrites the request
//! on its way out or the response on its way back. The first rule that matches a request decides
//! it; a request no rule matches goes to the origin untouched. A rule can also fail the request
//! ([`Fail`], #4769), and any rule can end after `limit` hits or `duration_s`, so a test can fail
//! twice and then recover.
//!
//! Rules live in a JSON file (an array of [`Rule`]) the proxy re-reads when it changes, as it does
//! its shaping profile ([`File`]); `network_mock` writes one, or points the proxy at a file a person
//! keeps. A `body_file` is read each time its rule answers, relative to the rules file's directory.
//!
//! This module is the pure part: the rules, their matching and the responses they make. The relay
//! that applies them is `mock_h1.rs` (HTTP/1.1) and `mock_h2.rs` (HTTP/2).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// The most rules a file may hold.
pub const MAX_RULES: usize = 256;
/// The largest body a rule may answer with (a `body`, or a `body_file` when it is read).
pub const MAX_BODY: usize = 16 << 20;
/// The largest rules file simee follows.
pub const MAX_RULES_FILE: usize = MAX_BODY;
/// The longest a rule may wait.
pub const MAX_DELAY_MS: u64 = 120_000;

/// The longest a rule may last.
pub const MAX_DURATION_S: u64 = 86_400;

/// A failure an app meets in place of an answer. Only these two can be had from a proxy: an app
/// whose proxy can't be reached, or refuses its `CONNECT`, reports a proxy error (iOS) or goes
/// direct (Android's `HttpURLConnection`), never a refused connection or an unknown host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fail {
    /// No answer comes, until the app's own timeout (or [`MAX_DELAY_MS`], then a 504).
    Timeout,
    /// The TLS handshake fails: with an alert, or an untrusted certificate on Android. Decided as the app connects, before it asks for
    /// anything, so only the host can be matched.
    Tls,
}

/// One mock rule.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The rule's name, unique in its file: a flow it decided carries it as `mocked`.
    pub id: String,
    /// What a request must be for the rule to apply; an empty match takes every request.
    #[serde(default, rename = "match", skip_serializing_if = "Match::is_empty")]
    pub when: Match,
    /// Answer with this instead of asking the origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respond: Option<Respond>,
    /// Wait this long first: before answering, or before sending the request on.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub delay_ms: u64,
    /// Change the request before it goes to the origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_request: Option<RequestRewrite>,
    /// Change the origin's response before the app gets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_response: Option<ResponseRewrite>,
    /// Fail the request instead (#4769).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail: Option<Fail>,
    /// The rule ends after deciding this many requests (`fail: tls`: connections).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// The rule ends this long after the rules were set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<u64>,
}

/// Reads header fields written as a list of `[name, value]` pairs (order and duplicates kept) or
/// as an object of name to value (in the object's order).
fn header_fields<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    use serde::de::{Error, MapAccess, SeqAccess, Visitor};
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<(String, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("headers: a list of [name, value] pairs or an object of name to value")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(p) = a.next_element::<(String, String)>()? {
                out.push(p);
            }
            Ok(out)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(p) = a.next_entry::<String, String>()? {
                out.push(p);
            }
            Ok(out)
        }
        fn visit_str<E: Error>(self, _: &str) -> Result<Self::Value, E> {
            Err(E::custom("headers: a list of [name, value] pairs or an object of name to value"))
        }
    }
    d.deserialize_any(V)
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What a request must be. Text is matched case-insensitively for the method, host and header
/// names, as written elsewhere; `*` in a pattern stands for any run of characters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    /// `GET`, `POST`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The host the request names (no port): `api.example.com`, `*.example.com`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The path without its query: `/v1/items`, `/v1/items/*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Query parameters that must be present, each with a value matching its pattern (`*`: any).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<(String, String)>,
    /// Header fields that must be present, each with a value matching its pattern (`*`: any).
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "header_fields")]
    pub headers: Vec<(String, String)>,
}

impl Match {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Match::default()
    }
}

/// A canned response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Respond {
    #[serde(default = "ok")]
    pub status: u16,
    /// Header fields as `[name, value]` pairs; the length is simee's to set.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "header_fields")]
    pub headers: Vec<(String, String)>,
    /// The body: a string as it is, any other JSON value as JSON (and `application/json` unless
    /// `headers` name a type).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    /// The body from this file, read each time the rule answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_file: Option<PathBuf>,
}

fn ok() -> u16 {
    200
}

/// Changes to a request the origin still answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRewrite {
    /// The path (and query) to ask for instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Header fields to set, replacing any of the same name.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "header_fields")]
    pub set_headers: Vec<(String, String)>,
    /// Header fields to remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_headers: Vec<String>,
}

/// Changes to the origin's response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseRewrite {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "header_fields")]
    pub set_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_headers: Vec<String>,
    /// A body to send instead of the origin's, as [`Respond::body`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_file: Option<PathBuf>,
}

/// A request as the rules see it.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub method: &'a str,
    /// The host it names, without a port.
    pub host: &'a str,
    /// The path and query.
    pub target: &'a str,
    pub headers: &'a [(String, String)],
}

/// Whether `text` matches `pattern`, where `*` stands for any run of characters (none included).
pub fn glob(pattern: &str, text: &str, fold: bool) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = if fold {
        (pattern.to_lowercase().chars().collect(), text.to_lowercase().chars().collect())
    } else {
        (pattern.chars().collect(), text.chars().collect())
    };
    // Greedy with backtracking to the last star: linear for the patterns rules use.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// A query string's `name=value` pairs, as written (not percent-decoded).
fn query_pairs(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query.split('&').filter(|s| !s.is_empty()).map(|kv| kv.split_once('=').unwrap_or((kv, "")))
}

impl Match {
    /// Whether `r` is a request this matches.
    pub fn matches(&self, r: &Request<'_>) -> bool {
        let (path, query) = r.target.split_once('?').unwrap_or((r.target, ""));
        self.method.as_deref().is_none_or(|m| m == "*" || m.eq_ignore_ascii_case(r.method))
            && self.host.as_deref().is_none_or(|h| glob(h, r.host, true))
            && self.path.as_deref().is_none_or(|p| glob(p, path, false))
            && self.query.iter().all(|(n, v)| query_pairs(query).any(|(qn, qv)| qn == n && glob(v, qv, false)))
            && self.headers.iter().all(|(n, v)| r.headers.iter().any(|(hn, hv)| hn.eq_ignore_ascii_case(n) && glob(v, hv, false)))
    }
}

/// Whether `name` is a header field name (an RFC 9110 token).
fn token(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn check_fields(id: &str, what: &str, fields: &[(String, String)]) -> Result<(), String> {
    for (n, v) in fields {
        if !token(n) {
            return Err(format!("rule `{id}`: {what} names `{n}`, which isn't a header field name"));
        }
        if v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(format!("rule `{id}`: {what}'s `{n}` holds a line break"));
        }
    }
    Ok(())
}

fn check_status(id: &str, status: u16) -> Result<(), String> {
    if (200..=599).contains(&status) { Ok(()) } else { Err(format!("rule `{id}`: status {status} isn't a final status (200 to 599)")) }
}

impl Rule {
    /// Why the rule can't be used, if it can't.
    pub fn check(&self) -> Result<(), String> {
        let id = &self.id;
        if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
            return Err("each rule needs an `id`: 1 to 128 characters, no control characters".into());
        }
        check_fields(id, "match.headers", &self.when.headers)?;
        if self.delay_ms > MAX_DELAY_MS {
            return Err(format!("rule `{id}`: delay_ms is at most {MAX_DELAY_MS}"));
        }
        if let Some(r) = &self.respond {
            if self.rewrite_request.is_some() || self.rewrite_response.is_some() {
                return Err(format!("rule `{id}`: `respond` answers without the origin, so it can't rewrite the request or its response"));
            }
            check_status(id, r.status)?;
            check_fields(id, "respond.headers", &r.headers)?;
            if r.body.is_some() && r.body_file.is_some() {
                return Err(format!("rule `{id}`: give `body` or `body_file`, not both"));
            }
        }
        if let Some(r) = &self.rewrite_request {
            check_fields(id, "rewrite_request.set_headers", &r.set_headers)?;
            if let Some(p) = &r.path
                && (!p.starts_with('/') || p.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()))
            {
                return Err(format!("rule `{id}`: rewrite_request.path must start with `/` and hold no spaces"));
            }
            if r.remove_headers.iter().chain(r.set_headers.iter().map(|(n, _)| n)).any(|n| pseudo_or_framing(n)) {
                return Err(format!("rule `{id}`: rewrite_request can't change Host, the length or the framing headers"));
            }
        }
        if let Some(r) = &self.rewrite_response {
            if let Some(s) = r.status {
                check_status(id, s)?;
            }
            check_fields(id, "rewrite_response.set_headers", &r.set_headers)?;
            if r.body.is_some() && r.body_file.is_some() {
                return Err(format!("rule `{id}`: give `body` or `body_file`, not both"));
            }
            if r.remove_headers.iter().chain(r.set_headers.iter().map(|(n, _)| n)).any(|n| pseudo_or_framing(n)) {
                return Err(format!("rule `{id}`: rewrite_response can't change the length or the framing headers (a new body sets them)"));
            }
        }
        if self.limit == Some(0) {
            return Err(format!("rule `{id}`: limit is 1 or more"));
        }
        if self.duration_s.is_some_and(|s| s == 0 || s > MAX_DURATION_S) {
            return Err(format!("rule `{id}`: duration_s is 1 to {MAX_DURATION_S}"));
        }
        if let Some(f) = self.fail {
            if self.respond.is_some() || self.delay_ms > 0 || self.rewrite_request.is_some() || self.rewrite_response.is_some() {
                return Err(format!("rule `{id}`: `fail` is all a rule does: no `respond`, `delay_ms` or rewrite with it"));
            }
            if f == Fail::Tls && self.when != (Match { host: self.when.host.clone(), ..Match::default() }) {
                return Err(format!("rule `{id}`: `fail: tls` is decided before the app asks for anything: it can match `host` only"));
            }
            return Ok(());
        }
        if self.respond.is_none() && self.delay_ms == 0 && self.rewrite_request.is_none() && self.rewrite_response.is_none() {
            return Err(format!("rule `{id}`: say what it does: `respond`, `delay_ms`, `rewrite_request`, `rewrite_response` or `fail`"));
        }
        Ok(())
    }

    /// The rule as the relays carry it out: a `timeout` is an answer the app doesn't wait for.
    fn acting(&self) -> Rule {
        if self.fail != Some(Fail::Timeout) {
            return self.clone();
        }
        let body = format!("simee mock rule `{}`: timeout\n", self.id);
        let respond = Respond { status: 504, headers: Vec::new(), body: Some(body.into()), body_file: None };
        Rule { respond: Some(respond), delay_ms: MAX_DELAY_MS, ..self.clone() }
    }

    /// The wait before it acts.
    pub fn delay(&self) -> Duration {
        Duration::from_millis(self.delay_ms)
    }
}

/// Header fields a rewrite leaves alone: what frames the message, and the host it names.
fn pseudo_or_framing(name: &str) -> bool {
    name.starts_with(':')
        || ["content-length", "transfer-encoding", "host", "connection", "upgrade"].iter().any(|h| name.eq_ignore_ascii_case(h))
}

/// What a list of rules has done since it was set: shared by its clones, and no part of what
/// makes two lists equal.
#[derive(Clone, Debug, Default)]
struct Uses {
    since: Option<Instant>,
    hits: Arc<Vec<AtomicU64>>,
    /// Hosts whose failed handshake the client may still retry, and until when.
    retries: Arc<Mutex<Vec<(String, Instant)>>>,
}

/// How soon a client that retries a failed handshake by itself does so (`URLSession`: 3 ms).
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
const RETRY: Duration = Duration::from_millis(250);

impl PartialEq for Uses {
    fn eq(&self, _: &Uses) -> bool {
        true
    }
}

/// A checked list of rules.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    uses: Uses,
    pub rules: Vec<Rule>,
    /// Where `body_file`s are found when relative: the rules file's directory.
    pub base: Option<PathBuf>,
}

impl Rules {
    /// Rules from a JSON array, checked.
    pub fn parse(text: &str, base: Option<PathBuf>) -> Result<Rules, String> {
        let rules: Vec<Rule> = serde_json::from_str(text).map_err(|e| format!("mock rules: {e}"))?;
        Self::new(rules, base)
    }

    /// `rules`, checked: each one usable, the ids unique, no more than [`MAX_RULES`].
    pub fn new(rules: Vec<Rule>, base: Option<PathBuf>) -> Result<Rules, String> {
        if rules.len() > MAX_RULES {
            return Err(format!("{} mock rules; at most {MAX_RULES}", rules.len()));
        }
        for (i, r) in rules.iter().enumerate() {
            r.check()?;
            if rules[..i].iter().any(|o| o.id == r.id) {
                return Err(format!("two mock rules are called `{}`: ids are unique", r.id));
            }
        }
        let uses = Uses {
            since: Some(Instant::now()),
            hits: Arc::new(rules.iter().map(|_| AtomicU64::new(0)).collect()),
            retries: Arc::default(),
        };
        Ok(Rules { uses, rules, base })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rule that decides `r`, counted as a hit: the first that matches it and hasn't ended.
    pub fn take(&self, r: &Request<'_>) -> Option<Rule> {
        self.take_first(|rule| rule.fail != Some(Fail::Tls) && rule.when.matches(r)).map(Rule::acting)
    }

    /// The `fail: tls` rule for a connection to `host`, counted as a hit. With `retried`, the
    /// client tries a failed handshake once more within the same call (`URLSession` does, always),
    /// so the next connection to the host fails too and isn't counted: a hit is a call.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn take_tls(&self, host: &str, retried: bool) -> Option<&Rule> {
        let fits = |rule: &Rule| rule.fail == Some(Fail::Tls) && rule.when.host.as_deref().is_none_or(|h| glob(h, host, true));
        let mut retries = self.uses.retries.lock().ok()?;
        let now = Instant::now();
        retries.retain(|(_, until)| *until > now);
        if let Some(i) = retries.iter().position(|(h, _)| h.eq_ignore_ascii_case(host)) {
            retries.remove(i);
            return self.rules.iter().find(|r| fits(r));
        }
        let rule = self.take_first(fits)?;
        if retried {
            retries.push((host.to_owned(), now + RETRY));
        }
        Some(rule)
    }

    fn take_first(&self, fits: impl Fn(&Rule) -> bool) -> Option<&Rule> {
        let age = self.age();
        self.rules.iter().enumerate().filter(|(_, rule)| fits(rule)).find(|(i, _)| self.count(*i, age)).map(|(_, rule)| rule)
    }

    fn age(&self) -> Duration {
        self.uses.since.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// Counts a hit on rule `i` unless it has ended, `age` after the rules were set.
    fn count(&self, i: usize, age: Duration) -> bool {
        let (Some(rule), Some(hits)) = (self.rules.get(i), self.uses.hits.get(i)) else { return false };
        rule.duration_s.is_none_or(|s| age < Duration::from_secs(s))
            && hits.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (rule.limit.is_none_or(|l| n < l)).then_some(n + 1)).is_ok()
    }

    /// Each rule's id, how many requests it decided since the rules were set, and whether it has
    /// ended (its `limit` or its `duration_s`).
    pub fn hits(&self) -> Vec<(&str, u64, bool)> {
        let age = self.age();
        let ended = |r: &Rule, n: u64| r.limit.is_some_and(|l| n >= l) || r.duration_s.is_some_and(|s| age >= Duration::from_secs(s));
        let rows = self.rules.iter().zip(self.uses.hits.iter());
        rows.map(|(r, n)| (r, n.load(Ordering::Relaxed))).map(|(r, n)| (r.id.as_str(), n, ended(r, n))).collect()
    }

    /// A body's bytes: `body` as text or JSON, or `body_file` read now. The second value is the
    /// content type it implies (JSON's), if any.
    pub fn body(&self, body: Option<&serde_json::Value>, file: Option<&Path>) -> Result<(Vec<u8>, Option<&'static str>), String> {
        if let Some(f) = file {
            let path = match &self.base {
                Some(b) if f.is_relative() => b.join(f),
                _ => f.to_path_buf(),
            };
            return read_regular(&path, MAX_BODY).map(|b| (b, None));
        }
        match body {
            None | Some(serde_json::Value::Null) => Ok((Vec::new(), None)),
            Some(serde_json::Value::String(s)) => Ok((s.clone().into_bytes(), None)),
            Some(v) => Ok((v.to_string().into_bytes(), Some("application/json"))),
        }
    }

    /// The response `rule` answers with (it has `respond`): status, header fields (no length) and
    /// body. A body file that can't be read answers 500, saying why.
    pub fn answer(&self, rule: &Rule) -> Answer {
        let Some(r) = &rule.respond else { return Answer::error(&rule.id, "the rule has no `respond`") };
        match self.body(r.body.as_ref(), r.body_file.as_deref()) {
            Ok((body, implied)) => {
                let mut headers: Vec<(String, String)> = r.headers.iter().filter(|(n, _)| !pseudo_or_framing(n)).cloned().collect();
                if let Some(t) = implied
                    && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("content-type".into(), t.into()));
                }
                Answer { status: r.status, headers, body }
            }
            Err(e) => Answer::error(&rule.id, &e),
        }
    }
}

/// A response simee makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    /// A 500 saying a rule couldn't answer, and why.
    pub fn error(id: &str, why: &str) -> Answer {
        Answer {
            status: 500,
            headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
            body: format!("simee mock rule `{id}` couldn't answer: {why}\n").into_bytes(),
        }
    }

    /// As HTTP/1.1 bytes: the head (with its length) and, unless the request was `HEAD`, the body.
    pub fn h1(&self, head_only: bool) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {} {}\r\n", self.status, crate::har::reason(self.status)).into_bytes();
        for (n, v) in &self.headers {
            out.extend_from_slice(format!("{n}: {v}\r\n").as_bytes());
        }
        out.extend_from_slice(format!("content-length: {}\r\n\r\n", self.body.len()).as_bytes());
        if !head_only {
            out.extend_from_slice(&self.body);
        }
        out
    }
}

/// Applies a request rewrite to a request's target and header fields.
pub fn rewrite_request(rw: &RequestRewrite, target: &mut String, headers: &mut Vec<(String, String)>) {
    if let Some(p) = &rw.path {
        p.clone_into(target);
    }
    set_and_remove(headers, &rw.set_headers, &rw.remove_headers);
}

/// Removes `remove` and then sets `set` (each replacing fields of its name) in `headers`.
pub fn set_and_remove(headers: &mut Vec<(String, String)>, set: &[(String, String)], remove: &[String]) {
    headers.retain(|(n, _)| !remove.iter().chain(set.iter().map(|(s, _)| s)).any(|r| r.eq_ignore_ascii_case(n)));
    headers.extend(set.iter().cloned());
}

/// A response rewrite resolved for one exchange: its new status, header changes and, when it
/// replaces the body, the body (or a 500 when its file couldn't be read).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rewrite {
    pub status: Option<u16>,
    pub set: Vec<(String, String)>,
    pub remove: Vec<String>,
    pub body: Option<Vec<u8>>,
}

impl Rewrite {
    /// `rule`'s response rewrite, its body read now.
    pub fn of(rules: &Rules, rule: &Rule) -> Option<Rewrite> {
        let rw = rule.rewrite_response.as_ref()?;
        let replaces = rw.body.is_some() || rw.body_file.is_some();
        let mut out = Rewrite { status: rw.status, set: rw.set_headers.clone(), remove: rw.remove_headers.clone(), body: None };
        if replaces {
            match rules.body(rw.body.as_ref(), rw.body_file.as_deref()) {
                Ok((body, implied)) => {
                    if let Some(t) = implied
                        && !out.set.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                    {
                        out.set.push(("content-type".into(), t.into()));
                    }
                    out.body = Some(body);
                }
                Err(e) => {
                    let a = Answer::error(&rule.id, &e);
                    out.status = Some(a.status);
                    out.set = a.headers;
                    out.body = Some(a.body);
                }
            }
        }
        Some(out)
    }

    /// Applies it to a response head: the status and fields. With a new body, the old body's
    /// encoding and length go (the caller frames the new one).
    pub fn head(&self, status: &mut u16, headers: &mut Vec<(String, String)>) {
        if let Some(s) = self.status {
            *status = s;
        }
        set_and_remove(headers, &self.set, &self.remove);
        if self.body.is_some() {
            headers.retain(|(n, _)| {
                !["content-length", "transfer-encoding", "content-encoding", "content-range"].iter().any(|h| n.eq_ignore_ascii_case(h))
            });
        }
    }
}

/// The bytes of the regular file at `path`, at most `max` of them. A device, a pipe or a directory
/// is refused without being read (`/dev/zero` has no end, a FIFO's open waits for a writer), and
/// a file that grows past `max` while it is read is refused too.
pub(crate) fn read_regular(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    // Opened without waiting for a writer (a FIFO swapped in after any earlier look would
    // block `open`), then judged by the open handle, which can't be swapped.
    let file = match open_nonblocking(path) {
        Ok(f) => f,
        // Windows refuses to open a directory at all ("Access is denied"): say what it is.
        Err(_) if path.is_dir() => return Err(at(&"not a regular file")),
        Err(e) => return Err(at(&e)),
    };
    let meta = file.metadata().map_err(|e| at(&e))?;
    if !meta.is_file() {
        return Err(at(&"not a regular file"));
    }
    if meta.len() > max as u64 {
        return Err(format!("{} is {} bytes; at most {max} are read", path.display(), meta.len()));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| at(&e))?;
    if bytes.len() > max {
        return Err(format!("{} is more than {max} bytes; at most {max} are read", path.display()));
    }
    Ok(bytes)
}

/// Opens `path` for reading without blocking on a FIFO's missing writer.
#[cfg(unix)]
fn open_nonblocking(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // O_NONBLOCK: 0x4 on macOS, 0o4000 on Linux (the std has no name for it).
    const NONBLOCK: i32 = if cfg!(target_os = "macos") { 0x4 } else { 0o4000 };
    std::fs::OpenOptions::new().read(true).custom_flags(NONBLOCK).open(path)
}

#[cfg(not(unix))]
fn open_nonblocking(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// What a connection's mocker made of bytes one side sent: what goes on to each side, and how
/// the relay must go on.
#[derive(Debug, Default)]
pub(crate) struct Out {
    /// Bytes for the origin.
    pub origin: Vec<u8>,
    /// Bytes for the device, written in the order made (under the mocker's lock).
    pub device: Vec<u8>,
    /// (request number or stream, rule id) for each exchange a rule decided.
    pub marks: Vec<(u32, String)>,
    /// Wait this long, then call [`Mocker::resume`]: a rule's delay that holds this direction.
    pub wait: Option<Duration>,
    /// Streams whose answers are due after their delays: the relay calls [`Mocker::release`]
    /// for each when it is.
    pub later: Vec<(Duration, u32)>,
    /// The connection can't go on (a header block that can't be decoded): why.
    pub fail: Option<&'static str>,
    /// Exchanges a breakpoint holds (#709): the relay holds each, then calls
    /// [`Mocker::resume_hold`].
    pub pauses: Vec<crate::breakpoint::Pause>,
}

/// Applies mock rules to one connection, between the device and the origin.
pub(crate) trait Mocker: Send {
    /// Bytes the device sent.
    fn client(&mut self, data: &[u8], rules: &Rules) -> Out;
    /// Goes on after [`Out::wait`].
    fn resume(&mut self, rules: &Rules) -> Out;
    /// Bytes the origin sent.
    fn server(&mut self, data: &[u8]) -> Out;
    /// The answer for `stream`, its delay over (nothing when the device gave up on it).
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    fn release(&mut self, _stream: u32) -> Vec<u8> {
        Vec::new()
    }
    /// The origin closed its side: what the device still needs before the answers to come
    /// (HTTP/2: a server preface the origin never sent, and the answers waiting for it; #1811).
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    fn origin_closed(&mut self) -> Vec<u8> {
        Vec::new()
    }
    /// Goes on after a hold of `stage` on exchange `key` ended (#709): `edit` is the rule that
    /// applies the caller's edit, none when it went on as it was.
    fn resume_hold(&mut self, _stage: crate::breakpoint::Stage, _key: u32, _edit: Option<Rule>, _rules: &Rules) -> Out {
        Out::default()
    }
}

/// The rules file a proxy follows: re-read at most every 250 ms when it changed. A file that
/// stops parsing keeps the last rules that did, and says why.
#[derive(Debug, Default)]
pub struct File {
    inner: Mutex<FileState>,
}

#[derive(Debug, Default)]
struct FileState {
    path: Option<PathBuf>,
    rules: Arc<Rules>,
    mtime: Option<SystemTime>,
    /// What was read while the file's last write was under [`crate::proxy::MTIME_TICK`] old: a second write may
    /// then have the same mtime (#5034), so the next look compares the bytes. `None` once it is older.
    fresh: Option<Vec<u8>>,
    checked: Option<Instant>,
    error: Option<String>,
}

impl File {
    /// Follows `path` (none: no rules), read now. Returns the rules read, or why they couldn't
    /// be (no rules then).
    pub fn set(&self, path: Option<PathBuf>) -> Result<Arc<Rules>, String> {
        let Ok(mut g) = self.inner.lock() else { return Err("the mock rules' lock is poisoned".into()) };
        *g = FileState { path, ..FileState::default() };
        g.reload();
        match &g.error {
            Some(e) => Err(e.clone()),
            None => Ok(g.rules.clone()),
        }
    }

    /// The rules now (re-read when the file changed), the file and the last read's error.
    pub fn now(&self) -> (Arc<Rules>, Option<PathBuf>, Option<String>) {
        let Ok(mut g) = self.inner.lock() else { return Default::default() };
        if g.path.is_some() && g.checked.is_none_or(|c| c.elapsed() >= Duration::from_millis(250)) {
            g.reload();
        }
        (g.rules.clone(), g.path.clone(), g.error.clone())
    }

    /// The rules now.
    pub fn rules(&self) -> Arc<Rules> {
        self.now().0
    }
}

impl FileState {
    fn reload(&mut self) {
        self.checked = Some(Instant::now());
        let Some(path) = &self.path else {
            self.rules = Arc::default();
            return;
        };
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let same = modified.is_some() && modified == self.mtime;
        let before = self.fresh.take();
        if same && before.is_none() {
            return;
        }
        self.mtime = modified;
        let now = SystemTime::now();
        let old = modified.is_some_and(|m| now.duration_since(m).is_ok_and(|age| age >= crate::proxy::MTIME_TICK));
        let base = path.parent().map(Path::to_path_buf);
        let bytes = read_regular(path, MAX_RULES_FILE);
        if !old {
            self.fresh = Some(bytes.clone().unwrap_or_default());
        }
        // The same file: the rules stay, and with them how often each has been hit.
        if same && before == Some(bytes.clone().unwrap_or_default()) {
            return;
        }
        let read = bytes.and_then(|b| String::from_utf8(b).map_err(|_| format!("{}: not UTF-8 text", path.display())));
        match read.and_then(|t| Rules::parse(&t, base)) {
            Ok(r) => {
                self.rules = Arc::new(r);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn req<'a>(method: &'a str, host: &'a str, target: &'a str, headers: &'a [(String, String)]) -> Request<'a> {
        Request { method, host, target, headers }
    }

    #[test]
    fn headers_take_pairs_or_an_object() {
        let pairs =
            Rules::parse(&json!([{"id": "a", "respond": {"headers": [["content-type", "text/html"], ["x-a", "1"]]}}]).to_string(), None)
                .expect("parses");
        let object =
            Rules::parse(&json!([{"id": "a", "respond": {"headers": {"content-type": "text/html", "x-a": "1"}}}]).to_string(), None)
                .expect("parses");
        assert_eq!(pairs, object);
        let dup =
            Rules::parse(&json!([{"id": "a", "respond": {"headers": [["set-cookie", "a=1"], ["set-cookie", "b=2"]]}}]).to_string(), None)
                .expect("parses");
        assert_eq!(dup.rules[0].respond.as_ref().expect("parses").headers.len(), 2);
        let both = Rules::parse(
            &json!([{"id": "b", "match": {"headers": {"x": "*"}}, "rewrite_request": {"set_headers": {"y": "1"}}, "rewrite_response": {"set_headers": {"z": "2"}}}]).to_string(), None,
        )
        .expect("parses");
        assert_eq!(both.rules[0].when.headers, [("x".to_owned(), "*".to_owned())]);
        for bad in [json!("x"), json!(5)] {
            let e = Rules::parse(&json!([{"id": "a", "respond": {"headers": bad}}]).to_string(), None).expect_err("refused");
            assert!(e.contains("headers: a list of [name, value] pairs or an object of name to value"), "{e}");
        }
        let text = serde_json::to_string(&pairs.rules[0]).expect("parses");
        assert!(text.contains(r#""headers":[["content-type","text/html"],["x-a","1"]]"#), "{text}");
    }

    #[test]
    fn globs_match_runs_of_anything() {
        assert!(glob("*.example.com", "api.example.com", true));
        assert!(!glob("*.example.com", "example.com", true));
        assert!(glob("/v1/*/items", "/v1/a/b/items", false));
        assert!(glob("*", "", false) && glob("a*b*c", "aXbYbZc", false) && !glob("a*b", "ac", false));
        assert!(glob("API.test", "api.TEST", true) && !glob("/A", "/a", false));
    }

    #[test]
    fn rules_match_by_method_host_path_query_and_headers_first_wins() {
        let rules = Rules::parse(
            &json!([
                {"id": "login-fails", "match": {"method": "POST", "host": "*.example.com", "path": "/login",
                    "headers": [["content-type", "application/json*"]]},
                 "respond": {"status": 401, "body": {"error": "nope"}}},
                {"id": "page-2", "match": {"path": "/items", "query": [["page", "2"], ["sort", "*"]]}, "delay_ms": 300,
                 "rewrite_request": {"path": "/items?page=3"}},
                {"id": "all", "respond": {"body": "fallback"}},
            ])
            .to_string(),
            None,
        )
        .expect("rules");
        let json = [("Content-Type".to_owned(), "application/json; charset=utf-8".to_owned())];
        let find = |m, h, t, hs: &[(String, String)]| rules.take(&req(m, h, t, hs)).map(|r| r.id);
        assert_eq!(find("post", "API.example.com", "/login", &json).as_deref(), Some("login-fails"));
        assert_eq!(find("POST", "api.example.com", "/login", &[]).as_deref(), Some("all"), "the header must be there");
        assert_eq!(find("GET", "x", "/items?sort=new&page=2", &[]).as_deref(), Some("page-2"));
        assert_eq!(find("GET", "x", "/items?page=2", &[]).as_deref(), Some("all"), "sort is missing");
        let a = rules.answer(&rules.rules[0]);
        assert_eq!((a.status, a.body.as_slice()), (401, &br#"{"error":"nope"}"#[..]));
        assert_eq!(a.headers, [("content-type".to_owned(), "application/json".to_owned())]);
        let h1 = String::from_utf8(a.h1(false)).expect("utf8");
        assert!(h1.starts_with("HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 16\r\n\r\n{"), "{h1}");
        assert!(String::from_utf8(a.h1(true)).expect("utf8").ends_with("content-length: 16\r\n\r\n"), "HEAD: no body");
    }

    #[test]
    fn bad_rules_say_what_is_wrong() {
        let bad = |v: serde_json::Value| Rules::parse(&v.to_string(), None).expect_err("refused");
        assert!(bad(json!([{"id": "x"}])).contains("say what it does"));
        assert!(bad(json!([{"id": "", "delay_ms": 1}])).contains("`id`"));
        assert!(bad(json!([{"id": "a", "delay_ms": 1}, {"id": "a", "delay_ms": 2}])).contains("unique"));
        assert!(bad(json!([{"id": "a", "respond": {"status": 101}}])).contains("final status"));
        assert!(bad(json!([{"id": "a", "respond": {}, "rewrite_request": {"path": "/b"}}])).contains("can't rewrite"));
        assert!(bad(json!([{"id": "a", "respond": {"headers": [["x y", "1"]]}}])).contains("header field name"));
        assert!(bad(json!([{"id": "a", "respond": {"headers": [["x", "1\r\nevil: 1"]]}}])).contains("line break"));
        assert!(bad(json!([{"id": "a", "rewrite_request": {"path": "nope"}}])).contains("start with"));
        assert!(bad(json!([{"id": "a", "rewrite_response": {"remove_headers": ["Content-Length"]}}])).contains("framing"));
        assert!(bad(json!([{"id": "a", "delay_ms": 1, "mtach": {}}])).contains("unknown field"));
        assert!(bad(json!([{"id": "a", "delay_ms": MAX_DELAY_MS + 1}])).contains("delay_ms"));
    }

    #[test]
    fn a_rule_ends_after_its_limit_or_its_time_and_the_next_one_decides() {
        let list = json!([{"id": "twice", "match": {"path": "/a"}, "respond": {"status": 503}, "limit": 2},
            {"id": "brief", "match": {"path": "/b"}, "fail": "timeout", "duration_s": 5}, {"id": "rest", "respond": {}}]);
        let rules = Rules::parse(&list.to_string(), None).expect("rules");
        let took = |t: &str| rules.take(&req("GET", "x", t, &[])).map(|r| r.id).expect("a rule");
        assert_eq!([took("/a"), took("/a"), took("/a"), took("/b")], ["twice", "twice", "rest", "brief"]);
        assert_eq!(rules.hits(), [("twice", 2, true), ("brief", 1, false), ("rest", 1, false)]);
        assert!(rules.count(1, Duration::from_millis(4_999)) && !rules.count(1, Duration::from_secs(5)), "its time is up");
        assert_eq!(rules, Rules::parse(&list.to_string(), None).expect("rules"), "hits are no part of the rules");
    }

    #[test]
    fn a_rule_can_fail_a_request_or_a_handshake() {
        let list = json!([{"id": "t", "match": {"path": "/slow"}, "fail": "timeout"}, {"id": "h", "match": {"host": "*.test"}, "fail": "tls", "limit": 1}]);
        let rules = Rules::parse(&list.to_string(), None).expect("rules");
        let slow = rules.take(&req("GET", "a.test", "/slow", &[])).expect("the timeout");
        assert_eq!((slow.delay(), rules.answer(&slow).status), (Duration::from_millis(MAX_DELAY_MS), 504));
        assert!(rules.take(&req("GET", "a.test", "/", &[])).is_none(), "a handshake's rule decides no request");
        assert!(rules.take_tls("a.example", false).is_none());
        assert_eq!(rules.take_tls("a.test", true).map(|r| r.id.as_str()), Some("h"));
        assert!(rules.take_tls("b.test", true).is_none(), "its limit is reached");
        assert!(rules.take_tls("a.test", true).is_some(), "the same call's retry fails too");
        assert!(rules.take_tls("a.test", true).is_none(), "once");
        assert_eq!(rules.hits()[1], ("h", 1, true));
        let bad = |v: serde_json::Value| Rules::parse(&json!([v]).to_string(), None).expect_err("refused");
        assert!(bad(json!({"id": "a", "fail": "tls", "match": {"path": "/x"}})).contains("`host` only"));
        assert!(bad(json!({"id": "a", "fail": "timeout", "delay_ms": 5})).contains("all a rule does"));
        assert!(bad(json!({"id": "a", "fail": "dns"})).contains("unknown variant"));
        assert!(bad(json!({"id": "a", "respond": {}, "limit": 0})).contains("limit"));
        assert!(bad(json!({"id": "a", "respond": {}, "duration_s": 0})).contains("duration_s"));
    }

    #[test]
    fn rewrites_change_the_head_and_a_new_body_drops_the_old_framing() {
        let rules = Rules::parse(
            &json!([{"id": "rw", "rewrite_response": {"status": 503, "set_headers": [["retry-after", "5"]],
                "remove_headers": ["etag"], "body": {"down": true}}}])
            .to_string(),
            None,
        )
        .expect("rules");
        let rw = Rewrite::of(&rules, &rules.rules[0]).expect("rewrite");
        let mut status = 200;
        let mut headers: Vec<(String, String)> =
            [("ETag", "1"), ("Content-Encoding", "gzip"), ("Content-Length", "99"), ("Retry-After", "1")]
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect();
        rw.head(&mut status, &mut headers);
        assert_eq!(status, 503);
        assert_eq!(headers, [("retry-after".to_owned(), "5".to_owned()), ("content-type".to_owned(), "application/json".to_owned())]);
        assert_eq!(rw.body.as_deref(), Some(&br#"{"down":true}"#[..]));
        let mut target = "/a?b=1".to_owned();
        let mut h = vec![("Accept".to_owned(), "x".to_owned()), ("Cookie".to_owned(), "c".to_owned())];
        let rq = RequestRewrite {
            path: Some("/z".into()),
            set_headers: vec![("accept".into(), "y".into())],
            remove_headers: vec!["cookie".into()],
        };
        rewrite_request(&rq, &mut target, &mut h);
        assert_eq!((target.as_str(), h), ("/z", vec![("accept".to_owned(), "y".to_owned())]));
    }

    #[test]
    fn the_file_is_reread_when_it_changes_and_keeps_good_rules_through_a_bad_edit() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-mock-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("mocks.json");
        std::fs::write(dir.join("body.txt"), "from a file").expect("body");
        std::fs::write(&path, json!([{"id": "f", "respond": {"body_file": "body.txt"}}]).to_string()).expect("write");
        let f = File::default();
        let rules = f.set(Some(path.clone())).expect("read");
        assert_eq!(rules.answer(&rules.rules[0]).body, b"from a file", "relative to the rules file");
        // A bad edit (a later mtime) keeps the rules and reports the error.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, "[{").expect("write");
        let t = std::time::SystemTime::now() + Duration::from_secs(2);
        std::fs::File::options().write(true).open(&path).and_then(|h| h.set_modified(t)).expect("mtime");
        std::thread::sleep(Duration::from_millis(300));
        let (rules, at, err) = f.now();
        assert_eq!((rules.rules.len(), at.as_deref()), (1, Some(path.as_path())));
        assert!(err.is_some_and(|e| e.contains("mock rules")));
        // A missing body file answers 500 and says so.
        std::fs::remove_file(dir.join("body.txt")).expect("rm");
        let a = rules.answer(&rules.rules[0]);
        assert_eq!(a.status, 500);
        assert!(String::from_utf8_lossy(&a.body).contains("body.txt"));
        assert!(f.set(None).expect("none").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Two rule files written in one mtime tick: the first stayed in force (#5034). One that didn't
    /// change keeps its rules, so a `limit` isn't counted from the start again.
    #[test]
    fn a_second_write_in_one_mtime_tick_is_read_and_an_unchanged_file_keeps_its_counts() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-mock-tick-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("mocks.json");
        let tick = SystemTime::now();
        let write = |id: &str, at: SystemTime| {
            std::fs::write(&path, json!([{"id": id, "respond": {"status": 200}}]).to_string()).expect("write");
            std::fs::File::options().write(true).open(&path).and_then(|h| h.set_modified(at)).expect("mtime");
        };
        let look = |f: &File| {
            std::thread::sleep(Duration::from_millis(270));
            f.rules()
        };
        write("a", tick);
        let f = File::default();
        let first = f.set(Some(path.clone())).expect("read");
        assert!(Arc::ptr_eq(&first, &look(&f)), "unchanged: the same rules and their hits");
        write("b", tick);
        let second = look(&f);
        assert_eq!(second.rules[0].id, "b");
        assert!(Arc::ptr_eq(&second, &look(&f)));
        // The same rules written again, later, start again, as before.
        write("b", tick + Duration::from_secs(1));
        assert!(!Arc::ptr_eq(&second, &look(&f)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_are_bounded_and_refuse_what_is_not_a_regular_file() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-mock-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let small = dir.join("small.txt");
        std::fs::write(&small, "12345").expect("write");
        assert_eq!(read_regular(&small, 5).expect("fits"), b"12345");
        assert!(read_regular(&small, 4).expect_err("over").contains("at most 4"));
        assert!(read_regular(&dir, 100).expect_err("directory").contains("not a regular file"));
        // `/dev/zero` has no end: it is refused, not read until memory runs out.
        #[cfg(unix)]
        {
            let zero = Path::new("/dev/zero");
            assert!(read_regular(zero, MAX_BODY).expect_err("device").contains("not a regular file"));
            let rules = Rules::new(Vec::new(), None).expect("rules");
            let err = rules.body(None, Some(zero)).expect_err("a body_file");
            assert!(err.contains("not a regular file"), "{err}");
            let f = File::default();
            assert!(f.set(Some(zero.to_path_buf())).expect_err("a rules file").contains("not a regular file"));
            // A FIFO with no writer is refused at once; opening it for reading blocking would wait.
            let fifo = dir.join("pipe");
            if std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
                let (tx, rx) = std::sync::mpsc::channel();
                let path = fifo.clone();
                std::thread::spawn(move || tx.send(read_regular(&path, 100)).ok());
                let got = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the read of a FIFO didn't block");
                assert!(got.expect_err("a FIFO").contains("not a regular file"));
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
