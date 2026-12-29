//! `simee mcp --http` (#3537) and `simee serve` (#5463) as a harness-private daemon: a PID file
//! that says where it listens, and a watchdog that ends it when whatever launched it is gone.
//!
//! [`PidFile`] is written once the server listens and removed when the process shuts down. The
//! watchdog ([`Watchdog`] decides, [`spawn`] polls) asks three questions every second: is the
//! launcher alive, is any session (a connection, for `serve`) open, is the PID file still there. A removed PID file ends
//! the server at once; a dead launcher ends it once no session has been open for the idle window.
//! Both questions are closures, so the tests drive them with fakes and an injected clock.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::http::Running;

/// How long a launcher may be gone, with no session open, before the daemon exits: AutoMobile's
/// private-daemon default (900000 ms).
pub const DEFAULT_ORPHAN_IDLE: Duration = Duration::from_secs(900);

/// How often the watchdog looks.
pub const POLL: Duration = Duration::from_secs(1);

/// What the PID file holds, as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub pid: u32,
    /// The file's other fields.
    pub fields: Value,
}

impl Record {
    /// This process, as `running` serves it. The address is the one bound (`running.addr()`), never
    /// the one asked for: a range binds one of its ports.
    pub fn of(running: &Running) -> Record {
        Record::this(json!({
            "addr": running.addr().to_string(),
            "url": running.url(),
            "token_file": running.token_file().map(|p| p.display().to_string()),
        }))
    }

    /// This process serving the API (`simee serve`) on `socket`.
    pub fn of_socket(socket: &Path) -> Record {
        Record::this(json!({"build": sim_api::identity()["build"], "socket": socket.display().to_string()}))
    }

    /// This process, its version and state directory as `identity` says them, and `fields`.
    fn this(mut fields: Value) -> Record {
        for key in ["version", "state_dir"] {
            fields[key] = sim_api::identity()[key].clone();
        }
        Record { pid: std::process::id(), fields }
    }

    fn to_json(&self) -> Value {
        let mut record = self.fields.clone();
        record["pid"] = json!(self.pid);
        record
    }
}

/// The PID in a PID file's text, `None` for text that isn't a record.
fn pid_in(text: &str) -> Option<u32> {
    serde_json::from_str::<Value>(text).ok()?.get("pid")?.as_u64()?.try_into().ok()
}

/// A written PID file. Dropping it removes the file, if it is still this process's.
#[derive(Debug)]
pub struct PidFile {
    path: PathBuf,
    pid: u32,
}

impl PidFile {
    /// Writes `record` to `path`: to a temporary name, then renamed over it (atomic), mode 0600. A
    /// file left by a PID that is gone (`alive` says so) or that isn't a record is replaced; one
    /// whose PID is alive and isn't this process's is refused.
    pub fn write(path: &Path, record: &Record, alive: impl Fn(u32) -> bool) -> io::Result<PidFile> {
        if let Some(pid) = std::fs::read_to_string(path).ok().as_deref().and_then(pid_in)
            && pid != record.pid
            && alive(pid)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} names process {pid}, which is running: stop it first, or give --pid-file another path", path.display()),
            ));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = path.with_file_name(format!(".{name}.{}.tmp", record.pid));
        let written = (|| {
            // A leftover of a crashed run of this PID is ours to clear; a planted link goes with it.
            let _ = std::fs::remove_file(&temp);
            let mut file = create_private(&temp)?;
            writeln!(file, "{}", record.to_json())?;
            file.sync_all()?;
            std::fs::rename(&temp, path)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(io::Error::new(e.kind(), format!("cannot write {}: {e}", path.display())));
        }
        Ok(PidFile { path: path.to_path_buf(), pid: record.pid })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the file if it still names this process (another daemon's replacement stays).
    pub fn remove(&self) {
        remove_if_ours(&self.path, self.pid);
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        self.remove();
    }
}

fn remove_if_ours(path: &Path, pid: u32) {
    if std::fs::read_to_string(path).ok().as_deref().and_then(pid_in) == Some(pid) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // A fresh file, never a link: the name is predictable (`.NAME.PID.tmp`), so one planted there fails.
    std::fs::OpenOptions::new().write(true).create_new(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(path)
}

/// The PID file the process shuts down with: the signal drain's exit doesn't run destructors.
static REGISTERED: Mutex<Option<(PathBuf, u32)>> = Mutex::new(None);

/// Names the PID file [`remove_registered`] removes.
pub fn register(file: &PidFile) {
    *REGISTERED.lock().unwrap_or_else(|e| e.into_inner()) = Some((file.path.clone(), file.pid));
}

/// Removes the registered PID file, if any, and the live session tokens' files: the shutdown calls it
/// before it exits.
pub fn remove_registered() {
    crate::scope::remove_files();
    remove_registered_pid_file();
}

fn remove_registered_pid_file() {
    if let Some((path, pid)) = REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        remove_if_ours(&path, pid);
    }
}

/// Whether process `pid` exists (`kill(pid, 0)`; a process another user owns counts as alive).
#[cfg(unix)]
pub fn process_alive(pid: u32) -> io::Result<bool> {
    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};
    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{pid} is not a process id")))?;
    match test_kill_process(pid) {
        Ok(()) | Err(Errno::PERM) => Ok(true),
        Err(Errno::SRCH) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Where there is no `kill(pid, 0)`: said, not guessed.
#[cfg(not(unix))]
pub fn process_alive(_pid: u32) -> io::Result<bool> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "--launcher-pid needs a process liveness check, which isn't implemented on Windows yet"))
}

