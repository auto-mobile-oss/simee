//! The live device a window shows. iOS devices come from the simulator service, which exists only
//! on macOS; elsewhere the iOS side lists no devices and never connects, so the window, its
//! headless scenes and its tests still build and run.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(any(target_os = "macos", test))]
use std::sync::{Arc, Condvar};
#[cfg(any(target_os = "macos", test))]
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", test))]
use sim_core::form_factor::FormFactor;
use sim_core::hid::Orientation;
use sim_core::rotation::Rotation;

#[cfg(target_os = "macos")]
pub use crate::ios::{Context, Live, boot, list, open_context, probe_service};
#[cfg(not(target_os = "macos"))]
pub use unavailable::{Context, Live, boot, list, open_context, probe_service};

impl crate::controls::Pad for Live {
    fn button(&self, button: sim_core::hid::Button, direction: sim_core::hid::Direction) -> Result<(), String> {
        Live::button(self, button, direction)
    }

    fn rotate(&mut self) -> Result<(), String> {
        Live::rotate(self)
    }

    fn toggle_appearance(&mut self) -> Result<(), String> {
        Live::toggle_appearance(self)
    }

    fn crown(&self, ticks: i32) -> Result<(), String> {
        Live::crown(self, ticks)
    }
}

#[cfg(any(target_os = "macos", test))]
/// How long after a Rotate a read that disagrees with it is taken as stale. Measured on an iPhone
/// 17 Pro simulator (iOS 27.2, 12 turns polled every 2 ms): backboardd reports a new orientation
/// 3.8 to 7.6 ms after `set_orientation` (median 5.0 ms), so this is 60x the worst.
pub const TURN_SETTLE: Duration = Duration::from_millis(500);

/// A Rotate of this window the device hasn't reported yet.
#[derive(Clone, Copy, Debug)]
struct Pending {
    /// Which press it was ([`Shared::press`]): only that press's answer settles it.
    #[cfg_attr(not(any(target_os = "macos", test)), expect(dead_code, reason = "only the Duo's rotate thread settles a press"))]
    press: u64,
    target: Orientation,
    turn: Rotation,
    /// When reads that disagree stop being stale; `None` until the press's answer (an iPhone
    /// Duo's sweep, however long it runs: `Shared::settled`, `Shared::abandon_turn`).
    until: Option<Instant>,
}

