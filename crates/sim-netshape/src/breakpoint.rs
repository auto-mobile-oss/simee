//! Breakpoints in the inspecting proxy (#709): a request or a response that matches a rule is held
//! until a caller edits and releases it (`network_release`), or until the rule's timeout runs out
//! and it goes on unchanged, so an app's own timeout is never the only bound on a forgotten
//! breakpoint. Every hold has a deadline, 30 s unless the rule says otherwise and 120 s at most.
//!
//! A breakpoint matches as a mock rule does ([`Match`]: method, host, path, query, headers of the
//! request) and names the stage it holds, the `request` before the origin hears of it or the
//! `response` before the app does. An edit is what the mock rules can do, made by hand: a request
//! is answered instead (`respond`) or changed on its way (`rewrite_request`), a response is
//! changed (`rewrite_response`), so the relays that apply mock rules apply it ([`Edit::rule`]).
//!
//! This module is the pure part and the registry of what is held now. The relays that hold are
//! `mock_h1.rs` and `mock_h2.rs`; `proxy.rs`'s `Mocking` waits on a [`Hold`] (HTTP/1.1: the
//! connection's direction waits, as a delay does) or hands it to the connection's timer thread
//! (HTTP/2: the other streams go on).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::mock::{Match, Request, RequestRewrite, Respond, ResponseRewrite, Rule};

/// How long a hold lasts when the rule doesn't say.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// The longest a hold may last.
pub const MAX_TIMEOUT_MS: u64 = crate::mock::MAX_DELAY_MS;
/// The most breakpoints a proxy follows.
pub const MAX_BREAKPOINTS: usize = 64;
/// The most exchanges held at once: past it they go on unheld (and say so).
pub const MAX_HELD: usize = 64;

/// Which message a breakpoint holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// The request, before the origin hears of it.
    #[default]
    Request,
    /// The origin's response, before the app gets it.
    Response,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Stage::Request => "request",
            Stage::Response => "response",
        }
    }
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_MS
}

/// One breakpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Breakpoint {
    /// The breakpoint's name, unique in its list: a held exchange carries it.
    pub id: String,
    /// What a request must be for the breakpoint to hold it (or its response); empty takes every
    /// request.
    #[serde(default, rename = "match", skip_serializing_if = "Match::is_empty")]
    pub when: Match,
    /// Whether it holds the request or the response.
    #[serde(default)]
    pub on: Stage,
    /// How long a hold lasts before the exchange goes on unchanged.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}

impl Breakpoint {
    /// Why the breakpoint can't be used, if it can't.
    pub fn check(&self) -> Result<(), String> {
        let id = &self.id;
        if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
            return Err("each breakpoint needs an `id`: 1 to 128 characters, no control characters".into());
        }
        for (n, v) in &self.when.headers {
            let token = !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !token || v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
                return Err(format!("breakpoint `{id}`: match.headers names `{n}`, which isn't a header field with a plain value"));
            }
        }
        if self.timeout_ms == 0 || self.timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!("breakpoint `{id}`: timeout_ms is 1 to {MAX_TIMEOUT_MS}: a hold always ends"));
        }
        Ok(())
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

/// A checked list of breakpoints.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Breakpoints {
    pub rules: Vec<Breakpoint>,
}

