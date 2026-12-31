//! The device-state tap (#6295): how the device is held (hinge angle, posture, lit screen, rotation,
//! screen on or off) read by a platform's source while a take or a ring runs, into
//! `device_state.jsonl`.
//!
//! A source is one function ([`Sources`]): it gets the device and a [`Readings`] to push what it
//! reads into, from a thread of its own, and answers with a [`Source`] that says what it reads and
//! ends it. It pushes the full state at each change (or each poll: repeats cost nothing) with the
//! time it happened on the host's monotonic clock, `moving` set while the hinge moves. When it stops
//! being able to read, it says [`Readings::gap`] and may go on later. Order, repeats and the ten rows a
//! second are [`Coalescer`]'s.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};

use sim_core::platform::Platform;
use sim_recording::recording::device_state::{Coalescer, DeviceStates, FILE, Row, State};
use sim_recording::recording::feed::gap_warning;
use sim_recording::recording::track::{DiskSink, TrackSink, append_row};
use sim_recording::recording::{DeviceDisplay, DeviceStateTrack, RecordingStore};

use super::Recorders;
use super::logs::STOP_WAIT;
use crate::stream::Target;

mod android;
mod ios;

/// A running reader of a device's state.
pub struct Source {
    /// What the angle is read from, or the rest without a hinge: the manifest's
    /// `tracks.device_state.source` (`console`, `pose_log`, `lit`).
    pub name: String,
    /// Ends the reader and waits for its thread. A recording waits a second for it at most, then goes on
    /// without it, with a warning.
    pub stop: Box<dyn FnOnce() + Send>,
}

/// What starts the reader of a device's state. It returns at once: connecting is its thread's work.
/// `None` for a device that says nothing of its state, whose recordings then have no such track; one that
/// takes connecting to find that out pushes nothing.
pub type Sources = dyn Fn(&Target, Readings) -> Result<Option<Source>, String> + Send + Sync;

/// The host's: each platform's reader is a module of its own.
pub(super) fn host_sources(target: &Target, into: Readings) -> Result<Option<Source>, String> {
    match target.platform {
        Platform::Android => android::source(target, into),
        Platform::Ios => ios::source(target, into),
    }
}

/// What says which two screens a device has where no source reads it (a stock take); empty for one with one.
pub(super) type Displays = dyn Fn(&Target) -> Vec<DeviceDisplay> + Send + Sync;

/// The host's: only Android has a stock take.
pub(super) fn host_displays(target: &Target) -> Vec<DeviceDisplay> {
    match target.platform {
        Platform::Android => android::displays(target),
        Platform::Ios => Vec::new(),
    }
}

/// None (the default under test).
pub(super) fn no_displays(_: &Target) -> Vec<DeviceDisplay> {
    Vec::new()
}

/// A foldable's two screens as the manifest's `device.displays` has them: their pixels, held naturally.
pub(super) fn two_displays(outer: (u32, u32), inner: (u32, u32)) -> Vec<DeviceDisplay> {
    let display = |name: &str, (width, height)| DeviceDisplay { name: name.into(), width, height, ..Default::default() };
    vec![display("outer", outer), display("inner", inner)]
}

/// No source (the default under test).
pub(super) fn no_sources(_: &Target, _: Readings) -> Result<Option<Source>, String> {
    Ok(None)
}

/// Where a source puts what it reads.
#[derive(Clone)]
pub struct Readings {
    origin_mono_ns: u64,
    staged: Arc<Mutex<Staged>>,
}

