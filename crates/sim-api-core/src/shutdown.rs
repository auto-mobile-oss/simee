//! Shutting down on SIGINT and SIGTERM (#388): `simee serve`, `simee mcp`.
//!
//! [`watch`] puts `signal-hook`'s iterator on a thread of its own: the signal handler only writes
//! to signal-hook's self-pipe, and that thread does the rest. The first signal marks the process
//! shutting down, so [`crate::progress::call_canceled`] is true from then on and a call in flight stops at
//! its next safe point, and runs the server's own shutdown on another thread. A second signal
//! exits at once, removing the sockets the process serves on the way out. Either way the process
//! exits with 128 + the signal: 130 for SIGINT, 143 for SIGTERM.
//!
//! Nothing here shuts down a device the process didn't start, but a shutdown does reach devices
//! it did: a call canceled at a safe point undoes what it made itself (a `create` or `clone` that
//! finishes during the drain is deleted; a `boot` waiting for admission boots nothing). And a
//! Ctrl-C at a terminal goes to the whole process group, so the Android emulators `serve` started
//! (its children) get the SIGINT too, and power off.

use sim_core::hostfs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use signal_hook::consts::{SIGINT, SIGTERM};

/// What a call that the shutdown canceled, or never ran, answers (its own error follows, if any).
pub const SHUTTING_DOWN: &str = "canceled: server shutting down";

/// The signal that started the shutdown; 0 while none has.
static SIGNAL: AtomicI32 = AtomicI32::new(0);

/// The sockets this process serves on (`serve`'s, the camera feeds'): removed however the process
/// exits, unless another server has replaced the file since.
static SOCKETS: Mutex<Vec<Bound>> = Mutex::new(Vec::new());

/// A socket file as this process bound it: its path, and the device and inode the path named
/// then. It is removed only while the path still names that same file, so a successor server's
/// socket at the path is left alone. Its owner keeps the listener open until the file is removed:
/// a socket still bound keeps its inode, so no new file can be given the same number meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bound {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Bound {
    /// The file at `path` now.
    fn of(path: &Path) -> Option<Bound> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(Bound { path: path.to_owned(), dev: meta.dev(), ino: meta.ino() })
    }

    /// Removes the file, if the path still names it.
    fn remove(&self) {
        if Bound::of(&self.path).as_ref() == Some(self) {
            std::fs::remove_file(&self.path).ok();
        }
    }
}

/// Calls running on the API server's connections; [`IDLE`] is told when one ends.
static IN_FLIGHT: Mutex<usize> = Mutex::new(0);
static IDLE: Condvar = Condvar::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The signal that started this process's shutdown, once one has.
pub fn signal() -> Option<i32> {
    match SIGNAL.load(Ordering::SeqCst) {
        0 => None,
        sig => Some(sig),
    }
}

/// Marks the process shutting down for `sig` without a signal (the orphan watchdog's SIGTERM),
/// so calls in flight cancel and a drain already running isn't started twice. False when a
/// shutdown had begun: the caller leaves it to that one.
pub fn begin(sig: i32) -> bool {
    SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// Shuts this process down as a SIGTERM does, through its own [`watch`] (the orphan watchdog of
/// `simee serve`). Nothing when a shutdown had begun: a second signal would cut its drain short.
#[cfg(unix)]
pub fn terminate() {
    if !shutting_down() {
        let _ = signal_hook::low_level::raise(SIGTERM);
    }
}

/// [`terminate`] where there are no signals, so no drain: exits at once.
#[cfg(not(unix))]
pub fn terminate() {
    exit(15)
}

/// Whether this process is shutting down (a SIGINT or SIGTERM arrived).
pub fn shutting_down() -> bool {
    signal().is_some()
}

/// The exit code for a process a signal stopped: 128 + its number (130 SIGINT, 143 SIGTERM).
pub fn exit_code(sig: i32) -> i32 {
    128 + sig
}

/// The signal's name, for the lines a shutdown prints.
#[cfg(unix)]
fn name(sig: i32) -> &'static str {
    match sig {
        SIGINT => "SIGINT",
        SIGTERM => "SIGTERM",
        _ => "signal",
    }
}

/// Watches SIGINT and SIGTERM from now on. The first marks the process shutting down and runs
/// `first` (the server's shutdown, which exits or ends the server) on a thread of its own, so
/// the watch goes on; a second exits at once, with [`exit_code`] of it, after removing the
/// sockets `remove_on_exit` names. Call it once per process.
#[cfg(unix)]
pub fn watch(first: impl FnOnce(i32) + Send + 'static) -> std::io::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM])?;
    std::thread::Builder::new().name("simee-signals".into()).spawn(move || {
        let mut first = Some(first);
        for sig in signals.forever() {
            let Some(shutdown) = first.take() else {
                sim_core::serve_log::info("simee", &format!("simee: a second {}: exiting now", name(sig)));
                hard_exit(sig);
            };
            SIGNAL.store(sig, Ordering::SeqCst);
            sim_core::serve_log::info("simee", &format!("simee: {}: shutting down (a second Ctrl-C or SIGTERM exits at once)", name(sig)));
            if let Err(e) = std::thread::Builder::new().name("simee-shutdown".into()).spawn(move || shutdown(sig)) {
                sim_core::serve_log::info("simee", &format!("simee: cannot start the shutdown ({e}): exiting now"));
                hard_exit(sig);
            }
        }
    })?;
    Ok(())
}