impl Breakpoints {
    /// `rules`, checked: each one usable, the ids unique, no more than [`MAX_BREAKPOINTS`].
    pub fn new(rules: Vec<Breakpoint>) -> Result<Breakpoints, String> {
        if rules.len() > MAX_BREAKPOINTS {
            return Err(format!("{} breakpoints; at most {MAX_BREAKPOINTS}", rules.len()));
        }
        for (i, r) in rules.iter().enumerate() {
            r.check()?;
            if rules[..i].iter().any(|o| o.id == r.id) {
                return Err(format!("two breakpoints are called `{}`: ids are unique", r.id));
            }
        }
        Ok(Breakpoints { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The first breakpoint on `stage` that matches `r`.
    pub fn find(&self, stage: Stage, r: &Request<'_>) -> Option<&Breakpoint> {
        self.rules.iter().find(|b| b.on == stage && b.when.matches(r))
    }
}

/// Where a connection's relay reads its breakpoints: the proxy's registry, read afresh at each
/// request or response (so clearing or replacing the rules reaches connections already open), or,
/// in tests, a fixed list.
#[derive(Clone)]
pub(crate) enum Source {
    Fixed(Arc<Breakpoints>),
    Live(Arc<Registry>),
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Source")
    }
}

impl Default for Source {
    fn default() -> Self {
        Source::Fixed(Arc::default())
    }
}

impl From<Arc<Breakpoints>> for Source {
    fn from(b: Arc<Breakpoints>) -> Self {
        Source::Fixed(b)
    }
}

impl Source {
    /// The first breakpoint now on `stage` that matches `r`.
    pub fn find(&self, stage: Stage, r: &Request<'_>) -> Option<Breakpoint> {
        match self {
            Source::Fixed(b) => b.find(stage, r).cloned(),
            Source::Live(reg) => reg.rules().find(stage, r).cloned(),
        }
    }
}

/// What a release changes: a request is answered (`respond`) or changed (`rewrite_request`), a
/// response is changed (`rewrite_response`). Bodies are given inline, never read from a file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respond: Option<Respond>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_request: Option<RequestRewrite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_response: Option<ResponseRewrite>,
}

impl Edit {
    /// The mock rule that applies the edit to an exchange held at `stage` by breakpoint `id`; an
    /// edit that changes nothing is none.
    pub fn rule(&self, stage: Stage, id: &str) -> Result<Option<Rule>, String> {
        if self.respond.is_none() && self.rewrite_request.is_none() && self.rewrite_response.is_none() {
            return Ok(None);
        }
        let allowed = match stage {
            Stage::Request => self.rewrite_response.is_none(),
            Stage::Response => self.respond.is_none() && self.rewrite_request.is_none(),
        };
        if !allowed {
            return Err(match stage {
                Stage::Request => {
                    "a request can be answered (`respond`) or changed (`rewrite_request`); its response isn't there yet".into()
                }
                Stage::Response => "a response can be changed (`rewrite_response`); the request has already gone".into(),
            });
        }
        if self.respond.as_ref().is_some_and(|r| r.body_file.is_some())
            || self.rewrite_response.as_ref().is_some_and(|r| r.body_file.is_some())
        {
            return Err("an edit gives its body inline (`body`), not from a file".into());
        }
        let rule = Rule {
            id: format!("bp:{id}"),
            respond: self.respond.clone(),
            rewrite_request: self.rewrite_request.clone(),
            rewrite_response: self.rewrite_response.clone(),
            ..Rule::default()
        };
        rule.check()?;
        Ok(Some(rule))
    }
}

/// What a relay asks to hold: the exchange and why.
#[derive(Clone, Debug)]
pub struct Pause {
    /// The request's number on its connection (HTTP/1.1) or its stream (HTTP/2).
    pub key: u32,
    pub stage: Stage,
    /// The breakpoint that holds it.
    pub breakpoint: String,
    pub timeout: Duration,
    pub host: String,
    pub method: String,
    /// The request's path and query.
    pub target: String,
    /// The request's header fields.
    pub headers: Vec<(String, String)>,
    /// The response's status and header fields, at the response stage.
    pub status: Option<u16>,
    pub response_headers: Vec<(String, String)>,
    /// The relay waits for the hold itself (HTTP/1.1); otherwise the connection's timer thread
    /// resolves it and the relay goes on.
    pub blocking: bool,
}

/// The response breakpoint a request met, kept with the request until its response comes.
#[derive(Clone, Debug)]
pub(crate) struct RespBp {
    pub id: String,
    pub timeout: Duration,
    pub host: String,
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
}

impl RespBp {
    pub fn new(b: &Breakpoint, host: &str, method: &str, target: &str, headers: &[(String, String)]) -> Self {
        RespBp {
            id: b.id.clone(),
            timeout: b.timeout(),
            host: host.to_owned(),
            method: method.to_owned(),
            target: target.to_owned(),
            headers: headers.to_vec(),
        }
    }

