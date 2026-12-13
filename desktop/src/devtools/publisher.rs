//! The thread that hands the panels' snapshots to the API: it writes
//! `<state dir>/devtools/host.json` (`sim_core::devtools_store`) a moment after the ring changes
//! and every few seconds besides, so the file says the host is alive. It is the window's neither
//! thread nor waker: a busy log costs a file write a second, a quiet one a write every five.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use sim_core::devtools_store;

/// How long the thread waits for a change before it writes anyway.
const HEARTBEAT: Duration = Duration::from_secs(5);

/// The least time between two writes.
const SPACING: Duration = Duration::from_secs(1);

struct Signal {
    changed: Mutex<bool>,
    cv: Condvar,
}

static SIGNAL: OnceLock<Signal> = OnceLock::new();

/// Says the ring changed. Free until [`start`] has run.
pub fn dirty() {
    if let Some(sig) = SIGNAL.get() {
        *sig.changed.lock().unwrap_or_else(|e| e.into_inner()) = true;
        sig.cv.notify_one();
    }
}

/// The panels' snapshots that need no window: the Console's from its ring, the Actions' from its
/// ring, and the State's as the open host last saw it (none before it has been opened).
fn snapshots() -> Vec<(&'static str, serde_json::Value)> {
    let mut out = vec![
        ("console", devtools_store::console_snapshot(&super::ring())),
        ("actions", super::actions::log().snapshot(sim_core::devtools_actions::MAX_ENTRIES)),
    ];
    if let Some(tree) = super::lock(&super::state::PUBLISHED).clone() {
        out.push(("state", serde_json::json!({"panel": "state", "version": sim_core::devtools::SNAPSHOT_VERSION, "tree": tree})));
    }
    if let Some(snapshot) = super::lock(&super::elements::PUBLISHED).clone() {
        out.push(("elements", snapshot));
    }
    out
}

/// Starts the thread, once, writing into `dir`.
pub fn start(dir: PathBuf) {
    if SIGNAL.set(Signal { changed: Mutex::new(true), cv: Condvar::new() }).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name(super::MARKER.to_owned()).spawn(move || {
        let Some(sig) = SIGNAL.get() else { return };
        loop {
            {
                let mut changed = sig.changed.lock().unwrap_or_else(|e| e.into_inner());
                if !*changed {
                    changed = sig.cv.wait_timeout(changed, HEARTBEAT).unwrap_or_else(|e| e.into_inner()).0;
                }
                *changed = false;
            }
            let panels = snapshots();
            if let Err(e) = devtools_store::publish(&dir, std::process::id(), super::now_ms(), &panels) {
                eprintln!("simee-desktop: devtools: {e}");
            }
            std::thread::sleep(SPACING);
        }
    });
    if let Err(e) = spawned {
        eprintln!("simee-desktop: devtools: the publisher didn't start: {e}");
    }
}

/// One write, now: what the thread does each time, for the tests.
#[cfg(test)]
pub fn write_now(dir: &std::path::Path) -> Result<(), String> {
    devtools_store::publish(dir, std::process::id(), super::now_ms(), &snapshots())
}
