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
use std::sync::{Arc, Mutex, MutexGuard};

use sim_core::platform::Platform;
use sim_recording::recording::device_state::{Coalescer, DeviceStates, FILE, Row, State};
use sim_recording::recording::feed::gap_warning;
use sim_recording::recording::track::{DiskSink, TrackSink, append_row};
use sim_recording::recording::{DeviceStateTrack, RecordingStore};

use super::Recorders;
use crate::stream::Target;

/// A running reader of a device's state.
pub struct Source {
    /// What the angle is read from, or the rest without a hinge: the manifest's
    /// `tracks.device_state.source` (`console`, `pose_log`, `lit`).
    pub name: String,
    /// Ends the reader and waits for its thread, within about a second.
    pub stop: Box<dyn FnOnce() + Send>,
}

/// What starts the reader of a device's state. It returns at once: connecting is its thread's work.
/// `None` for a device that says nothing of its state, whose recordings then have no such track.
pub type Sources = dyn Fn(&Target, Readings) -> Result<Option<Source>, String> + Send + Sync;

/// The host's: each platform's reader is a module of its own.
pub(super) fn host_sources(target: &Target, _into: Readings) -> Result<Option<Source>, String> {
    match target.platform {
        Platform::Android => Ok(None),
        Platform::Ios => Ok(None),
    }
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
    gap: bool,
    /// The recording has ended: what comes now isn't its.
    closed: bool,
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
            staged.rows.push(self.t(mono_ns), state);
        }
    }

    /// The source can't read the device from `mono_ns` on, until its next [`Readings::push`].
    pub fn gap(&self, mono_ns: u64) {
        let mut staged = lock(&self.staged);
        if !staged.closed {
            staged.rows.gap(self.t(mono_ns));
            staged.gap = true;
        }
    }

    fn close(&self) -> Vec<Row> {
        let mut staged = lock(&self.staged);
        staged.closed = true;
        staged.rows.finish()
    }

    fn warnings(&self) -> Vec<String> {
        let staged = lock(&self.staged);
        let late = staged.rows.late();
        let gap = staged.gap.then(|| gap_warning("device_state"));
        gap.into_iter().chain((late > 0).then(|| format!("late:device_state ({late} readings left out)"))).collect()
    }
}

/// A source and what it has read. Dropping it ends the source.
struct Tap {
    readings: Readings,
    name: String,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl Tap {
    fn start(sources: &Sources, target: &Target, origin_mono_ns: u64) -> Result<Option<Tap>, String> {
        let readings = Readings::new(origin_mono_ns);
        let source = sources(target, readings.clone())?;
        Ok(source.map(|s| Tap { readings, name: s.name, stop: Some(s.stop) }))
    }

    /// The rows settled by `now_ns` on the recording clock.
    fn settled(&self, now_ns: i64) -> Vec<Row> {
        lock(&self.readings.staged).rows.settled(now_ns)
    }

    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.stop();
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
}

impl Track {
    fn write(&mut self, rows: &[Row]) {
        if rows.is_empty() || self.error.is_some() {
            return;
        }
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

    /// Once a second: writes what has settled by `now_ns` on the recording clock.
    pub fn tick(&mut self, now_ns: i64) {
        let rows = self.tap.settled(now_ns);
        self.write(&rows);
        if let Some(sink) = self.sink.as_mut() {
            sink.tick(now_ns);
        }
    }

    /// Ends the source and the file: the manifest's entry (none without a row), and what to warn of.
    pub fn finish(mut self) -> (Option<DeviceStateTrack>, Vec<String>) {
        self.tap.stop();
        let rows = self.tap.readings.close();
        self.write(&rows);
        if let Some(sink) = self.sink.as_mut() {
            sink.flush();
            self.error = self.error.take().or_else(|| sink.error().map(|e| e.to_string()));
        }
        let mut warnings = self.tap.readings.warnings();
        warnings.extend(self.error.take().map(|e| format!("error: {FILE}: {e}")));
        (self.sink.as_ref().map(|s| self.entry(s.lines())), warnings)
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
    }

    /// The ring's worker ended: ends the source. A save still has what it read.
    pub fn end(&mut self) {
        self.tap.stop();
        self.rows.extend(self.tap.readings.close());
    }

    /// What a save of `from..=until` on the ring's clock writes, those read this moment included.
    pub fn saved(&self, from: i64, until: i64) -> Saved {
        let mut rows = self.rows.clone();
        rows.extend(lock(&self.tap.readings.staged).rows.clone().finish());
        Saved { rows: DeviceStates::new(rows).cut(from, until), source: self.tap.name.clone(), warnings: self.tap.readings.warnings() }
    }
}

/// The device states of a ring's save, on the saved recording's clock.
pub(super) struct Saved {
    rows: Vec<Row>,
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
        Ok(tap.map(|tap| Track { tap, dir: dir.to_owned(), store, device, id: id.to_owned(), sink: None, error: None }))
    }

    /// Starts reading `target`'s state for a ring whose clock began at `origin_mono_ns`.
    pub(super) fn device_state_ring(&self, target: &Target, origin_mono_ns: u64) -> Result<Option<RingStates>, String> {
        Ok(self.device_state_tap(target, origin_mono_ns)?.map(|tap| RingStates { tap, rows: Vec::new() }))
    }
}

#[cfg(test)]
#[path = "device_state_tests.rs"]
mod tests;