    /// The pause for the response `status` with `response_headers` to this request `key`.
    pub fn pause(&self, key: u32, status: u16, response_headers: Vec<(String, String)>, blocking: bool) -> Pause {
        Pause {
            key,
            stage: Stage::Response,
            breakpoint: self.id.clone(),
            timeout: self.timeout,
            host: self.host.clone(),
            method: self.method.clone(),
            target: self.target.clone(),
            headers: self.headers.clone(),
            status: Some(status),
            response_headers,
            blocking,
        }
    }
}

/// How a hold ended.
#[derive(Debug)]
pub struct Outcome {
    /// The edit as the mock rule that applies it, when there is one.
    pub edit: Option<Rule>,
    /// What the flow says: how long it was held and how it let go.
    pub note: String,
    /// The exchange wasn't held at all.
    pub unheld: bool,
}

impl Outcome {
    /// For an exchange the proxy had no room to hold.
    pub fn unheld(by: &str) -> Outcome {
        Outcome { edit: None, note: format!("not held by `{by}`: {MAX_HELD} exchanges were already held"), unheld: true }
    }
}

#[derive(Debug)]
enum Verdict {
    /// A caller released it, with this edit (as given).
    Released(Option<Box<Edit>>),
    /// Its breakpoints were replaced or cleared.
    Cleared,
}

#[derive(Default)]
struct State {
    verdict: Option<Verdict>,
    /// Someone took the outcome.
    taken: bool,
}

/// One exchange held now.
pub struct Hold {
    /// What `network_release` names: `p1`, `p2`, …
    pub id: String,
    pub breakpoint: String,
    pub stage: Stage,
    pub key: u32,
    pub host: String,
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub status: Option<u16>,
    pub response_headers: Vec<(String, String)>,
    /// Wall-clock milliseconds when the hold began.
    pub started_ms: u64,
    since: Instant,
    pub timeout: Duration,
    state: Mutex<State>,
    cv: Condvar,
    waker: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hold").field("id", &self.id).field("breakpoint", &self.breakpoint).field("stage", &self.stage).finish()
    }
}

impl Hold {
    /// When the hold times out.
    pub fn deadline(&self) -> Instant {
        self.since + self.timeout
    }

    /// Milliseconds held so far.
    pub fn held_ms(&self) -> u64 {
        self.since.elapsed().as_millis() as u64
    }

    /// Calls `f` when the hold is released (at once if it already was): how the timer thread of a
    /// connection that doesn't wait learns of it.
    pub fn on_release(&self, f: Box<dyn Fn() + Send + Sync>) {
        let released = self.state.lock().map_or(true, |s| s.verdict.is_some());
        if released {
            f();
        }
        if let Ok(mut w) = self.waker.lock() {
            *w = Some(f);
        }
    }

    fn finish(&self, v: Verdict) -> bool {
        let Ok(mut s) = self.state.lock() else { return false };
        if s.verdict.is_some() || s.taken {
            return false;
        }
        s.verdict = Some(v);
        drop(s);
        self.cv.notify_all();
        if let Ok(w) = self.waker.lock()
            && let Some(f) = w.as_ref()
        {
            f();
        }
        true
    }

    fn outcome(&self, s: &mut State, timed_out: bool) -> Option<Outcome> {
        if s.taken {
            return None;
        }
        let ms = self.held_ms();
        let by = &self.breakpoint;
        let (edit, note) = match s.verdict.take() {
            Some(Verdict::Released(Some(edit))) => match (*edit).rule(self.stage, by) {
                Ok(Some(rule)) => (Some(rule), format!("held {ms} ms by `{by}`, then edited")),
                _ => (None, format!("held {ms} ms by `{by}`, then released as it was")),
            },
            Some(Verdict::Released(None)) => (None, format!("held {ms} ms by `{by}`, then released as it was")),
            Some(Verdict::Cleared) => (None, format!("held {ms} ms by `{by}`, released as it was when the breakpoints changed")),
            None if timed_out => {
                (None, format!("held by `{by}` until its {} ms timeout ran out, then released as it was", self.timeout.as_millis()))
            }
            None => return None,
        };
        s.taken = true;
        Some(Outcome { edit, note, unheld: false })
    }

    /// How the hold ended, if it has: released, or past its deadline. Gives it once.
    pub fn poll(&self) -> Option<Outcome> {
        let mut s = self.state.lock().ok()?;
        let timed_out = Instant::now() >= self.deadline();
        self.outcome(&mut s, timed_out)
    }

    /// Waits until the hold ends.
    pub fn wait(&self) -> Outcome {
        let Ok(mut s) = self.state.lock() else { return Outcome { edit: None, note: "released as it was".into(), unheld: false } };
        loop {
            let now = Instant::now();
            if let Some(o) = self.outcome(&mut s, now >= self.deadline()) {
                return o;
            }
            s = match self.cv.wait_timeout(s, self.deadline().saturating_duration_since(now)) {
                Ok((g, _)) => g,
                Err(p) => p.into_inner().0,
            };
        }
    }
}

/// A proxy's breakpoints and what they hold now.
#[derive(Default)]
pub struct Registry {
    rules: Mutex<Arc<Breakpoints>>,
    held: Mutex<Vec<Arc<Hold>>>,
    seq: AtomicU64,
}

