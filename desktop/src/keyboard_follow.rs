//! The iOS devices a window drives type the host's keyboard layout (#1244): a German Mac's `z`
//! types `z` on the device. Connecting a device reads its keyboards (`keyboard_layout`'s
//! `restore_to`) and asks `keyboard_layout {layout: "host", save: false}` (the Mac's current input
//! source, mapped by `sim_core::keyboard_layout`); letting the last window on it go asks `restore`
//! with what that read answered, so the device gets back what it had when the window took it, and
//! the saved state a plain `restore` (the CLI's) reads is never touched. Which call is owed when is
//! `sim_core::keyboard_layout::HostFollow`.
//!
//! Each call takes seconds (the device's keyboard switch settles), so each device's calls run in
//! order on a thread of its own, never on the UI thread, and devices run side by side. A shutdown
//! or restart restores the device first, even with a window still on it ([`restore_before_stop`], at most [`STOP_WAIT`]); quitting
//! restores every device still followed at once, waiting at most [`QUIT_WAIT`] for all of them.
//! `SIMEE_FOLLOW_HOST_KEYBOARD=0` keeps each device's own layout.

// Elsewhere no window connects an iOS device, so only `quit` and `settle` (with nothing to do) run.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::keyboard_layout::{FOLLOW_HOST, HostFollow, RESTORE};

/// How long quitting waits for the restores still owed, all devices together (they run side by
/// side): one restore's switch and settle twice over (`sim_core::keyboard_layout::SETTLE`), with
/// room for a set still running.
pub const QUIT_WAIT: Duration = Duration::from_secs(10);

/// How long a shutdown or restart waits for the device's calls before it stops the device: a set
/// still running (up to about 7 s when it writes twice) and then the restore (about 4.5 s).
pub const STOP_WAIT: Duration = Duration::from_secs(15);

/// One `keyboard_layout` call: its parameters (with `device`) in, its answer out.
pub type Call = Box<dyn FnMut(&Value) -> Result<Value, String>>;

enum Job {
    Attach,
    Detach,
    /// Answers once every job before it ran.
    #[cfg(test)]
    Settle(Sender<()>),
    /// Restores what is owed now, while windows may still hold the device, then answers.
    Release(Sender<()>),
    /// Restores what is owed, then answers with the device.
    Quit(Sender<String>),
}

/// The threads that make the calls, one a device, and the queues to them.
pub struct Follower {
    make: Arc<dyn Fn() -> Call + Send + Sync>,
    workers: Mutex<BTreeMap<String, Sender<Job>>>,
}

impl Follower {
    /// `make` gives each device's thread its call (`keyboard_layout` with the given parameters).
    pub fn new(make: impl Fn() -> Call + Send + Sync + 'static) -> Self {
        Self { make: Arc::new(make), workers: Mutex::default() }
    }

    /// Queues `job` on `udid`'s thread, started when `start` and it has none; whether it went.
    fn send(&self, udid: &str, job: Job, start: bool) -> bool {
        let mut workers = self.workers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !workers.contains_key(udid) {
            if !start {
                return false;
            }
            let (tx, rx) = channel();
            let make = self.make.clone();
            let device = udid.to_owned();
            let spawned = std::thread::Builder::new().name("simee-keyboard-layout".into()).spawn(move || serve(&device, &rx, make()));
            if let Err(e) = spawned {
                eprintln!("keyboard layout: no thread to follow the host's layout on {udid}: {e}");
                return false;
            }
            workers.insert(udid.to_owned(), tx);
        }
        workers.get(udid).is_some_and(|tx| tx.send(job).is_ok())
    }

    pub fn attach(&self, udid: &str) {
        self.send(udid, Job::Attach, true);
    }

    pub fn detach(&self, udid: &str) {
        self.send(udid, Job::Detach, false);
    }

