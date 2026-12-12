//! The recording clock (docs/design/record-playback.md, "One clock"): the host's monotonic clock in
//! nanoseconds, and the mappings onto it from wall time, from `Instant`s and from an Android
//! guest's clocks. Pure arithmetic over readings the caller takes; the manifest's `clock` section
//! is these types serialized.

use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Unix milliseconds as ISO 8601 in UTC with milliseconds (`2026-11-29T12:00:00.123Z`).
pub fn iso8601(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (y, m, d) = crate::cert::civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", t / 3600, t / 60 % 60, t % 60, ms % 1000)
}

/// How often the recorder adds a snapshot to a [`ClockMap`].
pub const SNAPSHOT_EVERY_NS: u64 = 60_000_000_000;
/// A change in `unix - mono` above this is a host sleep or a stepped wall clock.
pub const STEP_THRESHOLD_NS: u64 = 50_000_000;
/// A guest pair and counter that disagree by more than this raise [`CLOCK_SKEW_GUEST`].
pub const GUEST_SKEW_NS: u64 = 1_000_000;
/// The manifest warning for a guest pair that disagrees with the exact counter mapping.
pub const CLOCK_SKEW_GUEST: &str = "clock_skew:guest";
/// Reads of the guest clock a calibration takes by default; the smallest bracket wins.
pub const DEFAULT_GUEST_READS: u32 = 8;

/// A reading of the host's raw monotonic clock in nanoseconds (`sim_hostclock::mono_ns`). The
/// caller supplies it, so this crate stays free of FFI.
pub type MonoFn = fn() -> u64;

/// An `Instant` and the host's monotonic clock read together, so an `Instant`-stamped event (a frame's capture
/// time) converts onto the recording clock: `mono = base + (instant - base_instant)`.
#[derive(Clone, Copy, Debug)]
pub struct InstantBase {
    pub instant: Instant,
    pub mono_ns: u64,
}

impl InstantBase {
    /// Reads both clocks now, the monotonic one through `mono`.
    pub fn now(mono: MonoFn) -> Self {
        Self::at(Instant::now(), mono())
    }

    /// A pair already read together.
    pub fn at(instant: Instant, mono_ns: u64) -> Self {
        Self { instant, mono_ns }
    }

    /// `instant` on the recording clock; an instant before the base maps before it (floored at 0).
    pub fn to_mono(&self, instant: Instant) -> u64 {
        if instant >= self.instant {
            let d = u64::try_from(instant.duration_since(self.instant).as_nanos()).unwrap_or(u64::MAX);
            self.mono_ns.saturating_add(d)
        } else {
            let d = u64::try_from(self.instant.duration_since(instant).as_nanos()).unwrap_or(u64::MAX);
            self.mono_ns.saturating_sub(d)
        }
    }

    /// The inverse of [`InstantBase::to_mono`], `None` when `mono` is out of `Instant`'s range.
    pub fn to_instant(&self, mono: u64) -> Option<Instant> {
        if mono >= self.mono_ns {
            self.instant.checked_add(std::time::Duration::from_nanos(mono - self.mono_ns))
        } else {
            self.instant.checked_sub(std::time::Duration::from_nanos(self.mono_ns - mono))
        }
    }
}

/// A monotonic and a Unix time read together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub mono_ns: u64,
    pub unix_ns: u64,
}

impl Snapshot {
    /// `unix - mono`: constant while both clocks run, which is what a step breaks.
    fn gap(&self) -> i128 {
        i128::from(self.unix_ns) - i128::from(self.mono_ns)
    }
}

/// A wall clock step [`ClockMap::observe`] saw: the new snapshot and how far the gap moved
/// (positive: the wall clock ran ahead, as over a host sleep).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockStep {
    pub snapshot: Snapshot,
    pub step_ns: i64,
}

/// Wall time against the recording clock: `(mono, unix)` snapshots, one at start, one every
/// [`SNAPSHOT_EVERY_NS`], one at stop and one at each step. A wall time maps through the latest
/// snapshot at or before it, so an NTP slew shows as a step between snapshots and no guess is made
/// across a gap.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockMap {
    pub snapshots: Vec<Snapshot>,
}

impl ClockMap {
    /// A map with its first snapshot.
    pub fn new(first: Snapshot) -> Self {
        Self { snapshots: vec![first] }
    }

    pub fn add_snapshot(&mut self, snapshot: Snapshot) {
        self.snapshots.push(snapshot);
    }

