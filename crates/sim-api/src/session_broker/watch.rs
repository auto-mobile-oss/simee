//! The scan that releases broker sessions on time (#5119): every 2 s while any is open, in each
//! long-lived process (`simee serve`, `simee mcp`, the desktop), whoever opened it. With none open a
//! scan is one `stat` every 30 s, which finds sessions other processes open; one opened or used here
//! is seen at once.
//!
//! A one-shot process scans only while it has a call in a session, to date that call and keep its
//! device lease: it could exit halfway through a release, so it leaves those to others.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, SystemTime};

use sim_core::broker::liveness::{SCAN_MS, Watch, lapse};

use super::live::Keep;
use super::{Record, State, Store, host, recover, unix_now_ms};
use crate::methods::Session;

/// How long a scan that found no open session waits before the next.
const REST: Duration = Duration::from_secs(30);

/// Since when this process has scanned without a break; 0: it doesn't scan.
#[cfg(not(test))]
mod since {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SINCE: AtomicU64 = AtomicU64::new(0);

    pub fn get() -> u64 {
        SINCE.load(Ordering::Relaxed)
    }

    pub fn set(at: u64) {
        SINCE.store(at, Ordering::Relaxed);
    }
}

/// Each test's own: the process's would mix their clocks.
#[cfg(test)]
pub(super) mod since {
    use std::cell::Cell;

    thread_local! {
        static SINCE: Cell<u64> = const { Cell::new(0) };
    }

    pub fn get() -> u64 {
        SINCE.with(Cell::get)
    }

    pub fn set(at: u64) {
        SINCE.with(|s| s.set(at));
    }
}

/// Since when this process has watched the sessions; none when it doesn't.
pub(super) fn since() -> Option<u64> {
    Some(since::get()).filter(|at| *at > 0)
}

/// What a scan found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub open: usize,
    /// A session's time is up, and no call is in flight in it.
    pub lapsed: bool,
}

/// The scans of one process.
pub(super) struct Scans {
    watch: Watch,
    /// The open sessions, and the date and size of the store they were read from.
    known: Option<((SystemTime, u64), Vec<Record>)>,
}

impl Scans {
    pub fn new(now: u64) -> Scans {
        Scans { watch: Watch::new(now), known: None }
    }

    /// Reads the store only when it changed since the last scan.
    fn open_sessions(&mut self, store: &Store) -> Result<&[Record], String> {
        let Ok(meta) = std::fs::metadata(&store.path) else {
            self.known = None;
            return Ok(&[]);
        };
        let stamp = (meta.modified().map_err(|e| e.to_string())?, meta.len());
        if self.known.as_ref().is_none_or(|(at, _)| *at != stamp) {
            let open = store.read()?.into_iter().filter(|r| r.state == State::Open).collect();
            self.known = Some((stamp, open));
        }
        Ok(self.known.as_ref().map_or(&[], |(_, open)| open))
    }

    /// One scan: dates the calls in flight here, and says whether a session is due for release.
    pub fn scan(&mut self, store: &Store, now: u64, keep: Keep<'_>) -> Result<Found, String> {
        self.watch.scan(now);
        let since = self.watch.since();
        since::set(since);
        store.live.tend_calls(now, keep);
        let open = self.open_sessions(store)?;
        let due = |r: &&Record| lapse(r.rules, store.seen(r), Some(since), now).is_some();
        // One that another process is releasing isn't due here.
        let lapsed = open.iter().filter(due).any(|r| store.live.seen(&r.session).is_none() || store.live.claim(&r.session).is_some());
        Ok(Found { open: open.len(), lapsed })
    }
}

/// Set while the scans rest, so [`start`] wakes them.
static RESTING: AtomicBool = AtomicBool::new(false);

/// Starts this process's scans, once, and wakes them if they rest: a session is in use here.
pub(super) fn start() {
    static SCANNER: OnceLock<Option<Thread>> = OnceLock::new();
    if cfg!(test) {
        return;
    }
    let thread =
        SCANNER.get_or_init(|| std::thread::Builder::new().name("simee-sessions".into()).spawn(run).ok().map(|h| h.thread().clone()));
    if RESTING.swap(false, Ordering::SeqCst)
        && let Some(thread) = thread
    {
        thread.unpark();
    }
}

fn run() {
    let mut scans = Scans::new(unix_now_ms());
    let mut releasing: Option<JoinHandle<()>> = None;
    loop {
        // Set before the store is read: a session opened after that wakes the scans.
        RESTING.store(true, Ordering::SeqCst);
        let Some(state) = crate::state_dir() else { return };
        let store = Store::new(&state);
        let now = unix_now_ms();
        let found = scans.scan(&store, now, &crate::lease::keep_session);
        let none = found.as_ref().is_ok_and(|f| f.open == 0);
        // While this process shuts down it refuses the heartbeats itself: nobody is gone for that.
        let due = found.is_ok_and(|f| f.lapsed) && crate::long_lived() && !crate::shutdown::shutting_down();
        // On a thread of its own: a reset can take minutes, and the scans go on meanwhile.
        if due && releasing.as_ref().is_none_or(JoinHandle::is_finished) {
            let release = move || release(&state, now);
            releasing = std::thread::Builder::new().name("simee-session-end".into()).spawn(release).ok();
        }
        if none {
            std::thread::park_timeout(REST);
        } else {
            RESTING.store(false, Ordering::SeqCst);
            std::thread::park_timeout(Duration::from_millis(SCAN_MS));
        }
    }
}

/// Releases the sessions that are due at `now`. A failure is tried again at the next scan, and
/// logged when it isn't the one before.
fn release(state: &Path, now: u64) {
    static SAID: Mutex<String> = Mutex::new(String::new());
    let failed = recover(&mut Session::default(), &Store::new(state), &mut host::Configured::load(state), now).err().unwrap_or_default();
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    if !failed.is_empty() && *said != failed {
        sim_core::serve_log::warn("sim_api", &format!("simee: releasing sessions: {failed}"));
    }
    *said = failed;
}
