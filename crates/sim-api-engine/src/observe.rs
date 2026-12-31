//! `observe` and `watch` (#2121): every window of a device with its accessibility tree, in the
//! observe/watch wire format v1 (`docs/observe.md`), read by the device's resident reader: on
//! Android simee's UiAutomation server (#2104), on iOS the in-device accessibility helper (#2118,
//! #2119) through `observe_ios` (#2180; macOS only, elsewhere iOS answers `unsupported`).
//!
//! - **`observe {device, automation?}`** is one read, answered as an observe frame. It always
//!   reads: a watcher recovering from a refused diff calls `watch` without a cursor, not `observe`
//!   (whose `seq` isn't the feed's).
//! - **`automation`** (iOS, on `observe` and `watch`, [`Automation`], #2228): by default the
//!   device's reader turns the device's automation mode on (without it iOS answers no windows) and
//!   holds it on until `observe_stop` (or the reader's end: a one-shot call's) puts the switches
//!   back (`docs/observe.md` "Automation mode"); where another simee process already asserts it, or
//!   the runtime can't set it, the call reads as `off` does. `assert` is the same but answers that
//!   as an error; `off` (or `report`) never sets them, and doesn't undo an assert already running.
//! - **`watch {device, cursor?, wait_ms?, stop?, kinds?, automation?}`** is a cursor long poll, as `prefs_watch` is: the
//!   first call starts (or joins) the device's feed in this (long-running) process and answers
//!   `{cursor, frames: [observe frame]}`; a call with the cursor answers the diff frames after it,
//!   oldest first, waiting up to `wait_ms` (at most 60000) for one. A cursor the feed no longer
//!   holds (another feed's, or one from before a reset, or one whose diffs were dropped) answers
//!   `reset: true` with the whole frame as of now. A feed's thread takes the reader's diffs into a
//!   ring of at most 16 MiB; one nobody reads for 5 minutes ends on its own and lets go of the
//!   reader's connection, and `stop: true` with a cursor ends it at once (`stopped` says whether it
//!   did). `ended: true` says the feed has ended, with `error` saying why when the reader failed;
//!   a caller that comes back with the cursor of a feed that ended reads that, from the last
//!   [`TOMBSTONES`] ended feeds this process remembers.
//! - **`events`** (#3048): every `watch` answer carries the transient UI events after its cursor
//!   (toasts, snackbars and other live regions, announcements, notifications;
//!   `sim_core::ui_events`), oldest first, of the kinds `kinds?` names (all when left out); a join
//!   answers none. An event takes a cursor position as a diff does and wakes a waiting caller (one of a
//!   kind it filtered out doesn't), but changes no frame and outlives a reset; the repeats of one appearance are dropped, and a caller
//!   behind the last [`MAX_EVENTS`] kept, or behind a feed that ended, is told (`events_dropped: true`). Android's reader sends
//!   toasts, snackbars, live regions, announcements and notifications; iOS's helper sends
//!   announcements (`UIAccessibility.post(notification: .announcement)`, with VoiceOver off).
//!
//! - **`view`** (Android, on `observe` and `watch`, #4462): `raw`, the default, is the frame as the
//!   reader read it, every window of every display topmost first; `automobile` is AutoMobile's
//!   tree of one display (`display`, 0 by default): pruned and occlusion-marked, windows bottom
//!   first, node keys kept (`sim_a11y::observe_view`, `docs/observe.md` "AutoMobile's view"). A
//!   watch of a view is its own feed ([`ViewStream`]): it reads the reader's frames, takes the
//!   view of each and diffs the views, so its diffs lead from one view to the next and a change
//!   the view doesn't show isn't one. `supplement: true` (`observe` only, #4468) merges the nodes
//!   of a `uiautomator dump` into a window the reader couldn't read ([`supplement_frame`]).
//!
//! - **`observe_stop {device}`** (#2173) stops the device's reader and gives back what it holds (on
//!   Android, the device's one UiAutomation connection; on iOS the helper, which puts back the
//!   automation switches an assert changed): the device's watch feed ends (`ended: true` to its
//!   cursor), its thread is let finish, and then the connection `observe` keeps is closed. The next
//!   `observe` or `watch` starts the reader again.
//!
//! In a process that outlives each call (`simee serve`, `simee mcp`), `observe` keeps one reader
//! connection per device ([`Conns`], #2175) and reads through it, so a warm read is one round trip,
//! not a probe of the device and a new `adb forward`; when the kept connection fails, the read
//! starts (or finds) the reader and connects anew, once. A one-shot CLI call keeps nothing: its
//! connection and forward close when the call ends. On iOS the kept connection is the device's
//! helper itself, and the device's watch feed reads through the same one.
//!
//! - **`act {device, window, key, action, args?, expect?}`** and **`global_action {device, action}`**
//!   (#2115) run an accessibility action on one node, addressed by the wire format's window id and
//!   node key, or a global action (back, home, recents...), through the same reader and kept
//!   connection as `observe`, checked first by `sim_a11y::act`. They answer whether the
//!   framework accepted the action. A key the window no longer holds, or a node that no longer
//!   shows `expect`'s label, value or identifier (a recycled row), is refused with the code
//!   `stale`, and nothing is performed. An action is sent once: a `ping` checks the kept connection
//!   first, and only when that fails (`sim_android::ui::NOT_SENT`) is it sent on a new connection;
//!   once written, any failure says it may have run (`sim_android::ui::MAY_HAVE_RUN`) and it is
//!   never sent again.
//! - **`hit_test {device, x, y, display?}`** reads the screen as `observe` does and answers the
//!   node at the pixel (`sim_a11y::act::hit_test`): its window, key and fields.
//!
//! - **Android's stock path** (#2432): `observe` and `act` with `backend: stock` read the screen with
//!   `uiautomator dump` (`sim_a11y::uiautomator_wire`) and act with `input` at the node's bounds;
//!   `auto` runs them only when the reader can't start on the device (`unsupported`, `not_built`),
//!   so nothing was read or sent. `watch` has the reader only.
//!
//! Otherwise no fallbacks: when the reader can't run, each answers an error whose message starts
//! with a code and a colon, `docs/observe.md` "Errors": `busy`, `not_booted`, `not_built`,
//! `unsupported` or `extract`. A reader is a [`Reader`]; the tests drive the feed with a fake one.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted, Global};
use sim_a11y::observe_view::{self, DisplaySel, ViewKey};
use sim_a11y::wire::{Frame, ObserveFrame};
use sim_android::Android;
use sim_core::platform::Platform;
use sim_core::ui_events::{Dedupe, Kind, UiEvent};

use sim_core::backend::Requested;
use sim_core::frame_stamp::{Prints, Stamp};

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module serves.
pub const METHODS: &[&str] = &["observe", "watch", "observe_stop", "act", "global_action", "hit_test"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The longest `watch` waits for a change (`docs/observe.md` "Watching").
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// How long a feed nobody reads keeps running.
const FEED_IDLE: Duration = Duration::from_secs(300);

/// The bytes of diffs a feed keeps for callers that are behind; past it the oldest go, and a
/// caller behind them is reset.
const FEED_BYTES: usize = 16 << 20;

/// The most transient UI events (#3048) a feed keeps for callers that are behind; a caller behind
/// the ones it dropped is told (`events_dropped`).
pub const MAX_EVENTS: usize = 256;

/// The most feeds one process runs at once (each has a thread and a reader connection).
pub const MAX_FEEDS: usize = 64;

/// How many ended feeds a process remembers, so a caller that returns with an ended feed's cursor
/// reads `ended` (and why) instead of a reset.
pub const TOMBSTONES: usize = 1024;

/// How often a feed's thread wakes to see whether it has ended or gone idle.
const TICK: Duration = Duration::from_millis(250);

/// The field of an `act` answer that says how the reader held it ([`sim_a11y::act::Held`], #4559):
/// `act_around` takes it off and gives it as `settle.reader`.
pub const HELD: &str = "held";

/// The error codes of `docs/observe.md` "Errors".
pub mod code {
    pub const BUSY: &str = "busy";
    pub const NOT_BOOTED: &str = "not_booted";
    pub const NOT_BUILT: &str = "not_built";
    pub const UNSUPPORTED: &str = "unsupported";
    pub const EXTRACT: &str = "extract";
    /// `act`: the node's window or key is gone (#2115).
    pub const STALE: &str = "stale";
    /// `act`: the connection failed after the action was sent, so it may or may not have run.
    /// Observe before sending it again.
    pub const AMBIGUOUS: &str = "ambiguous";
    pub const ALL: [&str; 7] = [BUSY, NOT_BOOTED, NOT_BUILT, UNSUPPORTED, EXTRACT, STALE, AMBIGUOUS];
}

/// `why` as an error with `code`, unless it already starts with one.
pub fn coded(code: &str, why: impl Into<String>) -> String {
    let why = why.into();
    if code::ALL.iter().any(|c| why.strip_prefix(c).is_some_and(|rest| rest.starts_with(": "))) {
        return why;
    }
    format!("{code}: {why}")
}

/// Whether iOS's in-device reader is built for the runtime `runtime_id`
/// (`com.apple.CoreSimulator.SimRuntime.watchOS-27-2`): iOS, tvOS, watchOS and visionOS (#2522).
/// Any other runtime is `unsupported` and says so, rather than borrowing another feature's refusal.
// Only macOS's `observe_ios` calls it; its tests run everywhere.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn check_ios_reader_runtime(runtime_id: &str) -> Result<(), String> {
    let name = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    if ["iOS-", "tvOS-", "watchOS-", "xrOS-"].iter().any(|os| name.starts_with(os)) {
        return Ok(());
    }
    let os = name.split('-').next().filter(|o| !o.is_empty()).unwrap_or(runtime_id);
    Err(coded(
        code::UNSUPPORTED,
        format!(
            "native observation isn't built for {os} (`{runtime_id}`): the accessibility helper runs on iOS, iPadOS, tvOS, watchOS and visionOS"
        ),
    ))
}

/// A reader's own failure as a coded error: another UiAutomation client holding the connection is
/// `busy`, a device below the reader's API level `unsupported`, anything else `extract`.
pub fn reader_error(why: String) -> String {
    let code = if why.contains(sim_android::ui::MAY_HAVE_RUN) {
        code::AMBIGUOUS
    } else if why.contains("another UiAutomation client holds") || why.contains("(busy)") {
        code::BUSY
    } else if why.contains("(stale)") {
        code::STALE
    } else if why.contains("the UI server needs API") {
        code::UNSUPPORTED
    } else {
        code::EXTRACT
    };
    coded(code, why)
}