/// Runs `reload` at each SIGHUP from now on, on a thread of its own (`--config`'s reload, #4280).
/// Without this call a SIGHUP ends the process, as ever.
#[cfg(unix)]
pub fn on_hangup(mut reload: impl FnMut() + Send + 'static) -> std::io::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGHUP])?;
    std::thread::Builder::new().name("simee-hangup".into()).spawn(move || signals.forever().for_each(|_| reload()))?;
    Ok(())
}

/// [`on_hangup`] where there are no signals: never called.
#[cfg(not(unix))]
pub fn on_hangup(_reload: impl FnMut() + Send + 'static) -> std::io::Result<()> {
    Ok(())
}

/// [`exit`] for a stuck shutdown: first stops the setup step running, if any (SIGTERM, then
/// SIGKILL to its group, which is its own and so never got the terminal's Ctrl-C), so it isn't
/// orphaned beside the next run. Nothing here allocates.
#[cfg(unix)]
fn hard_exit(sig: i32) -> ! {
    if let Some(stop) = HARD_EXIT.get() {
        stop();
    }
    exit(sig)
}

/// What a hard exit runs before it exits: stops the setup step running, which `simee-api` owns
/// ([`on_hard_exit`]).
#[cfg(unix)]
static HARD_EXIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Names what a second signal's hard exit runs first (the first call wins): it must not allocate.
/// A seam so this crate needs no more than the signals: the step lives where the setup does.
#[cfg(unix)]
pub fn on_hard_exit(stop: fn()) {
    let _ = HARD_EXIT.set(stop);
}

/// [`on_hard_exit`] where there are no signals.
#[cfg(not(unix))]
pub fn on_hard_exit(_stop: fn()) {}

/// Windows has no signals, and its console events aren't watched yet (#245): nothing is watched,
/// and `serve` and `mcp` shut down by the process being stopped (Ctrl-C ends it at once, with no
/// drain). It succeeds so that `simee mcp` starts there, as it must to be used at all.
#[cfg(not(unix))]
pub fn watch(_first: impl FnOnce(i32) + Send + 'static) -> std::io::Result<()> {
    Ok(())
}

/// Exits the process a signal stopped, with [`exit_code`] of it, removing its sockets first
/// (`simee mcp`'s shutdown, and a second signal's).
pub fn exit(sig: i32) -> ! {
    remove_sockets();
    std::process::exit(exit_code(sig))
}

/// Removes `path`, the socket this process just bound, when the process shuts down
/// ([`remove_sockets`]). The caller keeps its listener open until then.
pub fn remove_on_exit(path: &Path) {
    if let Some(bound) = Bound::of(path) {
        let mut sockets = lock(&SOCKETS);
        sockets.retain(|b| b.path != bound.path);
        sockets.push(bound);
    }
}

/// Forgets `path`: its socket was closed and removed by its owner (a camera feed that stopped).
pub fn forget(path: &Path) {
    lock(&SOCKETS).retain(|b| b.path != path);
}

/// Whether a shutdown would remove the socket at `path`.
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn removes(path: &Path) -> bool {
    lock(&SOCKETS).iter().any(|b| b.path == path)
}

/// Removes every socket [`remove_on_exit`] named that is still the file this process bound.
pub fn remove_sockets() {
    for bound in lock(&SOCKETS).drain(..) {
        bound.remove();
    }
}

/// A call running on a server connection: counted until it is dropped (after its reply is sent).
pub struct Call(());

impl Drop for Call {
    fn drop(&mut self) {
        let mut n = lock(&IN_FLIGHT);
        *n = n.saturating_sub(1);
        if *n == 0 {
            IDLE.notify_all();
        }
    }
}

/// Counts a call about to run; `None` once the process is shutting down: the call isn't run.
pub fn enter() -> Option<Call> {
    let mut n = lock(&IN_FLIGHT);
    if shutting_down() {
        return None;
    }
    *n += 1;
    Some(Call(()))
}

/// How many calls are running.
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn in_flight() -> usize {
    *lock(&IN_FLIGHT)
}

/// Waits up to `limit` for the calls running to end; whether they all did.
#[cfg(unix)]
pub fn drain(limit: Duration) -> bool {
    let until = Instant::now() + limit;
    let mut n = lock(&IN_FLIGHT);
    while *n > 0 {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        n = IDLE.wait_timeout(n, left).unwrap_or_else(PoisonError::into_inner).0;
    }
    true
}

/// A call's outcome, saying so when the shutdown canceled it: an error that ends a call once the
/// process is shutting down is the shutdown's.
pub fn outcome(result: Result<serde_json::Value, String>) -> Result<serde_json::Value, String> {
    match result {
        Err(e) if shutting_down() => Err(format!("{SHUTTING_DOWN} ({e})")),
        r => r,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_socket_is_removed_only_while_its_path_names_the_file_bound() {
        let dir = sim_core::scratch::Scratch::short("sd-bound");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let bound = Bound::of(&path).expect("stat");
        // The same inode number on another device, or another inode on this one: not this file.
        let other_dev = Bound { dev: bound.dev.wrapping_add(1), ..bound.clone() };
        let other_ino = Bound { ino: bound.ino.wrapping_add(1), ..bound.clone() };
        other_dev.remove();
        other_ino.remove();
        assert!(path.exists(), "a different file is left alone");
        bound.remove();
        assert!(!path.exists(), "the file bound is removed");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_signal_exits_with_128_plus_its_number() {
        assert_eq!((exit_code(SIGINT), exit_code(SIGTERM)), (130, 143));
        assert_eq!((name(SIGINT), name(SIGTERM)), ("SIGINT", "SIGTERM"));
    }
}
