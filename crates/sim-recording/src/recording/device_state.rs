//! The device-state track, `device_state.jsonl` (#6295): the hinge's angle, the posture, which
//! screen shows, the rotation and whether the screen is on, on the recording clock.
//!
//! ```text
//! {"t":0,"angle":0.0,"display":"outer","posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}
//! ```
//!
//! Each [`Row`] is the full [`State`], so one row answers "how was it at `t`". A field the device
//! doesn't say is absent, never guessed. Rows are written on a change only. While the hinge moves
//! (`moving: true`) there are at most ten a second for the angle alone, and [`DeviceStates::at`]
//! draws the angle between two of them as a straight line; at rest it is held. Where the device
//! couldn't be read there is a row with nothing but `unknown: true`, in force until the next one.
//!
//! - [`Coalescer`] makes the rows from a source's readings: late ones put in order, repeats left out.
//! - [`DeviceStates`] is a track read back. Its [`DeviceStates::parse`] needs no file.

#[cfg(not(target_family = "wasm"))]
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::events::Line;
use crate::order::{signed, sort_by_key};

/// The track's file in a recording.
pub const FILE: &str = "device_state.jsonl";
/// How long a reading waits for one that happened before it (a log line that arrives late).
pub const SETTLE_NS: i64 = 500_000_000;
/// Recording time between rows whose only news is the angle.
pub const ANGLE_EVERY_NS: i64 = 100_000_000;
/// How much earlier than due such a row may come: a poll is never exactly on time.
const EARLY_NS: i64 = ANGLE_EVERY_NS / 5;

/// How a foldable is held. The device's own word for it is [`State::state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Posture {
    Closed,
    HalfOpen,
    Open,
    Flipped,
    Tent,
    /// The device says one that is none of these, or a newer simee wrote it.
    #[serde(other)]
    Unknown,
}

impl Posture {
    /// The posture in words.
    pub fn label(self) -> &'static str {
        match self {
            Posture::Closed => "closed",
            Posture::HalfOpen => "half open",
            Posture::Open => "open",
            Posture::Flipped => "flipped",
            Posture::Tent => "tent",
            Posture::Unknown => "unknown",
        }
    }
}

/// Which screen of a two-screen device shows, as `device.displays` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Display {
    Outer,
    Inner,
    Both,
    /// Only read: a newer simee wrote a value this one doesn't know.
    #[serde(other)]
    Unknown,
}

/// Whether the screen is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    On,
    Off,
    /// On, at the lock screen.
    Locked,
    /// Only read: a newer simee wrote a value this one doesn't know.
    #[serde(other)]
    Unknown,
}

/// Where a reading came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Src {
    /// `console` (emu's), `pose_log` (SpringBoard's), `call` (simee's own `fold`), or `lit`: inferred
    /// from the lit screen, so closed or open only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<String>,
    /// `console` or `lit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

impl Src {
    fn is_empty(&self) -> bool {
        self.angle.is_none() && self.display.is_none()
    }
}

/// All that is known of the device at one time. The fields are in the order they are written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The hinge's angle in degrees, 0 closed and 180 flat; written to a tenth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Display>,
    /// The hinge moves from here to the next row. The row where it rests hasn't got it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moving: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posture: Option<Posture>,
    /// Degrees clockwise from the natural orientation: 0, 90, 180 or 270.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<Screen>,
    #[serde(default, skip_serializing_if = "Src::is_empty")]
    pub src: Src,
    /// The device's own name for its posture (`partiallyOpen+toOpen`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The device couldn't be read from here to the next row: nothing else is set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unknown: bool,
}

impl State {
    /// Whether nothing but the angle differs.
    fn same_but_angle(&self, other: &State) -> bool {
        State { angle: None, ..self.clone() } == State { angle: None, ..other.clone() }
    }
}

/// One line of the track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub t: i64,
    #[serde(flatten)]
    pub state: State,
}

impl Line for Row {
    fn t_ns(&self) -> i64 {
        self.t
    }
}

/// `angle` to a tenth of a degree. Adding 0 makes a negative zero a plain one.
fn tenth(angle: f64) -> f64 {
    (angle * 10.0).round() / 10.0 + 0.0
}