/// What a [`Stream`] gives next.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A diff frame (already applied to [`Stream::frame`]).
    Diff(Value),
    /// A diff with no changes that moves [`Stream::frame`] to a newer read (#4470): a view that the
    /// reader's change didn't touch still names the read the reader is on. It wakes nobody: the feed
    /// keeps it and gives it with the next answer.
    Carry(Value),
    /// [`Stream::frame`] was replaced whole: diffs before it don't lead to it.
    Reset,
    /// A transient UI event (#3048): it changes no frame.
    Event(Box<UiEvent>),
}

/// A device's reader.
pub trait Reader: Send {
    /// Whether this reader can run at all: a platform without one says why, for calls (`watch`'s
    /// `stop`) that otherwise wouldn't reach it.
    fn available(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// The device set the call in hand names (iOS's `set`); a reader that has none ignores it.
    fn use_set(&mut self, _set: Option<String>) {}
    /// One observe frame of every window, with the device's automation mode as `automation` asks
    /// (iOS).
    fn observe(&mut self, device: &str, automation: Automation) -> Result<Value, String>;
    /// A watch: the frame now, then each change; `automation` as `observe`'s.
    fn watch(&mut self, device: &str, automation: Automation) -> Result<Box<dyn Stream>, String>;
    /// Asserts automation mode on the device's running reader, as `automation` (which asserts)
    /// asks: a `watch` that joins a feed already running.
    fn assert_automation(&mut self, _device: &str, _automation: Automation) -> Result<(), String> {
        Err(automation_is_ios())
    }
    /// Whether the device's reader is up now, without starting it (#2563: a caller that starts it
    /// for one read puts it back). A reader that can't say answers `true`, so nobody stops one it
    /// didn't start.
    fn running(&mut self, _device: &str) -> Result<bool, String> {
        Ok(true)
    }
    /// The device's API level, when the reader can say (Android's, for AutoMobile's rules, which
    /// differ below API 30); `None` takes the API 30+ rules.
    fn api_level(&mut self, device: &str) -> Option<u32> {
        let _ = device;
        None
    }
    /// The package of the app in front (a stock read: `dumpsys activity`), when it can be told;
    /// `supplement` ties a dump to it.
    fn foreground_package(&mut self, device: &str) -> Option<String> {
        let _ = device;
        None
    }
    /// Stops the device's reader and lets go of what it holds; `true` when one was running.
    fn stop(&mut self, device: &str) -> Result<bool, String>;
    /// Runs an action on one node (#2115).
    fn act(&mut self, device: &str, act: &Act) -> Result<Acted, String> {
        let _ = (device, act);
        Err(coded(code::UNSUPPORTED, "node actions aren't on this platform's devices yet"))
    }
    /// Runs a node action on an iOS device (#2429): reads the screen, finds the node and performs
    /// the action through the accessibility helper, or (a long press) answers where simee's input
    /// presses. Only macOS's `ios/act.rs` calls it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn act_ios(&mut self, device: &str, act: &sim_a11y::ios_act::IosAct) -> Result<IosActed, String> {
        let _ = (device, act);
        Err(coded(code::UNSUPPORTED, "iOS node actions run in the iOS accessibility helper"))
    }
    /// An observe frame whose node with the screen reader's focus is flagged
    /// (`sim_a11y::screen_reader::FOCUS_FLAG`), and why the focus couldn't be read when it couldn't
    /// (#673). Android's frames flag it already; iOS asks the elements for it.
    fn observe_reader(&mut self, device: &str) -> Result<(Value, Option<String>), String> {
        self.observe(device, Automation::Default).map(|frame| (frame, None))
    }
    /// The stock path's observe (#2432): one `uiautomator dump` as an observe frame
    /// (`sim_a11y::uiautomator_wire`). Only Android has one.
    fn observe_stock(&mut self, device: &str) -> Result<Value, String> {
        let _ = device;
        Err(coded(code::UNSUPPORTED, "this platform's stock tools have no accessibility tree"))
    }
    /// [`Reader::observe_stock`] whose dumps get at most `limit` in all (`stock_timeout_ms`, #4913).
    fn observe_stock_within(&mut self, device: &str, limit: Option<Duration>) -> Result<Value, String> {
        let _ = limit;
        self.observe_stock(device)
    }
    /// The stock path's node action (#2432): a stock read finds the node, and `input` touches or
    /// types at its bounds. Only Android has one.
    fn act_stock(&mut self, device: &str, act: &Act) -> Result<Acted, String> {
        let _ = (device, act);
        Err(coded(code::UNSUPPORTED, "this platform's stock tools have no node actions"))
    }
    /// Whether the frame `stamp` (an observe frame's `epoch` and `seq`) is still the screen
    /// (#4470): the reader's own, and no content change seen since its read began. Only Android's
    /// reader counts them.
    fn frame_current(&mut self, device: &str, stamp: &Stamp) -> Result<bool, String> {
        let _ = (device, stamp);
        Err(coded(code::UNSUPPORTED, "frames aren't checked on this platform's devices yet"))
    }
    /// The stock path's [`Reader::frame_current`]: no events to count, so a fresh stock read is
    /// compared with what the stamped read looked like (`sim_core::frame_stamp::Prints`). A stamp
    /// that isn't one of this process's recent stock reads is not current.
    fn frame_current_stock(&mut self, device: &str, stamp: &Stamp) -> Result<bool, String> {
        let _ = (device, stamp);
        Err(coded(code::UNSUPPORTED, "frames aren't checked on this platform's devices yet"))
    }
    /// Whether `stamp` names a read of the stock path (only that path can vouch for it).
    fn is_stock_frame(&self, stamp: &Stamp) -> bool {
        let _ = stamp;
        false
    }
    /// Runs a global action (#2115).
    fn global(&mut self, device: &str, global: &Global) -> Result<Acted, String> {
        let _ = (device, global);
        Err(coded(code::UNSUPPORTED, "global actions aren't on this platform's devices yet"))
    }
}

/// What an iOS node action did (#2429), before any input simee adds.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct IosActed {
    /// Whether the app took the accessibility action (false for one simee's input runs).
    pub accepted: bool,
    /// Whether the node lists the action (a custom action: whether the element has it).
    pub offered: bool,
    /// The accessibility error the action answered, when the helper ran one.
    pub ax_error: Option<i64>,
    /// A custom action's: the names the element lists.
    pub custom_actions: Option<Vec<String>>,
    /// Where simee's input presses the node, in screen pixels, for a long press and for the tap
    /// after a refused `click` or `focus`: a point where the node is on top in a fresh read
    /// (`sim_a11y::ios_act::press_point`), or why there is none (covered, off screen, changed
    /// after the refusal). `None` when no press is considered.
    pub press: Option<Result<(i32, i32), String>>,
    /// Whether the app refused the action and the read after doesn't show the node as it was, or failed: it may have run.
    pub may_have_run: bool,
    /// Whether VoiceOver was switched on when `press` was found; `None` when no read said.
    pub voiceover: Option<bool>,
    /// The read `press` was found in as an observe frame, and the identity of the node there: what the
    /// screen must still be for VoiceOver's double tap (#6046). `None` with VoiceOver off.
    pub refused_in: Option<(Value, Option<String>)>,
    /// The link `activate_link` activated: its label.
    pub link: Option<String>,
    /// The control a `click` or a press held went to because the named node isn't one
    /// (`sim_a11y::ios_owner`, #4452); `None` when it went to the named node.
    pub owner: Option<sim_a11y::ios_act::Promoted>,
}

/// A running watch.
pub trait Stream: Send {
    /// The whole frame as of the last change.
    fn frame(&self) -> &Frame;
    /// The next change within `timeout`; `None` when nothing changed. An error ends the watch.
    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String>;
    /// A flag the stream's feed sets when it ends (`observe_stop`, `watch {stop}`, idle), for a
    /// stream that must not start anything after that (`observe_handoff::Resuming`).
    fn end_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }
}

/// The reader of a platform that has none on this host: every call says so.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct Unavailable {
    pub why: &'static str,
}

/// iOS's off macOS: its reader runs in a simulator.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub const IOS_NOT_HERE: &str = "observe and watch on iOS devices need macOS: their reader is an accessibility helper in the simulator";

impl Reader for Unavailable {
    fn available(&mut self) -> Result<(), String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn observe(&mut self, _: &str, _: Automation) -> Result<Value, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn watch(&mut self, _: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn act(&mut self, _: &str, _: &Act) -> Result<Acted, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn act_ios(&mut self, _: &str, _: &sim_a11y::ios_act::IosAct) -> Result<IosActed, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn global(&mut self, _: &str, _: &Global) -> Result<Acted, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }
}

/// One kept reader connection per device (#2175): a read goes through the device's connection when
/// there is one, and connects anew (once) when there is none or it fails.
///
/// Connections are kept only while `keep` says so: in a process that outlives each call (`simee
/// serve`, `simee mcp`). A one-shot caller (the CLI running a call in process) closes its
/// connection, and with it the device's `adb forward`, when the call ends: a static is never
/// dropped, so a connection kept there would leave its forward in the adb server after the exit.
///
/// Calls on one device take turns, holding the device's slot across their adb and socket I/O; calls
/// on different devices don't wait on each other. The turns are intended: a device has one reader
/// with one UiAutomation connection, so they make one start and one forward per device, and let
/// `observe_stop` ([`Conns::close_with`]) stop the reader with no read connecting meanwhile. The
/// cost is that a call queues behind the device's slow one: with a hung reader, a read waits out
/// the kept connection's answer limit (15 s) and then a fresh connection's, about 30 s, and every
/// call on that device waits behind it.
pub struct Conns<C> {
    slots: Mutex<Option<HashMap<String, Slot<C>>>>,
    keep: fn() -> bool,
}

/// One device's kept connection, if any.
type Slot<C> = Arc<Mutex<Option<C>>>;

impl<C> Conns<C> {
    /// Connections kept while `keep` answers `true`, checked at each call.
    pub const fn new(keep: fn() -> bool) -> Conns<C> {
        Conns { slots: Mutex::new(None), keep }
    }