    /// A wall time on the recording clock; a time before the first snapshot extrapolates from it.
    /// Floored at 0. `None` for a map with no snapshot.
    pub fn wall_to_mono(&self, unix_ns: u64) -> Option<u64> {
        let snap = self.snapshots.iter().rev().find(|s| s.unix_ns <= unix_ns).or(self.snapshots.first())?;
        Some(clamp(i128::from(snap.mono_ns) + i128::from(unix_ns) - i128::from(snap.unix_ns)))
    }

    /// A recording-clock time as wall time, for display; the same table the other way.
    pub fn mono_to_wall(&self, mono_ns: u64) -> Option<u64> {
        let snap = self.snapshots.iter().rev().find(|s| s.mono_ns <= mono_ns).or(self.snapshots.first())?;
        Some(clamp(i128::from(snap.unix_ns) + i128::from(mono_ns) - i128::from(snap.mono_ns)))
    }

    /// Whether the periodic snapshot is due: `every` ns since the latest one.
    pub fn due(&self, now_mono_ns: u64, every_ns: u64) -> bool {
        self.snapshots.last().is_none_or(|s| now_mono_ns.saturating_sub(s.mono_ns) >= every_ns)
    }

    /// The once-a-second check: reads of both clocks taken together. When `unix - mono` differs
    /// from the latest snapshot's by more than [`STEP_THRESHOLD_NS`] (the host slept while
    /// `CLOCK_UPTIME_RAW` stopped, or the clock was stepped) it adds a snapshot and reports the
    /// step; wall-stamped sources after it map through the new snapshot. An empty map takes the
    /// reading as its first snapshot without reporting a step.
    pub fn observe(&mut self, unix_ns: u64, mono_ns: u64) -> Option<ClockStep> {
        let now = Snapshot { mono_ns, unix_ns };
        let Some(last) = self.snapshots.last() else {
            self.snapshots.push(now);
            return None;
        };
        let step = now.gap() - last.gap();
        if step.unsigned_abs() <= u128::from(STEP_THRESHOLD_NS) {
            return None;
        }
        self.snapshots.push(now);
        Some(ClockStep { snapshot: now, step_ns: i64::try_from(step).unwrap_or(if step < 0 { i64::MIN } else { i64::MAX }) })
    }
}

fn clamp(v: i128) -> u64 {
    u64::try_from(v.max(0)).unwrap_or(u64::MAX)
}

/// Apple's `mach_timebase_info`: host ticks to nanoseconds is `ticks * numer / denom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timebase {
    pub numer: u32,
    pub denom: u32,
}

/// The guest counter's mapping on HVF (an optional refinement; KVM has no equivalent and
/// publishes none): emu sets `hv_vcpu_set_vtimer_offset` at vCPU start, so
/// `host_ticks = CNTVCT + offset_ticks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vtimer {
    pub offset_ticks: u64,
    pub cntfrq_hz: u64,
    pub timebase: Timebase,
}

/// The console sub-command that answers with emu's [`Vtimer`] line (`clock vtimer`).
pub const VTIMER_COMMAND: &str = "clock vtimer";

impl Vtimer {
    /// The line emu's console answers `clock vtimer` with (before its `OK`):
    /// `offset_ticks=<n> cntfrq_hz=<n> timebase=<numer>/<denom>`.
    pub fn to_line(&self) -> String {
        format!("offset_ticks={} cntfrq_hz={} timebase={}/{}", self.offset_ticks, self.cntfrq_hz, self.timebase.numer, self.timebase.denom)
    }

    /// [`Vtimer::to_line`] read back, from a console answer that may carry other lines (the
    /// `OK`, a prompt). `None` when no line names all three fields, as on a KVM host or an
    /// emulator that publishes no offset.
    pub fn parse_line(text: &str) -> Option<Vtimer> {
        text.lines().find_map(|line| {
            let (mut offset, mut freq, mut base) = (None, None, None);
            for word in line.split_whitespace() {
                match word.split_once('=')? {
                    ("offset_ticks", v) => offset = v.parse().ok(),
                    ("cntfrq_hz", v) => freq = v.parse().ok(),
                    ("timebase", v) => {
                        let (n, d) = v.split_once('/')?;
                        base = Some(Timebase { numer: n.parse().ok()?, denom: d.parse().ok()? });
                    }
                    _ => {}
                }
            }
            Some(Vtimer { offset_ticks: offset?, cntfrq_hz: freq?, timebase: base? })
        })
    }