impl Pending {
    /// Whether the press still holds the turn at `now`.
    fn holds(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

#[cfg(any(target_os = "macos", test))]
/// The turn the screen shown takes once the device is at `next`, for a Rotate to show at once:
/// the API's rule ([`sim_core::rotation::ios_upright`] on its stored turn, as
/// `sim_api::upright_turn` falls back to), from a screen `raw` pixels as stored. An iPhone's
/// interface doesn't follow it upside down ([`sim_core::rotation::ios_interface`]), so there the
/// turn `shown` now stays.
pub fn turn_at(device_type_id: &str, form_factor: Option<FormFactor>, raw: (u32, u32), next: Orientation, shown: Rotation) -> Rotation {
    if sim_core::rotation::ios_interface(form_factor, next, None) != next {
        return shown;
    }
    sim_core::rotation::ios_upright(device_type_id, form_factor, raw, None, || next)
}

#[cfg(any(target_os = "macos", test))]
/// The interface orientation the turn `shown` of a screen `raw` pixels as stored stands for (the
/// stored turn undone): where an iPhone Duo's next Rotate turns on from, as its interface
/// follows the display tool's sweep (#880) while backboardd's orientation needn't.
pub fn interface_of(device_type_id: &str, raw: (u32, u32), shown: Rotation) -> Orientation {
    let interface = shown.then(sim_core::duo::stored_turn(device_type_id, raw).inverse());
    Orientation::ALL[interface.quarters() as usize % Orientation::ALL.len()]
}

/// Shared between the UI and the capture thread.
#[derive(Default)]
pub struct Shared {
    pub stop: AtomicBool,
    /// Where a control's failure goes to reach the status line ([`Shared::report`]): the window's
    /// outbox, set once it drives the device. Without one the failure goes to stderr.
    outbox: Mutex<Option<(crate::work::Outbox, String)>>,
    /// The screen shown, in one word so a reader never sees one screen's turn with another's size
    /// (an iPhone Duo's fold swaps them together): the low 32 bits are the framebuffer's size in
    /// pixels, packed `w << 16 | h`, 0 until the first frame (the panel's: it keeps its size as
    /// the device turns); the bits above are how far its picture turns clockwise to show upright,
    /// in quarter turns: the API's own turn for that screen (`sim_api::upright_turn`, #912), from
    /// its interface orientation whoever set it (this window, the CLI, the API, MCP,
    /// Simulator.app; #800), an iPhone Duo's inner screen's stored quarter included, as the
    /// capture thread last read it; 0 while CarPlay's display shows. [`Shared::view`] reads both.
    view: AtomicU64,
    /// Presses of this window's Rotate so far, numbering each ([`Shared::press`]).
    presses: AtomicU64,
    pub frames: AtomicU32,
    /// When the capture thread saw each new frame (#665's iOS monitor, read by the framerate HUD,
    /// [`crate::hud`]): woken by the framebuffer's frame callback, it stamps the frames it shows.
    pub monitor: Mutex<sim_core::frames::FrameMonitor>,
    /// On a device with two built-in screens (the iPhone Duo), the screen ID of the one shown (the
    /// one in use), whose digitizer touches go to; 0 for the main digitizer.
    pub screen_id: AtomicU32,
    /// An iPhone's CarPlay display is attached and the view should show it (the window sets it
    /// once the API's `carplay` attached it, and clears it to show the iPhone again).
    pub carplay: AtomicBool,
    /// The capture thread presents the CarPlay display now (it follows [`Shared::carplay`] once
    /// that display has rendered): the size, touches and body are CarPlay's.
    pub showing_carplay: AtomicBool,
    /// The window wants each frame's blank verdict ([`Shared::blank`]): set while a foldable's
    /// posture change is under way in the 3D view (`sim_body::screen_hold`), so the capture
    /// thread reads the screen's pixels only then.
    pub watch_blank: AtomicBool,
    /// The frame presented last shows nothing (the screen shown reads black on a sparse grid),
    /// as read just before it was presented; false while [`Shared::watch_blank`] is clear.
    pub blank: AtomicBool,
    /// The orientation this window just asked the device for, the turn the screen shown takes
    /// there, and when to stop waiting for the device to report it: reads that disagree until
    /// then are stale, not a turn back.
    pending: Mutex<Option<Pending>>,
    /// Wakes the window the device is in, which changes as it pops out and back in.
    waker: Mutex<Option<rune::Waker>>,
    /// Reads of [`Shared::view`] so far: a test counts a redraw's snapshots (#957).
    #[cfg(test)]
    pub view_reads: AtomicU32,
}

impl Shared {
    /// The capture thread's verdict on the frame it presents: while the window asks
    /// ([`Shared::watch_blank`]) `lit` is read at the first look after the ask and for each
    /// fresh frame (`new_frame`), and [`Shared::blank`] says what it found; once the window stops
    /// asking the verdict is cleared and `lit` is not read. `was_watching` is the thread's memory
    /// of whether the last look was asked for.
    pub fn note_blank(&self, was_watching: &mut bool, new_frame: bool, lit: impl FnOnce() -> bool) {
        let watching = self.watch_blank.load(Ordering::Relaxed);
        if !watching {
            self.blank.store(false, Ordering::Relaxed);
        } else if new_frame || !*was_watching {
            self.blank.store(!lit(), Ordering::Relaxed);
        }
        *was_watching = watching;
    }

    /// The window [`Shared::wake`] wakes from now on: the one the device moved to (a pop-out,
    /// or the main window again).
    pub fn set_waker(&self, waker: rune::Waker) {
        // The replaced waker drops after the lock is let go.
        let old = self.waker.lock().map(|mut w| w.replace(waker));
        drop(old);
    }

    /// The outbox a failed control reports through ([`Shared::report`]), and the device it reports
    /// for: the window drops an outcome of a device it no longer shows (#4634).
    pub fn set_outbox(&self, outbox: crate::work::Outbox, device: &str) {
        if let Ok(mut o) = self.outbox.lock() {
            *o = Some((outbox, device.to_owned()));
        }
    }

    /// An asynchronous control's outcome (`seq` from [`crate::work::next_seq`], taken when it was
    /// asked for): the window shows a failure and lets a success clear the control's older one.
    /// From any thread; without an outbox a failure goes to the log.
    pub fn report(&self, what: &'static str, seq: u64, result: Result<(), String>) {
        match self.outbox.lock().ok().and_then(|o| o.clone()) {
            Some((outbox, device)) => outbox.post_control(crate::work::Done { what, device, seq, result }),
            None => {
                if let Err(e) = result {
                    dlog!("{}", crate::controls::failure(what, e));
                }
            }
        }
    }

    /// Wakes the window that shows the device (the screen changed size).
    pub fn wake(&self) {
        let waker = self.waker.lock().ok().and_then(|w| w.clone());
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Stops asking for the CarPlay display: the capture thread shows the iPhone's screen again.
    /// Whether it was asked for.
    pub fn leave_carplay(&self) -> bool {
        self.carplay.swap(false, Ordering::Relaxed)
    }

    /// The screen's size as it's shown: the panel's, turned as the device is.
    pub fn size(&self) -> Option<(u32, u32)> {
        let (turn, raw) = self.view();
        raw.map(|size| turn.turned(size))
    }

    /// The framebuffer's own size, which touches are normalized on.
    pub fn panel_size(&self) -> Option<(u32, u32)> {
        self.view().1
    }

    pub fn rotation(&self) -> Rotation {
        self.view().0
    }

    /// The turn and the framebuffer's size of the screen shown, read together: a touch or a
    /// redraw maps by these two, never by one screen's turn and another's size.
    pub fn view(&self) -> (Rotation, Option<(u32, u32)>) {
        #[cfg(test)]
        self.view_reads.fetch_add(1, Ordering::Relaxed);
        unpack_view(self.view.load(Ordering::Acquire))
    }

    /// Records the device's turn; whether it changed (the window then redraws and refits).
    pub fn set_rotation(&self, turn: Rotation) -> bool {
        self.publish(Some(turn), None)
    }

    /// Records the framebuffer's size (a new surface); whether it changed.
    pub fn set_panel_size(&self, raw: (u32, u32)) -> bool {
        self.publish(None, Some(raw))
    }

    /// Records a turn and a size at once, each kept as it is where `None`; whether either changed.
    fn publish(&self, turn: Option<Rotation>, raw: Option<(u32, u32)>) -> bool {
        let update = |v: u64| {
            let (old_turn, old_raw) = unpack_view(v);
            let next = pack_view(turn.unwrap_or(old_turn), raw.or(old_raw));
            (next != v).then_some(next)
        };
        self.view.try_update(Ordering::AcqRel, Ordering::Acquire, update).is_ok()
    }

    /// Follows the screen's turn as the capture thread read it (`sim_api::upright_turn`): `None`
    /// (no screen to read) keeps the turn, and CarPlay's display, which never turns, shows
    /// upright. Whether the turn changed.
    pub fn follow(&self, turn: Option<Rotation>, carplay: bool) -> bool {
        self.follow_at(turn, carplay, Instant::now())
    }

    /// [`Shared::follow`] at `now`: while a Rotate of this window is pending, a read that
    /// disagrees with the turn it expects is the device not having caught up yet, and is ignored
    /// until the device reports it or the hold passes.
    pub fn follow_at(&self, turn: Option<Rotation>, carplay: bool, now: Instant) -> bool {
        self.follow_screen_at(turn, None, carplay, now)
    }

    /// [`Shared::follow`] with the size of a new surface shown (`raw`, `None` when it's the same
    /// one): the turn and the size change together, in one store, so no redraw or touch sees the
    /// new screen's turn with the old one's size (an iPhone Duo's fold swapping its screens). A
    /// pending Rotate held the old screen's turn, so a different screen ends its hold. Whether
    /// either changed.
    pub fn follow_screen(&self, turn: Option<Rotation>, raw: Option<(u32, u32)>, carplay: bool) -> bool {
        self.follow_screen_at(turn, raw, carplay, Instant::now())
    }

    /// [`Shared::follow_screen`] at `now`.
    pub fn follow_screen_at(&self, turn: Option<Rotation>, raw: Option<(u32, u32)>, carplay: bool, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if raw.is_some_and(|r| self.panel_size().is_some_and(|old| old != r)) {
            *pending = None;
        }
        let turn = match (carplay, turn) {
            (true, _) => {
                *pending = None;
                Some(Rotation::Deg0)
            }
            (false, Some(t)) => match *pending {
                Some(p) if t != p.turn && p.holds(now) => None,
                _ => {
                    *pending = None;
                    Some(t)
                }
            },
            (false, None) => None,
        };
        self.publish(turn, raw)
    }

    /// The orientation a Rotate at `now` starts from: the one still pending from an earlier
    /// Rotate (the device may not report it yet), else the device's own (`read`), else the turn
    /// shown.
    pub fn rotate_from(&self, read: impl FnOnce() -> Option<Orientation>, now: Instant) -> Orientation {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).filter(|p| p.holds(now));
        pending
            .map(|p| p.target)
            .or_else(read)
            .unwrap_or_else(|| Orientation::ALL[self.rotation().quarters() as usize % Orientation::ALL.len()])
    }

    /// This window asked the device for `next`, where the screen shown turns `turn` (`turn_at`):
    /// turns the screen at once and holds the turn against stale reads until [`Shared::follow_at`]
    /// sees the device report it, or `hold` passes. Whether the turn changed.
    pub fn turned_to(&self, next: Orientation, turn: Rotation, carplay: bool, now: Instant, hold: Duration) -> bool {
        self.press(next, turn, carplay, now, hold).1
    }

    /// [`Shared::turned_to`], numbering the press: the number its answer settles
    /// (`Shared::settled`, `Shared::abandon_turn`), and whether the turn changed.
    pub fn press(&self, next: Orientation, turn: Rotation, carplay: bool, now: Instant, hold: Duration) -> (u64, bool) {
        self.hold(next, turn, carplay, now, Some(now + hold))
    }

    /// [`Shared::press`], held `until` then, or with `None` until the press's answer.
    fn hold(&self, next: Orientation, turn: Rotation, carplay: bool, now: Instant, until: Option<Instant>) -> (u64, bool) {
        let press = self.presses.fetch_add(1, Ordering::Relaxed) + 1;
        if carplay {
            return (press, self.follow_at(Some(Rotation::Deg0), true, now));
        }
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { press, target: next, turn, until });
        (press, self.set_rotation(turn))
    }

    #[cfg(any(target_os = "macos", test))]
    /// The device answered press `press` at `now` (an API call that ran for a while): if it is
    /// still the latest, a read that still disagrees is stale only for [`TURN_SETTLE`] from now.
    /// An earlier press's answer (the same target pressed twice) leaves the latest's hold alone.
    pub fn settled(&self, press: u64, now: Instant) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pending.as_mut().filter(|p| p.press == press) {
            let settle = now + TURN_SETTLE;
            p.until = Some(p.until.map_or(settle, |until| until.min(settle)));
        }
    }

