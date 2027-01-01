//! Android's one UiAutomation connection, shared between `observe`'s resident reader and the stock
//! path (#2114). While simee's UI server runs (after a native `observe` or `watch`, until
//! `observe_stop`) it holds the connection, and the system kills a `uiautomator dump`. Reads that
//! the server's wire format can serve go through it (`a11y_tree`, `a11y_element`, `a11y_audit` and
//! `biometric enroll`: `sim_android::Adb::screen_tree`). The stock path can't: its frames are
//! uiautomator's, with their own keys. So `observe`, `act` and `system_alert` with `backend: stock`
//! hand the connection over here ([`released`]): the server is stopped, the stock work runs, and
//! the server is started again.
//!
//! A watch feed in this process doesn't end at a hand-off ([`Resuming`]): its stream fails when the
//! server stops, waits for the hand-off to finish, watches the restarted server and gives its frame
//! as a reset, which a `watch` caller reads as `reset: true`. A feed in another process sees its
//! server go away and ends, as it does at that process's `observe_stop`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sim_a11y::wire::Frame;

use crate::observe::{Change, Stream, code, coded};

/// What a hand-off's stock read gets (a dump, about 2 s, retried on an animating screen), with room
/// to spare.
const STOCK_READ: Duration = Duration::from_secs(40);

/// How long a watch waits for a hand-off to finish when the server's start gets its 20 s limit: a
/// stock read and the server's restart.
pub const WAIT_LIMIT: Duration = wait_limit(Duration::from_secs(20));

/// How long a watch waits for a hand-off to finish: a stock read and the server's restart, which
/// gets `start`, the device's own start budget (`Adb::ui_start_budget`: minutes in software mode, #4389).
pub const fn wait_limit(start: Duration) -> Duration {
    Duration::from_secs(STOCK_READ.as_secs() + start.as_secs())
}

/// How long a watch pauses between two tries to watch a framework that is still coming up.
const RETRY_PAUSE: Duration = Duration::from_millis(500);

/// The hand-offs of each device (by adb serial) in this process: whether one runs, and how many
/// began.
#[derive(Default)]
struct Handoffs {
    active: HashMap<String, usize>,
    began: HashMap<String, u64>,
}

static HANDOFFS: Mutex<Option<Handoffs>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

fn with<T>(f: impl FnOnce(&mut Handoffs) -> T) -> T {
    let mut state = HANDOFFS.lock().unwrap_or_else(PoisonError::into_inner);
    f(state.get_or_insert_with(Handoffs::default))
}

/// How many hand-offs of `serial` began so far.
pub fn generation(serial: &str) -> u64 {
    with(|h| h.began.get(serial).copied().unwrap_or(0))
}

/// A hand-off running: ended (and waiting watches woken) when dropped, however the work ended.
struct Running(String);

impl Running {
    fn begin(serial: &str) -> Running {
        with(|h| {
            *h.active.entry(serial.to_owned()).or_default() += 1;
            *h.began.entry(serial.to_owned()).or_default() += 1;
        });
        Running(serial.to_owned())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        with(|h| {
            if let Some(n) = h.active.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    h.active.remove(&self.0);
                }
            }
        });
        CHANGED.notify_all();
    }
}