    /// A guest counter reading on the recording clock, exact. `None` for a zero timebase
    /// denominator (a corrupt record).
    pub fn cntvct_to_mono(&self, cntvct: u64) -> Option<u64> {
        if self.timebase.denom == 0 {
            return None;
        }
        let host_ticks = cntvct.wrapping_add(self.offset_ticks);
        let ns = u128::from(host_ticks) * u128::from(self.timebase.numer) / u128::from(self.timebase.denom);
        Some(u64::try_from(ns).unwrap_or(u64::MAX))
    }
}

/// One read of the guest's `CLOCK_MONOTONIC`: host readings before and after, the guest's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestRead {
    pub before_mono_ns: u64,
    pub guest_ns: u64,
    pub after_mono_ns: u64,
}

/// The guest's monotonic clock against the host's: the guest's `guest_ns` was read at
/// `host_mono_ns` give or take `bracket_ns / 2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonotonicPair {
    pub guest_ns: u64,
    pub host_mono_ns: u64,
    pub bracket_ns: u64,
    /// How many reads the pair was the best of.
    pub reads: u32,
}

/// How a guest's clocks reach the recording clock. Always `adb-pair` for the pair; the vtimer is
/// an HVF refinement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuestKind {
    #[default]
    #[serde(rename = "adb-pair")]
    AdbPair,
}

/// What [`GuestClock::resolve_pair`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairCheck {
    /// The adb pair's host time minus the exact one (positive: the pair read late).
    pub disagreement_ns: i64,
    /// Above [`GUEST_SKEW_NS`]: the manifest gets a [`CLOCK_SKEW_GUEST`] warning.
    pub skewed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestClock {
    pub kind: GuestKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monotonic_pair: Option<MonotonicPair>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vtimer: Option<Vtimer>,
    /// The pair read again when the take stopped, checked against `monotonic_pair` with
    /// [`GuestClock::drift`]. Lines are mapped through `monotonic_pair` as they arrive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_pair: Option<MonotonicPair>,
}

/// The shortest span between a take's two pairs over which their disagreement is judged: over a
/// shorter one adb's bracket noise is larger than the 1 ms per minute being looked for.
pub const GUEST_DRIFT_MIN_SPAN_NS: u64 = 60_000_000_000;

/// What [`GuestClock::drift`] found between a take's start and stop pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drift {
    /// Guest time elapsed minus host time elapsed between the pairs (positive: the guest ran fast).
    pub drift_ns: i64,
    /// Host time between the pairs.
    pub span_ns: u64,
    /// Over [`GUEST_SKEW_NS`] per minute of span, beyond what the two brackets allow: the
    /// manifest gets a [`CLOCK_SKEW_GUEST`] warning.
    pub skewed: bool,
}

impl GuestClock {
    /// Checks a take's start pair against its stop pair: the guest's clock should advance as the
    /// host's does. `None` when the stop pair isn't later than the start pair by at least
    /// [`GUEST_DRIFT_MIN_SPAN_NS`] (a short take can't tell drift from bracket noise). Skewed
    /// when `|drift|` exceeds 1 ms per minute of span plus half of each pair's bracket (the
    /// most the two reads can be off by between them).
    pub fn drift(start: &MonotonicPair, stop: &MonotonicPair) -> Option<Drift> {
        let span = stop.host_mono_ns.checked_sub(start.host_mono_ns)?;
        if span < GUEST_DRIFT_MIN_SPAN_NS {
            return None;
        }
        let guest = i128::from(stop.guest_ns) - i128::from(start.guest_ns);
        let d = guest - i128::from(span);
        let allowed = u128::from(GUEST_SKEW_NS) * u128::from(span) / u128::from(GUEST_DRIFT_MIN_SPAN_NS)
            + u128::from(start.bracket_ns / 2)
            + u128::from(stop.bracket_ns / 2);
        Some(Drift {
            drift_ns: i64::try_from(d).unwrap_or(if d < 0 { i64::MIN } else { i64::MAX }),
            span_ns: span,
            skewed: d.unsigned_abs() > allowed,
        })
    }
}

impl GuestClock {
    /// The best of the reads: the one with the smallest bracket (the first of equals), at its
    /// midpoint. An adb round trip is tens of ms, so the minimum of eight is what makes the
    /// mapping good to a few ms. `None` for no reads; a read whose clock ran backwards counts as
    /// a zero bracket.
    pub fn calibrate(reads: &[GuestRead]) -> Option<MonotonicPair> {
        let best = reads.iter().min_by_key(|r| r.after_mono_ns.saturating_sub(r.before_mono_ns))?;
        let bracket = best.after_mono_ns.saturating_sub(best.before_mono_ns);
        Some(MonotonicPair {
            guest_ns: best.guest_ns,
            host_mono_ns: best.before_mono_ns + bracket / 2,
            bracket_ns: bracket,
            reads: u32::try_from(reads.len()).unwrap_or(u32::MAX),
        })
    }