    #[cfg(any(target_os = "macos", test))]
    /// Press `press` failed: if it is still the latest, the next read is the truth again.
    pub fn abandon_turn(&self, press: u64) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_some_and(|p| p.press == press) {
            *pending = None;
        }
    }

    #[cfg(any(target_os = "macos", test))]
    /// The rotate thread ended: a press still waiting for its answer (queued when the connection
    /// dropped, never sent) gets none, so the next read is the truth again.
    fn release_unanswered(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_some_and(|p| p.until.is_none()) {
            *pending = None;
        }
    }
}

/// The turn and the screen size as stored, packed in one word.
fn pack_view(turn: Rotation, raw: Option<(u32, u32)>) -> u64 {
    let size = raw.map_or(0, |(w, h)| (w << 16) | (h & 0xffff));
    (u64::from(turn.quarters()) << 32) | u64::from(size)
}

fn unpack_view(v: u64) -> (Rotation, Option<(u32, u32)>) {
    let turn = Rotation::from_quarters((v >> 32) as u32);
    let size = (v & 0xffff_ffff) as u32;
    (turn, (size != 0).then_some((size >> 16, size & 0xffff)))
}

#[cfg(any(target_os = "macos", test))]
/// An iPhone Duo's Rotate (#880), pressed at `now` on a screen `raw` pixels as stored: turns on
/// from the interface the turn shown stands for (or the press still pending), shows at once the
/// turn the API will read there and holds it until its sweep answers (`Shared::settled`,
/// `Shared::abandon_turn`), however long the sweep ahead of it and its own run (#957), or until
/// the rotate thread ends. The press's number (for [`RotateQueue::push`]), its target, and
/// whether the turn changed.
pub fn press_duo(
    shared: &Shared,
    device_type_id: &str,
    form_factor: Option<FormFactor>,
    raw: (u32, u32),
    now: Instant,
) -> (u64, Orientation, bool) {
    let shown = shared.rotation();
    let next = shared.rotate_from(|| Some(interface_of(device_type_id, raw, shown)), now).clockwise();
    let turn = turn_at(device_type_id, form_factor, raw, next, shown);
    let (press, changed) = shared.hold(next, turn, false, now, None);
    (press, next, changed)
}

#[cfg(any(target_os = "macos", test))]
/// What an iPhone Duo's rotate thread does next: the latest press not yet started, only one
/// (each is an absolute orientation, so a newer press replaces an older one still waiting), so
/// at most one sweep runs and one waits however fast the Rotates come (a held ⌘→). Closed when
/// the window's device connection drops: nothing more is sent.
#[derive(Default)]
pub struct RotateQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct QueueState {
    next: Option<(u64, Orientation)>,
    closed: bool,
}

#[cfg(any(target_os = "macos", test))]
impl RotateQueue {
    /// Press `press` asks for `target`, replacing any press still waiting. False once closed.
    pub fn push(&self, press: u64, target: Orientation) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return false;
        }
        state.next = Some((press, target));
        self.ready.notify_one();
        true
    }

    /// Drops the press waiting and ends the thread once its sweep in progress (if any) answers.
    /// Never waits for that sweep.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.next = None;
        self.ready.notify_all();
    }

    /// Whether the queue is closed: its thread has ended (or is about to), by a panic or not.
    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    /// The next press to send, waiting for one; `None` once closed or `stop` is set.
    fn take(&self, stop: &AtomicBool) -> Option<(u64, Orientation)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self
            .ready
            .wait_while(state, |s| s.next.is_none() && !s.closed && !stop.load(Ordering::Relaxed))
            .unwrap_or_else(|e| e.into_inner());
        if state.closed || stop.load(Ordering::Relaxed) {
            return None;
        }
        state.next.take()
    }
}

#[cfg(any(target_os = "macos", test))]
/// An iPhone Duo's rotate thread ([`spawn_rotator`]): dropping it closes its queue without
/// waiting for the sweep in progress, so a window closing never blocks on the device.
pub struct Rotator {
    pub queue: Arc<RotateQueue>,
    /// The thread, never joined by the window (a sweep may run for seconds); tests join it.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests join the rotate thread"))]
    pub thread: Option<JoinHandle<()>>,
}

#[cfg(any(target_os = "macos", test))]
impl Drop for Rotator {
    fn drop(&mut self) {
        self.queue.close();
    }
}

#[cfg(any(target_os = "macos", test))]
/// Sends press `press` (asking for `target`) to the rotate thread in `slot`, starting one with
/// `spawn` when there is none or the last one has ended (a panic closes its queue, #998), so
/// Rotate works again without the device reconnecting. False if no thread took the press.
pub fn push_press(slot: &mut Option<Rotator>, spawn: impl FnOnce() -> Option<Rotator>, press: u64, target: Orientation) -> bool {
    if slot.as_ref().is_none_or(|r| r.queue.is_closed()) {
        *slot = spawn();
    }
    slot.as_ref().is_some_and(|r| r.queue.push(press, target))
}

