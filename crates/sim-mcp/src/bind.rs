//! `simee mcp --session <id>` (#5464): a stdio server bound to one open broker session, so a client
//! that spawns it for an agent needs no owner or device in the agent's calls. It has the rules of a
//! session-scoped token ([`crate::scope`]): the session's device alone, no fleet tool, a call that
//! names no `device` or `owner` gets the session's, and one that names another is refused.
//!
//! It heartbeats the session for as long as it runs; as for any client, a session with no call for
//! its idle window (2 minutes) is released. Once it ended, every call answers why (`session_ended`).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use sim_api::ReadableFile;
use sim_core::error_detail::coded;

use crate::backend::{Backend, Video};
use crate::keeper::Keeper;
use crate::policy::ClientPolicy;
use crate::safety::Safety;
use crate::scope::{confinable, confine};

/// What a bound server runs on, for as long as it serves.
pub(crate) struct Binding {
    pub backend: Arc<dyn Backend>,
    pub safety: Arc<Safety>,
    _keeper: Keeper,
}

/// The backend of a bound server: nothing runs once its session ended.
struct Bound {
    inner: Arc<dyn Backend>,
    session: String,
    ended: Arc<OnceLock<String>>,
}

impl Bound {
    fn live(&self) -> Result<(), String> {
        if self.ended.get().is_none()
            // Asked at each call too: the session may have ended since the last heartbeat.
            && let Err(e) = self.inner.call("session_heartbeat", &json!({"session": self.session}))
            && e.starts_with("session_ended:")
        {
            let _ = self.ended.set(e);
        }
        self.ended.get().map_or(Ok(()), |why| Err(why.clone()))
    }
}

impl Backend for Bound {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.live()?;
        self.inner.call(method, params)
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.live()?;
        self.inner.permits(method, params)
    }

    fn video(&self, device: &str) -> Result<Box<dyn Video>, String> {
        self.live()?;
        self.inner.video(device)
    }

    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        self.live()?;
        self.inner.recording_file(id, path, reveal)
    }
}

/// Binds a server to `session`, which must be open: `backend` with its end watched, and `base`'s
/// rules narrowed to its device. Refused when the server's device policy doesn't allow the device.
pub(crate) fn bind(session: &str, backend: Arc<dyn Backend>, base: &Safety, every: Duration) -> Result<Binding, String> {
    // Before it is looked up: an ended session says why here.
    backend.call("session_heartbeat", &json!({"session": session}))?;
    let listed = backend.call("sessions", &json!({}))?;
    let row = listed["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["session"] == session)
        .ok_or_else(|| coded("session_ended", format!("session `{session}` isn't open: `sessions` lists those that are")))?;
    let device = row["device"].as_str().ok_or("`sessions` doesn't say the session's device")?;
    // The lease's: the session's own `owner` may be a name its client picked.
    let owner = row["lease"]["owner"].as_str().or(row["owner"].as_str()).ok_or("`sessions` doesn't say the session's owner")?;
    confinable(&base.default_policy(), device)?;
    let safety = base.narrowed(|policy: &mut ClientPolicy| {
        let allowed = confinable(policy, device).is_ok();
        confine(policy, device, owner);
        if !allowed {
            // A client the policy names may be kept from the device: binding doesn't widen that.
            policy.devices = Some(Vec::new());
        }
    });
    let ended = Arc::new(OnceLock::new());
    let keeper = Keeper::new(backend.clone(), every);
    let told = ended.clone();
    keeper.hold(session, row, move |why| {
        let _ = told.set(why.to_owned());
    });
    Ok(Binding {
        backend: Arc::new(Bound { inner: backend, session: session.to_owned(), ended }),
        safety: Arc::new(safety),
        _keeper: keeper,
    })
}

#[cfg(test)]
mod tests;