    /// A guest `CLOCK_MONOTONIC` value on the recording clock. The counter's rate is the clock's,
    /// so one pair maps everything. `None` before a pair exists; floored at 0.
    pub fn guest_monotonic_to_mono(&self, guest_ns: u64) -> Option<u64> {
        let p = self.monotonic_pair?;
        Some(clamp(i128::from(p.host_mono_ns) + i128::from(guest_ns) - i128::from(p.guest_ns)))
    }

    /// A guest counter reading on the recording clock, exact; `None` without a vtimer.
    pub fn cntvct_to_mono(&self, cntvct: u64) -> Option<u64> {
        self.vtimer?.cntvct_to_mono(cntvct)
    }

    /// Checks the adb pair against the exact mapping, given a guest counter reading taken with
    /// the pair's (the same instant). With a vtimer the exact value wins: the pair's host time is
    /// replaced by it and its bracket becomes 0. `None` without both a pair and a vtimer
    /// (KVM recordings rely on the pair alone).
    pub fn resolve_pair(&mut self, cntvct_at_pair: u64) -> Option<PairCheck> {
        let exact = self.cntvct_to_mono(cntvct_at_pair)?;
        let pair = self.monotonic_pair.as_mut()?;
        let d = i128::from(pair.host_mono_ns) - i128::from(exact);
        pair.host_mono_ns = exact;
        pair.bracket_ns = 0;
        Some(PairCheck {
            disagreement_ns: i64::try_from(d).unwrap_or(if d < 0 { i64::MIN } else { i64::MAX }),
            skewed: d.unsigned_abs() > u128::from(GUEST_SKEW_NS),
        })
    }
}

/// What changed the guest's clock against the host's mid-take (the `clock` console command, #187).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockControl {
    Step,
    Freeze,
    Resume,
    Rate,
}

/// A [`ClockControl`] and when it took effect, on the recording clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockEvent {
    pub at_mono_ns: u64,
    pub control: ClockControl,
}

impl GuestRead {
    /// Whether a control event happened after this read began: the guest value it took may
    /// predate the change and the host window after it, so the pair is unusable.
    pub fn stale_after(&self, events: &[ClockEvent]) -> bool {
        events.iter().any(|e| e.at_mono_ns > self.before_mono_ns)
    }
}

impl MonotonicPair {
    /// Whether a control event fell at or after the start of the window the pair was read in
    /// (its midpoint less half the bracket): guest and host were then not on one mapping.
    pub fn is_stale(&self, events: &[ClockEvent]) -> bool {
        let start = self.host_mono_ns.saturating_sub(self.bracket_ns / 2);
        events.iter().any(|e| e.at_mono_ns >= start)
    }

    /// The tighter of two pairs (the first when equal).
    pub fn tighter(self, other: MonotonicPair) -> MonotonicPair {
        if other.bracket_ns < self.bracket_ns { other } else { self }
    }
}

impl GuestClock {
    /// [`GuestClock::calibrate`] over the reads no control event outdates; `None` when every
    /// read is stale, which is the caller's cue to read again.
    pub fn calibrate_fresh(reads: &[GuestRead], events: &[ClockEvent]) -> Option<MonotonicPair> {
        let fresh: Vec<GuestRead> = reads.iter().copied().filter(|r| !r.stale_after(events)).collect();
        let mut pair = Self::calibrate(&fresh)?;
        pair.reads = u32::try_from(reads.len()).unwrap_or(u32::MAX);
        Some(pair)
    }

    /// The tightest pair among those no control event outdates, for the start and stop pairs of
    /// a take; `None` when none is fresh.
    pub fn choose_pair(pairs: &[MonotonicPair], events: &[ClockEvent]) -> Option<MonotonicPair> {
        pairs.iter().copied().filter(|p| !p.is_stale(events)).reduce(MonotonicPair::tighter)
    }