#[cfg(any(target_os = "macos", test))]
/// What the rotate thread leaves behind whenever it ends, by a panic or not: its queue closed (a
/// later press is refused, not held for an answer that can't come) and the press still waiting
/// for one let go.
struct RotatorEnded<'a> {
    queue: &'a RotateQueue,
    shared: &'a Shared,
}

#[cfg(any(target_os = "macos", test))]
impl Drop for RotatorEnded<'_> {
    fn drop(&mut self) {
        self.queue.close();
        self.shared.release_unanswered();
        self.shared.wake();
    }
}

#[cfg(any(target_os = "macos", test))]
/// A thread that sends an iPhone Duo's Rotates through `call` (the API's `rotate`, made on the
/// thread by `make`, so its service connection stays there): the zero-movement sweep that leaves
/// its hinge where it is (#897), one at a time, the latest press only ([`RotateQueue`]). Each
/// answer shortens the window's hold on that press's turn (`Shared::settled`); a failure lets
/// the device's own turn show again (`Shared::abandon_turn`); an earlier press's answer leaves
/// a later one's hold alone. It ends when the queue closes (the [`Rotator`] drops, with the
/// window's device connection) or `shared.stop` is set, sending nothing more, and lets go of a
/// press still waiting for its answer (`Shared::release_unanswered`), also when `call` panics, and
/// then refuses later presses. `None` if no thread could
/// start.
pub fn spawn_rotator<M, F>(shared: Arc<Shared>, make: M) -> Option<Rotator>
where
    M: FnOnce() -> F + Send + 'static,
    F: FnMut(Orientation) -> Result<(), String>,
{
    let queue = Arc::new(RotateQueue::default());
    let rx = queue.clone();
    let spawned = std::thread::Builder::new().name("simee-rotate".into()).spawn(move || {
        // Runs on every way out, a panic in `call` included: later presses must not queue
        // behind a thread that is gone, held for good.
        let _ended = RotatorEnded { queue: &rx, shared: &shared };
        let mut call = make();
        while let Some((press, next)) = rx.take(&shared.stop) {
            // Asked in this order: the thread runs one press at a time.
            let seq = crate::work::next_seq();
            let result = call(next);
            match &result {
                Ok(()) => shared.settled(press, Instant::now()),
                Err(_) => shared.abandon_turn(press),
            }
            shared.report(crate::controls::ROTATE, seq, result);
            shared.wake();
        }
    });
    match spawned {
        Ok(thread) => Some(Rotator { queue, thread: Some(thread) }),
        Err(e) => {
            dlog!("rotate: no thread: {e}");
            None
        }
    }
}

#[cfg(test)]
impl Shared {
    /// A live device's capture state as the capture thread leaves it (for tests: no `Live` exists
    /// without the simulator service): `device`'s `raw` framebuffer read with the device in
    /// `orientation`, turned by the API's rule (`sim_core::rotation::ios_upright`, which
    /// `sim_api::upright_turn` answers from when the screen doesn't say: the stored quarter, then
    /// the device's turn), or CarPlay's display, which the thread never turns.
    pub fn read_as(device: &sim_core::device::DeviceInfo, raw: (u32, u32), orientation: Orientation, carplay: bool) -> Self {
        let shared = Self::default();
        shared.carplay.store(carplay, Ordering::Relaxed);
        shared.showing_carplay.store(carplay, Ordering::Relaxed);
        let turn =
            (!carplay).then(|| sim_core::rotation::ios_upright(&device.device_type_id, device.form_factor, raw, None, || orientation));
        shared.follow_screen(turn, Some(raw), carplay);
        shared
    }
}

/// The iOS side on hosts without the simulator service: no devices, and no way to get one.
#[cfg(not(target_os = "macos"))]
mod unavailable {
    use std::convert::Infallible;
    use std::sync::Arc;

    use rune::NativeSurface;
    use sim_core::device::DeviceInfo;
    use sim_core::frame::Frame;
    use sim_core::gesture::Phase;
    use sim_core::hid::{Button, Direction, KeyStroke};

    use super::Shared;
    use crate::scan::{ScanCause, ScanError};

    const REASON: &str = "iOS simulator devices need a macOS host with Xcode";

    /// Never constructed: there is no simulator service to connect to.
    pub struct Context(Infallible);

    impl Context {
        pub fn new() -> Result<Self, ScanError> {
            Err(ScanError::new(ScanCause::NoIos, REASON))
        }
    }

    /// Never constructed; its methods exist so the window compiles unchanged.
    pub struct Live {
        pub udid: String,
        pub shared: Arc<Shared>,
        pub dark: bool,
        never: Infallible,
    }

    impl Live {
        pub fn connect(ctx: &Context, _: &str, _: NativeSurface, _: rune::Waker) -> Result<Self, String> {
            match ctx.0 {}
        }

        pub fn touch(&self, _: f32, _: f32, _: Phase) {
            match self.never {}
        }

        pub fn carplay_touch(&self, _: f32, _: f32, _: Phase) {
            match self.never {}
        }

        pub fn touch_pair(&self, _: (f32, f32), _: (f32, f32), _: Phase) {
            match self.never {}
        }

        pub fn button(&self, _: Button, _: Direction) -> Result<(), String> {
            match self.never {}
        }

        pub fn crown(&self, _: i32) -> Result<(), String> {
            match self.never {}
        }

        pub fn rotate(&mut self) -> Result<(), String> {
            match self.never {}
        }

        pub fn set_visible(&self, _: bool) {
            match self.never {}
        }

        pub fn data_path(&self) -> String {
            match self.never {}
        }

        pub fn capture(&self) -> Result<Frame, String> {
            match self.never {}
        }

        pub fn strokes(&self, _: &[KeyStroke]) {
            match self.never {}
        }

        pub fn toggle_appearance(&mut self) -> Result<(), String> {
            match self.never {}
        }

        pub fn shutdown(&self) -> Result<(), String> {
            match self.never {}
        }
    }

    pub fn probe_service() -> Result<(), ScanError> {
        open_context().map(drop)
    }

    pub fn open_context() -> Result<Context, ScanError> {
        Context::new()
    }

    pub fn list(ctx: &Context) -> Result<Vec<DeviceInfo>, ScanError> {
        match ctx.0 {}
    }

