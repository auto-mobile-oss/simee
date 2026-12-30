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
//!
//! A hold whose app went away (#1824) leaves the registry at once: an HTTP/2 stream the app reset
//! (RST_STREAM), or a connection it closed. Its flow says so, the exchange goes nowhere (a held
//! request never reaches the origin), and `network_release` on its id says the app is gone. A
//! GOAWAY from the app is not going away: its last-stream-id covers the streams the origin would
//! open (RFC 9113 §6.8), and the app's own open streams still wait for their answers. A release
//! that came first wins: the exchange goes on, and the app's reset follows it. A relay learns this through its connection's `Conn`, which tags each
//! breakpoint it finds with the connection (`Source::Conn`) so the hold opened from it is the
//! connection's.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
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
/// The most holds whose app went away that `release` still recognizes.
const MAX_GONE: usize = 256;

/// Joins a breakpoint's id to the connection that found it (ids carry no control characters).
const CONN_TAG: char = '\u{1}';

/// A breakpoint id as a relay passes it on, and the connection it is tagged with, if any.
fn untag(id: &str) -> (&str, Option<u64>) {
    match id.split_once(CONN_TAG) {
        Some((b, c)) => (b, c.parse().ok()),
        None => (id, None),
    }
}

/// Why an app went away from a hold.
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
pub(crate) const RESET: &str = "it reset the stream";
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
pub(crate) const CLOSED: &str = "it closed the connection";
/// Not the app's doing: the proxy ended the connection under the hold (a relay failed, or it
/// refused a request), so no one is left to release it to.
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
pub(crate) const ENDED: &str = "the proxy ended its connection";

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
/// request or response (so clearing or replacing the rules reaches connections already open), for
/// one connection that says when its app goes away (#1824); or, in tests, a fixed list.
#[derive(Clone)]
pub(crate) enum Source {
    Fixed(Arc<Breakpoints>),
    Conn(Arc<Conn>),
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
            Source::Conn(c) => c.reg.rules().find(stage, r).map(|b| Breakpoint { id: format!("{}{CONN_TAG}{}", b.id, c.id), ..b.clone() }),
        }
    }

    /// The app reset exchange `key` (an HTTP/2 stream), held at `stage`. Returns whether what is
    /// held goes nowhere: not when a release (or the hold's timeout) came first, since then the
    /// exchange goes on and the reset follows it.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub fn reset(&self, stage: Stage, key: u32) -> bool {
        match self {
            Source::Conn(c) => c.reset(stage, key),
            _ => true,
        }
    }

    /// Whether the app went away from exchange `key` held at `stage`, so it goes nowhere.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub fn is_gone(&self, stage: Stage, key: u32) -> bool {
        match self {
            Source::Conn(c) => c.gone_why(stage, key).is_some(),
            _ => false,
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
        let by = untag(by).0;
        Outcome { edit: None, note: format!("not held by `{by}`: {MAX_HELD} exchanges were already held"), unheld: true }
    }
}