    /// Whether the clock's pair is outdated by `events` (it needs a new calibration); false
    /// without a pair.
    pub fn pair_is_stale(&self, events: &[ClockEvent]) -> bool {
        self.monotonic_pair.is_some_and(|p| p.is_stale(events))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn iso8601_formats_utc_milliseconds() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(951_782_400_123), "2000-02-29T00:00:00.123Z");
        assert_eq!(iso8601(1_796_040_000_000), "2026-11-30T12:00:00.000Z");
    }
    const MS: u64 = 1_000_000;
    const UNIX0: u64 = 1_795_000_000 * S;

    fn snap(mono: u64, unix: u64) -> Snapshot {
        Snapshot { mono_ns: mono, unix_ns: unix }
    }

    #[test]
    fn instant_round_trips_through_the_base() {
        let i0 = Instant::now();
        let base = InstantBase::at(i0, 5 * S);
        let later = i0 + Duration::from_millis(250);
        assert_eq!(base.to_mono(later), 5 * S + 250 * MS);
        assert_eq!(base.to_instant(5 * S + 250 * MS), Some(later));
        assert_eq!(base.to_mono(base.to_instant(4 * S).unwrap()), 4 * S);
        assert_eq!(InstantBase::at(i0, 10 * MS).to_mono(i0 + Duration::ZERO), 10 * MS);
    }

    #[test]
    fn an_instant_before_the_base_floors_at_zero() {
        let i0 = Instant::now() + Duration::from_secs(10);
        let base = InstantBase::at(i0, 2 * S);
        assert_eq!(base.to_mono(i0 - Duration::from_secs(1)), S);
        assert_eq!(base.to_mono(i0 - Duration::from_secs(5)), 0);
    }

    #[test]
    fn a_live_base_tracks_a_later_instant() {
        let base = InstantBase::now(|| 42 * S);
        assert_eq!(base.mono_ns, 42 * S);
        let t = base.instant + Duration::from_secs(1);
        assert_eq!(base.to_mono(t), base.mono_ns + S);
    }

    #[test]
    fn wall_maps_through_the_latest_snapshot_at_or_before_it() {
        // An NTP slew of +20 ms between the first and second snapshot.
        let mut m = ClockMap::new(snap(1000 * S, UNIX0));
        m.add_snapshot(snap(1060 * S, UNIX0 + 60 * S + 20 * MS));
        assert_eq!(m.wall_to_mono(UNIX0 + 30 * S), Some(1030 * S));
        // Past the second snapshot the new offset applies; just before it the old one still does.
        assert_eq!(m.wall_to_mono(UNIX0 + 60 * S + 20 * MS), Some(1060 * S));
        assert_eq!(m.wall_to_mono(UNIX0 + 60 * S + 19 * MS), Some(1060 * S + 19 * MS));
        assert_eq!(m.wall_to_mono(UNIX0 + 70 * S + 20 * MS), Some(1070 * S));
    }

    #[test]
    fn wall_before_the_first_snapshot_extrapolates_from_it() {
        let m = ClockMap::new(snap(1000 * S, UNIX0));
        assert_eq!(m.wall_to_mono(UNIX0 - 2 * S), Some(998 * S));
        assert_eq!(m.wall_to_mono(UNIX0 - 2000 * S), Some(0));
    }

    #[test]
    fn mono_to_wall_is_the_same_table_backwards() {
        let mut m = ClockMap::new(snap(1000 * S, UNIX0));
        m.add_snapshot(snap(1060 * S, UNIX0 + 80 * S));
        assert_eq!(m.mono_to_wall(1030 * S), Some(UNIX0 + 30 * S));
        assert_eq!(m.mono_to_wall(1070 * S), Some(UNIX0 + 90 * S));
        assert_eq!(m.mono_to_wall(990 * S), Some(UNIX0 - 10 * S));
        assert_eq!(ClockMap::default().mono_to_wall(1), None);
        assert_eq!(ClockMap::default().wall_to_mono(1), None);
    }

    #[test]
    fn due_every_sixty_seconds_from_the_latest_snapshot() {
        let mut m = ClockMap::new(snap(100 * S, UNIX0));
        assert!(!m.due(159 * S, SNAPSHOT_EVERY_NS));
        assert!(m.due(160 * S, SNAPSHOT_EVERY_NS));
        m.add_snapshot(snap(160 * S, UNIX0 + 60 * S));
        assert!(!m.due(200 * S, SNAPSHOT_EVERY_NS));
        assert!(ClockMap::default().due(0, SNAPSHOT_EVERY_NS));
    }

    #[test]
    fn a_host_sleep_adds_a_snapshot_and_later_wall_times_map_through_it() {
        let mut m = ClockMap::new(snap(1000 * S, UNIX0));
        assert_eq!(m.observe(UNIX0 + S, 1001 * S), None);
        // 20 s asleep: the wall clock ran on while CLOCK_UPTIME_RAW stopped.
        let step = m.observe(UNIX0 + 22 * S, 1002 * S).unwrap();
        assert_eq!(step.step_ns, (20 * S) as i64);
        assert_eq!(step.snapshot, snap(1002 * S, UNIX0 + 22 * S));
        assert_eq!(m.snapshots.len(), 2);
        assert_eq!(m.wall_to_mono(UNIX0 + 25 * S), Some(1005 * S));
        // Before the sleep the first snapshot still applies.
        assert_eq!(m.wall_to_mono(UNIX0 + 500 * MS), Some(1000 * S + 500 * MS));
        // Steady afterwards: no new snapshot.
        assert_eq!(m.observe(UNIX0 + 23 * S, 1003 * S), None);
    }

    #[test]
    fn a_backward_wall_step_is_reported_negative() {
        let mut m = ClockMap::new(snap(1000 * S, UNIX0));
        let step = m.observe(UNIX0 - 5 * S, 1001 * S).unwrap();
        assert_eq!(step.step_ns, -(6 * S as i64));
    }

    #[test]
    fn a_gap_change_within_fifty_ms_adds_nothing() {
        let mut m = ClockMap::new(snap(1000 * S, UNIX0));
        assert_eq!(m.observe(UNIX0 + S + 50 * MS, 1001 * S), None);
        assert_eq!(m.observe(UNIX0 + S - 50 * MS, 1001 * S), None);
        assert!(m.observe(UNIX0 + S + 51 * MS, 1001 * S).is_some());
        assert_eq!(m.snapshots.len(), 2);
    }

    #[test]
    fn observing_an_empty_map_seeds_it() {
        let mut m = ClockMap::default();
        assert_eq!(m.observe(UNIX0, 7 * S), None);
        assert_eq!(m.snapshots, vec![snap(7 * S, UNIX0)]);
    }

    fn vtimer() -> Vtimer {
        Vtimer { offset_ticks: 123_456_789, cntfrq_hz: 24_000_000, timebase: Timebase { numer: 125, denom: 3 } }
    }

    #[test]
    fn cntvct_maps_through_the_offset_and_the_timebase() {
        // (24_000_000 + 123_456_789) ticks * 125 / 3 ns.
        assert_eq!(vtimer().cntvct_to_mono(24_000_000), Some(6_144_032_875));
        // Counter zero is the offset itself; the sum wraps like the hardware's.
        assert_eq!(vtimer().cntvct_to_mono(0), Some(123_456_789 * 125 / 3));
        let wrap = Vtimer { offset_ticks: 10, ..vtimer() };
        assert_eq!(wrap.cntvct_to_mono(u64::MAX - 4), Some(5 * 125 / 3));
        let bad = Vtimer { timebase: Timebase { numer: 1, denom: 0 }, ..vtimer() };
        assert_eq!(bad.cntvct_to_mono(1), None);
    }

    fn read(before: u64, guest: u64, after: u64) -> GuestRead {
        GuestRead { before_mono_ns: before, guest_ns: guest, after_mono_ns: after }
    }

    #[test]
    fn calibration_keeps_the_smallest_bracket_of_eight() {
        let mut reads: Vec<GuestRead> =
            (0..8).map(|i| read(100 * S + i * S, 5 * S + i * S + 20 * MS, 100 * S + i * S + (40 + i * 7) * MS)).collect();
        // Read 5 is the tight one: 3 ms.
        reads[5] = read(105 * S, 10 * S + 2 * MS, 105 * S + 3 * MS);
        let p = GuestClock::calibrate(&reads).unwrap();
        assert_eq!(p, MonotonicPair { guest_ns: 10 * S + 2 * MS, host_mono_ns: 105 * S + MS + 500_000, bracket_ns: 3 * MS, reads: 8 });
        assert_eq!(GuestClock::calibrate(&[]), None);
    }

    #[test]
    fn calibration_ties_go_to_the_first_and_a_backward_read_is_a_zero_bracket() {
        let p = GuestClock::calibrate(&[read(10, 1, 20), read(30, 2, 40)]).unwrap();
        assert_eq!((p.guest_ns, p.host_mono_ns, p.bracket_ns), (1, 15, 10));
        let p = GuestClock::calibrate(&[read(50, 1, 40)]).unwrap();
        assert_eq!((p.host_mono_ns, p.bracket_ns), (50, 0));
    }

    fn ev(at: u64) -> ClockEvent {
        ClockEvent { at_mono_ns: at, control: ClockControl::Step }
    }

    #[test]
    fn a_read_begun_before_a_control_event_is_stale() {
        let r = read(100, 1, 110);
        assert!(r.stale_after(&[ev(101)]));
        assert!(!r.stale_after(&[ev(100)]));
        assert!(!r.stale_after(&[]));
        assert!(!r.stale_after(&[ev(50)]));
    }

    #[test]
    fn calibration_drops_reads_before_the_event_and_keeps_the_read_count() {
        // The tightest read (bracket 1) predates the step; the best fresh one has bracket 4.
        let reads = [read(10, 1, 11), read(100, 2, 108), read(120, 3, 124), read(130, 4, 138)];
        let p = GuestClock::calibrate_fresh(&reads, &[ev(50)]).unwrap();
        assert_eq!((p.guest_ns, p.bracket_ns, p.reads), (3, 4, 4));
        assert_eq!(GuestClock::calibrate_fresh(&reads, &[ev(500)]), None);
        assert_eq!(GuestClock::calibrate_fresh(&reads, &[]), GuestClock::calibrate(&reads));
    }

    fn pair(host: u64, bracket: u64) -> MonotonicPair {
        MonotonicPair { guest_ns: 0, host_mono_ns: host, bracket_ns: bracket, reads: 8 }
    }

    #[test]
    fn a_pair_is_stale_from_the_start_of_its_window() {
        let p = pair(1000, 100);
        assert!(p.is_stale(&[ev(950)]));
        assert!(!p.is_stale(&[ev(949)]));
        assert!(p.is_stale(&[ev(2000)]));
        assert!(!p.is_stale(&[]));
        let c = GuestClock { monotonic_pair: Some(p), ..GuestClock::default() };
        assert!(c.pair_is_stale(&[ev(1500)]));
        assert!(!GuestClock::default().pair_is_stale(&[ev(1)]));
    }

    #[test]
    fn the_tightest_fresh_pair_wins() {
        let pairs = [pair(100, 2), pair(1000, 30), pair(2000, 10), pair(3000, 10)];
        // After an event at 500 the first pair is stale; of the rest the first with bracket 10.
        assert_eq!(GuestClock::choose_pair(&pairs, &[ev(500)]), Some(pair(2000, 10)));
        assert_eq!(GuestClock::choose_pair(&pairs, &[]), Some(pair(100, 2)));
        assert_eq!(GuestClock::choose_pair(&pairs, &[ev(9000)]), None);
        assert_eq!(GuestClock::choose_pair(&[], &[]), None);
    }

    fn clock_with(pair_host: u64, vt: Option<Vtimer>) -> GuestClock {
        GuestClock {
            kind: GuestKind::AdbPair,
            monotonic_pair: Some(MonotonicPair { guest_ns: 5 * S, host_mono_ns: pair_host, bracket_ns: 800_000, reads: 8 }),
            vtimer: vt,
            stop_pair: None,
        }
    }

    #[test]
    fn the_vtimer_line_round_trips_and_a_partial_line_is_none() {
        let line = vtimer().to_line();
        assert_eq!(line, "offset_ticks=123456789 cntfrq_hz=24000000 timebase=125/3");
        assert_eq!(Vtimer::parse_line(&format!("{line}\r\nOK\r\n")), Some(vtimer()));
        assert_eq!(Vtimer::parse_line("OK\r\n"), None);
        assert_eq!(Vtimer::parse_line("offset_ticks=1 cntfrq_hz=2"), None);
        assert_eq!(Vtimer::parse_line("KO: no hypervisor counter offset"), None);
        assert_eq!(Vtimer::parse_line("offset_ticks=1 cntfrq_hz=2 timebase=3"), None);
        assert_eq!(VTIMER_COMMAND, "clock vtimer");
    }

    fn mpair(guest: u64, host: u64, bracket: u64) -> MonotonicPair {
        MonotonicPair { guest_ns: guest, host_mono_ns: host, bracket_ns: bracket, reads: 8 }
    }

    #[test]
    fn drift_is_judged_only_over_a_minute_or_more() {
        let start = mpair(10 * S, 100 * S, 0);
        // 59 s apart: too short to judge, however far apart.
        assert_eq!(GuestClock::drift(&start, &mpair(79 * S, 159 * S, 0)), None);
        // A stop pair before the start pair: nothing to judge.
        assert_eq!(GuestClock::drift(&start, &mpair(9 * S, 99 * S, 0)), None);
        // Exactly one minute, guest 1 ms fast: at the limit, quiet.
        let d = GuestClock::drift(&start, &mpair(70 * S + MS, 160 * S, 0)).unwrap();
        assert_eq!(d, Drift { drift_ns: MS as i64, span_ns: 60 * S, skewed: false });
        // 1 ms and 1 ns fast over a minute: skewed.
        assert!(GuestClock::drift(&start, &mpair(70 * S + MS + 1, 160 * S, 0)).unwrap().skewed);
    }

    #[test]
    fn drift_scales_with_the_span_and_allows_the_brackets() {
        let start = mpair(10 * S, 100 * S, 4 * MS);
        // Ten minutes, guest 9 ms slow: under 10 ms, quiet.
        let d = GuestClock::drift(&start, &mpair(609 * S + 991 * MS, 700 * S, 0)).unwrap();
        assert_eq!((d.drift_ns, d.skewed), (-(9 * MS as i64), false));
        // One minute, 3 ms fast: over 1 ms but within 1 ms plus half of each bracket (2 + 1 ms).
        let d = GuestClock::drift(&start, &mpair(70 * S + 3 * MS, 160 * S, 2 * MS)).unwrap();
        assert!(!d.skewed);
        let d = GuestClock::drift(&start, &mpair(70 * S + 5 * MS, 160 * S, 2 * MS)).unwrap();
        assert!(d.skewed);
    }

    #[test]
    fn the_stop_pair_is_serialized_only_when_taken() {
        let mut c = clock_with(900 * S, None);
        assert!(serde_json::to_value(c).unwrap().get("stop_pair").is_none());
        c.stop_pair = Some(mpair(70 * S, 960 * S, MS));
        let json = serde_json::to_value(c).unwrap();
        assert_eq!(json["stop_pair"]["host_mono_ns"], 960 * S);
        assert_eq!(serde_json::from_value::<GuestClock>(json).unwrap(), c);
    }

    #[test]
    fn guest_monotonic_maps_by_one_pair() {
        let c = clock_with(900 * S, None);
        assert_eq!(c.guest_monotonic_to_mono(5 * S), Some(900 * S));
        assert_eq!(c.guest_monotonic_to_mono(65 * S), Some(960 * S));
        assert_eq!(c.guest_monotonic_to_mono(4 * S), Some(899 * S));
        assert_eq!(GuestClock::default().guest_monotonic_to_mono(1), None);
        assert_eq!(c.cntvct_to_mono(1), None);
    }

    #[test]
    fn without_a_vtimer_the_pair_stands_unchecked() {
        let mut c = clock_with(900 * S, None);
        assert_eq!(c.resolve_pair(123), None);
        assert_eq!(c.monotonic_pair.unwrap().host_mono_ns, 900 * S);
    }

    #[test]
    fn with_a_vtimer_the_exact_value_wins_and_a_small_disagreement_is_quiet() {
        let vt = vtimer();
        let cnt = 24_000_000u64;
        let exact = vt.cntvct_to_mono(cnt).unwrap();
        let mut c = clock_with(exact + 700_000, Some(vt));
        let check = c.resolve_pair(cnt).unwrap();
        assert_eq!(check, PairCheck { disagreement_ns: 700_000, skewed: false });
        let p = c.monotonic_pair.unwrap();
        assert_eq!((p.host_mono_ns, p.bracket_ns), (exact, 0));
    }

    #[test]
    fn a_disagreement_over_a_millisecond_warns() {
        let vt = vtimer();
        let exact = vt.cntvct_to_mono(1_000).unwrap();
        let mut late = clock_with(exact + 1_000_001, Some(vt));
        assert!(late.resolve_pair(1_000).unwrap().skewed);
        let mut early = clock_with(exact - 3 * MS, Some(vt));
        let c = early.resolve_pair(1_000).unwrap();
        assert_eq!(c.disagreement_ns, -(3 * MS as i64));
        assert!(c.skewed);
        assert_eq!(CLOCK_SKEW_GUEST, "clock_skew:guest");
        let mut edge = clock_with(exact + MS, Some(vt));
        assert!(!edge.resolve_pair(1_000).unwrap().skewed);
    }

    #[test]
    fn the_manifest_clock_round_trips_as_json() {
        let c = clock_with(912_350 * S, Some(vtimer()));
        let json = serde_json::to_value(c).unwrap();
        assert_eq!(json["kind"], "adb-pair");
        assert_eq!(json["monotonic_pair"]["bracket_ns"], 800_000);
        assert_eq!(json["vtimer"]["timebase"]["numer"], 125);
        assert_eq!(serde_json::from_value::<GuestClock>(json).unwrap(), c);
        let kvm = serde_json::to_value(clock_with(1, None)).unwrap();
        assert!(kvm.get("vtimer").is_none());
        let map = ClockMap::new(snap(1, 2));
        let back: ClockMap = serde_json::from_str(&serde_json::to_string(&map).unwrap()).unwrap();
        assert_eq!(back, map);
    }
}
