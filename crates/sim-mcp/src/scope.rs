//! Session-scoped MCP tokens (#4282): `session_open` with `mcp: {toolsets?, tools_disabled?}` over
//! `simee mcp --http` also mints a bearer token that works on the MCP endpoint for that session's
//! device only.
//!
//! A scoped token carries the server's default policy ([`Safety::scoped`]) narrowed three ways,
//! never widened:
//!
//! - its devices are the session's device alone, so the policy's guard refuses every other
//!   device and hides it from lists;
//! - its toolsets are those asked for, within what the server and its default policy allow;
//! - its tools exclude the lifecycle and fleet tools ([`is_fleet`]) and whatever `tools_disabled`
//!   names, and a call that names no `device` goes to the session's.
//!
//! The token is 256 random bits in a 0600 file under a private directory; the result names the
//! file, never the token, so it stays out of tool results and logs. It is compared in constant time
//! against every live scope. It dies when `session_close` runs (revoked before the device is reset),
//! when the lease ends, or when the server stops.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::Backend;
use crate::http::{Clock, bearer, same};
use crate::safety::Safety;
use crate::server::Server;
use crate::tools::{self, Toolsets};

/// The most scoped tokens live at once.
pub const MAX_SCOPES: usize = 256;

/// The subdirectory of the state directory the token files live in.
pub const DIR: &str = "mcp-sessions";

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
        "erase",
        "boot_many",
        "reclaim",
        "host",
        "devices_usage",
        "runtimes",
        "admission_check",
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
}

impl Ask {
    /// Reads `session_open`'s `mcp` object.
    pub fn parse(value: &Value) -> Result<Ask, String> {
        let Value::Object(fields) = value else { return Err("`mcp` is an object: {toolsets?, tools_disabled?}".into()) };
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
                other => return Err(format!("unknown key `mcp.{other}` (choose from toolsets, tools_disabled)")),
            }
        }
        Ok(ask)
    }
}

/// The session a token is for, and its device.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub session: &'a str,
    pub device: &'a str,
}

/// One scoped token's rules and lifetime.
pub struct Scope {
    pub session: String,
    pub device: String,
    token: String,
    safety: Arc<Safety>,
    deadline: Instant,
    file: Option<PathBuf>,
    stateless: OnceLock<Server>,
    /// Set when the token is revoked or its lease ends, for the MCP sessions it opened.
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

    /// Whether the token is revoked or past its lease at `now`: the sessions it opened end too.
    pub fn ended(&self, now: Instant) -> bool {
        self.ended.load(Ordering::SeqCst) || now >= self.deadline
    }