#[derive(Debug)]
enum Verdict {
    /// A caller released it, with this edit (as given).
    Released(Option<Box<Edit>>),
    /// Its breakpoints were replaced or cleared.
    Cleared,
    /// Its app went away (#1824): why.
    Gone(&'static str),
}

#[derive(Default)]
struct State {
    verdict: Option<Verdict>,
    /// Someone took the outcome.
    taken: bool,
    /// Its app went away.
    gone: bool,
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
    /// The relay waits for the hold itself (HTTP/1.1), reading nothing more from the app meanwhile.
    pub blocking: bool,
    /// The connection whose breakpoint opened it (0: none said).
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    conn: u64,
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
        s.gone = matches!(v, Verdict::Gone(_));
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
            Some(Verdict::Gone(why)) => {
                // A request whose app is gone never reaches the origin: a relay that sends on what
                // it releases (HTTP/1.1) answers it itself instead, to nobody. Its flow names this
                // answer `bp:<id>:app-gone`, so it doesn't read as an edit.
                let edit = (self.blocking && self.stage == Stage::Request).then(|| Rule {
                    id: format!("bp:{by}:app-gone"),
                    respond: Some(Respond { status: 499, headers: Vec::new(), body: None, body_file: None }),
                    ..Rule::default()
                });
                let to = match self.stage {
                    Stage::Request => "the request never reached the origin",
                    Stage::Response => "the response never reached it",
                };
                (edit, format!("held {ms} ms by `{by}` until the app went away ({why}): {to}"))
            }
            None if timed_out => {
                (None, format!("held by `{by}` until its {} ms timeout ran out, then released as it was", self.timeout.as_millis()))
            }
            None => return None,
        };
        s.taken = true;
        Some(Outcome { edit, note, unheld: false })
    }

    /// Runs `f` if nothing has decided the hold yet, with nothing deciding it meanwhile.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    fn while_undecided(&self, f: impl FnOnce()) {
        if let Ok(s) = self.state.lock()
            && s.verdict.is_none()
            && !s.taken
        {
            f();
        }
    }

    /// Whether the exchange goes on: released, let go, or timed out (decided, and not because its
    /// app went away).
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    fn went_ahead(&self) -> bool {
        self.state.lock().is_ok_and(|s| (s.verdict.is_some() || s.taken) && !s.gone)
    }

    /// Whether the hold has ended: released, gone, or past its deadline.
    pub fn ended(&self) -> bool {
        Instant::now() >= self.deadline() || self.state.lock().map_or(true, |s| s.verdict.is_some() || s.taken)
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
    /// Holds whose app went away, newest last, and why: what `release` says of them.
    gone: Mutex<VecDeque<(String, &'static str)>>,
    /// The connections that say when their app goes away.
    conns: Mutex<HashMap<u64, Weak<Conn>>>,
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    conn_seq: AtomicU64,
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
        let (breakpoint, conn) = untag(&p.breakpoint);
        let mut held = self.held.lock().ok()?;
        if held.len() >= MAX_HELD {
            return None;
        }
        let n = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let hold = Arc::new(Hold {
            id: format!("p{n}"),
            breakpoint: breakpoint.to_owned(),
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
            blocking: p.blocking,
            conn: conn.unwrap_or(0),
            state: Mutex::default(),
            cv: Condvar::new(),
            waker: Mutex::new(None),
        });
        held.push(hold.clone());
        drop(held);
        // Checked after it is listed: an app that went away meanwhile finds it there, or it
        // finds the app gone here.
        if let Some(c) = conn.and_then(|c| self.conn_of(c)) {
            c.opened(self, &hold);
        }
        Some(hold)
    }

    fn conn_of(&self, id: u64) -> Option<Arc<Conn>> {
        self.conns.lock().ok()?.get(&id)?.upgrade()
    }

    /// Ends hold `h` because its app went away: it leaves the list at once. Returns whether it did
    /// (not when something else decided it first).
    fn drop_gone(&self, h: &Hold, why: &'static str) -> bool {
        // The record is held across the verdict: finishing wakes the relay, which may take the
        // hold off the list before this returns, and a `release` that then finds no hold must
        // find why (not "released, or timed out").
        let mut gone = self.gone.lock().unwrap_or_else(|p| p.into_inner());
        if !h.finish(Verdict::Gone(why)) {
            return false;
        }
        if gone.len() >= MAX_GONE {
            gone.pop_front();
        }
        gone.push_back((h.id.clone(), why));
        drop(gone);
        self.close(h);
        true
    }

    /// Ends the holds connection `conn` opened that `which` picks, because the app went away.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    fn drop_gone_where(&self, conn: u64, why: &'static str, which: impl Fn(&Hold) -> bool) {
        for h in self.paused().into_iter().filter(|h| h.conn == conn && which(h)) {
            self.drop_gone(&h, why);
        }
    }

    /// Why hold `id`'s app went away, if it did.
    fn gone_why(&self, id: &str) -> Option<&'static str> {
        self.gone.lock().ok()?.iter().rev().find(|(g, _)| g == id).map(|(_, why)| *why)
    }

    fn gone_error(id: &str, why: &str) -> String {
        format!("the app went away from `{id}` while it was held ({why}): there is no one to release it to")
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
        let Some(hold) = self.paused().into_iter().find(|h| h.id == id) else {
            return Err(match self.gone_why(id) {
                Some(why) => Self::gone_error(id, why),
                None => format!("nothing is held as `{id}`: it was released, or timed out (network_paused lists what is held)"),
            });
        };
        // A relay polls late: a hold past its deadline ends by its timeout, not by a release that
        // arrives before the relay looks.
        if Instant::now() >= hold.deadline() {
            return Err(format!("`{id}` timed out before it was released (its {} ms timeout ran out)", hold.timeout.as_millis()));
        }
        if let Some(e) = &edit {
            e.rule(hold.stage, &hold.breakpoint)?;
        }
        if hold.finish(Verdict::Released(edit.map(Box::new))) {
            return Ok(hold);
        }
        Err(match self.gone_why(id) {
            Some(why) => Self::gone_error(id, why),
            None => format!("`{id}` was just released, or timed out"),
        })
    }
}

