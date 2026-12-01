//! The recorder owner: one process per device holds `recordings/<device>/owner.lock` while it
//! records, says so in `owner.json` and answers the other processes on `owner.sock` (design:
//! docs/design/record-playback.md, "Ownership", #1064).
//!
//! [`acquire`] tries the lock: it gets it (the caller is the [`Role::Owner`], and its [`Guard`]
//! keeps the lock, the info file and the socket path for as long as it lives) or finds the owner's
//! [`Info`] (the caller is a [`Role::Client`]). The OS releases a dead owner's lock, so [`find`]
//! ignores an `owner.json` nobody holds the lock behind. The socket speaks the API's JSON lines
//! ([`crate::Client`] on one end, `serve_stream` on the other); the Windows form (a named pipe)
//! isn't built, and a Windows caller is told so ([`unsupported`]).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sim_core::perf::private_file;
use sim_core::recording::RecordingStore;

const LOCK: &str = "owner.lock";
const INFO: &str = "owner.json";
#[cfg(unix)]
const SOCKET: &str = "owner.sock";

/// What an owner writes about itself, in `owner.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Info {
    pub pid: u32,
    pub started_unix_ms: u64,
    pub socket: PathBuf,
    pub build: String,
}

/// What [`acquire`] made of the caller.
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) enum Role {
    Owner(Guard),
    Client(Info),
}

/// A device's owner lock, held. Dropping it removes `owner.json` and the socket, and releases the
/// lock.
pub(super) struct Guard {
    info: Info,
    dir: PathBuf,
    _lock: File,
}

impl Guard {
    pub fn info(&self) -> &Info {
        &self.info
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Only what is ours: a later owner may have written its own already.
        if read_info(&self.dir).is_some_and(|i| i == self.info) {
            let _ = std::fs::remove_file(self.dir.join(INFO));
        }
        let _ = std::fs::remove_file(&self.info.socket);
    }
}

/// Why a Windows process can't own a recording: what is missing.
#[cfg(not(unix))]
pub(super) fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported: recording needs a recorder owner process, which serves its device's other processes on a Unix socket; \
         the Windows form (a named pipe with the owner-only access list) isn't built yet",
    )
}

fn read_info(dir: &Path) -> Option<Info> {
    serde_json::from_slice(&std::fs::read(dir.join(INFO)).ok()?).ok()
}

/// The socket `device`'s owner serves: `owner.sock` in its directory, or, when that path is too
/// long for a socket, a short one in the temporary directory named by a hash of it.
#[cfg(unix)]
fn socket_path(dir: &Path) -> io::Result<PathBuf> {
    let own = dir.join(SOCKET);
    if crate::transport::check_socket_path(&own).is_ok() {
        return Ok(own);
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut hasher);
    let short = std::env::temp_dir().join(format!("simee-owner-{:016x}.sock", hasher.finish()));
    crate::transport::check_socket_path(&short).map(|()| short)
}

/// Takes `device`'s owner lock, or finds the process that holds it.
pub(super) fn acquire(store: &RecordingStore, device: &str) -> io::Result<Role> {
    #[cfg(not(unix))]
    {
        let _ = (store, device);
        Err(unsupported())
    }
    #[cfg(unix)]
    {
        let dir = store.device_dir(device)?;
        sim_core::perf::private_dir(store.root())?;
        sim_core::perf::private_dir(&dir)?;
        let lock = private_file().write(true).create(true).truncate(false).open(dir.join(LOCK))?;
        let socket = socket_path(&dir)?;
        // A probe or a recovery holds the lock for a moment: ask again before deciding it is an owner's.
        for _ in 0..100 {
            match lock.try_lock() {
                Ok(()) => {
                    let info = Info {
                        pid: std::process::id(),
                        started_unix_ms: super::wall_ns() / 1_000_000,
                        socket,
                        build: crate::forward::build(),
                    };
                    let bytes = serde_json::to_vec(&info).map_err(io::Error::other)?;
                    let tmp = dir.join(format!(".{INFO}.tmp"));
                    std::fs::write(&tmp, bytes)?;
                    std::fs::rename(&tmp, dir.join(INFO))?;
                    return Ok(Role::Owner(Guard { info, dir, _lock: lock }));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    if let Some(info) = read_info(&dir) {
                        return Ok(Role::Client(info));
                    }
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("a process holds {LOCK} for {device} but wrote no {INFO}")))
    }
}

/// The live owner of `device`: its `owner.json`, when some process holds the lock behind it. A
/// file with no holder is a dead owner's, and ignored.
pub(super) fn find(store: &RecordingStore, device: &str) -> Option<Info> {
    let dir = store.device_dir(device).ok()?;
    let info = read_info(&dir)?;
    let lock = private_file().write(true).open(dir.join(LOCK)).ok()?;
    match lock.try_lock_shared() {
        Err(std::fs::TryLockError::WouldBlock) => Some(info),
        _ => None,
    }
}

/// Sends `method` to the owner on `info`'s socket; its result, or its error as it said it.
pub(super) fn call(info: &Info, method: &str, params: &Value) -> Result<Value, String> {
    let mut last = String::new();
    // The owner may still be binding; a dead one's socket refuses at once.
    for _ in 0..25 {
        match crate::Client::connect(&info.socket) {
            Ok(mut client) => return client.call(method, params),
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("the recorder owner (pid {}) doesn't answer on {}: {last}", info.pid, info.socket.display()))
}

/// Answers a connection's request line: what the owner does with a method.
pub(super) type Handler = dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync;

/// A running `owner.sock` server: it stops when this is dropped.
pub(super) struct Server {
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Serves `path` (owner-only) with `handler`, a thread per connection, until the [`Server`] drops.
#[cfg(unix)]
pub(super) fn serve(path: &Path, handler: Arc<Handler>) -> io::Result<Server> {
    use sim_core::hostfs::PermissionsExt;
    crate::transport::check_socket_path(path)?;
    // We hold the owner lock: a file here is a dead owner's.
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = crate::transport::Listener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
    std::thread::Builder::new().name("simee-record-owner".into()).spawn(move || {
        while !done.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let handler = handler.clone();
                    if stream.set_nonblocking(false).is_ok() {
                        let _ = std::thread::Builder::new().name("simee-record-owner-conn".into()).spawn(move || {
                            crate::serve_stream(stream, |m, p| handler(m, p));
                        });
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    })?;
    Ok(Server { stop })
}

#[cfg(not(unix))]
pub(super) fn serve(_: &Path, _: Arc<Handler>) -> io::Result<Server> {
    Err(unsupported())
}

/// Who owns a device, asked often (every event a call makes) and so remembered for a moment.
pub(super) struct OwnerCache {
    ttl: Duration,
    entries: Mutex<std::collections::HashMap<String, (Instant, Option<Info>)>>,
}

impl OwnerCache {
    pub fn new(ttl: Duration) -> OwnerCache {
        OwnerCache { ttl, entries: Mutex::default() }
    }

    /// `device`'s owner as of the last `ttl`: no file read in between.
    pub fn route(&self, store: &RecordingStore, device: &str, now: Instant) -> Option<Info> {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, info)) = entries.get(device)
            && now.saturating_duration_since(*at) < self.ttl
        {
            return info.clone();
        }
        let info = find(store, device);
        entries.insert(device.to_owned(), (now, info.clone()));
        info
    }

    /// Asks again next time (an owner that didn't answer).
    pub fn forget(&self, device: &str) {
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).remove(device);
    }
}
