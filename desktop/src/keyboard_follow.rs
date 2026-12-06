//! The iOS devices a window drives type the host's keyboard layout (#1244): a German Mac's `z`
//! types `z` on the device. Connecting a device asks the API's `keyboard_layout {layout: "host"}`
//! (the Mac's current input source, mapped by `sim_core::keyboard_layout`), and letting the last
//! window on it go asks `restore`; which call is owed when is `sim_core::keyboard_layout::HostFollow`.
//! Each call takes seconds (the device's keyboard switch settles), so they run in order on one
//! thread of their own, never on the UI thread. Quitting restores every device still followed,
//! waiting at most [`QUIT_WAIT`]. `SIMEE_FOLLOW_HOST_KEYBOARD=0` keeps each device's own layout.

// Elsewhere no window connects an iOS device, so only `quit` (with nothing to restore) runs.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use sim_core::keyboard_layout::{HostFollow, RESTORE};

/// How long quitting waits for the restores still owed: one restore's switch and settle twice
/// over (`sim_core::keyboard_layout::SETTLE`), with room for a set still running.
pub const QUIT_WAIT: Duration = Duration::from_secs(10);

enum Job {
    Attach(String),
    Detach(String),
    Quit(Sender<()>),
}

/// The thread that makes the calls, and the queue to it.
pub struct Follower {
    tx: Sender<Job>,
}

impl Follower {
    /// Starts the thread; `make` runs on it and gives the call `keyboard_layout {device, layout}`.
    pub fn start<M, C>(make: M) -> Option<Self>
    where
        M: FnOnce() -> C + Send + 'static,
        C: FnMut(&str, &str) -> Result<(), String>,
    {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("simee-keyboard-layout".into())
            .spawn(move || serve(&rx, make()))
            .map_err(|e| eprintln!("keyboard layout: no thread to follow the host's layout: {e}"))
            .ok()?;
        Some(Self { tx })
    }

    pub fn attach(&self, udid: &str) {
        self.tx.send(Job::Attach(udid.to_owned())).ok();
    }

    pub fn detach(&self, udid: &str) {
        self.tx.send(Job::Detach(udid.to_owned())).ok();
    }

    /// Restores every device still followed, waiting at most `wait`; false when it ran out.
    pub fn quit(&self, wait: Duration) -> bool {
        let (done, rx) = channel();
        self.tx.send(Job::Quit(done)).is_ok() && rx.recv_timeout(wait).is_ok()
    }
}

/// Runs the jobs in the order they came, each call's failure printed and the job after it run.
fn serve(rx: &Receiver<Job>, mut call: impl FnMut(&str, &str) -> Result<(), String>) {
    let mut follow = HostFollow::default();
    let mut run = |udid: &str, layout: &str| {
        let r = call(udid, layout);
        if let Err(e) = &r {
            eprintln!("keyboard layout {layout} on {udid}: {e}");
        }
        r.is_ok()
    };
    for job in rx {
        match job {
            Job::Attach(udid) => {
                if let Some(layout) = follow.attach(&udid) {
                    let worked = run(&udid, layout);
                    follow.followed(&udid, worked);
                }
            }
            Job::Detach(udid) => {
                if let Some(layout) = follow.detach(&udid) {
                    run(&udid, layout);
                }
            }
            Job::Quit(done) => {
                for udid in follow.quit() {
                    run(&udid, RESTORE);
                }
                done.send(()).ok();
            }
        }
    }
}

/// Whether the environment opts out (`SIMEE_FOLLOW_HOST_KEYBOARD=0`, `false` or `off`).
fn opted_out(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// The process's follower over the API, started by the first device connected.
static FOLLOWER: OnceLock<Option<Follower>> = OnceLock::new();

/// [`FOLLOWER`], started on first use; none when opted out.
fn global() -> Option<&'static Follower> {
    FOLLOWER
        .get_or_init(|| {
            if opted_out(std::env::var("SIMEE_FOLLOW_HOST_KEYBOARD").ok().as_deref()) {
                return None;
            }
            Follower::start(|| {
                let mut session = sim_api::Session::default();
                move |udid: &str, layout: &str| {
                    let params = serde_json::json!({"device": udid, "layout": layout});
                    sim_api::call_method(&mut session, "keyboard_layout", &params).map(drop)
                }
            })
        })
        .as_ref()
}

/// A window started driving the iOS device `udid`.
pub fn attach(udid: &str) {
    if let Some(f) = global() {
        f.attach(udid);
    }
}

/// A window let the iOS device `udid` go.
pub fn detach(udid: &str) {
    if let Some(f) = global() {
        f.detach(udid);
    }
}

/// The app is quitting: puts back each followed device's layout (at most [`QUIT_WAIT`]).
pub fn quit() {
    // A follower no device started has followed nothing: quitting doesn't start one.
    if let Some(Some(f)) = FOLLOWER.get()
        && !f.quit(QUIT_WAIT)
    {
        eprintln!(
            "keyboard layout: quit before every device's layout was restored; `keyboard_layout {{layout: \"restore\"}}` puts one back"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    fn follower(refuse: &'static [&'static str]) -> (Follower, Calls) {
        let calls = Calls::default();
        let seen = calls.clone();
        let f = Follower::start(move || {
            move |udid: &str, layout: &str| {
                seen.lock().unwrap().push((udid.to_owned(), layout.to_owned()));
                if layout == sim_core::keyboard_layout::FOLLOW_HOST && refuse.contains(&udid) { Err("refused".into()) } else { Ok(()) }
            }
        })
        .expect("thread");
        (f, calls)
    }

    fn pairs(calls: &Calls) -> Vec<(String, String)> {
        calls.lock().unwrap().clone()
    }

    fn p(udid: &str, layout: &str) -> (String, String) {
        (udid.to_owned(), layout.to_owned())
    }

    #[test]
    fn a_connected_device_follows_the_host_and_is_restored_when_let_go() {
        let (f, calls) = follower(&[]);
        f.attach("A");
        f.attach("A");
        f.detach("A");
        f.detach("A");
        assert!(f.quit(Duration::from_secs(5)));
        assert_eq!(pairs(&calls), [p("A", "host"), p("A", "restore")]);
    }

    #[test]
    fn quitting_restores_the_devices_still_shown_and_skips_refused_ones() {
        let (f, calls) = follower(&["B"]);
        f.attach("A");
        f.attach("B");
        assert!(f.quit(Duration::from_secs(5)));
        assert_eq!(pairs(&calls), [p("A", "host"), p("B", "host"), p("A", "restore")]);
        // A device let go of after the quit is owed nothing.
        f.detach("A");
        assert!(f.quit(Duration::from_secs(5)));
        assert_eq!(pairs(&calls).len(), 3);
    }

    #[test]
    fn the_opt_out_takes_the_usual_off_words() {
        for v in ["0", "false", " OFF ", "no"] {
            assert!(opted_out(Some(v)), "{v}");
        }
        for v in [None, Some("1"), Some(""), Some("yes")] {
            assert!(!opted_out(v), "{v:?}");
        }
    }
}