    fn slot(&self, device: &str) -> Slot<C> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.get_or_insert_with(HashMap::new).entry(device.to_owned()).or_default().clone()
    }

    /// `op` on `device`'s kept connection; when there is none, or `op` fails on it (the reader
    /// restarted, the device rebooted, the forward went), on a new one from `connect`, kept when
    /// `op` succeeds on it and connections are kept. An error from the new connection is the call's.
    pub fn with<T>(
        &self,
        device: &str,
        connect: impl FnOnce() -> Result<C, String>,
        op: impl FnMut(&mut C) -> Result<T, String>,
    ) -> Result<T, String> {
        self.with_retry(device, connect, op, |_| true)
    }

    /// [`with`](Self::with), except that a failure on the kept connection is tried again on a new
    /// one only when `retry` says so (an action that may have been performed is never sent twice);
    /// otherwise the kept connection is dropped and the failure is the call's.
    pub fn with_retry<T>(
        &self,
        device: &str,
        connect: impl FnOnce() -> Result<C, String>,
        mut op: impl FnMut(&mut C) -> Result<T, String>,
        retry: impl Fn(&str) -> bool,
    ) -> Result<T, String> {
        let slot = self.slot(device);
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(conn) = held.as_mut() {
            match op(conn) {
                Ok(v) => return Ok(v),
                // Dropped before connecting anew: its forward goes first.
                Err(e) => {
                    *held = None;
                    if !retry(&e) {
                        return Err(e);
                    }
                }
            }
        }
        let mut conn = connect()?;
        let out = op(&mut conn)?;
        if (self.keep)() {
            *held = Some(conn);
        }
        Ok(out)
    }

    /// [`Conns::with`] for a connection others hold too (iOS's helper, which the device's watch
    /// feed reads through): when `op` fails on the kept one, `renew` replaces what it holds in
    /// place, and `op` runs again on it, so every holder sees the replacement and no second one
    /// starts beside it. A `renew` that fails is the call's error, and the connection stays kept
    /// for the next call to renew. With none kept, it is [`Conns::with`].
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn with_renew<T>(
        &self,
        device: &str,
        connect: impl FnOnce() -> Result<C, String>,
        renew: impl FnOnce(&mut C) -> Result<(), String>,
        mut op: impl FnMut(&mut C) -> Result<T, String>,
    ) -> Result<T, String> {
        let slot = self.slot(device);
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(conn) = held.as_mut() {
            if let Ok(v) = op(conn) {
                return Ok(v);
            }
            renew(conn)?;
            return op(conn);
        }
        let mut conn = connect()?;
        let out = op(&mut conn)?;
        if (self.keep)() {
            *held = Some(conn);
        }
        Ok(out)
    }

    /// Whether `device` has a kept connection now.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn holds(&self, device: &str) -> bool {
        self.slot(device).lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Closes `device`'s kept connection, then runs `then` still holding the device's slot, so a
    /// read that comes meanwhile waits for it instead of connecting to a reader `then` is stopping.
    /// Answers whether there was a connection, and `then`'s result.
    pub fn close_with<T>(&self, device: &str, then: impl FnOnce() -> T) -> (bool, T) {
        let slot = self.slot(device);
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let had = held.take().is_some();
        (had, then())
    }

    /// Runs `then` holding `device`'s slot, its kept connection left as it is: what `then` does
    /// waits for, and is waited for by, the device's other calls (a watch's reopen against
    /// `observe_stop`'s [`Conns::close_with`]).
    pub fn holding<T>(&self, device: &str, then: impl FnOnce() -> T) -> T {
        let slot = self.slot(device);
        let _held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        then()
    }

    /// Closes `device`'s kept connection; `true` when there was one.
    #[cfg(any(test, feature = "testing"))]
    pub fn close(&self, device: &str) -> bool {
        self.close_with(device, || ()).0
    }

    /// Closes every kept connection (a long-lived process's shutdown), so their forwards go.
    pub fn close_all(&self) {
        let slots: Vec<Slot<C>> = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            slots.take().map(|m| m.into_values().collect()).unwrap_or_default()
        };
        for slot in slots {
            slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }
}

/// The connections Android's `observe` keeps, one per device, while this process outlives each
/// call (a server, or an MCP server's in-process backend).
static ANDROID_CONNS: Conns<sim_android::ui::UiClient> = Conns::new(crate::holds_across_calls);

/// Closes every connection `observe` keeps, and with them their `adb forward`s: a long-lived
/// process's shutdown, since a static is never dropped.
pub fn close_kept() {
    ANDROID_CONNS.close_all();
    #[cfg(target_os = "macos")]
    crate::observe_ios::close_kept();
}

/// Android's reader: simee's UiAutomation server (`sim_android::ui`), started on first use.
#[derive(Default)]
pub struct AndroidReader {
    android: Option<Android>,
}

impl AndroidReader {
    pub fn with(android: Android) -> AndroidReader {
        AndroidReader { android: Some(android) }
    }

    /// adb for a running `device` and the SDK: `not_booted` says why not. The reader's dex isn't
    /// asked for here: `ui_start` needs it only when the device lacks the current server. Any adb device works (#2116): an AVD
    /// simee's emu or the stock emulator runs, or a physical device by its adb serial.
    fn ready(&mut self, device: &str) -> Result<(sim_android::apps::Adb, Option<PathBuf>), String> {
        let android = self.android.get_or_insert_with(crate::host_android);
        let d = android.device(device)?;
        if d.running.is_none() && !d.info.physical {
            return Err(coded(code::NOT_BOOTED, format!("{} isn't running; boot it first", d.info.name)));
        }
        let adb = d.adb(android).map_err(|e| coded(code::NOT_BOOTED, e))?;
        Ok((adb, android.env.sdk_root.clone()))
    }
}

/// The coded error for the reader's failure to start: [`reader_error`]'s, except that an `extract`
/// on a host that holds no built dex (`dex_cached` false) is `not_built` when `build` (the dex
/// build `ui_start` ran when the device lacked the server) fails too, saying why.
pub fn start_error(why: String, dex_cached: bool, build: impl FnOnce() -> Result<PathBuf, String>) -> String {
    let coded_why = reader_error(why);
    if dex_cached || !coded_why.starts_with("extract: ") {
        return coded_why;
    }
    match build() {
        Err(e) => coded(code::NOT_BUILT, format!("the UI server's dex can't be built: {e}")),
        Ok(_) => coded_why,
    }
}

/// [`start_error`] for this host's dex cache and `sdk`.
fn android_start_error(sdk: Option<&std::path::Path>) -> impl FnOnce(String) -> String + '_ {
    move |why| {
        let cached = sim_android::ui::cache_dir().join(sim_android::ui::dex_name()).is_file();
        start_error(why, cached, || sim_android::ui::dex(sdk))
    }
}

/// Starts the reader with `start`, its failure classified by `start_failed` (which may build the
/// dex to tell `not_built` apart), then runs `then`, whose failure is the reader's own
/// ([`reader_error`]): a connect or a first frame that fails keeps its cause and builds nothing
/// (#2173).
pub fn after_start<T>(
    start: impl FnOnce() -> Result<(), String>,
    start_failed: impl FnOnce(String) -> String,
    then: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    start().map_err(start_failed)?;
    then().map_err(reader_error)
}

impl AndroidReader {
    /// A new reader connection for `device`, starting the reader when it isn't running.
    fn connect(&mut self, device: &str) -> Result<sim_android::ui::UiClient, String> {
        let (adb, sdk) = self.ready(device)?;
        after_start(|| adb.ui_start(sdk.as_deref()).map(drop), android_start_error(sdk.as_deref()), || adb.ui_connect())
    }

    /// An action through the kept connection, sent again on a new one only when it never reached
    /// a running reader.
    fn action(&mut self, device: &str, op: impl FnMut(&mut sim_android::ui::UiClient) -> Result<Acted, String>) -> Result<Acted, String> {
        let not_sent = |e: &str| e.starts_with(sim_android::ui::NOT_SENT);
        ANDROID_CONNS.with_retry(device, || self.connect(device), op, not_sent).map_err(reader_error)
    }
}

impl Reader for AndroidReader {
    fn observe(&mut self, device: &str, _: Automation) -> Result<Value, String> {
        // A warm read is one round trip on the kept connection. Connecting anew checks the device
        // first, so a device that stopped answers `not_booted`, not the old connection's failure.
        // A server that went away under the read (the framework restarted: it ends itself, #4524)
        // is started on the new system_server and asked once more.
        let read = |this: &mut Self| ANDROID_CONNS.with(device, || this.connect(device), |c| c.observe_value().map_err(reader_error));
        let mut frame = match read(self) {
            Err(e) if sim_android::ui::server_gone(&e) => read(self),
            other => other,
        }?;
        crate::reader_press::note_android(&mut frame);
        Ok(frame)
    }

    fn act(&mut self, device: &str, act: &Act) -> Result<Acted, String> {
        self.action(device, |c| c.act(act))
    }

    fn global(&mut self, device: &str, global: &Global) -> Result<Acted, String> {
        self.action(device, |c| c.global(global))
    }

    fn frame_current(&mut self, device: &str, stamp: &Stamp) -> Result<bool, String> {
        // Nothing is performed, so a server that went away under the question (the framework
        // restarted) is started anew and asked again: its epoch is another, and the answer is no.
        let ask = |this: &mut Self| {
            ANDROID_CONNS.with(
                device,
                || this.connect(device),
                |c| c.frame_current(&stamp.epoch, stamp.seq).map(|answer| answer.current).map_err(reader_error),
            )
        };
        match ask(self) {
            Err(e) if sim_android::ui::server_gone(&e) => ask(self),
            other => other,
        }
    }

    fn frame_current_stock(&mut self, device: &str, stamp: &Stamp) -> Result<bool, String> {
        if !self.is_stock_frame(stamp) {
            return Ok(false);
        }
        let (adb, sdk) = self.ready(device)?;
        let Some(then) = stock_prints().get(&adb.serial, stamp) else { return Ok(false) };
        let now = released(device, &adb, sdk, || stock_observe(&adb, None))?;
        // The read recorded what it looked like under its own stamp.
        let now = Stamp::of_frame(&now).and_then(|s| stock_prints().get(&adb.serial, &s));
        Ok(now == Some(then))
    }