/// Makes a track's rows from a source's readings.
///
/// Readings wait [`SETTLE_NS`] and come out in time order. A repeat makes no row, and one whose
/// only news is the angle makes at most one each [`ANGLE_EVERY_NS`]. Any other change always does.
#[derive(Clone, Debug, Default)]
pub struct Coalescer {
    /// Not yet settled; `None` is a gap.
    waiting: Vec<(i64, Option<State>)>,
    /// The time of the last reading taken out of `waiting`.
    reached: Option<i64>,
    written: Option<Row>,
    /// The last reading, when it made no row.
    skipped: Option<Row>,
    /// When the next row for the angle alone is due.
    due: i64,
    /// The times of the readings that came too late.
    late: Vec<i64>,
    /// The hinge's least and greatest angle, where the device states them.
    range: Option<(f64, f64)>,
}

impl Coalescer {
    /// The device was in `state` at `t` on the recording clock. The last reading from before the
    /// recording began (a negative `t`) is the state at 0.
    pub fn push(&mut self, t: i64, mut state: State) {
        let (min, max) = self.range.unwrap_or((0.0, 360.0));
        state.angle = state.angle.filter(|a| a.is_finite()).map(|a| tenth(a.max(min).min(max)));
        self.waiting.push((t, (!state.unknown).then_some(state)));
    }

    /// The device states its hinge goes from `min` to `max` degrees: later angles are kept within
    /// them (without this, within 0 to 360). A range that isn't one is ignored.
    pub fn set_range(&mut self, min: f64, max: f64) {
        if min.is_finite() && max.is_finite() && min <= max {
            self.range = Some((min, max));
        }
    }

    /// Nothing is known from `t` until the next reading (the source died): always a row, so a
    /// reader doesn't take the last state for the one there.
    pub fn gap(&mut self, t: i64) {
        self.waiting.push((t, None));
    }

    /// How many readings of `from..=until` were left out because they came more than [`SETTLE_NS`] late.
    pub fn late(&self, from: i64, until: i64) -> usize {
        self.late.iter().filter(|t| (from..=until).contains(*t)).count()
    }

    /// Forgets the late readings from before `t`, which no recording asks for any more.
    pub fn forget_late(&mut self, t: i64) {
        self.late.retain(|l| *l >= t);
    }

    /// The rows settled by `now`.
    pub fn settled(&mut self, now: i64) -> Vec<Row> {
        self.until(now.saturating_sub(SETTLE_NS))
    }

    /// The rows left when the recording ends at `end`, its last reading always among them. Readings
    /// from after it are dropped.
    pub fn finish(&mut self, end: i64) -> Vec<Row> {
        let mut out = self.until(end);
        self.write_last(&mut out);
        self.waiting.clear();
        out
    }

    fn until(&mut self, until: i64) -> Vec<Row> {
        // Stable: readings of one time keep the order they came in.
        self.waiting.sort_by_key(|(t, _)| *t);
        let n = self.waiting.partition_point(|(t, _)| *t <= until);
        let ready: Vec<_> = self.waiting.drain(..n).collect();
        let mut out = Vec::new();
        for (i, (t, state)) in ready.iter().enumerate() {
            if self.reached.is_some_and(|r| *t < r) {
                self.late.push(*t);
                continue;
            }
            self.reached = Some(*t);
            // Of several from before the start, the last is the state there.
            if *t <= 0 && matches!(ready.get(i + 1), Some((..=0, _))) {
                continue;
            }
            if state.is_none() {
                self.write_last(&mut out);
            }
            let state = state.clone().unwrap_or(State { unknown: true, ..State::default() });
            self.reading(Row { t: (*t).max(0), state }, &mut out);
        }
        // The next reading is after `until`, so a skipped one that far back stands alone.
        let written = self.written.as_ref();
        if let Some(alone) =
            self.skipped.take_if(|s| until.saturating_sub(s.t) >= ANGLE_EVERY_NS && written.is_some_and(|w| w.state != s.state))
        {
            self.write_paced(alone, &mut out);
        }
        out
    }

