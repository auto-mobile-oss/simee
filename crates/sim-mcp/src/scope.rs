//! Session-scoped MCP tokens (#4282): `session_open` with `mcp: {toolsets?, tools_disabled?,
//! inline_token?}` over `simee mcp --http` also mints a bearer token that works on the MCP endpoint for that session's
//! device only.
//!
//! A scoped token carries the rules of the client that opened the session ([`Safety::scoped_for`]; the
//! server's default for a client with none of its own) narrowed three ways, never widened:
//!
//! - its devices are the session's device alone, so the policy's guard refuses every other
//!   device and hides it from lists;
//! - its toolsets are those asked for, within what the server and its default policy allow;
//! - its tools exclude the lifecycle and fleet tools ([`is_fleet`]) and whatever `tools_disabled`
//!   names, and a call that names no `device` goes to the session's, with its `owner`.
//!
//! The token is 256 random bits in a 0600 file under a private directory; the result names the
//! file, never the token, so it stays out of tool results and logs. A client that can't read this
//! host's files asks for the value with `inline_token: true` (#5456): it is added to the reply here,
//! above `sim-api`, so no session record, receipt or call trace ever holds it; a result kept as a
//! file leaves it out (`inline_token`) and a finished task gives it to one `tasks/get`
//! (`forget_token`). It is compared in constant time against every live scope. It dies when `session_close` runs (revoked before the device is reset),
//! when the session ends any other way, or when the server stops. For [`ENDED_KEPT`] after the
//! session's end its requests are told so (`session_ended`, #5465), from the token's hash.
//!
//! `session_token` (#5506) mints more tokens for a session, each from the rules of the token `session_open` returned
//! (never from the caller's or the server's), narrowed again: so none can do more than that first one. They end with
//! the session, or after their own `ttl_s`.
//!
//! `preauthorized` (#5506) names destructive tools whose confirmation the session's opener gives ahead of time. It is
//! taken over the socket only, never over MCP, where the caller may be the agent the confirmation is there to stop. The
//! grant is part of the token's rules: on the session's device alone, gone with the token. A later token has none
//! unless it is asked for, again over the socket, and only one the first token has. Nor has a reissued first token,
//! unless the reissue names it.
//!
//! The token's client can't heartbeat the session (it is served no session tools), so the server
//! does for as long as it runs (`Keeper`): the session ends 2 minutes after the client's last call.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_api::ReadableFile;
use sim_api::{CallMethod, McpFront};
use sim_core::error_detail::coded;

use crate::backend::Backend;
use crate::http::{bearer, same};
use crate::keeper::Keeper;
use crate::policy::{ClientPolicy, Grant};
use crate::safety::{Safety, may_preauthorize};
use crate::server::Server;
use crate::tools::{self, Toolsets};

/// The most scoped tokens live at once.
pub const MAX_SCOPES: usize = 256;

/// The subdirectory of the state directory the token files live in.
pub const DIR: &str = "mcp-sessions";

/// How long an ended session's token is still told apart from one that never was (#5465).
pub const ENDED_KEPT: Duration = Duration::from_secs(600);

/// The most ended tokens remembered: past it the oldest is forgotten.
const MAX_ENDED: usize = 1024;

/// Tools a scoped token is never served: they create, delete or reshape devices, or act on the
/// host, the fleet or the broker, not on the session's device.
pub fn is_fleet(tool: &str) -> bool {
    const PREFIXES: &[&str] = &["tooling_", "farm_", "pool", "session", "golden_", "camera_", "link", "storage"];
    const NAMES: &[&str] = &[
        "create",
        "delete",
        "clone",
        "import",
        "rename",
        "relocate",
        "erase",
        "boot_many",
        "shutdown_all",
        "reclaim",
        "host",
        "ready",
        "devices_usage",
        "runtimes",
        "runtimes_partial",
        "admission_check",
        "requirement_resolve",
        "device_lease",
        "unlink",
    ];
    NAMES.contains(&tool) || PREFIXES.iter().any(|p| tool.starts_with(p))
}