    fn remove_file(&self) {
        self.ended.store(true, Ordering::SeqCst);
        if let Some(path) = &self.file {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The live scoped tokens.
#[derive(Default)]
pub struct Scopes {
    entries: Mutex<Vec<Arc<Scope>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A session id is part of a file name: nothing that could name another path.
fn safe_name(session: &str) -> bool {
    !session.is_empty() && session.len() <= 64 && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Scopes {
    /// A token for `session`'s `device`, valid for `ttl` from `now`, with the rules of `base`
    /// narrowed as `ask` says. Its file, `<dir>/<session>.token`, is written 0600 (`dir` is
    /// made private first); `None` keeps the token in memory only, for tests. Returns the scope
    /// and the file's path.
    pub fn mint(
        &self,
        target: Target<'_>,
        ask: &Ask,
        base: &Safety,
        ttl: Duration,
        now: Instant,
        dir: Option<&Path>,
    ) -> Result<(Arc<Scope>, Option<PathBuf>), String> {
        let Target { session, device } = target;
        if !safe_name(session) {
            return Err(format!("session id `{session}` can't name a token file"));
        }
        // The policy's patterns have no escape: a device named with one would match others.
        if device.is_empty() || device.contains(['*', '?']) {
            return Err(format!("device `{device}` can't be the only device of a scoped token (it has `*` or `?`)"));
        }
        let policy = base.default_policy();
        if !policy.allows_device(device, device, &Default::default()) {
            return Err(format!("the server's device policy doesn't allow device `{device}`, so no token can be scoped to it"));
        }
        let requested = ask.toolsets.as_ref().map(|names| Toolsets::parse(&names.join(","))).transpose()?;
        let disabled: std::collections::BTreeSet<String> =
            tools::all_tools().filter(|t| is_fleet(t)).map(str::to_owned).chain(ask.tools_disabled.iter().cloned()).collect();
        let safety = Arc::new(base.scoped(|p| {
            p.devices = Some(vec![device.to_owned()]);
            p.default_device = Some(device.to_owned());
            p.tools_disabled = disabled;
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
            token,
            safety,
            deadline: now + ttl,
            file: file.clone(),
            stateless: OnceLock::new(),
            ended: AtomicBool::new(false),
        });
        let mut entries = lock(&self.entries);
        sweep(&mut entries, now);
        if entries.len() >= MAX_SCOPES {
            scope.remove_file();
            return Err(format!("{MAX_SCOPES} scoped tokens are live: close a session first"));
        }
        // A session has one token: opening again replaces it.
        entries.retain(|s| {
            let keep = s.session != session;
            if !keep {
                s.remove_file();
            }
            keep
        });
        entries.push(scope.clone());
        Ok((scope, file))
    }

    /// The live scope an `Authorization` header's bearer token belongs to. Every live token is
    /// compared, each in time that depends only on its length, so how long this takes says
    /// nothing about which token was close.
    pub fn check(&self, authorization: Option<&str>, now: Instant) -> Option<Arc<Scope>> {
        let presented = authorization.and_then(bearer)?;
        let mut entries = lock(&self.entries);
        sweep(&mut entries, now);
        let mut found = None;
        for scope in entries.iter() {
            if same(scope.token.as_bytes(), presented.as_bytes()) {
                found = Some(scope.clone());
            }
        }
        found
    }

    /// Revokes every token of `session`; they are refused from now on.
    pub fn revoke(&self, session: &str) -> Vec<Arc<Scope>> {
        let mut entries = lock(&self.entries);
        let (gone, kept): (Vec<_>, Vec<_>) = entries.drain(..).partition(|s| s.session == session);
        *entries = kept;
        for scope in &gone {
            scope.remove_file();
        }
        gone
    }

    /// How many tokens are live.
    pub fn live(&self, now: Instant) -> usize {
        let mut entries = lock(&self.entries);
        sweep(&mut entries, now);
        entries.len()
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

/// Drops the tokens whose lease has ended.
fn sweep(entries: &mut Vec<Arc<Scope>>, now: Instant) {
    entries.retain(|s| {
        let live = now < s.deadline;
        if !live {
            s.remove_file();
        }
        live
    });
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
                file.write_all(format!("{token}\n").as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt == 0 => std::fs::remove_file(&path)?,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "the token file keeps reappearing"))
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
    pub(crate) clock: Clock,
}

/// Milliseconds since the Unix epoch.
fn unix_now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Scoping {
    fn open(&self, params: &Value) -> Result<Value, String> {
        let mut params = params.clone();
        let ask = match params.as_object_mut().and_then(|fields| fields.remove("mcp")) {
            Some(Value::Null) | None => return self.inner.call("session_open", &params),
            Some(value) => Ask::parse(&value)?,
        };
        if !self.authenticated {
            return Err("`mcp` needs an authenticated server: start `simee mcp --http` with a token file (a token on a server with --no-auth protects nothing)".into());
        }
        let Some(dir) = self.dir.as_deref() else {
            return Err("`mcp` needs a state directory for the token file: set HOME or SIMEE_STATE_DIR".into());
        };
        let mut opened = self.inner.call("session_open", &params)?;
        let minted = (|| {
            let session = opened["session"].as_str().ok_or("session_open answered no session")?;
            let device = opened["device"].as_str().ok_or("session_open answered no device")?;
            let expires = opened["lease"]["expires_at_ms"].as_u64().ok_or("session_open answered no lease end")?;
            let ttl = Duration::from_millis(expires.saturating_sub(unix_now_ms()));
            let (scope, file) = self.scopes.mint(Target { session, device }, &ask, &self.base, ttl, self.clock.now(), Some(dir))?;
            Ok::<_, String>((scope.session.clone(), file, expires))
        })();
        match minted {
            Ok((_, file, expires)) => {
                let file = file.map(|f| f.display().to_string());
                opened["mcp"] = json!({"url": self.url, "token_file": file, "expires_at_ms": expires});
                Ok(opened)
            }
            Err(e) => {
                // No half-open session: the caller asked for an endpoint and gets none.
                if let Some(session) = opened["session"].as_str() {
                    let _ = self.inner.call("session_close", &json!({"session": session}));
                }
                Err(format!("session_open: {e}"))
            }
        }
    }
}

impl Backend for Scoping {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "session_open" => self.open(params),
            "session_close" => {
                // Revoked first: the token is dead before the device is reset, even if the reset fails.
                if let Some(session) = params["session"].as_str() {
                    self.scopes.revoke(session);
                }
                self.inner.call(method, params)
            }
            _ => self.inner.call(method, params),
        }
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