    fn reading(&mut self, row: Row, out: &mut Vec<Row>) {
        // The line to this reading starts at the skipped one before it where a stall ended, or where
        // that isn't right behind it (a source that says only changes).
        if let Some(before) = self.skipped.take_if(|s| s.state != row.state)
            && let Some(last) = self.written.as_ref().filter(|w| w.state.moving)
            && (self.is_due(before.t) || (before.state != last.state && row.t.saturating_sub(before.t) >= ANGLE_EVERY_NS))
        {
            self.write_paced(before, out);
        }
        let Some(last) = &self.written else { return self.write(row, out) };
        if row.state == last.state {
            self.skipped = Some(row);
            return;
        }
        let angle_only = last.state.moving && row.state.same_but_angle(&last.state);
        match angle_only {
            true if self.is_due(row.t) => self.write_paced(row, out),
            true => self.skipped = Some(row),
            false => self.write(row, out),
        }
    }

    /// Writes the last reading when what it says isn't written yet.
    fn write_last(&mut self, out: &mut Vec<Row>) {
        if let Some(row) = self.skipped.take()
            && self.written.as_ref().is_none_or(|w| w.state != row.state)
        {
            self.write(row, out);
        }
    }

    /// Whether a row for the angle alone may be written at `t`.
    fn is_due(&self, t: i64) -> bool {
        t >= self.due.saturating_sub(EARLY_NS)
    }

    /// Writes a row for the angle alone: the next is due a step after this one was, so early and
    /// late ones make ten a second between them.
    fn write_paced(&mut self, row: Row, out: &mut Vec<Row>) {
        let steps = row.t.saturating_sub(self.due).max(0) / ANGLE_EVERY_NS + 1;
        let due = self.due.saturating_add(steps.saturating_mul(ANGLE_EVERY_NS));
        self.write(row, out);
        self.due = due;
    }

    fn write(&mut self, row: Row, out: &mut Vec<Row>) {
        self.due = row.t.saturating_add(ANGLE_EVERY_NS);
        self.skipped = None;
        self.written = Some(row.clone());
        out.push(row);
    }
}

/// A recording's device-state track, by time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceStates {
    rows: Vec<Row>,
}

impl DeviceStates {
    /// `rows` in time order; those of one time keep the order they came in.
    pub fn new(mut rows: Vec<Row>) -> DeviceStates {
        sort_by_key(&mut rows, |r| (signed(r.t), 0));
        DeviceStates { rows }
    }

    /// The track in `bytes`. A line that isn't a row is skipped, as the torn last one of a
    /// recording that was cut off.
    pub fn parse(bytes: &[u8]) -> DeviceStates {
        DeviceStates::new(bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect())
    }

    /// The track in the file at `path`.
    #[cfg(not(target_family = "wasm"))]
    pub fn read(path: &Path) -> std::io::Result<DeviceStates> {
        Ok(DeviceStates::parse(&std::fs::read(path)?))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The device at `t`: the last row at or before it, with the angle on the line to the next row
    /// while the hinge moves. Before the first row it is the first one, whose `t` then is later than
    /// the one asked for. A row that is `unknown` says since when. `None` with no rows.
    pub fn at(&self, t: i64) -> Option<Row> {
        let next = self.rows.partition_point(|r| r.t <= t);
        let mut row = self.rows.get(next.saturating_sub(1))?.clone();
        if next > 0
            && row.state.moving
            && let (Some(from), Some(after)) = (row.state.angle, self.rows.get(next))
            && let Some(to) = after.state.angle
        {
            // As floats: a damaged file's times may be too far apart for an i64.
            let part = (t as f64 - row.t as f64) / (after.t as f64 - row.t as f64);
            row.state.angle = Some(from + (to - from) * part.clamp(0.0, 1.0));
        }
        Some(row)
    }

    /// The rows of `from..=until` on a clock that starts at `from`, the first of them the state there.
    pub fn cut(&self, from: i64, until: i64) -> Vec<Row> {
        let mut out: Vec<Row> = self.at(from).filter(|r| r.t <= from).into_iter().collect();
        for first in &mut out {
            first.t = 0;
            first.state.angle = first.state.angle.map(tenth);
        }
        let after = self.rows.iter().filter(|r| r.t > from && r.t <= until);
        out.extend(after.map(|r| Row { t: r.t.saturating_sub(from), state: r.state.clone() }));
        out
    }
}

#[cfg(test)]
pub(crate) mod tests;