    fn is_stock_frame(&self, stamp: &Stamp) -> bool {
        stamp.epoch == stock_epoch()
    }

    fn observe_stock(&mut self, device: &str) -> Result<Value, String> {
        self.observe_stock_within(device, None)
    }

    fn observe_stock_within(&mut self, device: &str, limit: Option<Duration>) -> Result<Value, String> {
        let (adb, sdk) = self.ready(device)?;
        released(device, &adb, sdk, || stock_observe(&adb, limit))
    }

    fn act_stock(&mut self, device: &str, act: &Act) -> Result<Acted, String> {
        let (adb, sdk) = self.ready(device)?;
        // The input runs before the reader comes back: it needs no UiAutomation, and the action
        // isn't held up by the reader's start.
        released(device, &adb, sdk, || {
            let frame = ObserveFrame::from_value(&stock_observe(&adb, None)?).map_err(|e| coded(code::EXTRACT, e))?;
            let input = sim_a11y::uiautomator_wire::plan(&frame, act).map_err(|e| coded(code::EXTRACT, e))?;
            adb.stock_input(&input.script()).map_err(reader_error)?;
            Ok(input.acted())
        })
    }

    fn watch(&mut self, device: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        let (adb, sdk) = self.ready(device)?;
        let (serial, device) = (adb.serial.clone(), device.to_owned());
        let exited = adb.clone();
        // A hand-off's wait covers the server's restart, which gets this device's start budget.
        let start_budget = adb.ui_start_budget();
        // The server the watch is on, by pid: what the device's exit file is asked about.
        let on = Arc::new(AtomicU32::new(0));
        let open = {
            let on = on.clone();
            move || {
                after_start(
                    || adb.ui_start(sdk.as_deref()).map(|server| on.store(server.pid, Ordering::SeqCst)),
                    android_start_error(sdk.as_deref()),
                    || adb.ui_connect().and_then(sim_android::ui::UiClient::watch),
                )
            }
        };
        // In the device's slot, so it doesn't connect to a reader that `android_screen_once` started
        // and is about to stop.
        let watch = ANDROID_CONNS.holding(&device, &open)?;
        // A stock call's hand-off stops the reader under this watch; it then watches anew (#2114),
        // in the device's slot and only while its feed hasn't ended, so the reopen never starts
        // the reader after `observe_stop` stopped it.
        let reopen = move |ended: &AtomicBool| crate::observe_handoff::reopen_unless_ended(&ANDROID_CONNS, &device, ended, &open);
        let wait = crate::observe_handoff::wait_limit(start_budget);
        // A framework restart ends the server too (#4524): the watch follows it to its replacement
        // when the server said so, or its connection closed and the device says this server (by its
        // pid, which another server's start doesn't change) left with the framework; a close at
        // another client's `observe_stop` ends the watch.
        let stream = crate::observe_handoff::Resuming::new(watch, &serial, Box::new(reopen))
            .waiting(wait)
            .after_restart(Box::new(move || exited.ui_exited_with_framework(on.load(Ordering::SeqCst))));
        Ok(Box::new(stream))
    }

    fn running(&mut self, device: &str) -> Result<bool, String> {
        let (adb, _) = self.ready(device)?;
        adb.ui_running().map_err(reader_error)
    }

    fn api_level(&mut self, device: &str) -> Option<u32> {
        let (adb, _) = self.ready(device).ok()?;
        // Asked twice: a failure here is a view read with the wrong rules.
        (0..2).find_map(|_| adb.ui_running_api().ok().flatten().filter(|api| *api > 0))
    }

    fn foreground_package(&mut self, device: &str) -> Option<String> {
        let (adb, _) = self.ready(device).ok()?;
        adb.foreground_package_if_any().ok().flatten()
    }

    fn stop(&mut self, device: &str) -> Result<bool, String> {
        let (adb, _) = self.ready(device)?;
        // The kept connection goes first, and the reader stops with the device's slot held: an
        // `observe` that comes meanwhile waits, then starts the reader anew.
        ANDROID_CONNS.close_with(device, || adb.ui_stop()).1.map_err(reader_error)
    }
}

/// The stock path's reads in this process (#2432): an epoch picked once, and a read counter.
static STOCK_SEQ: AtomicU64 = AtomicU64::new(0);

fn stock_epoch() -> &'static str {
    static EPOCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    EPOCH.get_or_init(|| {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        format!("{:016x}", sim_a11y::wire::fnv1a64(format!("stock/{}/{ns}", std::process::id()).as_bytes()))
    })
}

/// What the last stock reads looked like, for [`Reader::frame_current_stock`].
fn stock_prints() -> MutexGuard<'static, Prints> {
    static PRINTS: Mutex<Prints> = Mutex::new(Prints::new());
    PRINTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a stock read looked like, for [`Reader::frame_current_stock`]: the screen's fingerprint with
/// each node's draw order (#4679). `retry_if_no_change` and `wait_settled` leave the draw order out
/// (a pressed button flips it, #4660), but a gesture sent with an older frame must be refused when two
/// overlapping views swapped places, as the same point then lands on the other one.
fn stock_print(frame: &ObserveFrame) -> u64 {
    sim_core::act_settle::Snapshot::of(frame).fingerprint_ordered()
}

/// One stock read of the device `adb` reaches, as an observe frame; what it looked like is kept
/// under its `epoch` and `seq` (#4470).
fn stock_observe(adb: &sim_android::apps::Adb, limit: Option<Duration>) -> Result<Value, String> {
    let (printed, took) = adb.stock_read_within(limit).map_err(reader_error)?;
    let read = sim_a11y::uiautomator_wire::StockRead {
        device: adb.serial.clone(),
        epoch: stock_epoch().to_owned(),
        seq: STOCK_SEQ.fetch_add(1, Ordering::Relaxed) + 1,
        captured_ns: sim_hostclock::mono_ns(),
        read_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
    };
    let frame = sim_a11y::uiautomator_wire::observe_frame(&printed, &read).map_err(|e| coded(code::EXTRACT, e))?;
    if let (Some(stamp), Ok(typed)) = (Stamp::of_frame(&frame), ObserveFrame::from_value(&frame)) {
        stock_prints().record(&adb.serial, stamp, stock_print(&typed));
    }
    Ok(frame)
}

/// The UI server on the device `adb` reaches, as a hand-off stops and starts it.
struct AdbServer<'a> {
    adb: &'a sim_android::apps::Adb,
    sdk: Option<PathBuf>,
}

impl crate::observe_handoff::Server for AdbServer<'_> {
    fn running(&self) -> Result<bool, String> {
        self.adb.ui_running()
    }

    fn stop(&self) -> Result<bool, String> {
        self.adb.ui_stop()
    }

    fn start(&self) -> Result<(), String> {
        self.adb.ui_start(self.sdk.as_deref()).map(drop)
    }
}

/// Runs the stock path's `stock` on `device` with the UiAutomation connection simee's reader holds
/// handed over (#2114, `observe_handoff::released`): the kept connection is closed and the reader
/// stopped and started again with the device's slot held, so an `observe` that comes meanwhile
/// waits for the reader instead of connecting to one going away.
fn released<T>(
    device: &str,
    adb: &sim_android::apps::Adb,
    sdk: Option<PathBuf>,
    stock: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let server = AdbServer { adb, sdk };
    ANDROID_CONNS.close_with(device, || crate::observe_handoff::released(&adb.serial, &server, stock)).1
}

/// The screen on `device` through simee's reader for one read (`a11y_tree {backend: "native"}`,
/// `sim_android::Adb::screen_once`), with the device's slot held: an `observe`, or a `watch`'s
/// start, that comes meanwhile waits, then has a reader of its own.
pub fn android_screen_once(
    device: &str,
    adb: &sim_android::apps::Adb,
    sdk: Option<&std::path::Path>,
) -> Result<sim_android::a11y::Screen, String> {
    ANDROID_CONNS.holding(device, || adb.screen_once(sdk)).map_err(android_start_error(sdk))
}

/// [`android_screen_once`], or a dump when the reader can't be started or read, with why
/// (`sim_android::Adb::screen_auto`): `backend: auto`.
pub fn android_screen_auto(
    device: &str,
    adb: &sim_android::apps::Adb,
    sdk: Option<&std::path::Path>,
    layers: bool,
) -> Result<(sim_android::a11y::Screen, Option<String>), String> {
    ANDROID_CONNS.holding(device, || adb.screen_auto(sdk, layers))
}

/// `dump` on `device` with the UiAutomation connection handed over ([`released`]).
pub fn android_screen_stock<T>(
    device: &str,
    adb: &sim_android::apps::Adb,
    sdk: Option<PathBuf>,
    dump: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    released(device, adb, sdk, dump)
}

/// Each platform's reader, per connection.
pub struct Session {
    pub ios: Box<dyn Reader>,
    pub android: Box<dyn Reader>,
}

impl Default for Session {
    fn default() -> Session {
        #[cfg(target_os = "macos")]
        let ios: Box<dyn Reader> = Box::new(crate::observe_ios::IosReader::default());
        #[cfg(not(target_os = "macos"))]
        let ios: Box<dyn Reader> = Box::new(Unavailable { why: IOS_NOT_HERE });
        Session { ios, android: Box::new(AndroidReader::default()) }
    }
}

impl Session {
    /// A session whose Android reader uses this SDK and AVD home instead of the environment's.
    pub fn with_android(android: Android) -> Session {
        Session { android: Box::new(AndroidReader::with(android)), ..Session::default() }
    }

    pub fn reader(&mut self, platform: Platform) -> &mut dyn Reader {
        match platform {
            Platform::Ios => &mut *self.ios,
            Platform::Android => &mut *self.android,
        }
    }
}

/// `watch`'s parameters, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchArgs {
    pub cursor: Option<String>,
    pub wait: Duration,
    pub stop: bool,
}

/// Reads `cursor?`, `wait_ms?` (at most [`MAX_WAIT`]) and `stop?`.
pub fn watch_args(p: &Value) -> Result<WatchArgs, String> {
    let cursor = match p.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => return Err("`cursor` is empty: pass the one `watch` answered, or none".into()),
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => return Err(format!("`cursor` must be a string, not {other}")),
    };
    let wait = match p.get("wait_ms") {
        None | Some(Value::Null) => Duration::ZERO,
        Some(v) => Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?),
    };
    let stop = opt_bool(p, "stop")?.unwrap_or(false);
    if stop && cursor.is_none() {
        return Err("`stop` needs the `cursor` of the feed to stop".into());
    }
    Ok(WatchArgs { cursor, wait: wait.min(MAX_WAIT), stop })
}