/// Whether a hand-off of `serial` began after generation `seen` (or runs now): once none runs, or
/// after `within`, the generation then. `None` when there was none, so the caller's failure is its own.
pub fn after(serial: &str, seen: u64, within: Duration) -> Option<u64> {
    let deadline = Instant::now() + within;
    let mut state = HANDOFFS.lock().unwrap_or_else(PoisonError::into_inner);
    let h = state.get_or_insert_with(Handoffs::default);
    let now = |h: &Handoffs| h.began.get(serial).copied().unwrap_or(0);
    if now(h) == seen && !h.active.contains_key(serial) {
        return None;
    }
    loop {
        let h = state.get_or_insert_with(Handoffs::default);
        let left = deadline.saturating_duration_since(Instant::now());
        if !h.active.contains_key(serial) || left.is_zero() {
            return Some(now(h));
        }
        state = CHANGED.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// The device's UI server, as a hand-off drives it.
pub trait Server {
    /// Whether it serves now (without starting it).
    fn running(&self) -> Result<bool, String>;
    /// Stops it, letting go of UiAutomation.
    fn stop(&self) -> Result<bool, String>;
    /// Starts it again.
    fn start(&self) -> Result<(), String>;
}

/// Runs `stock` (work that needs UiAutomation itself: a `uiautomator dump`) on the device `serial`,
/// whose UI server, when one runs, is stopped first and started again after, whatever `stock`
/// answered. With no server running, `stock` just runs. A server that won't stop is the call's
/// error (`busy`), and nothing ran; one that won't start again isn't: `stock`'s answer stands, and
/// the next `observe` or a waiting watch starts it.
pub fn released<T>(serial: &str, server: &dyn Server, stock: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if !server.running().unwrap_or(false) {
        return stock();
    }
    // Begun before the stop, so a watch whose stream fails at the stop finds it running.
    let _running = Running::begin(serial);
    server.stop().map_err(|e| {
        coded(
            code::BUSY,
            format!("simee's UI server holds the device's UiAutomation connection and didn't let it go for the stock path: {e}"),
        )
    })?;
    let out = stock();
    let _ = server.start();
    out
}

/// A watch on the device's UI server.
pub trait UiWatch: Send {
    fn frame(&self) -> &Frame;
    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String>;
}

/// How a [`Resuming`] stream watches its device again after a hand-off, given the flag its feed
/// sets when it ends: a reopen checks it where `observe_stop` can't run meanwhile
/// ([`reopen_unless_ended`]), so it never starts the server after the feed's stop.
pub type Reopen<W> = Box<dyn FnMut(&AtomicBool) -> Result<W, String> + Send>;

/// `open` (which starts the UI server when it doesn't run) in `device`'s slot of `conns`, unless
/// the feed has ended (`ended`). `observe_stop` ends the feed before it stops the server in the same
/// slot, so either this start finishes before that stop, or this sees the feed ended and starts
/// nothing: no server is left running after `observe_stop` answered.
pub fn reopen_unless_ended<C, W>(
    conns: &crate::observe::Conns<C>,
    device: &str,
    ended: &AtomicBool,
    open: impl FnOnce() -> Result<W, String>,
) -> Result<W, String> {
    conns.holding(device, || {
        if ended.load(Ordering::SeqCst) { Err("the watch ended while the stock path had the UI server".into()) } else { open() }
    })
}

/// A watch that outlives hand-offs of its device ([`released`]) and framework restarts: when its
/// stream fails because a hand-off stopped the server, it waits for the hand-off to end, watches the
/// server again (`reopen`, which starts it when the hand-off couldn't) and answers [`Change::Reset`]
/// with the new frame. The same when the server went away with a framework restart (#4524): it
/// said `restarted`, or its connection closed and `restarted` says the server left with the
/// framework ([`Resuming::after_restart`]). Any other failure ends it, as before.
pub struct Resuming<W> {
    watch: W,
    serial: String,
    seen: u64,
    reopen: Reopen<W>,
    /// Set by the feed when it ends ([`Stream::end_flag`]): no reopen after that.
    ended: Arc<AtomicBool>,
    /// How long it waits for a hand-off to end ([`wait_limit`]), and for a framework that is
    /// restarting to bring its server back.
    wait: Duration,
    /// How long it pauses between two tries to watch a framework that is still coming up.
    pause: Duration,
    /// Whether a connection that closed was the server leaving with the framework, not stopped by
    /// another client (the device's `simee-ui.exit`); none: only a `restarted` answer counts.
    restarted: Option<Box<dyn Fn() -> bool + Send>>,
}

impl<W: UiWatch> Resuming<W> {
    pub fn new(watch: W, serial: &str, reopen: Reopen<W>) -> Resuming<W> {
        Resuming {
            watch,
            seen: generation(serial),
            serial: serial.to_owned(),
            reopen,
            ended: Arc::default(),
            wait: WAIT_LIMIT,
            pause: RETRY_PAUSE,
            restarted: None,
        }
    }

    /// This stream also watching again when its connection closes and `restarted` says the server
    /// went with a framework restart.
    pub fn after_restart(mut self, restarted: Box<dyn Fn() -> bool + Send>) -> Self {
        self.restarted = Some(restarted);
        self
    }

    /// This stream waiting `wait` for a hand-off to end, in place of [`WAIT_LIMIT`].
    pub fn waiting(mut self, wait: Duration) -> Resuming<W> {
        self.wait = wait;
        self
    }

    /// This stream pausing `pause` between two tries, in place of [`RETRY_PAUSE`].
    #[cfg(any(test, feature = "testing"))]
    pub fn pausing(mut self, pause: Duration) -> Resuming<W> {
        self.pause = pause;
        self
    }
}

impl<W: UiWatch> Stream for Resuming<W> {
    fn frame(&self) -> &Frame {
        self.watch.frame()
    }

    fn end_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.ended.clone())
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        match self.watch.next(timeout) {
            Ok(change) => Ok(change),
            Err(e) => {
                let handoff = after(&self.serial, self.seen, self.wait);
                let restarted = handoff.is_none() && self.went_with_framework(&e);
                let Some(now) = handoff.or(restarted.then_some(self.seen)) else { return Err(e) };
                if self.ended.load(Ordering::SeqCst) {
                    return Err(e);
                }
                self.watch = self.reopen_within(&e, restarted)?;
                self.seen = now;
                Ok(Some(Change::Reset))
            }
        }
    }
}