    /// Nothing can boot here.
    pub fn boot(_: &str) -> Result<(), String> {
        Err(REASON.into())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::Shared;

    /// #251, #4634: the rotate thread's outcome reaches the status line as `rotate failed: <why>`
    /// and a success posts the control's clear, both for the device the outbox was set for; a
    /// device with no window outbox only logs.
    #[test]
    fn a_control_outcome_is_posted_for_its_device() {
        let outbox = crate::work::Outbox::default();
        let shared = Shared::default();
        shared.set_outbox(outbox.clone(), "duo");
        assert!(outbox.take_posted().is_empty(), "nothing before an outcome");
        shared.report("rotate", 4, Err("no HID service".into()));
        shared.report("rotate", 5, Ok(()));
        let posted = outbox.take_posted();
        let [crate::work::Posted::Control(failed), crate::work::Posted::Control(worked)] = &posted[..] else { panic!("two outcomes") };
        assert_eq!(
            (failed.what, failed.device.as_str(), failed.seq, failed.result.as_ref().map_err(String::as_str)),
            ("rotate", "duo", 4, Err("no HID service"))
        );
        assert_eq!((worked.what, worked.device.as_str(), worked.seq, worked.result.as_ref().ok()), ("rotate", "duo", 5, Some(&())));
        Shared::default().report("rotate", 1, Err("no outbox: logged, no panic".into()));
    }

    /// #907: the capture thread reads a frame's verdict only while the window asks: at the first
    /// look after the ask and for each fresh frame; once the ask stops, the verdict is cleared and
    /// the screen isn't read.
    #[test]
    fn the_blank_verdict_is_read_only_while_the_window_asks() {
        let shared = Shared::default();
        let (mut was, reads) = (false, std::cell::Cell::new(0));
        let lit = |lit: bool| {
            let reads = &reads;
            move || {
                reads.set(reads.get() + 1);
                lit
            }
        };
        shared.note_blank(&mut was, true, lit(false));
        assert_eq!((reads.get(), shared.blank.load(Ordering::Relaxed)), (0, false), "not asked: not read");
        shared.watch_blank.store(true, Ordering::Relaxed);
        shared.note_blank(&mut was, false, lit(false));
        assert_eq!((reads.get(), shared.blank.load(Ordering::Relaxed)), (1, true), "read once at the ask");
        shared.note_blank(&mut was, false, lit(true));
        assert_eq!((reads.get(), shared.blank.load(Ordering::Relaxed)), (1, true), "no fresh frame: the verdict stands");
        shared.note_blank(&mut was, true, lit(true));
        assert_eq!((reads.get(), shared.blank.load(Ordering::Relaxed)), (2, false), "a fresh frame is read again");
        // 3D goes off mid-change: the window clears its ask, the verdict goes, and nothing is read.
        shared.note_blank(&mut was, true, lit(false));
        assert!(shared.blank.load(Ordering::Relaxed));
        shared.watch_blank.store(false, Ordering::Relaxed);
        shared.note_blank(&mut was, true, lit(false));
        assert_eq!((reads.get(), shared.blank.load(Ordering::Relaxed)), (3, false), "cleared, not read");
    }

    /// #800: the window follows the device's orientation, whoever turned it: the shown size
    /// turns, touches land on the panel pixel shown under them, and an unreadable read (or a
    /// device lying flat) keeps the turn. CarPlay's display shows upright.
    #[test]
    fn the_screen_follows_the_devices_orientation() {
        use sim_core::gesture::ScreenEdge;
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;

        let shared = Shared::default();
        assert_eq!(shared.size(), None);
        shared.set_panel_size((1206, 2622));
        assert!(!shared.follow(Some(Orientation::Portrait.rotation()), false), "portrait is where it starts");
        // A touch lands where the window's whole turn puts it on the panel (`crate::live_point_of`).
        let at = |p| crate::live_point_of(shared.rotation(), shared.panel_size(), p, Some(ScreenEdge::Top));
        assert_eq!((shared.size(), at((10.0, 20.0))), (Some((1206, 2622)), ((10.0, 20.0), Some(ScreenEdge::Top))));
        assert!(shared.follow(Some(Orientation::LandscapeRight.rotation()), false), "turned from outside the window");
        assert_eq!((shared.rotation(), shared.size(), shared.panel_size()), (Rotation::Deg90, Some((2622, 1206)), Some((1206, 2622))));
        // The top-left of the screen shown is the panel's bottom-left; the top edge its left.
        assert_eq!(at((0.0, 0.0)), ((0.0, 2621.0), Some(ScreenEdge::Left)));
        assert!(!shared.follow(None, false), "no screen to read keeps the turn");
        assert_eq!(shared.rotation(), Rotation::Deg90);
        assert!(shared.follow(Some(Orientation::LandscapeRight.rotation()), true), "CarPlay's display shows upright");
        assert_eq!(shared.size(), Some((1206, 2622)));
        assert!(shared.follow(Some(Orientation::LandscapeLeft.rotation()), false));
        assert_eq!((shared.size(), at((0.0, 0.0)).0), (Some((2622, 1206)), (1205.0, 0.0)));
    }

    /// A Rotate turns the window at once and holds the turn against reads from before the device
    /// caught up (it lags the request by milliseconds), so a look in between neither turns it
    /// back and forward again nor loses a quick second Rotate. A read that never agrees gives up
    /// after the settle time.
    #[test]
    fn a_rotate_holds_against_stale_reads() {
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        /// A device whose orientation reads lag its last set by `lag` looks.
        struct Fake {
            reported: Orientation,
            target: Orientation,
            left: u32,
            lag: u32,
        }
        impl Fake {
            fn set(&mut self, o: Orientation) {
                (self.target, self.left) = (o, self.lag);
            }
            fn read(&mut self) -> Option<Orientation> {
                if self.left == 0 {
                    self.reported = self.target;
                } else {
                    self.left -= 1;
                }
                Some(self.reported)
            }
        }
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        let mut dev = Fake { reported: Orientation::Portrait, target: Orientation::Portrait, left: 0, lag: 3 };
        let mut turns = 0;
        // One Rotate, the device three looks behind: the window turns once, never back.
        let next = shared.rotate_from(|| dev.read(), ms(0)).clockwise();
        dev.set(next);
        turns += u32::from(shared.turned_to(next, next.rotation(), false, ms(0), super::TURN_SETTLE));
        for i in 1..=6 {
            let read = dev.read();
            turns += u32::from(shared.follow_at(read.map(Orientation::rotation), false, ms(i * 25)));
        }
        assert_eq!((turns, shared.rotation()), (1, Rotation::Deg90));
        // Two quick Rotates before the device reports the first: two turns.
        let mut dev = Fake { reported: Orientation::Portrait, target: Orientation::Portrait, left: 0, lag: 100 };
        let shared = Shared::default();
        let mut turns = 0;
        let a = shared.rotate_from(|| dev.read(), ms(0)).clockwise();
        dev.set(a);
        turns += u32::from(shared.turned_to(a, a.rotation(), false, ms(0), super::TURN_SETTLE));
        let b = shared.rotate_from(|| dev.read(), ms(10)).clockwise();
        dev.set(b);
        turns += u32::from(shared.turned_to(b, b.rotation(), false, ms(10), super::TURN_SETTLE));
        assert_eq!((turns, shared.rotation()), (2, Rotation::Deg180));
        // The device never reports it: the settle time ends, and its own state wins again.
        assert!(!shared.follow_at(Some(Rotation::Deg0), false, ms(100)), "still held");
        assert!(shared.follow_at(Some(Rotation::Deg0), false, ms(10) + super::TURN_SETTLE), "gave up");
        assert_eq!(shared.rotation(), Rotation::Deg0);
    }

    /// An iPhone Duo's Rotate goes through the API's `rotate` (#880, #912), a display-tool sweep
    /// that runs for a while: the window shows the turn the API will read at once and holds it
    /// through the call, then for [`super::TURN_SETTLE`] after its answer; a quick second press
    /// turns on from the first. A failed call lets the device's own turn show again.
    #[test]
    fn a_duo_rotate_holds_its_turn_through_the_sweep() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        shared.set_panel_size(inner);
        // Portrait: the inner screen's stored quarter.
        shared.follow_at(Some(Rotation::Deg90), false, ms(0));
        let press = |at| super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, at);
        let (first, next, _) = press(ms(0));
        assert_eq!((next, shared.rotation()), (Orientation::LandscapeRight, Rotation::Deg180));
        // The sweep runs for two seconds; the screen still reads portrait meanwhile.
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(1500)), "held through the sweep");
        // A second press during it turns on from landscape-right.
        let (second, next, _) = press(ms(1600));
        assert_eq!((next, shared.rotation()), (Orientation::PortraitUpsideDown, Rotation::Deg270));
        shared.settled(first, ms(2000));
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(2600)), "the first answer doesn't end the second's hold");
        shared.settled(second, ms(4000));
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(4100)), "stale for the settle time");
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(4000) + super::TURN_SETTLE), "then the device's own");
        // The device reports the turn: the hold ends there.
        press(ms(5000));
        assert_eq!(shared.rotation(), Rotation::Deg180);
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(5100)));
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(5200)), "reported, so a later read is a turn");
        // A failed sweep: the device's own turn shows at the next read.
        let (failed, _, _) = press(ms(6000));
        shared.abandon_turn(failed);
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(6100)));
        assert_eq!(shared.rotation(), Rotation::Deg90);
    }

    const DUO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";

    /// #957 item 2: a Duo's sweep that runs for longer than any fixed hold (here 30 s) keeps the
    /// press queued behind it held until the sweep answers, so a later press still turns on from
    /// the queued one's target, never from the device's stale reading a quarter short. The
    /// answer then shortens the hold to [`super::TURN_SETTLE`], as before (#958).
    #[test]
    fn a_long_sweep_keeps_the_queued_press_held_until_it_answers() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Orientation::*;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        shared.set_panel_size(inner);
        shared.follow_at(Some(Rotation::Deg90), false, ms(0));
        let press = |at| super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, at);
        let (_first, next, _) = press(ms(0));
        assert_eq!(next, LandscapeRight);
        // Queued behind the first sweep, which is still running 30 s on.
        let (second, next, _) = press(ms(1000));
        assert_eq!((next, shared.rotation()), (PortraitUpsideDown, Rotation::Deg270));
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(30_000)), "still held: no sweep has answered");
        let (third, next, _) = press(ms(30_000));
        assert_eq!((next, shared.rotation()), (LandscapeLeft, Rotation::Deg0), "turns on from the queued press");
        // The second's answer leaves the third's hold alone; the third's shortens it.
        shared.settled(second, ms(45_000));
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(45_000) + super::TURN_SETTLE * 2), "the third's hold");
        shared.settled(third, ms(60_000));
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(60_100)), "stale for the settle time");
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(60_000) + super::TURN_SETTLE), "then the device's own");
    }

    /// #957 item 2: a hold that waits for an answer never outlives the rotate thread. Once the
    /// thread ends (its connection dropped with a press still queued, never sent), the device's
    /// own turn shows at the next read.
    #[test]
    fn a_held_press_ends_with_its_rotate_thread() {
        use sim_core::form_factor::FormFactor;
        use sim_core::rotation::Rotation;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let shared = Arc::new(Shared::default());
        shared.set_panel_size(inner);
        shared.follow(Some(Rotation::Deg90), false);
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let mut rotator = super::spawn_rotator(shared.clone(), move || {
            move |o| {
                started_tx.send(o).ok();
                release_rx.recv().map_err(|e| e.to_string())
            }
        })
        .expect("a rotate thread");
        let (first, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
        assert!(rotator.queue.push(first, target));
        assert_eq!(started.recv_timeout(Duration::from_secs(5)), Ok(target));
        let (queued, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
        assert!(rotator.queue.push(queued, target));
        let thread = rotator.thread.take().expect("its thread");
        drop(rotator);
        assert!(!shared.follow(Some(Rotation::Deg90), false), "held while the sweep runs");
        release.send(()).unwrap();
        thread.join().expect("the thread ends");
        assert!(shared.follow(Some(Rotation::Deg90), false), "the device's own turn once the thread ends");
        assert_eq!(shared.rotation(), Rotation::Deg90);
    }

    /// #4634: the rotate thread reports each press's answer under `rotate`, the device it was
    /// set for and a growing ask number: a failure, then a success that can clear it.
    #[test]
    fn the_rotate_thread_reports_failures_and_successes_for_its_device() {
        use sim_core::form_factor::FormFactor;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let outbox = crate::work::Outbox::default();
        let shared = Arc::new(Shared::default());
        shared.set_outbox(outbox.clone(), "duo-1");
        shared.set_panel_size(inner);
        let (answers, replies) = mpsc::channel::<Result<(), String>>();
        let replies = std::sync::Mutex::new(replies);
        let mut rotator =
            super::spawn_rotator(shared.clone(), move || move |_| replies.lock().expect("replies").recv().map_err(|e| e.to_string())?)
                .expect("a rotate thread");
        let thread = rotator.thread.take().expect("its thread");
        let mut posted = Vec::new();
        for (n, answer) in [Err("sweep failed".to_owned()), Ok(())].into_iter().enumerate() {
            answers.send(answer).expect("answer");
            let (press, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
            assert!(rotator.queue.push(press, target));
            let start = Instant::now();
            while posted.len() <= n {
                assert!(start.elapsed() < Duration::from_secs(5), "the press was answered");
                std::thread::sleep(Duration::from_millis(2));
                posted.extend(outbox.take_posted());
            }
        }
        drop(rotator);
        thread.join().expect("the thread ends");
        let [crate::work::Posted::Control(failed), crate::work::Posted::Control(worked)] = &posted[..] else { panic!("two outcomes") };
        assert_eq!((failed.what, failed.device.as_str()), ("rotate", "duo-1"));
        assert_eq!(failed.result.as_ref().err().map(String::as_str), Some("sweep failed"));
        assert!(worked.result.is_ok() && worked.seq > failed.seq && worked.device == "duo-1");
    }

    /// Review of #912, finding 2: five quick presses from portrait ask for landscape-right,
    /// upside down, landscape-left, portrait and landscape-right again. The first press's answer
    /// (same target as the fifth) neither shortens nor ends the fifth's hold; the fifth's does.
    #[test]
    fn only_the_latest_press_settles_the_hold() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Orientation::*;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        shared.set_panel_size(inner);
        shared.follow_at(Some(Rotation::Deg90), false, ms(0));
        let presses: Vec<_> = (0..5).map(|i| super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, ms(i * 50))).collect();
        let targets: Vec<_> = presses.iter().map(|p| p.1).collect();
        assert_eq!(targets, [LandscapeRight, PortraitUpsideDown, LandscapeLeft, Portrait, LandscapeRight]);
        let fifth_turn = shared.rotation();
        assert_eq!(fifth_turn, Rotation::Deg180);
        // The first LR answers (and later another of the same target fails): the device still
        // reads portrait while the queue drains, and the window doesn't spin through it.
        shared.settled(presses[0].0, ms(2000));
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(2000) + super::TURN_SETTLE * 2), "still the fifth's hold");
        shared.abandon_turn(presses[0].0);
        assert!(!shared.follow_at(Some(Rotation::Deg270), false, ms(3000)), "still held after the first's failure");
        assert_eq!(shared.rotation(), fifth_turn);
        // The fifth's answer shortens its own hold.
        shared.settled(presses[4].0, ms(4000));
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(4000) + super::TURN_SETTLE));
    }

    /// Review of #912, finding 1: the rotate thread sends the latest press only, one sweep at a
    /// time. Holding ⌘→ for 20 presses while the first sweep runs sends two rotates, the second
    /// to the last press's target, and that answer settles the last press's hold.
    #[test]
    fn a_held_rotate_sends_at_most_two_sweeps() {
        use sim_core::form_factor::FormFactor;
        use sim_core::rotation::Rotation;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let inner = sim_core::duo::INNER_PX;
        let shared = Arc::new(Shared::default());
        shared.set_panel_size(inner);
        shared.follow(Some(Rotation::Deg90), false);
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let rotator = super::spawn_rotator(shared.clone(), move || {
            move |o| {
                started_tx.send(o).ok();
                release_rx.recv().map_err(|e| e.to_string())
            }
        })
        .expect("a rotate thread");
        let press = || {
            let (n, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
            assert!(rotator.queue.push(n, target));
            target
        };
        let first = press();
        let wait = Duration::from_secs(5);
        assert_eq!(started.recv_timeout(wait), Ok(first), "the first sweep starts");
        let last = (1..20).fold(first, |_, _| press());
        release.send(()).unwrap();
        assert_eq!(started.recv_timeout(wait), Ok(last), "then the last press only");
        release.send(()).unwrap();
        assert!(started.recv_timeout(Duration::from_millis(300)).is_err(), "nothing more: two rotates for 20 presses");
        drop(rotator);
    }

    /// A rotate thread whose device connection dropped (the window closed, the device switched)
    /// sends nothing more: the press waiting is dropped, the sweep in progress ends the thread
    /// once it answers, and the drop never waits for it. `shared.stop` stops it the same way.
    #[test]
    fn a_dropped_rotator_sends_nothing_more() {
        use sim_core::hid::Orientation::*;
        use std::sync::mpsc;
        use std::time::Duration;

        let wait = Duration::from_secs(5);
        let shared = Arc::new(Shared::default());
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let mut rotator = super::spawn_rotator(shared.clone(), move || {
            move |o| {
                started_tx.send(o).ok();
                release_rx.recv().map_err(|e| e.to_string())
            }
        })
        .expect("a rotate thread");
        assert!(rotator.queue.push(1, LandscapeRight));
        assert_eq!(started.recv_timeout(wait), Ok(LandscapeRight));
        assert!(rotator.queue.push(2, PortraitUpsideDown), "waits behind the sweep");
        let (queue, thread) = (rotator.queue.clone(), rotator.thread.take().expect("its thread"));
        drop(rotator); // returns at once, the sweep still running
        assert!(!queue.push(3, LandscapeLeft), "closed");
        release.send(()).unwrap();
        thread.join().expect("the thread ends");
        assert!(started.try_recv().is_err(), "nothing sent after the drop");

        // Stopped through `shared.stop` (the capture's flag) with the queue still open.
        let shared = Arc::new(Shared::default());
        let (started_tx, started) = mpsc::channel();
        let mut rotator =
            super::spawn_rotator(shared.clone(), move || move |o| started_tx.send(o).map_err(|e| e.to_string())).expect("a rotate thread");
        shared.stop.store(true, Ordering::Relaxed);
        assert!(rotator.queue.push(1, LandscapeRight));
        let thread = rotator.thread.take().expect("its thread");
        thread.join().expect("the thread ends");
        assert!(started.try_recv().is_err(), "a stopped device sends nothing");
    }

    /// #976: a rotate call that panics ends the thread without an answer. Its press is let go
    /// (the device's own turn shows again) and its queue closes, so a later press is refused
    /// rather than held for good.
    #[test]
    fn a_panicking_rotate_releases_its_press_and_closes_the_queue() {
        use sim_core::form_factor::FormFactor;
        use sim_core::rotation::Rotation;
        use std::time::Instant;

        let inner = sim_core::duo::INNER_PX;
        let shared = Arc::new(Shared::default());
        shared.set_panel_size(inner);
        shared.follow(Some(Rotation::Deg90), false);
        let mut rotator = super::spawn_rotator(shared.clone(), || |_| -> Result<(), String> { panic!("the API call panicked") })
            .expect("a rotate thread");
        let (press, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
        assert!(!shared.follow(Some(Rotation::Deg90), false), "held for the press");
        assert!(rotator.queue.push(press, target));
        let thread = rotator.thread.take().expect("its thread");
        assert!(thread.join().is_err(), "the thread panicked");
        assert!(shared.follow(Some(Rotation::Deg90), false), "the device's own turn once the thread is gone");
        assert!(!rotator.queue.push(press + 1, target), "closed: a later press is refused, not held");
    }

    /// #998: after the rotate thread panicked, the next press starts a fresh thread and is sent.
    #[test]
    fn a_press_after_a_panicked_rotate_thread_starts_a_new_one() {
        use sim_core::form_factor::FormFactor;
        use sim_core::rotation::Rotation;
        use std::sync::atomic::AtomicUsize;
        use std::time::Instant;

        let inner = sim_core::duo::INNER_PX;
        let shared = Arc::new(Shared::default());
        shared.set_panel_size(inner);
        shared.follow(Some(Rotation::Deg90), false);
        let calls = Arc::new(AtomicUsize::new(0));
        let spawn = |panic: bool| {
            let (shared, calls) = (shared.clone(), calls.clone());
            move || {
                super::spawn_rotator(shared, move || {
                    move |_| -> Result<(), String> {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if panic {
                            panic!("the API call panicked");
                        }
                        Ok(())
                    }
                })
            }
        };
        let mut slot = None;
        let (press, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
        assert!(super::push_press(&mut slot, spawn(true), press, target));
        slot.as_mut().and_then(|r| r.thread.take()).expect("its thread").join().expect_err("panicked");
        assert!(slot.as_ref().is_some_and(|r| r.queue.is_closed()), "the dead thread's queue is closed");
        let (press, target, _) = super::press_duo(&shared, DUO, Some(FormFactor::Foldable), inner, Instant::now());
        assert!(super::push_press(&mut slot, spawn(false), press, target), "a fresh thread takes the press");
        slot.as_mut().and_then(|r| r.thread.take()).expect("its thread");
        let started = Instant::now();
        while calls.load(Ordering::SeqCst) < 2 && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the second press was sent");
        // A live thread is kept, not replaced.
        assert!(super::push_press(&mut slot, || panic!("no respawn"), press + 1, target));
    }

    /// Review of #912, finding 3: an iPhone Duo unfolding swaps the cover for the inner screen.
    /// The capture thread publishes the new screen's turn and size in one store, so a reader on
    /// another thread (a redraw, a touch) only ever sees the cover's turn with the cover's size
    /// or the inner screen's with the inner screen's. A pending Rotate held for the old screen
    /// ends with it.
    #[test]
    fn a_fold_swap_publishes_turn_and_size_together() {
        use sim_core::rotation::Rotation;
        use std::sync::atomic::AtomicBool;
        use std::time::Instant;

        let (inner, outer) = (sim_core::duo::INNER_PX, sim_core::duo::OUTER_PX);
        let shared = Arc::new(Shared::default());
        assert!(shared.follow_screen(Some(Rotation::Deg0), Some(outer), false));
        assert_eq!(shared.view(), (Rotation::Deg0, Some(outer)));
        let (done, reading) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let reader = {
            let (shared, done, reading) = (shared.clone(), done.clone(), reading.clone());
            std::thread::spawn(move || {
                let mut seen = 0u32;
                while !done.load(Ordering::Relaxed) {
                    let view = shared.view();
                    assert!(view == (Rotation::Deg0, Some(outer)) || view == (Rotation::Deg90, Some(inner)), "torn: {view:?}");
                    seen += 1;
                    reading.store(true, Ordering::Release);
                }
                seen
            })
        };
        // On a loaded host the reader may not have run by the time the writes are over: start them once it has read.
        while !reading.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        for _ in 0..20_000 {
            assert!(shared.follow_screen(Some(Rotation::Deg90), Some(inner), false), "unfolded");
            assert!(shared.follow_screen(Some(Rotation::Deg0), Some(outer), false), "folded");
        }
        done.store(true, Ordering::Relaxed);
        assert!(reader.join().expect("no torn view") > 0);
        // The same screen with a new turn changes the turn only; nothing new changes nothing.
        assert!(shared.follow_screen(Some(Rotation::Deg90), None, false));
        assert_eq!(shared.view(), (Rotation::Deg90, Some(outer)));
        assert!(!shared.follow_screen(None, None, false));
        // A Rotate held on the cover; the fold swaps to the inner screen: its read shows at once.
        let now = Instant::now();
        shared.turned_to(sim_core::hid::Orientation::LandscapeLeft, Rotation::Deg270, false, now, super::TURN_SETTLE);
        assert!(!shared.follow_screen_at(Some(Rotation::Deg0), None, false, now), "held on the same screen");
        assert!(shared.follow_screen_at(Some(Rotation::Deg90), Some(inner), false, now));
        assert_eq!(shared.view(), (Rotation::Deg90, Some(inner)));
    }

    /// A saved screenshot is turned as the window shows the device: a landscape panel frame
    /// (its top-left pixel red, the rest blue) comes out wide with the pixel where the screen's
    /// own top-left is.
    #[test]
    fn a_screenshot_is_saved_as_the_window_shows_it() {
        use sim_core::frame::Frame;
        use sim_core::hid::Orientation;

        let shared = Shared::default();
        // A 2x3 portrait panel; the red pixel is its top-left.
        let mut rgba = [0, 0, 255, 255].repeat(6);
        rgba[..4].copy_from_slice(&[255, 0, 0, 255]);
        let panel = Frame { width: 2, height: 3, rgba };
        let still = sim_core::overlay::upright(panel.clone(), shared.rotation());
        assert_eq!((still.width, still.height, still.rgba), (2, 3, panel.rgba.clone()));
        shared.follow(Some(Orientation::LandscapeRight.rotation()), false);
        let shot = sim_core::overlay::upright(panel.clone(), shared.rotation());
        assert_eq!((shot.width, shot.height), (3, 2), "wide, as the window shows it");
        // Turned a quarter clockwise, the panel's top-left is the shown screen's top-right.
        assert_eq!(&shot.rgba[2 * 4..3 * 4], &[255, 0, 0, 255]);
        assert_eq!(shot.rgba.chunks(4).filter(|p| *p == [255, 0, 0, 255]).count(), 1);
    }

    /// A pop-out has no CarPlay control, so the device leaves CarPlay as it moves out.
    #[test]
    fn leaving_carplay_clears_what_the_window_asked_for() {
        let shared = Shared::default();
        assert!(!shared.leave_carplay(), "nothing to leave");
        shared.carplay.store(true, Ordering::Relaxed);
        assert!(shared.leave_carplay());
        assert!(!shared.carplay.load(Ordering::Relaxed));
    }

    /// The capture thread wakes the window the device is in now: a pop-out once it's moved
    /// there, the main window again once it's back, never both.
    #[test]
    fn the_capture_thread_wakes_the_window_that_shows_the_device() {
        let shared = Shared::default();
        shared.wake();
        let (main, popout) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let waker = |n: &Arc<AtomicUsize>| -> rune::Waker {
            let n = n.clone();
            Arc::new(move || {
                n.fetch_add(1, Ordering::Relaxed);
            })
        };
        shared.set_waker(waker(&main));
        shared.wake();
        shared.set_waker(waker(&popout));
        shared.wake();
        shared.wake();
        assert_eq!((main.load(Ordering::Relaxed), popout.load(Ordering::Relaxed)), (1, 2));
    }
}