/// The refusal of `automation: "assert"` where there is no automation mode.
fn automation_is_ios() -> String {
    "`automation: \"assert\"` is iOS's: Android has no automation mode to assert".into()
}

/// What an `observe` or `watch` call asks of an iOS device's automation mode (`automation?`,
/// #2228). Every iOS frame says whether it was on (`automation`), whichever is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Automation {
    /// `off` (or `report`, its older name): never set it. Android's only one.
    Off,
    /// `assert`: turn it on and hold it until the reader stops; refused (`busy`) while another
    /// simee process asserts it, and an error on a runtime that can't set it.
    Assert,
    /// iOS's default: as `Assert`, except that where another simee process already asserts it, or
    /// the runtime can't set it, the call reads as `Off` does instead of failing.
    Default,
}

impl Automation {
    /// Whether the call asks the reader to assert. Only the iOS reader asks (macOS builds).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn asserts(self) -> bool {
        self != Automation::Off
    }
}

/// Reads `automation?`: `off` (or `report`) or `assert`, which only iOS takes; left out, iOS
/// asserts ([`Automation::Default`]) and Android has nothing to set.
pub fn automation_arg(p: &Value, platform: Platform) -> Result<Automation, String> {
    match p.get("automation") {
        None | Some(Value::Null) => Ok(match platform {
            Platform::Ios => Automation::Default,
            Platform::Android => Automation::Off,
        }),
        Some(Value::String(s)) if s == "off" || s == "report" => Ok(Automation::Off),
        Some(Value::String(s)) if s == "assert" => match platform {
            Platform::Ios => Ok(Automation::Assert),
            Platform::Android => Err(automation_is_ios()),
        },
        Some(other) => Err(format!("`automation` is `assert` or `off`, not {other}")),
    }
}

/// What an `observe` or `watch` call asks of the frame's shape (`view?`, `display?`, `supplement?`,
/// #4462, #4468, #4476).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewArgs {
    /// `Some`: AutoMobile's tree of a display, or the reader's frame cut to one. `None`: the frame as
    /// the reader read it, every display.
    pub view: Option<ViewKey>,
    /// Merge a `uiautomator dump`'s nodes into a window the reader couldn't read.
    pub supplement: bool,
}

/// Reads `view?` (`raw`, the default, or `automobile`), and Android's `display?` (an id, `active` or
/// `all`) and `supplement?` (`observe`'s, the reader's frame), each refused where it would mean
/// nothing rather than ignored.
///
/// With no `display` the reader's frame is every display's, as it was before `display` (callers of
/// `observe` that name none read what they always did), and AutoMobile's tree is the display
/// AutoMobile's capture takes with none asked for (`active`).
pub fn view_args(p: &Value, platform: Platform, method: &str) -> Result<ViewArgs, String> {
    let automobile = match p.get("view") {
        None | Some(Value::Null) => false,
        Some(Value::String(v)) if v == "raw" => false,
        Some(Value::String(v)) if v == observe_view::AUTOMOBILE => true,
        Some(other) => return Err(format!("`view` is `raw` or `automobile`, not {other}")),
    };
    let display = DisplaySel::parse(p.get("display"))?;
    if display.is_some() && platform != Platform::Android {
        return Err("`display` is Android's: it picks the windows AutoMobile's capture reads for one display".to_owned());
    }
    if automobile && display == Some(DisplaySel::All) {
        // `observe` answers a frame for each display (#4552); a diff leads from one frame to the next.
        if method != "observe" {
            return Err("with `view: automobile`, `watch` reads one display: its diffs are of one frame, and that view has one for each \
                        display; give `display` an id or `active`, or `view: raw` for every display"
                .to_owned());
        }
        if p.get("scope").is_some_and(|s| !s.is_null()) {
            return Err("`scope` cuts one frame, and `view: automobile` with `display: all` has one for each display: give `display` an \
                        id or `active`"
                .to_owned());
        }
    }
    let supplement = opt_bool(p, "supplement")?.unwrap_or(false);
    if supplement {
        if platform != Platform::Android {
            return Err("`supplement` merges a `uiautomator dump` into Android's frame".to_owned());
        }
        if method != "observe" {
            return Err("`supplement` is `observe`'s: a dump takes seconds and hands the reader's connection over, which a watch can't do at each change".to_owned());
        }
        if Requested::parse(str_param(p, "backend"))? == Requested::Stock {
            return Err("`supplement` merges a dump into the reader's frame: with `backend: stock` the frame is the dump".to_owned());
        }
    }
    let view = match (automobile, display) {
        (false, None | Some(DisplaySel::All)) => None,
        (automobile, display) => Some(ViewKey { automobile, display: display.unwrap_or(DisplaySel::Active) }),
    };
    Ok(ViewArgs { view, supplement })
}

/// A reader's [`Stream`] shown as a view of its frames (#4462, #4476): AutoMobile's tree of a
/// display or the reader's frame cut to one. The frame it holds is the view of the reader's, and
/// each change the reader makes is the diff between the view before and the view after, so the
/// diffs a caller applies lead from one view to the next. A reader's diff that changes nothing the
/// view shows (a wrapper the rules prune moved, a window of another display) is no change of the
/// view, but the read it moved the reader to is the one a gesture's `frame` must name to stay
/// current (#4470): the view takes it and the change is a [`Change::Carry`], which the feed keeps
/// without waking a caller and gives with the next answer (merged with the ones before it).
struct ViewStream {
    inner: Box<dyn Stream>,
    key: ViewKey,
    api: Option<u32>,
    view: Frame,
}

impl ViewStream {
    fn open(inner: Box<dyn Stream>, key: ViewKey, api: Option<u32>) -> Result<ViewStream, String> {
        let view = observe_view::view_frame(inner.frame(), key, api).map_err(|e| coded(code::EXTRACT, e))?;
        Ok(ViewStream { inner, key, api, view })
    }

    fn next_view(&self) -> Result<Frame, String> {
        observe_view::view_frame(self.inner.frame(), self.key, self.api).map_err(|e| coded(code::EXTRACT, e))
    }
}

impl Stream for ViewStream {
    fn frame(&self) -> &Frame {
        &self.view
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        match self.inner.next(timeout)? {
            None => Ok(None),
            Some(event @ (Change::Event(_) | Change::Carry(_))) => Ok(Some(event)),
            Some(Change::Reset) => {
                self.view = self.next_view()?;
                Ok(Some(Change::Reset))
            }
            Some(Change::Diff(_)) => {
                let next = self.next_view()?;
                // `display: active` moved to another display: the frames' `view.display` is no
                // diff's to change, so the caller replaces what it holds.
                if next.view_display() != self.view.view_display() {
                    self.view = next;
                    return Ok(Some(Change::Reset));
                }
                let diff = self.view.diff(&next);
                let carry = diff.is_empty();
                if carry && next.seq() == self.view.seq() {
                    return Ok(None);
                }
                self.view = next;
                let diff = serde_json::to_value(&diff).map_err(|e| format!("couldn't write a diff: {e}"))?;
                // Nothing the view shows changed: it moves to the read the reader is on, with no changes.
                Ok(Some(if carry { Change::Carry(diff) } else { Change::Diff(diff) }))
            }
        }
    }

    fn end_flag(&self) -> Option<Arc<AtomicBool>> {
        self.inner.end_flag()
    }
}

/// `frame` with the nodes of a `uiautomator dump` merged into the window the reader couldn't read
/// (`supplement: true`, #4468): the dump is read (the reader's connection handed over for it, as
/// `backend: stock` does) only when the frame says it is short of nodes, and a dump that fails
/// leaves the frame as it was, saying why in `supplement`.
fn supplement_frame(reader: &mut dyn Reader, device: &str, frame: Value, limit: Option<Duration>) -> Value {
    if let Err(why) = observe_view::needs_supplement(&frame) {
        return observe_view::declined(&frame, &why);
    }
    // The app in front, before and after the dump: AutoMobile merges only when it didn't change.
    let before = reader.foreground_package(device);
    let dump = reader.observe_stock_within(device, limit);
    let after = reader.foreground_package(device);
    let foreground = before.filter(|b| after.as_deref() == Some(b.as_str()));
    match dump.and_then(|dump| observe_view::supplement(&frame, &dump, foreground.as_deref())) {
        Ok(merged) => merged,
        Err(why) => observe_view::declined(&frame, &format!("the dump couldn't be read: {why}")),
    }
}

/// The most `stock_timeout_ms` may be: what the read's three tries may take without it.
const MAX_STOCK_TIMEOUT_MS: u64 = 90_000;

/// `stock_timeout_ms`: how long `observe`'s `uiautomator` dumps may take in all (#4913).
fn stock_timeout(p: &Value, platform: Platform) -> Result<Option<Duration>, String> {
    let Some(v) = p.get("stock_timeout_ms").filter(|v| !v.is_null()) else { return Ok(None) };
    if platform != Platform::Android {
        return Err("`stock_timeout_ms` bounds Android's `uiautomator dump`: iOS has no stock read".to_owned());
    }
    match v.as_u64() {
        Some(ms) if (1..=MAX_STOCK_TIMEOUT_MS).contains(&ms) => Ok(Some(Duration::from_millis(ms))),
        _ => Err(format!("`stock_timeout_ms` is a whole number of milliseconds from 1 to {MAX_STOCK_TIMEOUT_MS}, not {v}")),
    }
}

/// Why `observe` has no `backend: stock` on iOS (#2430): what the stock tool lacks.
fn no_stock_path(platform: Platform) -> String {
    match platform {
        Platform::Ios => "observe has no stock path on iOS: `simctl` has no accessibility tree, no interface orientation and no \
                          per-process read errors; only simee's in-device helper reads them"
            .to_owned(),
        Platform::Android => "observe's stock path on Android is `uiautomator dump`".to_owned(),
    }
}

/// Whether a reader's error says it couldn't start on the device (an API below its floor, no dex),
/// so nothing was read or sent and Android's stock path may run instead (#2432).
pub fn unstarted(e: &str) -> bool {
    e.starts_with("unsupported: ") || e.starts_with("not_built: ")
}