impl<W: UiWatch> Resuming<W> {
    /// Watches the device again (`reopen`), and after a framework restart keeps trying for `wait`
    /// while the framework is still coming up (#4524): the restarted system_server answers a new
    /// server's connect with a `DeadObjectException` until it is up, and then with no windows for a
    /// moment. Neither is the screen, so neither is given as the watch's frame. Anything else ends
    /// the watch at once, and so does the feed ending (a cancel, `observe_stop`): the try in
    /// progress is cut short through the start's bound.
    fn reopen_within(&mut self, e: &str, framework: bool) -> Result<W, String> {
        let after = if framework { "the framework restarted" } else { "the stock path used it" };
        let deadline = Instant::now() + self.wait;
        loop {
            let ended = self.ended.clone();
            let bound = sim_android::ui::StartBound { deadline, canceled: Box::new(move || ended.load(Ordering::SeqCst)) };
            let mut empty = false;
            let last = match sim_android::ui::with_start_bound(bound, || (self.reopen)(&self.ended)) {
                Ok(watch) if !framework || shows_windows(&watch) => return Ok(watch),
                Ok(_) => {
                    empty = true;
                    "the new server read no windows".to_owned()
                }
                Err(why) if framework && sim_android::ui::framework_coming_up(&why) => why,
                Err(why) => return Err(format!("{e}; the UI server didn't come back after {after}: {why}")),
            };
            if self.ended.load(Ordering::SeqCst) {
                return Err(e.to_owned());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left < self.pause {
                // A server that stays healthy but shows nothing (the screen is off) is the screen
                // as it is: out of time, its frame is given as it reads.
                if empty {
                    return (self.reopen)(&self.ended).map_err(|why| format!("{e}; the UI server didn't come back after {after}: {why}"));
                }
                return Err(format!("{e}; the UI server didn't come back after {after} within {:?}: {last}", self.wait));
            }
            // In slices, so a cancel in the gap ends the watch at once.
            let until = Instant::now() + self.pause;
            while Instant::now() < until && !self.ended.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20).min(self.pause));
            }
        }
    }
}

/// Whether a watch's first frame has a window: a server on a system_server that is still coming up
/// reads none.
fn shows_windows<W: UiWatch>(watch: &W) -> bool {
    watch.frame().observe().map_or(true, |frame| !frame.windows.is_empty())
}

impl<W> Resuming<W> {
    /// Whether the failure `e` is the server leaving with a framework restart: it answered
    /// `restarted`, or its connection closed and the device says it went with the framework.
    fn went_with_framework(&self, e: &str) -> bool {
        e.contains(sim_android::ui::RESTARTED)
            || (sim_android::ui::server_gone(e) && self.restarted.as_ref().is_some_and(|restarted| restarted()))
    }
}

impl UiWatch for sim_android::ui::Watch {
    fn frame(&self) -> &Frame {
        sim_android::ui::Watch::frame(self)
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        use sim_android::ui::Update;
        match sim_android::ui::Watch::next(self, timeout).map_err(crate::observe::reader_error)? {
            None => Ok(None),
            Some(Update::Diff(d)) => {
                serde_json::to_value(&*d).map(|v| Some(Change::Diff(v))).map_err(|e| coded(code::EXTRACT, e.to_string()))
            }
            Some(Update::Reset(_)) => Ok(Some(Change::Reset)),
            Some(Update::Event(e)) => Ok(Some(Change::Event(e))),
        }
    }
}

#[cfg(test)]
#[path = "observe_handoff_tests.rs"]
pub mod tests;
