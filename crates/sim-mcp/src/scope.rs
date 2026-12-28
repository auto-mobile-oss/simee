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
//! The token's client can't heartbeat the session (it is served no session tools), so the server
//! does for as long as it runs (`Keeper`): the session ends 2 minutes after the client's last call.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_api::{CallMethod, McpFront};
use sim_core::error_detail::coded;

use crate::backend::Backend;
use crate::http::{bearer, same};
use crate::keeper::Keeper;
use crate::policy::ClientPolicy;
use crate::safety::Safety;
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
        "reclaim",
        "host",
        "ready",
        "devices_usage",
        "runtimes",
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
}

impl Ask {
    /// Reads `session_open`'s `mcp` object.
    pub fn parse(value: &Value) -> Result<Ask, String> {
        let Value::Object(fields) = value else { return Err("`mcp` is an object: {toolsets?, tools_disabled?, inline_token?}".into()) };
        let mut ask = Ask::default();
        for (key, value) in fields {
            let list = |what: &str| -> Result<Vec<String>, String> {
                let items = value.as_array().ok_or_else(|| format!("`mcp.{what}` is a list of strings"))?;
                items.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`mcp.{what}` is a list of strings"))).collect()
            };
            match key.as_str() {
                "toolsets" => {
                    let names = list("toolsets")?;
                    Toolsets::parse(&names.join(",")).map_err(|e| format!("`mcp.toolsets`: {e}"))?;
                    ask.toolsets = Some(names);
                }
                "tools_disabled" => {
                    let names = list("tools_disabled")?;
                    if let Some(unknown) = names.iter().find(|t| !tools::is_tool(t)) {
                        return Err(format!("`mcp.tools_disabled`: `{unknown}` is not a tool"));
                    }
                    ask.tools_disabled = names;
                }
                "inline_token" => ask.inline_token = value.as_bool().ok_or("`mcp.inline_token` is true or false")?,
                other => return Err(format!("unknown key `mcp.{other}` (choose from toolsets, tools_disabled, inline_token)")),
            }
        }
        Ok(ask)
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
        self.ended.load(Ordering::SeqCst)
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
        let requested = ask.toolsets.as_ref().map(|names| Toolsets::parse(&names.join(","))).transpose()?;
        let safety = Arc::new(base.scoped(|p| {
            confine(p, device, owner);
            p.tools_disabled.extend(ask.tools_disabled.iter().cloned());
            if let Some(requested) = requested {
                p.toolsets = Some(match p.toolsets.take() {
                    Some(own) => requested.intersect(&own),
                    None => requested,
                });
            }
        }));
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
        });
        let mut entries = lock(&self.entries);
        if entries.len() >= MAX_SCOPES {
            scope.remove_file();
            return Err(format!("{MAX_SCOPES} scoped tokens are live: close a session first"));
        }
        // A session has one token: opening again replaces it, and its file (the same path).
        entries.retain(|s| {
            let keep = s.session != session;
            if !keep {
                s.ended.store(true, Ordering::SeqCst);
            }
            keep
        });
        entries.push(scope.clone());
        Ok((scope, file))
    }

    /// The live scope an `Authorization` header's bearer token belongs to. Every live token is
    /// compared, each in time that depends only on its length, so how long this takes says
    /// nothing about which token was close.
    pub fn check(&self, authorization: Option<&str>) -> Option<Arc<Scope>> {
        let presented = authorization.and_then(bearer)?;
        let entries = lock(&self.entries);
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
        // While the live ones are locked, so that no request finds the token in neither.
        let mut ended = lock(&self.ended);
        for scope in &gone {
            scope.remove_file();
            if let Some(hash) = hash(&scope.token) {
                ended.push_back(Ended { hash, why: why.to_owned(), at: Instant::now() });
            }
        }
        let over = ended.len().saturating_sub(MAX_ENDED);
        ended.drain(..over);
        gone
    }

    /// What the live token of `session` was asked with.
    fn ask_of(&self, session: &str) -> Option<Ask> {
        lock(&self.entries).iter().find(|s| s.session == session).map(|s| s.ask.clone())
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

/// The token in a `session_open` result opened with `inline_token`.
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
    /// Runs `session_open` through `call`, with a token when it asks for one. `client`: whose rules the
    /// token starts from (`None`: the server's default).
    fn open(&self, client: Option<&str>, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
        let mut params = params.clone();
        let ask = match params.as_object_mut().and_then(|fields| fields.remove("mcp")) {
            Some(Value::Null) | None => None,
            Some(value) => Some(Ask::parse(&value)?),
        };
        // A retry may be of an open that asked for a token.
        if ask.is_none() && params["request_id"].is_null() {
            return call("session_open", &params);
        }
        if ask.is_some() && !self.authenticated {
            return Err("`mcp` needs an authenticated server: start its HTTP listener with a token file (a token on a server with --no-auth protects nothing)".into());
        }
        let Some(dir) = self.dir.as_deref() else {
            if ask.is_none() {
                return call("session_open", &params);
            }
            return Err("`mcp` needs a state directory for the token file: set HOME or SIMEE_STATE_DIR".into());
        };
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
            (None, Some(had)) => had,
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
                let file = file.map(|f| f.display().to_string());
                opened["mcp"] = json!({"url": self.url, "token_file": file});
                if ask.inline_token {
                    opened["mcp"]["token"] = json!(scope.token());
                }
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

impl Backend for Scoping {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        McpFront::call(self, method, params, &mut |method, params| self.inner.call(method, params))
    }

    fn open_session(&self, client: &str, params: &Value) -> Result<Value, String> {
        self.open(Some(client), params, &mut |method, params| self.inner.call(method, params))
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.inner.permits(method, params)
    }

    fn video(&self, device: &str) -> Result<Box<dyn crate::backend::Video>, String> {
        self.inner.video(device)
    }
}

#[cfg(test)]
mod tests;