/// How long `observe_stop` waits for the device's feed to let go of its reader.
const FEED_GONE_WITHIN: Duration = Duration::from_secs(10);

/// Runs `observe` or `watch` on the `platform` device `device` (resolved by the dispatcher).
pub fn call(reader: &mut dyn Reader, platform: Platform, device: &str, method: &str, p: &Value) -> Result<Value, String> {
    call_with(&FEEDS, reader, platform, device, method, p)
}

/// [`call`] with the process's feeds in `feeds` (the tests give their own, with a short idle time).
fn call_with(
    feeds: &Mutex<Option<Feeds>>,
    reader: &mut dyn Reader,
    platform: Platform,
    device: &str,
    method: &str,
    p: &Value,
) -> Result<Value, String> {
    match method {
        "observe" => {
            let automation = automation_arg(p, platform)?;
            let view = view_args(p, platform, "observe")?;
            let scope = crate::part_of_screen::ScopeArgs::of(p)?;
            let suggest = crate::part_of_screen::suggest_arg(p)?;
            let stock_limit = stock_timeout(p, platform)?;
            // The resident reader first (#2430). iOS has no stock path: `backend: stock` is
            // answered `unsupported` before anything runs. Android's is `uiautomator dump`
            // (#2432), which `auto` reads when the reader fails.
            if platform == Platform::Ios && Requested::parse(str_param(p, "backend"))? == Requested::Stock {
                return Err(coded(code::UNSUPPORTED, no_stock_path(platform)));
            }
            // The reader's failure, unless it couldn't start here: `auto` reads stock only when
            // the reader can't run on the device (a busy, an extract or a device that stopped
            // would fail a dump too), and any other failure is answered as it was, with its code.
            let mut ctx: (&mut dyn Reader, Option<String>) = (&mut *reader, None);
            let mut frame = crate::backend::run(
                "observe",
                platform,
                p,
                &mut ctx,
                |_| None,
                (
                    |_| Ok(()),
                    |(reader, failed), ()| {
                        reader.observe(device, automation).inspect_err(|e| {
                            if !unstarted(e) {
                                *failed = Some(e.clone());
                            }
                        })
                    },
                ),
                (
                    |(_, failed)| match failed.take() {
                        Some(e) => Err(e),
                        None if platform == Platform::Android => Ok(()),
                        None => Err(no_stock_path(platform)),
                    },
                    |(reader, _), ()| reader.observe_stock_within(device, stock_limit),
                ),
            )?;
            // From the frame as it was read: a `view` or a `scope` leaves out what covers a node.
            let suggested =
                suggest.map(|n| ObserveFrame::from_value(&frame).map(|f| sim_core::selector::suggest::suggest(&f, n))).transpose()?;
            if let Some(key) = view.view {
                let api = key.automobile.then(|| reader.api_level(device)).flatten();
                frame = observe_view::view_of(&frame, key, api)?;
            }
            if view.supplement {
                frame = supplement_frame(reader, device, frame, stock_limit);
            }
            if let Some(scope) = scope {
                scope.apply(&mut frame)?;
            }
            // Last: a `view` and a `scope` read the identity off the windows they leave.
            if let Some(host) = crate::sdk_host::SdkHost::of(device) {
                sim_a11y::screen::stamp_sdk_route(&mut frame, |app| host.route(app));
            }
            if let Some(suggested) = suggested {
                frame["suggestions"] = Value::Array(suggested);
            }
            Ok(frame)
        }
        "watch" => {
            reader.available()?;
            let args = watch_args(p)?;
            let kinds = sim_core::ui_events::parse_kinds(p.get("kinds"))?;
            let automation = automation_arg(p, platform)?;
            let view = view_args(p, platform, "watch")?;
            let feed_id = args.cursor.as_deref().and_then(parse_cursor).map(|(id, _)| id);
            let key = FeedKey { platform, device: device.to_owned(), view: view.view };
            let ended = |end: End| {
                let mut out = json!({"cursor": args.cursor, "frames": [], "events": [], "ended": true});
                if end.lost_events(args.cursor.as_deref()) {
                    out["events_dropped"] = true.into();
                }
                if let Some(e) = end.error {
                    out["error"] = e.into();
                }
                out
            };
            if args.stop {
                let mut out = json!({"cursor": args.cursor, "frames": [], "events": []});
                match with_feeds(feeds, |f| f.stop(&key, feed_id)) {
                    Stop::Stopped(end) => {
                        out["stopped"] = true.into();
                        out["ended"] = true.into();
                        if end.lost_events(args.cursor.as_deref()) {
                            out["events_dropped"] = true.into();
                        }
                    }
                    Stop::Ended(end) => {
                        out["stopped"] = false.into();
                        let why = end.error.map_or_else(String::new, |e| format!(" ({e})"));
                        out["note"] = format!("nothing was stopped: this cursor's feed had already ended{why}").into();
                    }
                    Stop::Unknown => {
                        out["stopped"] = false.into();
                        out["note"] = format!(
                            "nothing was stopped: this cursor names no watch feed of {device} in this process (another process's \
                             cursor, or one older than the last {TOMBSTONES} ended feeds)"
                        )
                        .into();
                    }
                }
                return Ok(out);
            }
            let mut started = false;
            let found = feed_for(feeds, key, feed_id, || {
                started = true;
                let stream = reader.watch(device, automation)?;
                match view.view {
                    None => Ok(stream),
                    Some(key) => {
                        let api = key.automobile.then(|| reader.api_level(device)).flatten();
                        Ok(Box::new(ViewStream::open(stream, key, api)?) as Box<dyn Stream>)
                    }
                }
            })?;
            // A feed that was already running: its reader asserts from now on. The default asks
            // only at a join (no cursor), not at every poll of the feed.
            let joins = automation == Automation::Assert || (automation == Automation::Default && args.cursor.is_none());
            if joins && !started && matches!(found, Found::Feed(_)) {
                reader.assert_automation(device, automation)?;
            }
            match found {
                Found::Feed(feed) => Ok(feed.poll(args.cursor.as_deref(), args.wait, &kinds)),
                Found::Ended(end) => Ok(ended(end)),
                Found::Start => Err("a watch feed was neither found nor started".into()),
            }
        }
        "observe_stop" => {
            reader.available()?;
            // The feed ends first, so the reader going away isn't its error, and its thread is let
            // finish: it drops its stream, and with it (on iOS) its hold on the helper, before the
            // reader stops.
            let key = FeedKey { platform, device: device.to_owned(), view: None };
            let ended = with_feeds(feeds, |f| f.end_device(&key));
            let watch_ended = !ended.is_empty();
            for feed in ended {
                feed.wait_finished(FEED_GONE_WITHIN);
            }
            let stopped = reader.stop(device)?;
            Ok(json!({"stopped": stopped, "watch_ended": watch_ended}))
        }
        "act" => {
            reader.available()?;
            // iOS's paths are `ios::act_text` (#2434) and `ios::act_node` (#2429); Android's run
            // here: the reader, or `input` at the node's bounds (#2432).
            if platform != Platform::Android {
                crate::backend::refuse_on_bypass(
                    "act",
                    p,
                    &format!("on {} ({})", platform.label(), need_str(p, "action").unwrap_or("this action")),
                )?;
            }
            if platform == Platform::Android && str_param(p, "action") == Some("append_text") {
                return Err(coded(
                    code::UNSUPPORTED,
                    "append_text is iOS's: on Android, set_text the field's value (observe gives it) with the text after it",
                ));
            }
            let window = p.get("window").and_then(Value::as_i64).ok_or("`window` must be a window's `id` from observe or watch")?;
            let key = need_str(p, "key")?;
            let action = need_str(p, "action")?;
            let act =
                Act::new(window, key, action, p.get("args").unwrap_or(&Value::Null))?.expecting(p.get("expect").unwrap_or(&Value::Null))?;
            // Only `act_around` leaves the parameter on the call: the reader then holds its answer (#4559).
            let quiet = sim_core::act_settle::Options::parse(p.get("wait_settled"), false)?.and_then(|o| o.quiet());
            let act = Act { quiet, ..act };
            let answer = |acted: Acted| {
                let mut out = json!({"accepted": acted.accepted, "offered": acted.offered, "window": window, "key": key, "action": action});
                if let Some(held) = acted.held {
                    out[HELD] = json!(held);
                }
                out
            };
            if platform != Platform::Android {
                return reader.act(device, &act).map(answer);
            }
            let mut reader: &mut dyn Reader = reader;
            crate::backend::run(
                "act",
                platform,
                p,
                &mut reader,
                |_| None,
                (
                    |_| Ok(()),
                    // A reader that couldn't start here (too old an API, no dex) sent nothing, so
                    // `auto` may act through input instead.
                    |reader, ()| {
                        reader.act(device, &act).map(answer).map_err(|e| if unstarted(&e) { sim_core::backend::refused(e) } else { e })
                    },
                ),
                (
                    |_| Ok(()),
                    |reader, ()| {
                        let mut out = answer(reader.act_stock(device, &act)?);
                        out["via"] = json!("input");
                        Ok(out)
                    },
                ),
            )
        }
        "global_action" => {
            reader.available()?;
            let global = Global::new(need_str(p, "action")?)?;
            let acted = reader.global(device, &global)?;
            Ok(json!({"accepted": acted.accepted, "action": global.action}))
        }
        "hit_test" => {
            reader.available()?;
            let coord = |name: &str| {
                p.get(name)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .map(|v| v.floor() as i32)
                    .ok_or_else(|| format!("`{name}` must be a number of screen pixels"))
            };
            let (x, y) = (coord("x")?, coord("y")?);
            let display = match p.get("display") {
                None | Some(Value::Null) => 0,
                Some(v) => v.as_i64().ok_or_else(|| format!("`display` must be a display's `id` from observe, not {v}"))?,
            };
            let observed = reader.observe(device, Automation::Off)?;
            let frame = ObserveFrame::from_value(&observed).map_err(|e| coded(code::EXTRACT, e))?;
            sim_a11y::act::check_point_on_display(&frame, display, x, y)?;
            Ok(match sim_a11y::act::hit_test(&frame, display, x, y) {
                Some((window, node)) => {
                    let mut node = node.clone();
                    node.children.clear();
                    json!({"hit": true, "window": window.id, "key": node.key, "node": node, "seq": frame.seq})
                }
                None => json!({"hit": false, "window": null, "key": null, "node": null, "seq": frame.seq}),
            })
        }
        other => Err(format!("`{other}` isn't an observe method")),
    }
}