#[derive(Default)]
struct Staged {
    rows: Coalescer,
    /// The device's two screens, once the source has said them.
    displays: Vec<DeviceDisplay>,
    /// What the source has read and can't say yet whether the hinge moves: a recording that ends
    /// now has it all the same.
    pending: Vec<(i64, State)>,
    /// From when to when the device's state was partly unread; the last may be open (`i64::MAX`).
    stale: Vec<(i64, i64)>,
    /// The recording has ended: what comes now isn't its.
    closed: bool,
    /// Why the source has said nothing yet, where it should have.
    unread: Option<String>,
    /// It has said something.
    heard: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Readings {
    fn new(origin_mono_ns: u64) -> Readings {
        Readings { origin_mono_ns, staged: Arc::default() }
    }

    /// `mono_ns` on the recording clock: negative before its start.
    fn t(&self, mono_ns: u64) -> i64 {
        i64::try_from(i128::from(mono_ns) - i128::from(self.origin_mono_ns)).unwrap_or(i64::MAX)
    }

    /// The device was in `state` at `mono_ns`, on the host's monotonic clock.
    pub fn push(&self, mono_ns: u64, state: State) {
        let mut staged = lock(&self.staged);
        if !staged.closed {
            staged.heard = true;
            staged.rows.push(self.t(mono_ns), state);
        }
    }

    /// The source can't read the device from `mono_ns` on, until its next [`Readings::push`].
    pub fn gap(&self, mono_ns: u64) {
        let mut staged = lock(&self.staged);
        if !staged.closed {
            staged.heard = true;
            staged.rows.gap(self.t(mono_ns));
        }
    }

    /// Why nothing is read yet: a recording that ends or is saved before the first [`Readings::push`] or
    /// [`Readings::gap`] warns of it. `None` where there is nothing to read.
    pub fn unread(&self, why: Option<String>) {
        lock(&self.staged).unread = why;
    }

    /// What was read since the last [`Readings::push`] and isn't clear yet, instead of what was given
    /// here before: a recording that ends or is saved now takes it as it is.
    pub fn pending(&self, readings: &[(u64, State)]) {
        let mut staged = lock(&self.staged);
        if !staged.closed {
            staged.pending = readings.iter().map(|(t, s)| (self.t(*t), s.clone())).collect();
        }
    }

    /// From `mono_ns` a part of the state (the screen's, say) can't be read: rows go on with what was
    /// known last, and a recording of that time warns.
    pub fn stale(&self, mono_ns: u64) {
        let mut staged = lock(&self.staged);
        if !staged.closed && staged.stale.last().is_none_or(|s| s.1 != i64::MAX) {
            let t = self.t(mono_ns);
            staged.stale.push((t, i64::MAX));
        }
    }

    /// It is read again: at `Some` time, or so soon that nothing was missed.
    pub fn fresh(&self, missed_until: Option<u64>) {
        let mut staged = lock(&self.staged);
        if staged.closed {
            return;
        }
        if let Some(mut last) = staged.stale.pop_if(|s| s.1 == i64::MAX)
            && let Some(until) = missed_until
        {
            last.1 = self.t(until);
            staged.stale.push(last);
        }
    }

    /// The device states that its hinge goes from `min` to `max` degrees: angles pushed later are kept
    /// within them. A source that doesn't say it gets 0 to 360.
    pub fn hinge_range(&self, min: f64, max: f64) {
        lock(&self.staged).rows.set_range(min, max);
    }

    /// The device has two screens of so many pixels, held naturally: what tells apart the parts of its video.
    pub fn displays(&self, outer: (u32, u32), inner: (u32, u32)) {
        let mut staged = lock(&self.staged);
        if !staged.closed {
            staged.displays = two_displays(outer, inner);
        }
    }

    /// The screens it said, none for a device with one.
    fn said_displays(&self) -> Vec<DeviceDisplay> {
        lock(&self.staged).displays.clone()
    }

    /// The rows left of a recording that ended at `end` on its clock.
    fn close(&self, end: i64) -> Vec<Row> {
        let mut staged = lock(&self.staged);
        staged.closed = true;
        for (t, state) in std::mem::take(&mut staged.pending) {
            staged.rows.push(t, state);
        }
        staged.rows.finish(end)
    }

    /// What to warn of a recording of `from..=until`, `gap` when its rows have one.
    fn warnings(&self, gap: bool, from: i64, until: i64) -> Vec<String> {
        let staged = lock(&self.staged);
        let late = staged.rows.late(from, until);
        let stale = staged.stale.iter().any(|s| s.0 <= until && s.1 >= from);
        let unread = staged.unread.as_ref().filter(|_| !staged.heard);
        let gap = gap.then(|| gap_warning("device_state"));
        let none = unread.map(|why| format!("error: device state: {why}"));
        let late = (late > 0).then(|| format!("late:device_state ({late} readings left out)"));
        let stale = stale.then(|| "stale:device_state (for a time the device didn't say its screen's state)".to_owned());
        gap.into_iter().chain(none).chain(late).chain(stale).collect()
    }
}

/// What ends a source; dropping it does. It is the platform's code, so it runs on a thread of its
/// own: one that hangs or panics doesn't take the recording with it.
#[derive(Default)]
pub(super) struct Stop(Option<Box<dyn FnOnce() + Send>>);

impl Stop {
    /// Ends the source, waiting [`STOP_WAIT`] at most; what to warn of. Not under a lock.
    pub fn run(&mut self) -> Option<String> {
        let stop = self.0.take()?;
        let (done, ended) = sync_channel(1);
        let thread = std::thread::Builder::new().name("simee-record-state-stop".into()).spawn(move || {
            stop();
            let _ = done.send(());
        });
        if let Err(e) = thread {
            return Some(format!("error: device state: stopping its reader: {e}"));
        }
        match ended.recv_timeout(STOP_WAIT) {
            Ok(()) => None,
            Err(RecvTimeoutError::Timeout) => {
                Some(format!("error: device state: its reader didn't stop within {} ms", STOP_WAIT.as_millis()))
            }
            Err(RecvTimeoutError::Disconnected) => Some("error: device state: its reader failed as it stopped".into()),
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.run();
    }
}

/// A source and what it has read. Dropping it ends the source.
struct Tap {
    readings: Readings,
    name: String,
    stop: Stop,
}

impl Tap {
    fn start(sources: &Sources, target: &Target, origin_mono_ns: u64) -> Result<Option<Tap>, String> {
        let readings = Readings::new(origin_mono_ns);
        let source = sources(target, readings.clone())?;
        Ok(source.map(|s| Tap { readings, name: s.name, stop: Stop(Some(s.stop)) }))
    }