/// What `session_open`'s `mcp` asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    /// The toolsets the token may use (`None`: the server's default policy's).
    pub toolsets: Option<Vec<String>>,
    /// Tools to remove besides the fleet ones.
    pub tools_disabled: Vec<String>,
    /// Whether the reply carries the token itself beside its file.
    pub inline_token: bool,
    /// Destructive tools to run on the session's device without a confirmation.
    pub preauthorized: Vec<String>,
}

impl Ask {
    /// Reads `session_open`'s `mcp` object.
    pub fn parse(value: &Value) -> Result<Ask, String> {
        let Value::Object(fields) = value else {
            return Err("`mcp` is an object: {toolsets?, tools_disabled?, inline_token?, preauthorized?}".into());
        };
        Ask::read(fields, "mcp.")
    }

    /// Reads the keys of an ask, called `at` and the key in what it says.
    fn read(fields: &serde_json::Map<String, Value>, at: &str) -> Result<Ask, String> {
        let mut ask = Ask::default();
        for (key, value) in fields {
            let list = |what: &str| -> Result<Vec<String>, String> {
                let items = value.as_array().ok_or_else(|| format!("`{at}{what}` is a list of strings"))?;
                items.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`{at}{what}` is a list of strings"))).collect()
            };
            match key.as_str() {
                "toolsets" => {
                    let names = list("toolsets")?;
                    Toolsets::parse(&names.join(",")).map_err(|e| format!("`{at}toolsets`: {e}"))?;
                    ask.toolsets = Some(names);
                }
                "tools_disabled" => {
                    let names = list("tools_disabled")?;
                    if let Some(unknown) = names.iter().find(|t| !tools::is_tool(t)) {
                        return Err(format!("`{at}tools_disabled`: `{unknown}` is not a tool"));
                    }
                    ask.tools_disabled = names;
                }
                "inline_token" => ask.inline_token = value.as_bool().ok_or_else(|| format!("`{at}inline_token` is true or false"))?,
                "preauthorized" => {
                    let names = list("preauthorized")?;
                    if let Some(name) = names.iter().find(|t| !may_preauthorize(t)) {
                        let choices: Vec<&str> = crate::safety::CONFIRM.iter().copied().filter(|t| may_preauthorize(t)).collect();
                        return Err(format!("`{at}preauthorized`: `{name}` can't be (choose from {})", choices.join(", ")));
                    }
                    ask.preauthorized = names;
                }
                other => {
                    return Err(format!("unknown key `{at}{other}` (choose from toolsets, tools_disabled, inline_token, preauthorized)"));
                }
            }
        }
        Ok(ask)
    }

    /// The grant asked for, within what `policy` (the server's, or the session's first token's) lets it be.
    fn grant(&self, session: &str, policy: &ClientPolicy, first: Option<&ClientPolicy>) -> Result<Option<Grant>, String> {
        let held = |t: &str| first.is_none_or(|p| p.preauthorized.as_ref().is_some_and(|g| g.tools.contains(t)));
        for tool in &self.preauthorized {
            if !held(tool) {
                return Err(format!("`{tool}` wasn't preauthorized when session `{session}` was opened, so no later token can have it"));
            }
            if policy.confirm_also.contains(tool) {
                return Err(format!("the server's policy asks to confirm `{tool}`, so it can't be preauthorized"));
            }
        }
        let tools: std::collections::BTreeSet<String> = self.preauthorized.iter().cloned().collect();
        Ok((!tools.is_empty()).then(|| Grant { session: session.to_owned(), tools }))
    }

    /// Takes from `policy` what isn't asked for; nothing here adds to it.
    fn narrow(&self, policy: &mut ClientPolicy) -> Result<(), String> {
        policy.tools_disabled.extend(self.tools_disabled.iter().cloned());
        if let Some(names) = &self.toolsets {
            let asked = Toolsets::parse(&names.join(","))?;
            policy.toolsets = Some(match policy.toolsets.take() {
                Some(own) => asked.intersect(&own),
                None => asked,
            });
        }
        Ok(())
    }
}

/// The session a token is for, its device, and the owner of the device's lease.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub session: &'a str,
    pub device: &'a str,
    pub owner: &'a str,
}