/// Why the watchdog ended the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The launcher is gone and no session has been open for the idle window.
    Orphaned,
    /// The PID file was removed.
    PidFileGone,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reason::Orphaned => f.write_str("the launcher is gone and no session is open"),
            Reason::PidFileGone => f.write_str("the PID file was removed"),
        }
    }
}

/// The watchdog's decision, with no clock or process of its own.
#[derive(Debug)]
pub struct Watchdog {
    idle: Duration,
    /// Since when the launcher has been gone with no session open.
    quiet_since: Option<Instant>,
}

impl Watchdog {
    pub fn new(idle: Duration) -> Watchdog {
        Watchdog { idle, quiet_since: None }
    }

    /// One look at `now`. The launcher alive, or any session open, restarts the idle window.
    pub fn tick(&mut self, now: Instant, launcher_alive: bool, sessions: usize, pid_file_present: bool) -> Option<Reason> {
        if !pid_file_present {
            return Some(Reason::PidFileGone);
        }
        if launcher_alive || sessions > 0 {
            self.quiet_since = None;
            return None;
        }
        let since = *self.quiet_since.get_or_insert(now);
        (now.saturating_duration_since(since) >= self.idle).then_some(Reason::Orphaned)
    }
}

/// What the watchdog thread looks at.
pub struct Watch {
    /// Whether the launcher is alive; `None` watches only the PID file.
    pub launcher_alive: Option<Box<dyn Fn() -> bool + Send>>,
    /// How many sessions are open.
    pub sessions: Box<dyn Fn() -> usize + Send>,
    /// The PID file whose removal, or replacement by another process's, ends the server.
    pub pid_file: Option<PathBuf>,
    pub idle: Duration,
    pub poll: Duration,
}

/// Starts the watchdog thread; it calls `end` once, with why, and stops.
pub fn spawn(watch: Watch, end: impl FnOnce(Reason) + Send + 'static) -> io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("simee-watchdog".into()).spawn(move || {
        let mut dog = Watchdog::new(watch.idle);
        loop {
            std::thread::sleep(watch.poll);
            let alive = watch.launcher_alive.as_ref().is_none_or(|f| f());
            // Gone, or replaced by another daemon's (two raced for the name): not ours any more.
            let present = watch
                .pid_file
                .as_ref()
                .is_none_or(|p| std::fs::read_to_string(p).ok().as_deref().and_then(pid_in) == Some(std::process::id()));
            if let Some(reason) = dog.tick(Instant::now(), alive, (watch.sessions)(), present) {
                return end(reason);
            }
        }
    })
}

#[cfg(test)]
mod tests;