    /// The rows settled by `now_ns` on the recording clock.
    fn settled(&self, now_ns: i64) -> Vec<Row> {
        lock(&self.readings.staged).rows.settled(now_ns)
    }
}

/// A take's device-state track: its source, and its file once there is a row.
pub(super) struct Track {
    tap: Tap,
    dir: PathBuf,
    store: RecordingStore,
    device: String,
    id: String,
    sink: Option<DiskSink>,
    error: Option<String>,
    /// A row says the device couldn't be read.
    gap: bool,
    /// The manifest names the device's screens.
    named: bool,
}

/// What a take's track leaves for its manifest.
#[derive(Default)]
pub(super) struct Ended {
    /// `tracks.device_state`: none without a row.
    pub track: Option<DeviceStateTrack>,
    /// `device.displays`: empty for a device with one screen, or where they weren't read.
    pub displays: Vec<DeviceDisplay>,
    pub warnings: Vec<String>,
}

impl Track {
    fn write(&mut self, rows: &[Row]) {
        if rows.is_empty() || self.error.is_some() {
            return;
        }
        self.gap |= rows.iter().any(|r| r.state.unknown);
        if self.sink.is_none() {
            match DiskSink::open(&self.dir.join(FILE)) {
                Ok(sink) => self.sink = Some(sink),
                Err(e) => return self.error = Some(e.to_string()),
            }
            // Named as soon as it is there: a recording cut off here still has it.
            let track = self.entry(0);
            if let Err(e) = self.store.update(&self.device, &self.id, |m| m.tracks.device_state = Some(track)) {
                self.error = Some(e.to_string());
            }
        }
        if let Some(sink) = self.sink.as_mut() {
            self.error = append(sink, rows).err();
        }
    }

    /// Names the device's screens in the manifest once the source has said them, so that a recording cut off
    /// later has them. The take's end does it too, so a write that fails here is only tried again.
    fn name_displays(&mut self) {
        let displays = if self.named { Vec::new() } else { self.tap.readings.said_displays() };
        if !displays.is_empty() {
            self.named = self.store.update(&self.device, &self.id, |m| m.device.displays = displays).is_ok();
        }
    }

    /// Once a second: writes what has settled by `now_ns` on the recording clock.
    pub fn tick(&mut self, now_ns: i64) {
        self.name_displays();
        let rows = self.tap.settled(now_ns);
        self.write(&rows);
        if let Some(sink) = self.sink.as_mut() {
            sink.tick(now_ns);
        }
    }

    /// Ends the source, and the file of a take that ended at `end_ns` on its clock.
    pub fn finish(mut self, end_ns: i64) -> Ended {
        let stopped = self.tap.stop.run();
        let rows = self.tap.readings.close(end_ns);
        self.write(&rows);
        if let Some(sink) = self.sink.as_mut() {
            sink.flush();
            self.error = self.error.take().or_else(|| sink.error().map(|e| e.to_string()));
        }
        let mut warnings = self.tap.readings.warnings(self.gap, 0, end_ns);
        warnings.extend(stopped);
        warnings.extend(self.error.take().map(|e| format!("error: {FILE}: {e}")));
        let track = self.sink.as_ref().map(|s| self.entry(s.lines()));
        Ended { track, displays: self.tap.readings.said_displays(), warnings }
    }