impl Registry {
    /// Follows `rules` from now on; what is held under the old ones goes on as it was.
    pub fn set(&self, rules: Breakpoints) -> Arc<Breakpoints> {
        let rules = Arc::new(rules);
        if let Ok(mut r) = self.rules.lock() {
            *r = rules.clone();
        }
        for h in self.paused() {
            h.finish(Verdict::Cleared);
        }
        rules
    }

    pub fn rules(&self) -> Arc<Breakpoints> {
        self.rules.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// Holds the exchange `p` describes, or none when [`MAX_HELD`] are held already.
    pub fn open(&self, p: &Pause) -> Option<Arc<Hold>> {
        let mut held = self.held.lock().ok()?;
        if held.len() >= MAX_HELD {
            return None;
        }
        let n = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let hold = Arc::new(Hold {
            id: format!("p{n}"),
            breakpoint: p.breakpoint.clone(),
            stage: p.stage,
            key: p.key,
            host: p.host.clone(),
            method: p.method.clone(),
            target: p.target.clone(),
            headers: p.headers.clone(),
            status: p.status,
            response_headers: p.response_headers.clone(),
            started_ms: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
            since: Instant::now(),
            timeout: p.timeout,
            state: Mutex::default(),
            cv: Condvar::new(),
            waker: Mutex::new(None),
        });
        held.push(hold.clone());
        Some(hold)
    }

    /// Forgets a hold that ended.
    pub fn close(&self, h: &Hold) {
        if let Ok(mut held) = self.held.lock() {
            held.retain(|x| x.id != h.id);
        }
    }

    /// What is held now, oldest first.
    pub fn paused(&self) -> Vec<Arc<Hold>> {
        self.held.lock().map(|h| h.clone()).unwrap_or_default()
    }

    /// Releases hold `id` with `edit` (none: as it was). The edit is checked against the hold's
    /// stage first; a hold that already ended (released, or timed out) says so.
    pub fn release(&self, id: &str, edit: Option<Edit>) -> Result<Arc<Hold>, String> {
        let hold = self
            .paused()
            .into_iter()
            .find(|h| h.id == id)
            .ok_or_else(|| format!("nothing is held as `{id}`: it was released, or timed out (network_paused lists what is held)"))?;
        if let Some(e) = &edit {
            e.rule(hold.stage, &hold.breakpoint)?;
        }
        if hold.finish(Verdict::Released(edit.map(Box::new))) { Ok(hold) } else { Err(format!("`{id}` was just released, or timed out")) }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bp(v: serde_json::Value) -> Breakpoints {
        Breakpoints::new(serde_json::from_value(v).expect("json")).expect("breakpoints")
    }

    fn pause(stage: Stage, timeout_ms: u64) -> Pause {
        Pause {
            key: 1,
            stage,
            breakpoint: "b".into(),
            timeout: Duration::from_millis(timeout_ms),
            host: "api.test".into(),
            method: "GET".into(),
            target: "/x".into(),
            headers: Vec::new(),
            status: None,
            response_headers: Vec::new(),
            blocking: true,
        }
    }

    #[test]
    fn breakpoints_are_checked_and_matched_by_stage() {
        let b = bp(json!([
            {"id": "req", "match": {"path": "/a/*"}},
            {"id": "resp", "on": "response", "match": {"method": "POST"}, "timeout_ms": 5000},
        ]));
        assert_eq!((b.rules[0].on, b.rules[0].timeout_ms), (Stage::Request, DEFAULT_TIMEOUT_MS));
        let get = Request { method: "GET", host: "h", target: "/a/b", headers: &[] };
        let post = Request { method: "POST", host: "h", target: "/z", headers: &[] };
        assert_eq!(b.find(Stage::Request, &get).map(|b| b.id.as_str()), Some("req"));
        assert!(b.find(Stage::Response, &get).is_none());
        assert_eq!(b.find(Stage::Response, &post).map(|b| b.id.as_str()), Some("resp"));
        let err = |v: serde_json::Value| Breakpoints::new(serde_json::from_value(v).expect("json")).expect_err("refused");
        assert!(err(json!([{"id": ""}])).contains("`id`"));
        assert!(err(json!([{"id": "a"}, {"id": "a"}])).contains("unique"));
        assert!(err(json!([{"id": "a", "timeout_ms": 0}])).contains("a hold always ends"));
        assert!(err(json!([{"id": "a", "timeout_ms": 120_001}])).contains("timeout_ms"));
        assert!(err(json!([{"id": "a", "match": {"headers": [["bad name", "x"]]}}])).contains("header"));
        assert!(serde_json::from_value::<Vec<Breakpoint>>(json!([{"id": "a", "when": {}}])).is_err(), "unknown fields are refused");
    }

    #[test]
    fn an_edit_is_checked_against_the_stage_it_is_for() {
        let respond: Edit = serde_json::from_value(json!({"respond": {"status": 503}})).expect("edit");
        let rewrite: Edit = serde_json::from_value(json!({"rewrite_response": {"status": 500, "body": "x"}})).expect("edit");
        let rule = respond.rule(Stage::Request, "b").expect("ok").expect("a rule");
        assert_eq!(rule.id, "bp:b");
        assert!(respond.rule(Stage::Response, "b").expect_err("no").contains("rewrite_response"));
        assert!(rewrite.rule(Stage::Request, "b").expect_err("no").contains("respond"));
        assert!(rewrite.rule(Stage::Response, "b").expect("ok").is_some());
        assert_eq!(Edit::default().rule(Stage::Request, "b"), Ok(None), "an empty edit changes nothing");
        let file: Edit = serde_json::from_value(json!({"respond": {"body_file": "/etc/hosts"}})).expect("edit");
        assert!(file.rule(Stage::Request, "b").expect_err("no").contains("inline"));
        let bad: Edit = serde_json::from_value(json!({"respond": {"status": 99}})).expect("edit");
        assert!(bad.rule(Stage::Request, "b").is_err(), "the mock rule's own checks apply");
    }

    #[test]
    fn a_hold_ends_when_released_or_when_its_timeout_runs_out() {
        let r = Registry::default();
        let h = r.open(&pause(Stage::Request, 60_000)).expect("room");
        assert_eq!(r.paused().len(), 1);
        assert!(h.poll().is_none(), "still held");
        let edit: Edit = serde_json::from_value(json!({"rewrite_request": {"path": "/y"}})).expect("edit");
        let waiter = std::thread::scope(|scope| {
            let w = scope.spawn(|| h.wait());
            std::thread::sleep(Duration::from_millis(20));
            r.release(&h.id, Some(edit)).expect("released");
            w.join().expect("waiter")
        });
        assert!(waiter.edit.is_some_and(|e| e.rewrite_request.is_some()));
        assert!(waiter.note.contains("then edited"), "{}", waiter.note);
        assert!(r.release(&h.id, None).is_err(), "only once");
        r.close(&h);
        assert!(r.paused().is_empty());
        assert!(r.release(&h.id, None).expect_err("gone").contains("timed out"));

        // A timeout releases it as it was, and says so.
        let t = r.open(&pause(Stage::Response, 30)).expect("room");
        let o = t.wait();
        assert!(o.edit.is_none() && o.note.contains("timeout ran out"), "{}", o.note);
        assert!(t.poll().is_none(), "the outcome is given once");
        assert!(r.release(&t.id, None).is_err(), "a hold that timed out can't be released");
    }

    #[test]
    fn a_wrong_stage_edit_is_refused_and_leaves_the_hold_held() {
        let r = Registry::default();
        let h = r.open(&pause(Stage::Response, 60_000)).expect("room");
        let edit: Edit = serde_json::from_value(json!({"respond": {"status": 200}})).expect("edit");
        assert!(r.release(&h.id, Some(edit)).is_err());
        assert!(h.poll().is_none());
        assert_eq!(r.paused().len(), 1);
    }

    #[test]
    fn replacing_the_breakpoints_releases_what_is_held_and_the_number_held_is_bounded() {
        let r = Registry::default();
        let h = r.open(&pause(Stage::Request, 60_000)).expect("room");
        let woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = woke.clone();
        h.on_release(Box::new(move || w.store(true, Ordering::SeqCst)));
        assert!(!woke.load(Ordering::SeqCst));
        r.set(Breakpoints::default());
        assert!(woke.load(Ordering::SeqCst), "its connection's timer is told");
        assert!(h.poll().expect("ended").note.contains("breakpoints changed"));
        r.close(&h);
        let held: Vec<_> = (0..MAX_HELD).map(|_| r.open(&pause(Stage::Request, 60_000)).expect("room")).collect();
        assert!(r.open(&pause(Stage::Request, 60_000)).is_none(), "{MAX_HELD} at a time");
        assert!(Outcome::unheld("b").note.contains("already held"));
        drop(held);
    }
}