/// One connection's part in the registry (#1824): its relay says when the app resets an exchange
/// or goes away, and the holds it opened end then. A relay that waits for a hold (HTTP/1.1's
/// request) reads nothing from the app meanwhile, so a connection made `with_reader` hands the
/// app's side to a reader for as long as such a hold lasts ([`Conn::next_stalled`]).
pub(crate) struct Conn {
    reg: Arc<Registry>,
    id: u64,
    reader: bool,
    state: Mutex<ConnState>,
    cv: Condvar,
}

#[derive(Default)]
struct ConnState {
    /// The app is done with the connection: why.
    closed: Option<&'static str>,
    /// Exchanges the app reset, newest last.
    reset: VecDeque<(Stage, u32)>,
    /// The holds opened since the relay last marked their flows ([`Conn::mark_opened`]).
    opened: Vec<Arc<Hold>>,
    /// The holds opened lately, newest last: what a reset decides against.
    recent: VecDeque<Arc<Hold>>,
    /// A waiting hold that keeps the relay from reading the app, for the reader to take.
    stalled: Option<Arc<Hold>>,
    /// The reader has the app's side.
    busy: bool,
    shut: bool,
}

#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
impl Conn {
    /// A connection on `reg`'s breakpoints; `reader`: a reader takes the app's side while a hold
    /// waits.
    pub fn new(reg: Arc<Registry>, reader: bool) -> Arc<Conn> {
        let id = reg.conn_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let c = Arc::new(Conn { reg: reg.clone(), id, reader, state: Mutex::default(), cv: Condvar::new() });
        if let Ok(mut m) = reg.conns.lock() {
            m.insert(id, Arc::downgrade(&c));
        }
        c
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ConnState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn gone_why(&self, stage: Stage, key: u32) -> Option<&'static str> {
        let s = self.state();
        s.closed.or_else(|| s.reset.contains(&(stage, key)).then_some(RESET))
    }

    /// Hold `h`, just listed by `reg`, is this connection's.
    fn opened(&self, reg: &Registry, h: &Arc<Hold>) {
        if let Some(why) = self.gone_why(h.stage, h.key) {
            reg.drop_gone(h, why);
            return;
        }
        let mut s = self.state();
        if s.recent.len() >= 2 * MAX_HELD {
            s.recent.pop_front();
        }
        s.recent.push_back(h.clone());
        if s.opened.len() < MAX_HELD {
            s.opened.push(h.clone());
        }
        if self.reader && h.blocking && h.stage == Stage::Request && !s.shut {
            s.stalled = Some(h.clone());
            s.busy = true;
            drop(s);
            self.cv.notify_all();
        }
    }

    /// The app reset exchange `key`, held at `stage`. Returns whether what is held goes nowhere:
    /// not when a release or the hold's timeout came first, so `network_release` never says
    /// `released` of a request that is then dropped. Decided under the connection's lock, so a
    /// relay asking [`Source::is_gone`] sees the answer.
    pub fn reset(&self, stage: Stage, key: u32) -> bool {
        let mut s = self.state();
        if s.reset.len() >= 2 * MAX_HELD {
            s.reset.pop_front();
        }
        s.reset.push_back((stage, key));
        // A reset before the hold is listed is found by `opened`.
        let Some(h) = s.recent.iter().rev().find(|h| h.stage == stage && h.key == key).cloned() else { return true };
        if !self.reg.drop_gone(&h, RESET) && h.went_ahead() {
            s.reset.pop_back();
            return false;
        }
        true
    }

    /// The app is done with the connection.
    pub fn closed(&self, why: &'static str) {
        self.state().closed.get_or_insert(why);
        self.reg.drop_gone_where(self.id, why, |_| true);
    }