    /// Waits at most `wait` for every call queued for `udid` (its restore, when it was let go);
    /// false when it ran out.
    #[cfg(test)]
    pub fn settle(&self, udid: &str, wait: Duration) -> bool {
        let (done, rx) = channel();
        !self.send(udid, Job::Settle(done), false) || rx.recv_timeout(wait).is_ok()
    }

    /// The device is about to stop: restores what it is owed now, even with windows still holding
    /// it (they restore nothing more), waiting at most `wait`; false when it ran out. A device not
    /// followed returns at once; a restore that fails stays owed.
    pub fn restore_before_stop(&self, udid: &str, wait: Duration) -> bool {
        let (done, rx) = channel();
        !self.send(udid, Job::Release(done), false) || rx.recv_timeout(wait).is_ok()
    }

    /// Restores every device still followed, all at once, waiting at most `wait` for all of them:
    /// the devices not done in time, which keep the host's layout.
    pub fn quit(&self, wait: Duration) -> Vec<String> {
        let (done, rx) = channel();
        let udids: Vec<String> = self.workers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keys().cloned().collect();
        let mut left: Vec<String> = udids.into_iter().filter(|u| self.send(u, Job::Quit(done.clone()), false)).collect();
        drop(done);
        let deadline = Instant::now() + wait;
        while !left.is_empty() {
            let Ok(udid) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) else { break };
            left.retain(|u| *u != udid);
        }
        left
    }
}

/// The device's keyboards as a read answers them, for a restore to put back (`restore_to`).
fn read_state(call: &mut Call, udid: &str) -> Result<Value, String> {
    let answer = call(&json!({"device": udid}))?;
    answer.get("restore_to").filter(|v| v.is_object()).cloned().ok_or_else(|| "the read answered no `restore_to`".to_owned())
}