static FEEDS: Mutex<Option<Feeds>> = Mutex::new(None);

/// Feed ids: a per-process start, so a cursor from another process's feed doesn't name one here.
static NEXT_FEED: AtomicU64 = AtomicU64::new(0);

fn next_feed_id() -> u64 {
    if NEXT_FEED.load(Ordering::Relaxed) == 0 {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let seed = (u64::from(std::process::id()) << 32 | u64::from(ns)) & 0x7fff_ffff_ffff_0000 | 1;
        let _ = NEXT_FEED.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
    }
    NEXT_FEED.fetch_add(1, Ordering::Relaxed)
}

fn with_feeds<T>(feeds: &Mutex<Option<Feeds>>, f: impl FnOnce(&mut Feeds) -> T) -> T {
    let mut guard = feeds.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(|| Feeds::new(FEED_BYTES, FEED_IDLE, MAX_FEEDS)))
}

/// The feed for `key` (or that the cursor's feed ended), started with `start` when there is none.
/// `start` (the reader's `watch`, which may start the reader on the device) runs without the lock;
/// when two calls start the same feed at once, the first one in is kept and the other's stream is
/// dropped.
fn feed_for(
    feeds: &Mutex<Option<Feeds>>,
    key: FeedKey,
    id: Option<u64>,
    start: impl FnOnce() -> Result<Box<dyn Stream>, String>,
) -> Result<Found, String> {
    match with_feeds(feeds, |f| f.find(&key, id))? {
        Found::Start => {}
        found => return Ok(found),
    }
    let stream = start()?;
    with_feeds(feeds, |f| f.insert(key, id, stream))
}

/// What [`Feeds::find`] found for a caller.
enum Found {
    /// The device's running feed.
    Feed(Arc<Feed>),
    /// The caller's cursor names a feed that ended.
    Ended(End),
    /// No feed: start one.
    Start,
}

/// What is remembered of a feed that ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct End {
    /// Why, when the reader failed.
    error: Option<String>,
    /// The position of its last UI event: the events went with the feed.
    events: u64,
}

impl End {
    /// Whether the feed ended with events after `cursor`, one of its own, unread.
    fn lost_events(&self, cursor: Option<&str>) -> bool {
        cursor.and_then(parse_cursor).is_some_and(|(_, at)| at < self.events)
    }
}

/// What [`Feeds::stop`] did.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Stopped(End),
    /// The cursor's feed had already ended.
    Ended(End),
    /// The cursor names no feed of the device this process ran.
    Unknown,
}

/// What a feed follows: one device.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FeedKey {
    platform: Platform,
    device: String,
    /// The view of a feed (`view`, `display`); `None` is the reader's frame as it is. A device runs one
    /// feed of each view; `stop`, `observe_stop` and a cursor's tombstone name the device, whatever
    /// the view.
    view: Option<ViewKey>,
}

impl FeedKey {
    fn same_device(&self, other: &FeedKey) -> bool {
        self.platform == other.platform && self.device == other.device
    }
}

/// The feeds of this process: the running one of each device, and the last [`TOMBSTONES`] that
/// ended.
struct Feeds {
    feeds: HashMap<FeedKey, Arc<Feed>>,
    /// Each ended feed's device, id and end, oldest first.
    ended: VecDeque<(FeedKey, u64, End)>,
    capacity: usize,
    idle: Duration,
    most: usize,
}

impl Feeds {
    fn new(capacity: usize, idle: Duration, most: usize) -> Feeds {
        Feeds { feeds: HashMap::new(), ended: VecDeque::new(), capacity, idle, most }
    }

    /// Moves the feeds that ended (the reader failed or nobody read them) to the tombstones.
    fn sweep(&mut self) {
        let mut gone = Vec::new();
        self.feeds.retain(|key, feed| {
            let state = feed.state();
            if state.ended {
                gone.push((key.clone(), feed.id, state.end()));
            }
            !state.ended
        });
        for (key, id, end) in gone {
            self.bury(key, id, end);
        }
    }

    fn bury(&mut self, key: FeedKey, id: u64, end: End) {
        self.ended.push_back((key, id, end));
        while self.ended.len() > TOMBSTONES {
            self.ended.pop_front();
        }
    }

    /// The end of feed `id` of `key`, when it is one that ended.
    fn tombstone(&self, key: &FeedKey, id: Option<u64>) -> Option<End> {
        let id = id?;
        self.ended.iter().rev().find(|(k, i, _)| k.same_device(key) && *i == id).map(|(.., end)| end.clone())
    }

    /// What a caller with feed `id`'s cursor (or none) gets for `key`: the running feed, or that
    /// the cursor's feed ended (it reads that, and why), or [`Found::Start`]: start one, refused
    /// when `most` run. A cursor of no feed this process knows gets the running feed, which
    /// resets it.
    fn find(&mut self, key: &FeedKey, id: Option<u64>) -> Result<Found, String> {
        self.sweep();
        if let Some(feed) = self.feeds.get(key)
            && (id.is_none_or(|id| id == feed.id) || self.tombstone(key, id).is_none())
        {
            feed.state().used = Instant::now();
            return Ok(Found::Feed(feed.clone()));
        }
        if let Some(end) = self.tombstone(key, id) {
            return Ok(Found::Ended(end));
        }
        let running = self.feeds.len();
        if running >= self.most {
            return Err(format!(
                "{running} watch feeds are running in this process, the most it runs: poll one with its cursor, stop one, or let \
                 one end (a feed nobody reads stops after 5 minutes)"
            ));
        }
        Ok(Found::Start)
    }

    /// Ends the feed for `key` if it is feed `id` (a stale cursor never stops a newer feed).
    fn stop(&mut self, key: &FeedKey, id: Option<u64>) -> Stop {
        self.sweep();
        let running = self.feeds.iter().find(|(k, feed)| k.same_device(key) && Some(feed.id) == id).map(|(k, _)| k.clone());
        if let Some(running) = running
            && let Some(feed) = self.feeds.remove(&running)
        {
            let end = feed.end(None);
            self.bury(running, feed.id, end.clone());
            return Stop::Stopped(end);
        }
        match self.tombstone(key, id) {
            Some(end) => Stop::Ended(end),
            None => Stop::Unknown,
        }
    }

    /// Ends the running feeds of `key`'s device, whatever their id or view (`observe_stop`); the
    /// feeds that ran.
    fn end_device(&mut self, key: &FeedKey) -> Vec<Arc<Feed>> {
        self.sweep();
        let running: Vec<FeedKey> = self.feeds.keys().filter(|k| k.same_device(key)).cloned().collect();
        let mut ended = Vec::new();
        for k in running {
            if let Some(feed) = self.feeds.remove(&k) {
                let end = feed.end(None);
                self.bury(k, feed.id, end);
                ended.push(feed);
            }
        }
        ended
    }

    fn insert(&mut self, key: FeedKey, id: Option<u64>, stream: Box<dyn Stream>) -> Result<Found, String> {
        match self.find(&key, id)? {
            Found::Start => {}
            found => return Ok(found),
        }
        let feed = Feed::start(stream, self.capacity, self.idle)?;
        self.feeds.insert(key, feed.clone());
        Ok(Found::Feed(feed))
    }
}

/// One device's feed: its thread owns the reader's stream and takes each change into `state`;
/// callers read from there and wait on `changed`.
struct Feed {
    id: u64,
    state: Mutex<FeedState>,
    changed: Condvar,
    /// Disconnected once the feed's thread has ended and dropped its stream.
    finished: Mutex<Option<mpsc::Receiver<()>>>,
    /// The stream's [`Stream::end_flag`], set when the feed ends.
    end_flag: Option<Arc<AtomicBool>>,
}

struct FeedState {
    /// The whole frame as of `head`.
    frame: Frame,
    /// Each kept diff with its position (base + 1, base + 2, ...), size and whether it only moves
    /// the caller to a newer read (a settled carry: no change to wake anyone for), oldest first.
    diffs: VecDeque<(u64, usize, Value, bool)>,
    bytes: usize,
    capacity: usize,
    /// The position of the last change (a diff or a reset).
    head: u64,
    /// The carries since the last position, merged into one diff: `frame` is already on the read it
    /// names, and it is given (taking a position) with the next answer, or before the next diff.
    carry: Option<Value>,
    /// The position of the last reset: a cursor before it can't be brought forward by diffs.
    base: u64,
    used: Instant,
    waiting: usize,
    /// The reader failed, `stop` ended it, or nobody read it for the idle time.
    ended: bool,
    /// Why the reader's watch failed, when it did.
    error: Option<String>,
    /// The position of the last diff dropped for the bytes: a cursor before it can't be brought
    /// forward by diffs.
    dropped: u64,
    /// Each kept transient UI event with its position, oldest first, at most [`MAX_EVENTS`].
    events: VecDeque<(u64, UiEvent)>,
    /// The position of the last event dropped: for the count, or with the feed when it ended.
    events_dropped: u64,
    /// The repeats of one appearance, dropped before they take a position.
    dedupe: Dedupe,
}

impl FeedState {
    /// A carry moves the whole frame (a fresh watch starts from it) and waits, merged with those
    /// before it, for the next answer: it takes no position and wakes no one.
    fn carry(&mut self, diff: Value, frame: Frame) {
        match &mut self.carry {
            None => self.carry = Some(diff),
            Some(held) => {
                // One diff from where the first started to where the last ended.
                for field in ["seq", "captured_ns", "device_uptime_ms", "read_ms"] {
                    if let Some(v) = diff.get(field) {
                        held[field] = v.clone();
                    }
                }
                // What led to each read is what led to the merged one: none is left out.
                if let Some(more) = diff.get("causes").and_then(Value::as_array) {
                    merge_causes(held, more);
                }
            }
        }
        self.frame = frame;
    }

    /// Gives the carry waiting, if there is one, a position (before the diff or the answer that
    /// follows it, so every caller who reads past it holds the read the next diff leads from).
    fn settle(&mut self) {
        if let Some(diff) = self.carry.take() {
            self.queue(diff, true);
        }
    }

    fn push(&mut self, diff: Value, frame: Frame) {
        self.settle();
        self.queue(diff, false);
        self.frame = frame;
    }