/// One scoped token's rules.
pub struct Scope {
    pub session: String,
    pub device: String,
    ask: Ask,
    token: String,
    safety: Arc<Safety>,
    file: Option<PathBuf>,
    stateless: OnceLock<Server>,
    /// Set when the token is revoked, for the MCP sessions it opened.
    ended: AtomicBool,
    /// Whether `session_open` returned it: the session's other tokens are narrowed from this one.
    first: bool,
    /// When it ends though its session goes on (`session_token`'s `ttl_s`).
    expires: Option<Instant>,
}

impl std::fmt::Debug for Scope {
    /// Never the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scope").field("session", &self.session).field("device", &self.device).finish_non_exhaustive()
    }
}

impl Scope {
    /// The rules this token's servers run under.
    pub fn safety(&self) -> &Arc<Safety> {
        &self.safety
    }

    /// The token's own server for a client that opens no MCP session (the current revision),
    /// made by `make` the first time.
    pub fn stateless(&self, make: impl FnOnce() -> Server) -> &Server {
        self.stateless.get_or_init(make)
    }

    /// The token itself, which is what the server's sessions are owned by.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// Whether the token is revoked: the sessions it opened end too.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst) || self.expired(Instant::now())
    }

    fn expired(&self, now: Instant) -> bool {
        self.expires.is_some_and(|at| at <= now)
    }

    fn remove_file(&self) {
        self.ended.store(true, Ordering::SeqCst);
        if let Some(path) = &self.file {
            lock(&FILES).remove(path);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A token whose session ended: its hash alone, so what is kept opens nothing.
struct Ended {
    hash: String,
    why: String,
    at: Instant,
}

/// The files of the live tokens: a signal's exit runs no destructors ([`remove_files`]).
static FILES: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Removes every live token's file: the process is about to exit, and its tokens with it.
pub fn remove_files() {
    for path in std::mem::take(&mut *lock(&FILES)) {
        let _ = std::fs::remove_file(path);
    }
}

/// The live scoped tokens, and for [`ENDED_KEPT`] the ended ones.
#[derive(Default)]
pub struct Scopes {
    entries: Mutex<Vec<Arc<Scope>>>,
    ended: Mutex<VecDeque<Ended>>,
}

fn hash(token: &str) -> Option<String> {
    sim_core::desktop_fetch::sha256_hex(token.as_bytes()).ok()
}

/// Narrows `policy` to one session's device: that device alone, whose calls carry the session's
/// `owner`, and no fleet tool ([`is_fleet`]). The caller checked that the policy allows the device.
pub(crate) fn confine(policy: &mut ClientPolicy, device: &str, owner: &str) {
    policy.devices = Some(vec![device.to_owned()]);
    policy.default_device = Some(device.to_owned());
    policy.owner = Some(owner.to_owned());
    policy.tools_disabled.extend(tools::all_tools().filter(|t| is_fleet(t)).map(str::to_owned));
}

/// Whether `device` can be all a policy allows (its patterns have no escape: a device named with one
/// would match others), and `policy` allows it, as the error that says why not.
pub(crate) fn confinable(policy: &ClientPolicy, device: &str) -> Result<(), String> {
    if device.is_empty() || device.contains(['*', '?']) {
        return Err(format!("device `{device}` can't be the only device of a scoped token (it has `*` or `?`)"));
    }
    if !policy.allows_device(device, device, &Default::default()) {
        return Err(format!("the server's device policy doesn't allow device `{device}`, so no token can be scoped to it"));
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A session id is part of a file name: nothing that could name another path.
fn safe_name(session: &str) -> bool {
    !session.is_empty() && session.len() <= 64 && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Scopes {
    /// A token for `target`, valid until [`Scopes::revoke`], with the rules of `base` narrowed as
    /// `ask` says. Its file, `<dir>/<session>.token`, is written 0600 (`dir` is made private first);
    /// `None` keeps the token in memory only, for tests. Returns the scope and the file's path.
    pub fn mint(&self, target: Target<'_>, ask: &Ask, base: &Safety, dir: Option<&Path>) -> Result<(Arc<Scope>, Option<PathBuf>), String> {
        let Target { session, device, owner } = target;
        if !safe_name(session) {
            return Err(format!("session id `{session}` can't name a token file"));
        }
        confinable(&base.default_policy(), device)?;
        let grant = ask.grant(session, &base.default_policy(), None)?;
        let mut narrowed = Ok(());
        let safety = Arc::new(base.scoped(|p| {
            confine(p, device, owner);
            p.preauthorized = grant;
            narrowed = ask.narrow(p);
        }));
        narrowed?;
        let token = sim_core::entropy::hex(32).map_err(|e| format!("no random token: {e}"))?;
        let file = match dir {
            Some(dir) => Some(write_token(dir, session, &token).map_err(|e| format!("token file for `{session}`: {e}"))?),
            None => None,
        };
        let scope = Arc::new(Scope {
            session: session.to_owned(),
            device: device.to_owned(),
            ask: ask.clone(),
            token,
            safety,
            file: file.clone(),
            stateless: OnceLock::new(),
            ended: AtomicBool::new(false),
            first: true,
            expires: None,
        });
        let mut entries = lock(&self.entries);
        self.forget_expired(&mut entries, Instant::now());
        // The session's own make room: a reissue at the limit replaces them.
        if entries.iter().filter(|s| s.session != session).count() >= MAX_SCOPES {
            scope.remove_file();
            return Err(format!("{MAX_SCOPES} scoped tokens are live: close a session first"));
        }
        // Opening again (a replay or a reissue) replaces the session's tokens, and the first one's file (the same path).
        entries.retain(|s| {
            let keep = s.session != session;
            if !keep && s.first {
                s.ended.store(true, Ordering::SeqCst);
            } else if !keep {
                s.remove_file();
            }
            keep
        });
        entries.push(scope.clone());
        Ok((scope, file))
    }

    /// The live token `session_open` returned for `session`.
    fn first(&self, session: &str) -> Result<Arc<Scope>, String> {
        let entries = lock(&self.entries);
        entries.iter().find(|s| s.first && s.session == session).cloned().ok_or_else(|| {
            let why = format!("session `{session}` has no MCP token here to narrow: `session_token` is for an open session that `session_open {{mcp}}` opened through this server");
            coded("invalid_requirement", why)
        })
    }

    /// Another token for `session`: the rules of the one `session_open` returned, narrowed as `ask`
    /// says and to what `asker` may do, until [`Scopes::revoke`] or for `ttl`. Its file is `<dir>/<session>.<random>.token`.
    pub fn narrow(
        &self,
        session: &str,
        ask: &Ask,
        asker: Option<&ClientPolicy>,
        ttl: Option<Duration>,
        dir: Option<&Path>,
    ) -> Result<(Arc<Scope>, Option<PathBuf>), String> {
        let first = self.first(session)?;
        let expires = match ttl.map(|t| Instant::now().checked_add(t)) {
            Some(None) => return Err(coded("bad_request", "`ttl_s` is too long".to_owned())),
            at => at.flatten(),
        };
        let mut narrowed = Ok(());
        let had = first.safety.default_policy();
        let grant = ask.grant(session, &had, Some(&had)).map_err(|e| coded("bad_request", e))?;
        let safety = Arc::new(first.safety.scoped(|p| {
            // The first token's grant isn't passed on: only what this ask names, and never to an MCP client.
            p.preauthorized = grant.filter(|_| asker.is_none());
            if let Some(asker) = asker {
                p.limit_to(asker);
            }
            narrowed = ask.narrow(p);
        }));
        narrowed?;
        let random = |bytes| sim_core::entropy::hex(bytes).map_err(|e| format!("no random token: {e}"));
        let token = random(32)?;
        let file = match dir {
            // A session id has no `.`, so no session's first token has this name.
            Some(dir) => Some(
                write_token(dir, &format!("{session}.{}", random(8)?), &token).map_err(|e| format!("token file for `{session}`: {e}"))?,
            ),
            None => None,
        };
        let scope = Arc::new(Scope {
            session: session.to_owned(),
            device: first.device.clone(),
            ask: ask.clone(),
            token,
            safety,
            file: file.clone(),
            stateless: OnceLock::new(),
            ended: AtomicBool::new(false),
            first: false,
            expires,
        });
        let mut entries = lock(&self.entries);
        self.forget_expired(&mut entries, Instant::now());
        // The session may have ended meanwhile, or its first token been replaced, and its tokens with it: this one
        // mustn't outlive them.
        let refusal = if entries.iter().any(|s| s.first && s.session == session && !Arc::ptr_eq(s, &first)) {
            Some(coded("bad_request", format!("the tokens of session `{session}` were replaced meanwhile: ask again")))
        } else if !entries.iter().any(|s| Arc::ptr_eq(s, &first)) {
            Some(coded("session_ended", format!("session `{session}` ended: open another with `session_open`")))
        } else if entries.len() >= MAX_SCOPES {
            Some(format!("{MAX_SCOPES} scoped tokens are live: close a session first"))
        } else {
            None
        };
        if let Some(refusal) = refusal {
            scope.remove_file();
            return Err(refusal);
        }
        entries.push(scope.clone());
        Ok((scope, file))
    }

    /// Takes out the tokens whose `ttl_s` has passed, remembered as ended ones are.
    fn forget_expired(&self, entries: &mut Vec<Arc<Scope>>, now: Instant) {
        let (gone, kept): (Vec<_>, Vec<_>) = entries.drain(..).partition(|s| s.expired(now));
        *entries = kept;
        for scope in gone {
            let why = format!(
                "this token of session `{}` was asked for with a `ttl_s` that has passed: ask for another with `session_token`",
                scope.session
            );
            self.remember(&[scope], &coded("token_expired", why), now);
        }
    }

    /// The live scope an `Authorization` header's bearer token belongs to. Every live token is
    /// compared, each in time that depends only on its length, so how long this takes says
    /// nothing about which token was close.
    pub fn check(&self, authorization: Option<&str>) -> Option<Arc<Scope>> {
        let presented = authorization.and_then(bearer)?;
        self.check_at(presented, Instant::now())
    }

    fn check_at(&self, presented: &str, now: Instant) -> Option<Arc<Scope>> {
        let mut entries = lock(&self.entries);
        self.forget_expired(&mut entries, now);
        let mut found = None;
        for scope in entries.iter() {
            if same(scope.token.as_bytes(), presented.as_bytes()) {
                found = Some(scope.clone());
            }
        }
        found
    }

    /// Revokes every token of `session`; from now on they are refused, for [`ENDED_KEPT`] with `why`.
    pub fn revoke(&self, session: &str, why: &str) -> Vec<Arc<Scope>> {
        let mut entries = lock(&self.entries);
        let (gone, kept): (Vec<_>, Vec<_>) = entries.drain(..).partition(|s| s.session == session);
        *entries = kept;
        self.remember(&gone, why, Instant::now());
        gone
    }

    /// Ends `gone` and keeps their hashes. Called while the live ones are locked, so that no request
    /// finds a token in neither.
    fn remember(&self, gone: &[Arc<Scope>], why: &str, at: Instant) {
        let mut ended = lock(&self.ended);
        for scope in gone {
            scope.remove_file();
            if let Some(hash) = hash(&scope.token) {
                ended.push_back(Ended { hash, why: why.to_owned(), at });
            }
        }
        let over = ended.len().saturating_sub(MAX_ENDED);
        ended.drain(..over);
    }

    /// What the first token of `session` was asked with, while it is live.
    fn ask_of(&self, session: &str) -> Option<Ask> {
        lock(&self.entries).iter().find(|s| s.first && s.session == session).map(|s| s.ask.clone())
    }

    /// Why the session of an `Authorization` header's token ended, if it did within [`ENDED_KEPT`].
    pub fn why_ended(&self, authorization: Option<&str>) -> Option<String> {
        self.why_ended_at(authorization, Instant::now())
    }

    fn why_ended_at(&self, authorization: Option<&str>, now: Instant) -> Option<String> {
        let presented = hash(authorization.and_then(bearer)?)?;
        let mut ended = lock(&self.ended);
        ended.retain(|e| now.saturating_duration_since(e.at) < ENDED_KEPT);
        ended.iter().find(|e| same(e.hash.as_bytes(), presented.as_bytes())).map(|e| e.why.clone())
    }

    /// How many tokens are live.
    pub fn live(&self) -> usize {
        lock(&self.entries).len()
    }
}

impl Drop for Scopes {
    /// A stopped server leaves no token file that could be mistaken for a live one.
    fn drop(&mut self) {
        for scope in lock(&self.entries).iter() {
            scope.remove_file();
        }
    }
}

/// Writes `token` to `<dir>/<session>.token`, readable by the owner only. The directory must be
/// private ([`crate::http::ensure_private_dir`]). A file left by an earlier run is replaced.
fn write_token(dir: &Path, session: &str, token: &str) -> io::Result<PathBuf> {
    crate::http::ensure_private_dir(dir)?;
    let path = dir.join(format!("{session}.token"));
    for attempt in 0..2 {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => {
                lock(&FILES).insert(path.clone());
                file.write_all(format!("{token}\n").as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt == 0 => std::fs::remove_file(&path)?,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "the token file keeps reappearing"))
}

/// The token in a `session_open` or `session_token` result asked for with `inline_token`.
pub(crate) fn inline_token(opened: &Value) -> Option<&str> {
    opened["mcp"]["token"].as_str()
}

/// Takes an inline token out of a `CallToolResult`, its text included, that is kept after it was
/// delivered.
pub(crate) fn forget_token(result: &mut Value) {
    let Some(token) = inline_token(&result["structuredContent"]).map(str::to_owned) else { return };
    result["structuredContent"]["mcp"]["token"] = sim_core::redact::REDACTED.into();
    for block in result["content"].as_array_mut().into_iter().flatten() {
        if let Some(text) = block["text"].as_str().filter(|t| t.contains(&token)) {
            block["text"] = text.replace(&token, sim_core::redact::REDACTED).into();
        }
    }
}

/// What the HTTP server wraps its backend in: `session_open` with `mcp` mints a token, and
/// `session_close` revokes it before the device is reset. Everything else passes through.
pub(crate) struct Scoping {
    pub inner: Arc<dyn Backend>,
    pub scopes: Arc<Scopes>,
    pub base: Arc<Safety>,
    /// The server's own toolsets, which every token's are within.
    pub serves: Toolsets,
    /// The endpoint a scoped client connects to.
    pub url: String,
    /// Where token files go (`None`: nowhere to put one, so `mcp` is refused).
    pub dir: Option<PathBuf>,
    /// Whether the server authenticates: without it a token would protect nothing.
    pub authenticated: bool,
    /// Heartbeats the sessions that have a token.
    pub keeper: Keeper,
}

impl Scoping {
    /// Where the token files go, on a server a token means something to.
    fn ready(&self) -> Result<&Path, String> {
        if !self.authenticated {
            return Err("`mcp` needs an authenticated server: start its HTTP listener with a token file (a token on a server with --no-auth protects nothing)".into());
        }
        self.dir.as_deref().ok_or_else(|| "`mcp` needs a state directory for the token file: set HOME or SIMEE_STATE_DIR".into())
    }

    /// `session_token`: another token for an open session, narrowed from its first. Answered here, so the
    /// token is in no call trace; `call` is asked only whether the session is still open. `client` gets no
    /// more than its own rules let it have; `None` is a socket's caller, which has none.
    fn token(&self, client: Option<&str>, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
        let bad = |why: String| coded("bad_request", why);
        if let Some(extra) = tools::unknown_arguments("session_token", params) {
            return Err(bad(format!(
                "`session_token` has no parameter `{extra}`; it takes session, toolsets, tools_disabled, ttl_s, inline_token, preauthorized"
            )));
        }
        let session = params["session"]
            .as_str()
            .ok_or_else(|| bad("missing `session`: session_token needs the session to make a token for".into()))?;
        let ttl = match &params["ttl_s"] {
            Value::Null => None,
            seconds => {
                Some(seconds.as_u64().filter(|s| *s > 0).ok_or_else(|| bad("`ttl_s` is a whole number of seconds, 1 or more".into()))?)
            }
        };
        let asked = ["toolsets", "tools_disabled", "inline_token", "preauthorized"].iter().filter(|k| !params[**k].is_null());
        let ask = Ask::read(&asked.map(|k| ((*k).to_owned(), params[*k].clone())).collect(), "").map_err(bad)?;
        let dir = self.ready()?;
        let first = self.scopes.first(session)?;
        self.usable(&first.safety.default_policy(), &ask).map_err(bad)?;
        call("session_heartbeat", &json!({"session": session}))?;
        let asker = client.map(|client| self.base.policy_for(client));
        let (scope, file) = self.scopes.narrow(session, &ask, asker.as_deref(), ttl.map(Duration::from_secs), Some(dir))?;
        let (tools, dropped) = self.given(&scope, &ask)?;
        let mut answer = json!({"session": session, "device": scope.device, "tools": tools, "dropped": dropped,
            "mcp": self.endpoint(&scope, file, ask.inline_token)});
        if let Some(seconds) = ttl {
            answer["ttl_s"] = json!(seconds);
        }
        Ok(answer)
    }

    /// Refuses a preauthorized tool that a token with the rules of `policy`, narrowed as `ask` says, couldn't call at all.
    fn usable(&self, policy: &ClientPolicy, ask: &Ask) -> Result<(), String> {
        let mut own = policy.clone();
        ask.narrow(&mut own)?;
        let served = crate::selection::listed(&own, &self.serves);
        match ask.preauthorized.iter().find(|t| !served.contains(&t.as_str())) {
            Some(tool) => Err(format!(
                "`{tool}` can't be preauthorized: the token's own rules refuse it (the server's policy and tools, `toolsets` and `tools_disabled`)"
            )),
            None => Ok(()),
        }
    }

    /// The tools `scope` is served, and those of the toolsets asked for that it isn't.
    fn given(&self, scope: &Scope, ask: &Ask) -> Result<(Vec<&'static str>, Vec<&'static str>), String> {
        let mut serves = self.serves.clone();
        // A token's tools are chosen when it is made (`Server::toolsets_of`).
        serves.turn(&[tools::SET_TOOL], None, false);
        let tools = crate::selection::listed(&scope.safety.default_policy(), &serves);
        let dropped = match &ask.toolsets {
            None => Vec::new(),
            Some(names) => {
                let asked = Toolsets::parse(&names.join(","))?;
                let kept = |t: &str| tools.contains(&t) || t == tools::SET_TOOL || ask.tools_disabled.iter().any(|d| d == t);
                tools::all_tools().filter(|t| asked.contains(t) && !kept(t)).collect()
            }
        };
        Ok((tools, dropped))
    }

    /// `mcp` as a reply has it.
    fn endpoint(&self, scope: &Scope, file: Option<PathBuf>, inline: bool) -> Value {
        let mut mcp = json!({"url": self.url, "token_file": file.map(|f| f.display().to_string())});
        if inline {
            mcp["token"] = json!(scope.token());
        }
        mcp
    }

    /// Runs `session_open` through `call`, with a token when it asks for one. `client`: whose rules the
    /// token starts from (`None`: the server's default).
    fn open(&self, client: Option<&str>, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
        let mut params = params.clone();
        let ask = match params.as_object_mut().and_then(|fields| fields.remove("mcp")) {
            Some(Value::Null) | None => None,
            Some(value) => Some(Ask::parse(&value)?),
        };
        // A retry may be of an open that asked for a token.
        if ask.is_none() && (params["request_id"].is_null() || self.ready().is_err()) {
            return call("session_open", &params);
        }
        let dir = self.ready()?;
        // Before a device is taken.
        if let Some(ask) = &ask {
            ask.grant("", &self.base.default_policy(), None)?;
            self.usable(&self.base.default_policy(), ask)?;
        }
        let mut opened = call("session_open", &params)?;
        let replayed = opened["replayed"] == true;
        let had = opened["session"].as_str().filter(|_| replayed).and_then(|s| self.scopes.ask_of(s));
        let ask = match (ask, had) {
            (None, None) => return Ok(opened),
            (ask, Some(had)) if params["reissue"] != true && ask.as_ref() != Some(&had) => {
                return Err("request_id_conflict: this request_id opened its session with another `mcp`: retry with the same one, or \
                            open another session with a new request_id"
                    .into());
            }
            (Some(ask), _) => ask,
            // A grant is only ever what the call itself names, so a reissue over MCP can't carry one on.
            (None, Some(had)) => Ask { preauthorized: Vec::new(), ..had },
        };
        let minted = (|| {
            let session = opened["session"].as_str().ok_or("session_open answered no session")?;
            let device = opened["device"].as_str().ok_or("session_open answered no device")?;
            // The lease's: `owner` may be a name the client gave the session, which proves nothing.
            let owner = opened["lease"]["owner"].as_str().or(opened["owner"].as_str()).ok_or("session_open answered no owner")?;
            let own = match client {
                Some(client) if !self.base.may_open(&*self.inner, client, device, opened["created"] == true)? => {
                    return Err(format!("this client's device policy doesn't allow device `{device}`, so no token can be scoped to it"));
                }
                // The device was judged just now, by its name and by who made it too.
                Some(client) => Some(self.base.scoped_for(client, |p| p.devices = None)),
                None => None,
            };
            let base = own.as_ref().unwrap_or(&self.base);
            let (scope, file) = self.scopes.mint(Target { session, device, owner }, &ask, base, Some(dir))?;
            Ok::<_, String>((scope, file))
        })();
        match minted {
            Ok((scope, file)) => {
                let (scopes, session) = (self.scopes.clone(), scope.session.clone());
                self.keeper.hold(&scope.session, &opened, move |why| drop(scopes.revoke(&session, why)));
                opened["mcp"] = self.endpoint(&scope, file, ask.inline_token);
                Ok(opened)
            }
            Err(e) => {
                // No half-open session: the caller asked for an endpoint and gets none. One that was open before stays.
                if let Some(session) = opened["session"].as_str().filter(|_| !replayed) {
                    let _ = call("session_close", &json!({"session": session}));
                }
                Err(format!("session_open: {e}"))
            }
        }
    }
}

/// What `sim-api`'s socket calls the sessions' methods through, when one process serves both (#5460).
impl McpFront for Scoping {
    fn call(&self, method: &str, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
        match method {
            "session_open" => self.open(None, params, call),
            "session_token" => self.token(None, params, call),
            "session_close" => {
                // Revoked first: the token is dead before the device is reset, even if the reset fails.
                if let Some(session) = params["session"].as_str() {
                    let closed = format!("session `{session}` was closed: open another with `session_open`");
                    self.scopes.revoke(session, &coded("session_ended", closed));
                    self.keeper.release(session);
                }
                call(method, params)
            }
            _ => call(method, params),
        }
    }

    fn drain(&self, limit: Duration) -> bool {
        crate::Drain::shared().finish(limit)
    }
}

/// Refuses a call over MCP that would preauthorize something, whoever makes it: it may be an agent's.
fn not_preauthorizing(method: &str, params: &Value) -> Result<(), String> {
    let asked = match method {
        "session_open" => &params["mcp"]["preauthorized"],
        "session_token" => &params["preauthorized"],
        _ => &Value::Null,
    };
    if asked.is_null() {
        return Ok(());
    }
    Err(coded(
        "bad_request",
        format!(
            "`{method}`: `preauthorized` is taken over `simee serve`'s socket only, from whoever runs the agent, and never over MCP (docs/mcp-safety.md)"
        ),
    ))
}

impl Backend for Scoping {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        not_preauthorizing(method, params)?;
        McpFront::call(self, method, params, &mut |method, params| self.inner.call(method, params))
    }

    fn call_for(&self, client: &str, method: &str, params: &Value) -> Result<Value, String> {
        not_preauthorizing(method, params)?;
        let mut call = |method: &str, params: &Value| self.inner.call(method, params);
        match method {
            "session_open" => self.open(Some(client), params, &mut call),
            "session_token" => self.token(Some(client), params, &mut call),
            _ => Backend::call(self, method, params),
        }
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.inner.permits(method, params)
    }

    fn video(&self, device: &str) -> Result<Box<dyn crate::backend::Video>, String> {
        self.inner.video(device)
    }

    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        self.inner.recording_file(id, path, reveal)
    }
}

#[cfg(test)]
mod tests;