/// Runs `udid`'s jobs in the order they came, each call's failure printed and the job after it run.
fn serve(udid: &str, rx: &Receiver<Job>, mut call: Call) {
    let mut follow = HostFollow::<Value>::default();
    let say = |what: &str, e: &str| eprintln!("keyboard layout {what} on {udid}: {e}");
    for job in rx {
        match job {
            Job::Attach => {
                if follow.attach(udid).is_none() {
                    continue;
                }
                // A device still owed a restore types the host's layout already: keep what it had.
                let state = match follow.owed(udid).cloned() {
                    Some(state) => state,
                    None => match read_state(&mut call, udid) {
                        Ok(state) => state,
                        Err(e) => {
                            // Unread, it couldn't be put back: leave it as it is.
                            say("read", &e);
                            continue;
                        }
                    },
                };
                let set = call(&json!({"device": udid, "layout": FOLLOW_HOST, "save": false}));
                let changed = match set {
                    Ok(_) => true,
                    Err(e) => {
                        say(FOLLOW_HOST, &e);
                        // A failed set may have written some keys or switched: owed unless the
                        // device still reads as it did.
                        read_state(&mut call, udid).map_or(true, |now| now != state)
                    }
                };
                follow.followed(udid, changed.then_some(state));
            }
            Job::Detach => {
                if let Some(state) = follow.detach(udid)
                    && let Err(e) = call(&json!({"device": udid, "layout": RESTORE, "restore_to": state}))
                {
                    say(RESTORE, &e);
                    follow.unrestored(udid, state);
                }
            }
            #[cfg(test)]
            Job::Settle(done) => {
                done.send(()).ok();
            }
            Job::Release(done) => {
                if let Some(state) = follow.release(udid)
                    && let Err(e) = call(&json!({"device": udid, "layout": RESTORE, "restore_to": state}))
                {
                    say(RESTORE, &e);
                    follow.unrestored(udid, state);
                }
                done.send(()).ok();
            }
            Job::Quit(done) => {
                for (udid, state) in follow.quit() {
                    if let Err(e) = call(&json!({"device": udid, "layout": RESTORE, "restore_to": state})) {
                        say(RESTORE, &e);
                    }
                }
                done.send(udid.to_owned()).ok();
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
            Some(Follower::new(|| {
                let mut session = sim_api::Session::default();
                Box::new(move |params: &Value| sim_api::call_method(&mut session, "keyboard_layout", params))
            }))
        })
        .as_ref()
}

/// A window driving the iOS device it names: made, the device follows the host's layout; dropped,
/// the last one on the device puts the device's own back. A live iOS connection holds one.
pub struct Hold {
    udid: String,
    follower: Option<&'static Follower>,
}

impl Hold {
    /// A window started driving the iOS device `udid`.
    pub fn new(udid: &str) -> Self {
        Self::on(global(), udid)
    }

    fn on(follower: Option<&'static Follower>, udid: &str) -> Self {
        if let Some(f) = follower {
            f.attach(udid);
        }
        Self { udid: udid.to_owned(), follower }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(f) = self.follower {
            f.detach(&self.udid);
        }
    }
}

/// A shutdown or restart of `udid` is about to start, with or without a window still on it (a
/// pop-out or split pane that lets go only after the shutdown worked): restores its layout now,
/// at most [`STOP_WAIT`], and owes nothing after, so the device isn't stopped under a restore
/// that would fail. Returns at once for a device not followed.
pub fn restore_before_stop(udid: &str) {
    if let Some(Some(f)) = FOLLOWER.get()
        && !f.restore_before_stop(udid, STOP_WAIT)
    {
        eprintln!("keyboard layout: stopping {udid} before its layout was restored: it may keep the host's layout");
    }
}

#[cfg(test)]
thread_local! {
    /// How many times [`quit`] ran on this thread, for the main window's wiring test.
    pub static QUITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The app is quitting: puts back each followed device's layout, all at once (at most
/// [`QUIT_WAIT`]), and names the ones it ran out of time for.
pub fn quit() {
    #[cfg(test)]
    QUITS.with(|q| q.set(q.get() + 1));
    // A follower no device started has followed nothing: quitting doesn't start one.
    if let Some(Some(f)) = FOLLOWER.get() {
        let left = f.quit(QUIT_WAIT);
        if !left.is_empty() {
            eprintln!(
                "keyboard layout: quit before restoring {}: they keep the host's layout; `simee call keyboard_layout {{\"layout\":\"<layout>\"}}` sets theirs",
                left.join(", ")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    /// A device's keyboards in memory: a read answers `restore_to` as the device's `layout`.
    #[derive(Default)]
    struct Fake {
        calls: Vec<(String, String)>,
        layout: BTreeMap<String, String>,
    }

    struct Opts {
        /// Devices whose set fails after writing (`true`) or before it (`false`).
        refuse: &'static [(&'static str, bool)],
        /// Devices whose restore fails the first time.
        flaky_restore: &'static [&'static str],
        /// How long each call takes.
        delay: Duration,
    }

    const PLAIN: Opts = Opts { refuse: &[], flaky_restore: &[], delay: Duration::ZERO };

    fn follower(o: Opts) -> (&'static Follower, Calls, Arc<Mutex<Fake>>) {
        let calls = Calls::default();
        let fake = Arc::new(Mutex::new(Fake::default()));
        let (seen, dev) = (calls.clone(), fake.clone());
        let f = Follower::new(move || {
            let (seen, dev) = (seen.clone(), dev.clone());
            Box::new(move |p: &Value| {
                std::thread::sleep(o.delay);
                let udid = p["device"].as_str().unwrap_or_default().to_owned();
                let layout = p.get("layout").and_then(Value::as_str).unwrap_or("read").to_owned();
                seen.lock().unwrap().push((udid.clone(), layout.clone()));
                let mut d = dev.lock().unwrap();
                let now = d.layout.get(&udid).cloned().unwrap_or_else(|| "own".into());
                match layout.as_str() {
                    "read" => Ok(json!({"restore_to": {"layout": now}})),
                    FOLLOW_HOST => {
                        assert_eq!(p["save"], json!(false), "the follow keeps nothing for a plain restore");
                        match o.refuse.iter().find(|(u, _)| *u == udid) {
                            Some((_, wrote)) => {
                                if *wrote {
                                    d.layout.insert(udid, "half-written".into());
                                }
                                Err("refused".into())
                            }
                            None => {
                                d.layout.insert(udid, "host".into());
                                Ok(json!({}))
                            }
                        }
                    }
                    RESTORE => {
                        let tries = d.calls.iter().filter(|(u, l)| *u == udid && l == RESTORE).count();
                        d.calls.push((udid.clone(), layout));
                        if tries == 0 && o.flaky_restore.contains(&udid.as_str()) {
                            return Err("the device didn't answer".into());
                        }
                        let back = p["restore_to"]["layout"].as_str().expect("restore_to").to_owned();
                        d.layout.insert(udid, back);
                        Ok(json!({}))
                    }
                    other => panic!("{other}"),
                }
            }) as Call
        });
        (Box::leak(Box::new(f)), calls, fake)
    }

    fn pairs(calls: &Calls) -> Vec<(String, String)> {
        calls.lock().unwrap().clone()
    }

    fn p(udid: &str, layout: &str) -> (String, String) {
        (udid.to_owned(), layout.to_owned())
    }

    fn layout(fake: &Arc<Mutex<Fake>>, udid: &str) -> String {
        fake.lock().unwrap().layout.get(udid).cloned().unwrap_or_else(|| "own".into())
    }

    #[test]
    fn a_held_device_follows_the_host_and_gets_its_attach_time_layout_back_when_let_go() {
        let (f, calls, fake) = follower(PLAIN);
        fake.lock().unwrap().layout.insert("A".into(), "French (set by the CLI)".into());
        let main = Hold::on(Some(f), "A");
        let popout = Hold::on(Some(f), "A");
        drop(main);
        assert!(f.settle("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "host", "the pop-out still drives it");
        drop(popout);
        assert!(f.settle("A", Duration::from_secs(5)));
        assert_eq!(pairs(&calls), [p("A", "read"), p("A", "host"), p("A", "restore")]);
        assert_eq!(layout(&fake, "A"), "French (set by the CLI)");
        assert!(f.quit(Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn a_set_that_failed_after_writing_is_restored_and_one_that_wrote_nothing_is_not() {
        let (f, calls, fake) = follower(Opts { refuse: &[("A", true), ("B", false)], ..PLAIN });
        drop(Hold::on(Some(f), "A"));
        drop(Hold::on(Some(f), "B"));
        assert!(f.settle("A", Duration::from_secs(5)) && f.settle("B", Duration::from_secs(5)));
        let a: Vec<_> = pairs(&calls).into_iter().filter(|(u, _)| u == "A").collect();
        assert_eq!(a, [p("A", "read"), p("A", "host"), p("A", "read"), p("A", "restore")]);
        assert_eq!(layout(&fake, "A"), "own");
        let b: Vec<_> = pairs(&calls).into_iter().filter(|(u, _)| u == "B").collect();
        assert_eq!(b, [p("B", "read"), p("B", "host"), p("B", "read")], "nothing changed, nothing to restore");
    }

    #[test]
    fn a_failed_restore_stays_owed_and_the_quit_puts_it_back() {
        let (f, calls, fake) = follower(Opts { flaky_restore: &["A"], ..PLAIN });
        drop(Hold::on(Some(f), "A"));
        assert!(f.settle("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "host");
        // Driven again: no fresh read (it would read the host's layout), the first state kept.
        let again = Hold::on(Some(f), "A");
        assert!(f.quit(Duration::from_secs(5)).is_empty());
        assert_eq!(layout(&fake, "A"), "own");
        assert_eq!(pairs(&calls), [p("A", "read"), p("A", "host"), p("A", "restore"), p("A", "host"), p("A", "restore")]);
        drop(again);
    }

    #[test]
    fn a_stop_waits_for_the_restore_queued_before_it() {
        let (f, _, fake) = follower(Opts { delay: Duration::from_millis(50), ..PLAIN });
        drop(Hold::on(Some(f), "A"));
        // What the shutdown job does before `shutdown`: the restore is done when it returns.
        assert!(f.settle("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "own");
        assert!(f.settle("never held", Duration::ZERO), "nothing queued, nothing to wait for");
    }

    #[test]
    fn a_stop_restores_once_before_it_with_a_window_still_on_the_device() {
        let (f, calls, fake) = follower(PLAIN);
        fake.lock().unwrap().layout.insert("A".into(), "French".into());
        let pane = Hold::on(Some(f), "A");
        assert!(f.settle("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "host");
        // The shutdown job: the restore first, the Hold still alive.
        assert!(f.restore_before_stop("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "French", "restored before the stop");
        calls.lock().unwrap().push(p("A", "STOP"));
        // The pane lets go after the stop worked, and the quit follows: nothing more is asked.
        drop(pane);
        assert!(f.settle("A", Duration::from_secs(5)));
        assert!(f.quit(Duration::from_secs(5)).is_empty());
        assert_eq!(pairs(&calls), [p("A", "read"), p("A", "host"), p("A", "restore"), p("A", "STOP")]);
    }

    #[test]
    fn a_stop_of_a_device_not_followed_returns_at_once() {
        let (f, calls, _) = follower(PLAIN);
        let t = Instant::now();
        assert!(f.restore_before_stop("never held", Duration::from_secs(5)));
        assert!(t.elapsed() < Duration::from_secs(1));
        assert!(pairs(&calls).is_empty());
    }

    #[test]
    fn a_stop_whose_restore_failed_leaves_it_owed_for_the_quit() {
        let (f, calls, fake) = follower(Opts { flaky_restore: &["A"], ..PLAIN });
        let pane = Hold::on(Some(f), "A");
        assert!(f.restore_before_stop("A", Duration::from_secs(5)));
        assert_eq!(layout(&fake, "A"), "host");
        assert!(f.quit(Duration::from_secs(5)).is_empty());
        assert_eq!(layout(&fake, "A"), "own");
        assert_eq!(pairs(&calls), [p("A", "read"), p("A", "host"), p("A", "restore"), p("A", "restore")]);
        drop(pane);
    }

    #[test]
    fn quitting_restores_every_device_at_once_within_one_cap_and_names_the_late_ones() {
        // Each call takes 300 ms: three devices' set and restore one after another would take
        // 2.7 s, side by side 0.9 s.
        let (f, _, fake) = follower(Opts { delay: Duration::from_millis(300), ..PLAIN });
        let holds: Vec<Hold> = ["A", "B", "C"].iter().map(|u| Hold::on(Some(f), u)).collect();
        assert!(f.quit(Duration::from_secs(2)).is_empty());
        for u in ["A", "B", "C"] {
            assert_eq!(layout(&fake, u), "own", "{u}");
        }
        drop(holds);
        // A device whose restore can't finish in time is named.
        let (f, _, _) = follower(Opts { delay: Duration::from_millis(400), ..PLAIN });
        let held = Hold::on(Some(f), "slow");
        assert_eq!(f.quit(Duration::from_millis(100)), ["slow"]);
        drop(held);
    }

    #[test]
    fn the_main_window_closing_runs_the_quit() {
        let before = QUITS.with(std::cell::Cell::get);
        crate::on_main_close(&mut crate::init(), &mut rune::Tx::default());
        assert_eq!(QUITS.with(std::cell::Cell::get), before + 1, "on_main_close must call keyboard_follow::quit");
    }

    #[test]
    fn the_live_ios_connection_holds_the_device() {
        // Last resort, as `ios.rs` is macOS-only and a `Live` needs a booted device: its connection
        // makes a `Hold` and keeps it as a field, which drops with the connection.
        let src = include_str!("ios.rs");
        assert!(src.contains("keyboard_follow::Hold::new(udid)"), "Live::connect must make a keyboard_follow::Hold");
        assert!(src.contains(": crate::keyboard_follow::Hold,"), "Live must keep the Hold as a field");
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
