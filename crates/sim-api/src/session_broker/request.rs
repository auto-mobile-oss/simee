//! An open's `request_id` (#5478): the session it opened, for an exact retry, and the open of it that
//! is still under way, here or in another process. `<state dir>/broker/requests/<digest>` is locked by
//! that open, so a second one waits for it; the kernel drops a dead process's lock. An open that fails
//! leaves its refusal there for those that waited. The sessions themselves are in the store.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::broker::admission::Code;
use sim_core::broker::request_id;
use sim_core::error_detail::coded;

use super::asked::text;
use super::prepare::Deadline;
use super::refuse;

/// How long the file of an open that is over is kept.
const KEEP: Duration = Duration::from_secs(86_400);
/// The pause between two looks at whether the open ahead is over.
const LOOK_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 100 });

/// What a session's record keeps of the request that opened it: digests, never the id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Request {
    pub key: String,
    pub params: String,
}

impl Request {
    pub fn read(p: &Value) -> Result<Option<Request>, String> {
        let Some(id) = text(p, "request_id")? else { return Ok(None) };
        request_id::check(&id).map_err(|e| coded("invalid_request_id", e))?;
        // What the server adds of the client's devices changes with the host, and is no other request.
        let mut asked = p.clone();
        asked.as_object_mut().map(|fields| fields.remove(crate::WITHIN));
        Ok(Some(Request { key: request_id::digest(&id), params: request_id::params_digest(&asked) }))
    }

    fn path(&self, state: &Path) -> PathBuf {
        dir(state).join(&self.key)
    }

    /// Whether an open of it is under way.
    pub fn opening(&self, state: &Path) -> bool {
        let file = File::open(self.path(state));
        file.is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }

    pub fn conflict() -> String {
        coded(
            "request_id_conflict",
            "this request_id opened a session with other parameters: retry with the same ones, or open another with a new request_id",
        )
    }
}

fn dir(state: &Path) -> PathBuf {
    state.join("broker").join("requests")
}

/// The one open of a request that is under way, until this drops.
pub(super) struct Underway {
    file: File,
    params: String,
    /// How the open this one waited for failed.
    pub failed: Option<String>,
}

impl Underway {
    /// Waits for the open of `request` that is under way, if one is, until `deadline`.
    pub fn take(state: &Path, request: &Request, deadline: &Deadline<'_>) -> Result<Underway, String> {
        let path = request.path(state);
        let fail = |e: std::io::Error| format!("can't keep {}: {e}", path.display());
        std::fs::create_dir_all(dir(state)).map_err(fail)?;
        sweep(state);
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(fail)?;
        let mut waited = false;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::Error(e)) => return Err(fail(e)),
                Err(TryLockError::WouldBlock) if crate::progress::call_canceled() => return Err(refuse(Code::NotReady, "canceled")),
                Err(TryLockError::WouldBlock) if deadline.left_ms() == 0 => {
                    let why = format!("the first open of this request_id is still under way after timeout_s {}", deadline.limit_s);
                    return Err(refuse(Code::NotReady, why));
                }
                Err(TryLockError::WouldBlock) => {
                    waited = true;
                    std::thread::sleep(LOOK_AGAIN);
                }
            }
        }
        // Only for those that waited: one that comes later is a new try.
        let mut left = String::new();
        if waited {
            file.read_to_string(&mut left).map_err(fail)?;
        }
        let left: Value = serde_json::from_str(&left).unwrap_or_default();
        let failed =
            left["error"].as_str().map(|e| if left["params"] == request.params.as_str() { e.to_owned() } else { Request::conflict() });
        if failed.is_none() {
            // What an open before left, which this one doesn't answer for.
            file.set_len(0).map_err(fail)?;
        }
        Ok(Underway { file, params: request.params.clone(), failed })
    }

    /// Leaves how this open failed to those that wait for it; nothing when it worked, or was canceled:
    /// its client may have lost its connection and be the one that waits, on a new one (#6042), so
    /// that one opens for itself.
    pub fn over(mut self, result: &Result<Value, String>) {
        let failed = result.as_ref().err().filter(|_| !crate::progress::call_canceled());
        let text = failed.map(|e| json!({"params": self.params, "error": e}).to_string()).unwrap_or_default();
        // One that isn't written leaves the next one to try for itself.
        let _ = self.file.seek(SeekFrom::Start(0)).and_then(|_| self.file.set_len(0)).and_then(|()| self.file.write_all(text.as_bytes()));
    }
}

impl Drop for Underway {
    fn drop(&mut self) {
        // An explicit unlock: a child spawned meanwhile holds a copy of the open file description.
        let _ = self.file.unlock();
    }
}

/// Removes the files of opens that were over long ago.
fn sweep(state: &Path) {
    for entry in std::fs::read_dir(dir(state)).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|past| past > KEEP));
        if old && File::open(entry.path()).is_ok_and(|f| f.try_lock().is_ok()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