    /// Marks the flow of each hold opened since the last call that is still undecided, with
    /// `mark(exchange, note)`: a relay calls it before its watcher sees more of the app's bytes,
    /// so a flow that ends while held (the app resets an HTTP/2 stream) says why. A hold decided
    /// meanwhile is skipped: how it ended is marked when its relay goes on, after this.
    pub fn mark_opened(&self, mut mark: impl FnMut(u32, String)) {
        let opened = std::mem::take(&mut self.state().opened);
        for h in opened {
            h.while_undecided(|| mark(h.key, format!("held by `{}` until the app went away: the exchange went no further", h.breakpoint)));
        }
    }

    /// The reader's side: waits for a hold that keeps the relay from reading the app, until
    /// [`Conn::shut`]. The reader then reads the app until the hold ends (or the app goes) and
    /// calls [`Conn::resumed`].
    pub fn next_stalled(&self) -> Option<Arc<Hold>> {
        let mut s = self.state();
        loop {
            if s.shut {
                return None;
            }
            if let Some(h) = s.stalled.take() {
                s.busy = true;
                return Some(h);
            }
            s = self.cv.wait(s).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// The reader gives the app's side back, unless another hold already waits for it to take
    /// (the relay held the next pipelined request while the reader was still on this one).
    pub fn resumed(&self) {
        let mut s = self.state();
        s.busy = s.stalled.is_some();
        drop(s);
        self.cv.notify_all();
    }

    #[cfg(test)]
    fn busy(&self) -> bool {
        self.state().busy
    }

    /// Whether a reader takes the app's side while a hold waits.
    #[cfg(test)]
    pub(crate) fn takes_reader(&self) -> bool {
        self.reader
    }

    /// The relay's side: waits while the reader has the app's side.
    pub fn wait_resumed(&self) {
        let mut s = self.state();
        while s.busy && !s.shut {
            s = self.cv.wait(s).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// The relay is over: the reader ends, and no one waits for it.
    pub fn shut(&self) {
        let mut s = self.state();
        s.shut = true;
        s.stalled = None;
        drop(s);
        self.cv.notify_all();
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Ok(mut m) = self.reg.conns.lock() {
            m.remove(&self.id);
        }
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
    fn a_release_after_the_deadline_is_refused_and_the_hold_ends_by_its_timeout() {
        let reg = Registry::default();
        let hold = reg.open(&pause(Stage::Request, 20)).expect("held");
        std::thread::sleep(Duration::from_millis(60));
        // The relay hasn't polled yet: the hold is listed, past its deadline.
        let err = reg.release(&hold.id, None).expect_err("a release after the deadline");
        assert!(err.contains("timed out"), "{err}");
        let o = hold.poll().expect("ended");
        assert!(o.note.contains("timeout ran out"), "{}", o.note);
        assert!(o.edit.is_none());
        assert!(hold.poll().is_none(), "the end is given once");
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

    /// A pause as a connection's relay makes it: from a breakpoint its source found.
    fn conn_pause(c: &Arc<Conn>, stage: Stage, key: u32, blocking: bool) -> Pause {
        let b = Source::Conn(c.clone()).find(stage, &Request { method: "GET", host: "h", target: "/x", headers: &[] }).expect("matches");
        Pause { key, breakpoint: b.id, blocking, ..pause(stage, 60_000) }
    }

    #[test]
    fn a_hold_whose_app_reset_its_stream_leaves_the_list_and_cannot_be_released() {
        let r = Arc::new(Registry::default());
        r.set(bp(json!([{"id": "b"}, {"id": "r", "on": "response"}])));
        let c = Conn::new(r.clone(), false);
        let other = Conn::new(r.clone(), false);
        let h = r.open(&conn_pause(&c, Stage::Request, 1, false)).expect("room");
        assert_eq!(h.breakpoint, "b", "the connection's tag stays out of the hold");
        let resp = r.open(&conn_pause(&c, Stage::Response, 3, false)).expect("room");
        let kept = r.open(&conn_pause(&other, Stage::Request, 1, false)).expect("room");
        let woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = woke.clone();
        h.on_release(Box::new(move || w.store(true, Ordering::SeqCst)));
        let mut marked = Vec::new();
        c.mark_opened(|key, note| marked.push((key, note)));
        assert_eq!(marked.len(), 2, "both holds' flows say they were held, in case the app goes: {marked:?}");
        assert!(marked[0].1.contains("until the app went away"), "{}", marked[0].1);

        c.reset(Stage::Request, 1);
        assert!(woke.load(Ordering::SeqCst), "its connection's timer is told");
        let ids: Vec<_> = r.paused().iter().map(|h| h.id.clone()).collect();
        assert_eq!(ids, [resp.id.clone(), kept.id.clone()], "only the reset hold left: the other connection's stream 1 stays");
        let o = h.poll().expect("ended");
        assert!(o.note.contains("app went away (it reset the stream)") && o.note.contains("never reached the origin"), "{}", o.note);
        assert!(o.edit.is_none(), "a relay that doesn't wait drops it itself");
        let err = r.release(&h.id, None).expect_err("gone");
        assert!(err.contains("the app went away") && err.contains("reset the stream"), "{err}");
        assert!(Source::Conn(c.clone()).is_gone(Stage::Request, 1));
        assert!(!Source::Conn(c.clone()).is_gone(Stage::Request, 3));

        // A live hold on the same connection still releases normally.
        let released = r.release(&resp.id, None).expect("a live hold releases");
        assert!(released.poll().expect("ended").note.contains("released as it was"));
        r.close(&released);

        // Closing the connection ends the rest of its holds; one opened after is gone at once.
        c.closed(CLOSED);
        assert_eq!(r.paused().len(), 1, "the other connection's hold stays");
        let late = r.open(&conn_pause(&c, Stage::Response, 5, false)).expect("listed");
        assert_eq!(r.paused().len(), 1, "a hold opened after its app went is gone at once");
        assert!(late.poll().expect("ended").note.contains("closed the connection"));
        assert!(r.release(&late.id, None).expect_err("gone").contains("closed the connection"));
        assert!(r.release(&kept.id, None).is_ok());
    }

    /// A relay woken by the verdict takes the hold off the list and a caller releases it, all
    /// before `drop_gone` returns: the release still says the app went away (the HTTP/2 close
    /// tests flaked on it).
    #[test]
    fn a_release_racing_the_drop_of_a_gone_hold_still_says_the_app_went_away() {
        let r = Arc::new(Registry::default());
        r.set(bp(json!([{"id": "b"}])));
        let h = r.open(&pause(Stage::Request, 60_000)).expect("room");
        let (reg, held) = (r.clone(), h.clone());
        let seen = Arc::new(Mutex::new(None));
        let out = seen.clone();
        h.on_release(Box::new(move || {
            reg.close(&held);
            let reg = reg.clone();
            let id = held.id.clone();
            let out = out.clone();
            // A caller on another thread: it waits for the record, which is made under a lock.
            std::thread::spawn(move || *out.lock().unwrap_or_else(|p| p.into_inner()) = Some(reg.release(&id, None).expect_err("gone")));
        }));
        assert!(r.drop_gone(&h, CLOSED));
        let until = Instant::now() + Duration::from_secs(10);
        let err = loop {
            if let Some(e) = seen.lock().unwrap_or_else(|p| p.into_inner()).take() {
                break e;
            }
            assert!(Instant::now() < until, "the release never answered");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(err.contains("the app went away") && err.contains("closed the connection"), "{err}");
    }

    #[test]
    fn a_waiting_hold_whose_app_went_away_answers_it_locally_and_a_reader_takes_over_meanwhile() {
        let r = Arc::new(Registry::default());
        r.set(bp(json!([{"id": "b"}])));
        let c = Conn::new(r.clone(), true);
        let h = r.open(&conn_pause(&c, Stage::Request, 1, true)).expect("room");
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let stalled = c.next_stalled().expect("the held request stalls the relay");
                assert_eq!(stalled.id, h.id);
                c.closed(CLOSED);
                c.resumed();
                assert!(c.next_stalled().is_none(), "ends when the relay does");
            });
            let o = h.wait();
            c.wait_resumed();
            assert!(o.note.contains("closed the connection"), "{}", o.note);
            let rule = o.edit.expect("answered here, so the origin never hears of it");
            assert_eq!(rule.respond.map(|a| a.status), Some(499));
            c.shut();
            reader.join().expect("reader");
        });
        assert!(r.paused().is_empty());
        let dropped = Arc::downgrade(&c);
        drop(c);
        assert!(dropped.upgrade().is_none());
        assert!(r.conns.lock().expect("conns").is_empty(), "a connection leaves the registry with its relay");
    }

    fn conn_rules() -> Arc<Registry> {
        let r = Arc::new(Registry::default());
        r.set(bp(json!([{"id": "b", "timeout_ms": 60_000}])));
        r
    }

    /// The pause a connection's relay asks for: `key`, held by breakpoint `b` found on `c` (`r`
    /// follows [`conn_rules`]).
    fn held_on(r: &Registry, c: &Arc<Conn>, key: u32) -> Arc<Hold> {
        let found = Source::Conn(c.clone()).find(Stage::Request, &Request { method: "GET", host: "h", target: "/", headers: &[] });
        let b = found.expect("matches");
        r.open(&Pause { key, breakpoint: b.id, ..pause(Stage::Request, 60_000) }).expect("room")
    }

    /// #1824: the relay held the next pipelined request while the reader was still on the one
    /// before: the reader takes it before the relay reads the app again, so only one of them
    /// reads.
    #[test]
    fn the_reader_keeps_the_apps_side_for_a_hold_opened_while_it_had_it() {
        let r = conn_rules();
        let c = Conn::new(r.clone(), true);
        let one = held_on(&r, &c, 1);
        assert!(c.busy());
        let taken = c.next_stalled().expect("the first hold");
        assert_eq!(taken.id, one.id);
        r.release(&one.id, None).expect("released");
        // The relay goes on and holds request 2 before the reader notices request 1 ended.
        let two = r.open(&Pause { key: 2, breakpoint: format!("b{CONN_TAG}{}", c.id), ..pause(Stage::Request, 60_000) }).expect("room");
        c.resumed();
        assert!(c.busy(), "the app's side stays the reader's: hold 2 waits for it");
        let taken = c.next_stalled().expect("the second hold");
        assert_eq!(taken.id, two.id);
        assert!(c.busy());
        c.resumed();
        assert!(!c.busy(), "nothing else waits: the relay reads again");
        c.wait_resumed();
    }

    /// A connection with no reader (its relay couldn't clone the app's socket, #1835) never
    /// hands the app's side to one: a held request leaves the relay free to go on reading.
    #[test]
    fn a_connection_without_a_reader_never_waits_for_one() {
        let r = conn_rules();
        let c = Conn::new(r.clone(), false);
        let _held = held_on(&r, &c, 1);
        assert!(!c.busy(), "no reader would give the side back");
        c.wait_resumed();
    }

    /// #1824: an app's reset drops a hold still undecided, but not one a release decided first:
    /// that exchange goes on, so `released` is never said of what is then dropped.
    #[test]
    fn a_reset_drops_only_an_undecided_hold() {
        let r = conn_rules();
        let c = Conn::new(r.clone(), false);
        let src = Source::Conn(c.clone());
        let undecided = held_on(&r, &c, 1);
        assert!(src.reset(Stage::Request, 1), "dropped");
        assert!(src.is_gone(Stage::Request, 1));
        assert!(r.release(&undecided.id, None).expect_err("gone").contains("reset the stream"));
        assert!(undecided.poll().expect("ended").note.contains("until the app went away"));

        let released = held_on(&r, &c, 3);
        r.release(&released.id, None).expect("released");
        assert!(!src.reset(Stage::Request, 3), "the release came first");
        assert!(!src.is_gone(Stage::Request, 3), "the relay sends it on");
        assert!(released.poll().expect("released").note.contains("released as it was"));
        // Taken by the relay's timer, then reset before it sends it on: still not gone.
        let taken = held_on(&r, &c, 5);
        r.release(&taken.id, None).expect("released");
        assert!(taken.poll().is_some());
        assert!(!src.reset(Stage::Request, 5));
        assert!(!src.is_gone(Stage::Request, 5));
        // A reset before the hold is listed drops it when it is.
        assert!(src.reset(Stage::Request, 7));
        let late = held_on(&r, &c, 7);
        assert!(late.poll().expect("ended").note.contains("until the app went away"));
    }
}