    fn entry(&self, count: u64) -> DeviceStateTrack {
        entry(&self.tap.name, count)
    }
}

fn entry(source: &str, count: u64) -> DeviceStateTrack {
    DeviceStateTrack { file: FILE.into(), count, source: source.to_owned(), ..Default::default() }
}

fn append(sink: &mut DiskSink, rows: &[Row]) -> Result<(), String> {
    for row in rows {
        append_row(sink, row).map_err(|e| e.to_string())?;
    }
    sink.error().map_or(Ok(()), |e| Err(e.to_string()))
}

/// A ring's device states: the rows of its window and the one in force at its start. At most ten a
/// second, so about 1 MB for the longest window with a hinge that never rests.
pub(super) struct RingStates {
    tap: Tap,
    rows: Vec<Row>,
}

impl RingStates {
    /// Once a second: takes in what has settled, and drops what `window_ns` before `now_ns` no longer needs.
    pub fn tick(&mut self, now_ns: i64, window_ns: i64) {
        self.rows.extend(self.tap.settled(now_ns));
        let from = now_ns.saturating_sub(window_ns);
        let before = self.rows.partition_point(|r| r.t <= from);
        self.rows.drain(..before.saturating_sub(1));
        let mut staged = lock(&self.tap.readings.staged);
        staged.rows.forget_late(from);
        staged.stale.retain(|s| s.1 >= from);
    }

    /// What ends the source, for the caller to run once it has let go of the lock these are under.
    pub fn take_stop(&mut self) -> Stop {
        std::mem::take(&mut self.tap.stop)
    }

    /// The ring ended at `end_ns` on its clock. A save still has what was read.
    pub fn close(&mut self, end_ns: i64) {
        self.rows.extend(self.tap.readings.close(end_ns));
    }

    /// What a save of `from..=until` on the ring's clock writes, those read this moment included.
    pub fn saved(&self, from: i64, until: i64) -> Saved {
        let mut rows = self.rows.clone();
        rows.extend({
            let staged = lock(&self.tap.readings.staged);
            let mut unwritten = staged.rows.clone();
            for (t, state) in &staged.pending {
                unwritten.push(*t, state.clone());
            }
            unwritten.finish(until)
        });
        let rows = DeviceStates::new(rows).cut(from, until);
        let gap = rows.iter().any(|r| r.state.unknown);
        let displays = self.tap.readings.said_displays();
        Saved { rows, displays, source: self.tap.name.clone(), warnings: self.tap.readings.warnings(gap, from, until) }
    }
}

/// The device states of a ring's save, on the saved recording's clock.
pub(super) struct Saved {
    rows: Vec<Row>,
    /// The device's screens, for the saved manifest's `device.displays`.
    pub displays: Vec<DeviceDisplay>,
    source: String,
    pub warnings: Vec<String>,
}

impl Saved {
    /// Writes the track into `dir`; the manifest's entry, none without a row.
    pub fn write(&self, dir: &Path) -> Result<Option<DeviceStateTrack>, String> {
        if self.rows.is_empty() {
            return Ok(None);
        }
        let named = |e: String| format!("{FILE}: {e}");
        let mut sink = DiskSink::open(&dir.join(FILE)).map_err(|e| named(e.to_string()))?;
        append(&mut sink, &self.rows).map_err(named)?;
        sink.flush();
        sink.error().map_or(Ok(()), |e| Err(named(e.to_string())))?;
        Ok(Some(entry(&self.source, sink.lines())))
    }
}

impl Recorders {
    fn device_state_tap(&self, target: &Target, origin_mono_ns: u64) -> Result<Option<Tap>, String> {
        let sources = self.device_state_sources.read().unwrap_or_else(|p| p.into_inner()).clone();
        Tap::start(&*sources, target, origin_mono_ns).map_err(|e| format!("error: device state: {e}"))
    }

    /// Starts reading `target`'s state for the take `id` in `dir`.
    pub(super) fn device_state_track(&self, target: &Target, id: &str, dir: &Path, origin_mono_ns: u64) -> Result<Option<Track>, String> {
        let tap = self.device_state_tap(target, origin_mono_ns)?;
        let (store, device) = (self.store.clone(), target.udid.clone());
        Ok(tap.map(|tap| {
            let (dir, id) = (dir.to_owned(), id.to_owned());
            let mut track = Track { tap, dir, store, device, id, sink: None, error: None, gap: false, named: false };
            track.name_displays();
            track
        }))
    }

    /// The two screens of a foldable whose state no source reads.
    pub(super) fn displays_of(&self, target: &Target) -> Vec<DeviceDisplay> {
        let displays = self.device_displays.read().unwrap_or_else(|p| p.into_inner()).clone();
        displays(target)
    }

    /// Starts reading `target`'s state for a ring whose clock began at `origin_mono_ns`.
    pub(super) fn device_state_ring(&self, target: &Target, origin_mono_ns: u64) -> Result<Option<RingStates>, String> {
        Ok(self.device_state_tap(target, origin_mono_ns)?.map(|tap| RingStates { tap, rows: Vec::new() }))
    }
}

#[cfg(test)]
#[path = "device_state_tests.rs"]
mod tests;