    fn queue(&mut self, diff: Value, carried: bool) {
        let size = json_len(&diff);
        self.head += 1;
        self.bytes += size;
        self.diffs.push_back((self.head, size, diff, carried));
        while self.bytes > self.capacity {
            let Some((seq, size, ..)) = self.diffs.pop_front() else { break };
            self.bytes -= size;
            self.dropped = seq;
        }
    }

    /// A transient UI event takes the next position, unless it repeats one just kept. It moves no
    /// frame, and outlives a reset: what a caller missed is still its to read.
    fn event(&mut self, event: UiEvent) -> bool {
        if !self.dedupe.admit(&event) {
            return false;
        }
        self.head += 1;
        self.events.push_back((self.head, event));
        while self.events.len() > MAX_EVENTS {
            if let Some((seq, _)) = self.events.pop_front() {
                self.events_dropped = seq;
            }
        }
        true
    }

    /// The feed is over: what it kept goes, and its unread events count as dropped.
    fn finish(&mut self) {
        self.ended = true;
        self.events_dropped = self.events.back().map_or(self.events_dropped, |(seq, _)| *seq);
        self.diffs.clear();
        self.events.clear();
        self.bytes = 0;
    }

    /// What is remembered of the feed once it has ended.
    fn end(&self) -> End {
        End { error: self.error.clone(), events: self.events_dropped }
    }

    fn reset(&mut self, frame: Frame) {
        self.carry = None;
        self.head += 1;
        self.base = self.head;
        self.diffs.clear();
        self.bytes = 0;
        self.frame = frame;
    }

    /// Whether diffs can bring a caller at `at` to `head`: none after it were dropped and no
    /// reset came after it. (Positions count events too, so the kept diffs aren't contiguous.)
    fn reaches(&self, at: u64) -> bool {
        at >= self.base && at >= self.dropped
    }

    /// Whether a caller at `at` that reads the events of `kinds` has anything after it: a diff, a
    /// reset, dropped events, or an event of those kinds. An event of a kind it filtered out takes a
    /// position but is nothing to it, so it doesn't end the caller's wait (#3048).
    fn news(&self, at: u64, kinds: &[Kind]) -> bool {
        self.head != at
            && (!self.reaches(at)
                || at < self.events_dropped
                // A settled carry moves a caller to a newer read, which is no change to wake one for:
                // another caller's answer gave it its position (#4612).
                || self.diffs.iter().rev().take_while(|(seq, ..)| *seq > at).any(|(.., carried)| !carried)
                || self.events.iter().rev().take_while(|(seq, _)| *seq > at).any(|(_, e)| kinds.contains(&e.kind)))
    }
}

impl Feed {
    fn start(stream: Box<dyn Stream>, capacity: usize, idle: Duration) -> Result<Arc<Feed>, String> {
        let state = FeedState {
            frame: stream.frame().clone(),
            diffs: VecDeque::new(),
            bytes: 0,
            capacity,
            head: 0,
            carry: None,
            base: 0,
            used: Instant::now(),
            waiting: 0,
            ended: false,
            error: None,
            dropped: 0,
            events: VecDeque::new(),
            events_dropped: 0,
            dedupe: Dedupe::default(),
        };
        let (done, finished) = mpsc::channel::<()>();
        let feed = Arc::new(Feed {
            id: next_feed_id(),
            state: Mutex::new(state),
            changed: Condvar::new(),
            finished: Mutex::new(Some(finished)),
            end_flag: stream.end_flag(),
        });
        let reading = feed.clone();
        std::thread::Builder::new()
            .name("simee-watch-feed".into())
            // The stream drops when `run` returns, which closes the reader's connection; `done`
            // goes after it.
            .spawn(move || {
                reading.run(stream, idle);
                drop(done);
            })
            .map_err(|e| format!("can't start a watch feed: {e}"))?;
        Ok(feed)
    }

    /// Waits up to `within` for the feed's thread to end (after [`Feed::end`]); whether it did.
    fn wait_finished(&self, within: Duration) -> bool {
        let Some(rx) = self.finished.lock().unwrap_or_else(PoisonError::into_inner).take() else { return true };
        matches!(rx.recv_timeout(within), Err(mpsc::RecvTimeoutError::Disconnected) | Ok(()))
    }

    fn state(&self) -> MutexGuard<'_, FeedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the feed: kept diffs go, waiting callers get `ended` (with `error` when given).
    fn end(&self, error: Option<String>) -> End {
        if let Some(flag) = &self.end_flag {
            flag.store(true, Ordering::SeqCst);
        }
        let mut state = self.state();
        state.finish();
        state.error = state.error.take().or(error);
        let end = state.end();
        drop(state);
        self.changed.notify_all();
        end
    }

    /// The feed's thread: takes each change from the stream, and ends the feed when the stream
    /// fails, `stop` ended it, or nobody has read (or waited on) it for `idle`.
    fn run(&self, mut stream: Box<dyn Stream>, idle: Duration) {
        let tick = TICK.min(idle / 4).max(Duration::from_millis(5));
        loop {
            // The frame is copied (its windows are shared, not their trees) before the lock is taken.
            let got = stream.next(tick).map(|change| change.map(|c| (c, stream.frame().clone())));
            let mut state = self.state();
            if state.ended {
                return;
            }
            let mut wake = true;
            match got {
                Ok(Some((Change::Diff(diff), frame))) => state.push(diff, frame),
                Ok(Some((Change::Carry(diff), frame))) => {
                    state.carry(diff, frame);
                    wake = false;
                }
                Ok(Some((Change::Reset, frame))) => state.reset(frame),
                Ok(Some((Change::Event(event), _))) => wake = state.event(*event),
                Ok(None) => wake = false,
                Err(e) => {
                    state.finish();
                    state.error = Some(e);
                }
            }
            if !state.ended && state.waiting == 0 && state.used.elapsed() >= idle {
                state.finish();
                wake = true;
            }
            let ended = state.ended;
            drop(state);
            if wake {
                self.changed.notify_all();
            }
            if ended {
                return;
            }
        }
    }

    /// The answer to one `watch` call (`docs/observe.md` "Watching"), with the events of `kinds`.
    fn poll(&self, cursor: Option<&str>, wait: Duration, kinds: &[Kind]) -> Value {
        let mut state = self.state();
        state.used = Instant::now();
        let id = self.id;
        let answer = |state: &FeedState, frames: Vec<Value>, reset: bool| {
            // The events after the caller's position: none for a join, which starts from now.
            let after = cursor.and_then(parse_cursor).filter(|(feed, at)| *feed == id && *at <= state.head).map(|(_, at)| at);
            let events: Vec<Value> = after.map_or_else(Vec::new, |at| {
                state
                    .events
                    .iter()
                    .filter(|(seq, e)| *seq > at && kinds.contains(&e.kind))
                    .filter_map(|(_, e)| serde_json::to_value(e).ok())
                    .collect()
            });
            let mut out = json!({"cursor": format!("{id}:{}", state.head), "frames": frames, "events": events});
            if after.is_some_and(|at| at < state.events_dropped) {
                out["events_dropped"] = true.into();
            }
            if reset {
                out["reset"] = true.into();
            }
            if state.ended {
                out["ended"] = true.into();
                if let Some(e) = &state.error {
                    out["error"] = e.clone().into();
                }
            }
            out
        };
        let whole = |state: &FeedState| vec![state.frame.to_value()];
        let at = match cursor.map(parse_cursor) {
            None => {
                state.settle();
                return answer(&state, whole(&state), false);
            }
            Some(Some((feed, at))) if feed == id && at <= state.head => at,
            Some(_) => {
                state.settle();
                return answer(&state, whole(&state), true);
            }
        };
        if !state.news(at, kinds) && !state.ended && !wait.is_zero() {
            let deadline = Instant::now() + wait;
            state.waiting += 1;
            while !state.news(at, kinds) && !state.ended {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
            }
            state.waiting -= 1;
            state.used = Instant::now();
        }
        if state.ended && state.head != at {
            // What it kept went when it ended: nothing after `at` is left to give.
            return answer(&state, Vec::new(), false);
        }
        // The answer ends the caller's wait (a change, or its time): the carry waiting goes with it.
        state.settle();
        if !state.reaches(at) {
            return answer(&state, whole(&state), true);
        }
        let frames = state.diffs.iter().filter(|(seq, ..)| *seq > at).map(|(_, _, d, _)| d.clone()).collect();
        answer(&state, frames, false)
    }
}

/// `more`'s `causes` folded into `held`'s, as [`sim_a11y::watch::Causes::merge`] folds them: each cause
/// once with its counts added, in the order first seen, and past [`sim_a11y::watch::Causes::MAX`]
/// distinct ones the rest only counted in the `more` entry.
fn merge_causes(held: &mut Value, more: &[Value]) {
    const MORE: &str = "more";
    let is_more = |c: &Value| c["source"] == MORE;
    let count = |c: &Value| c["count"].as_u64().unwrap_or(0);
    let mut causes: Vec<Value> = held.get("causes").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut dropped: u64 = causes.iter().filter(|c| is_more(c)).map(count).sum();
    causes.retain(|c| !is_more(c));
    for c in more {
        if is_more(c) {
            dropped += count(c);
            continue;
        }
        let same = |other: &Value| {
            let (Some(a), Some(b)) = (c.as_object(), other.as_object()) else { return false };
            a.len() == b.len() && a.iter().all(|(k, v)| k == "count" || b.get(k) == Some(v))
        };
        if let Some(found) = causes.iter_mut().find(|other| same(other)) {
            found["count"] = (count(found) + count(c)).into();
        } else if causes.len() < sim_a11y::watch::Causes::MAX {
            causes.push(c.clone());
        } else {
            dropped += count(c);
        }
    }
    if dropped > 0 {
        causes.push(json!({"source": MORE, "count": dropped}));
    }
    held["causes"] = causes.into();
}

/// The bytes of `value` as JSON, counted without building them.
fn json_len(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_or(0, |()| count.0)
}

/// `<feed>:<position>`.
fn parse_cursor(cursor: &str) -> Option<(u64, u64)> {
    let (id, at) = cursor.split_once(':')?;
    Some((id.parse().ok()?, at.parse().ok()?))
}

#[cfg(test)]
mod tests;

/// A reader both this module's tests and the table's drive.
#[cfg(any(test, feature = "testing"))]
pub mod testing;
