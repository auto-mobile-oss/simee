//! Guest time under the user's control (#187): an Android guest's virtual counter frozen,
//! stepped forward, or run faster or slower than the host's.
//!
//! The guest reads its counter as `host - offset` (arm64's `CNTVCT_EL0 = CNTPCT_EL0 -
//! CNTVOFF_EL2`; Hypervisor.framework's `hv_vcpu_set_vtimer_offset`, KVM's VM-wide
//! `KVM_ARM_SET_COUNTER_OFFSET`). An offset can't stop the counter or change its rate: the counter
//! runs at the host's rate whenever a vCPU runs. So the model drives two things the VMM can do —
//! programming the offset and holding every vCPU out of the guest — and derives time from them:
//!
//! - **Frozen:** vCPUs are held; on release the offset is set so the counter resumes where it
//!   stopped. A held guest observes nothing, so its time didn't pass.
//! - **Step:** while held, the counter's next value moves forward by the step.
//! - **Rate:** host time is cut into quanta of [`QUANTUM_NS`]. Faster than real time, every
//!   quantum ends with a forward jump of `(rate - 1) * quantum`; slower, every quantum runs the
//!   guest for `rate * quantum` and holds it for the rest. Either way the guest's time over a
//!   quantum advances by `rate * quantum` and never goes backwards.
//!
//! [`GuestTime::guest_at`] is that schedule as a function of host time; every change re-anchors
//! it at the value the guest already reached ([`GuestTime::freeze`]'s `floor`), so the counter is
//! monotonic across every transition. Pure arithmetic over readings the caller takes: the VMM's
//! runtime is `emu_vmm::clock`.

use std::fmt;

/// A rate of 1 in parts per million.
pub const PPM: u64 = 1_000_000;
/// The slowest rate `clock rate` takes: 0.001 (a guest second per 1000 host seconds).
pub const MIN_RATE_PPM: u64 = 1_000;
/// The fastest: 1000 (a guest hour in 3.6 host seconds).
pub const MAX_RATE_PPM: u64 = 1_000 * PPM;
/// Host time per rate quantum. Shorter makes the guest's time smoother at a rate other than 1
/// and costs a hold of every vCPU per quantum (tens of microseconds); 10 ms keeps a 60 Hz
/// frame within one quantum's jitter.
pub const QUANTUM_NS: u64 = 10_000_000;
/// The most sub-steps one step takes: deadlines closer together than `step / MAX_SUBSTEPS` fire
/// together. Each sub-step lets the guest run until its due timers are handled (at most
/// `emu_vmm::clock::SETTLE_MAX`), so this bounds how long a step takes.
pub const MAX_SUBSTEPS: u64 = 256;

/// How fast guest time runs against host time, in parts per million.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rate(u64);

impl Rate {
    /// Real time.
    pub const REAL: Rate = Rate(PPM);

    /// A rate of `ppm` millionths, within [`MIN_RATE_PPM`]..=[`MAX_RATE_PPM`].
    pub fn from_ppm(ppm: u64) -> Result<Rate, String> {
        if (MIN_RATE_PPM..=MAX_RATE_PPM).contains(&ppm) {
            Ok(Rate(ppm))
        } else {
            Err(format!("rate must be from {} to {}", Rate(MIN_RATE_PPM), Rate(MAX_RATE_PPM)))
        }
    }

    /// `10`, `0.5`, `1.25`, with an optional trailing `x`; at most six decimals.
    pub fn parse(text: &str) -> Result<Rate, String> {
        let t = text.trim();
        let t = t.strip_suffix(['x', 'X']).unwrap_or(t);
        let ppm = parse_fixed(t, PPM).ok_or_else(|| format!("'{text}' is not a rate (10, 0.5, 2x)"))?;
        Rate::from_ppm(ppm)
    }

    pub fn ppm(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, frac) = (self.0 / PPM, self.0 % PPM);
        if frac == 0 {
            write!(f, "{whole}")
        } else {
            let digits = format!("{frac:06}");
            write!(f, "{whole}.{}", digits.trim_end_matches('0'))
        }
    }
}

/// `text` as a non-negative decimal times `unit` (`1.5` with `unit` 1000 is 1500), or `None`
/// for anything else, more decimals than `unit` holds, or an overflow.
fn parse_fixed(text: &str, unit: u64) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && frac.is_empty() || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value = if whole.is_empty() { 0 } else { whole.parse::<u64>().ok()?.checked_mul(unit)? };
    let mut scale = unit;
    for d in frac.bytes() {
        if !scale.is_multiple_of(10) {
            return None;
        }
        scale /= 10;
        value = value.checked_add(u64::from(d - b'0') * scale)?;
    }
    Some(value)
}

/// A duration such as `1h`, `90s`, `250ms`, `1h30m` or `1.5s` (units `h`, `m`, `s`, `ms`, `us`,
/// `ns`; a bare number is seconds), in nanoseconds.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let bad = || format!("'{text}' is not a duration (1h, 30m, 90s, 250ms, 1h30m)");
    let t = text.trim();
    if t.is_empty() {
        return Err(bad());
    }
    if let Some(secs) = parse_fixed(t, 1_000_000_000) {
        return Ok(secs);
    }
    let mut total: u64 = 0;
    let mut rest = t;
    while !rest.is_empty() {
        let n = rest.find(|c: char| !c.is_ascii_digit() && c != '.').ok_or_else(bad)?;
        let (number, tail) = rest.split_at(n);
        let u = tail.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(tail.len());
        let (unit, next) = tail.split_at(u);
        let ns = match unit {
            "h" => 3_600_000_000_000,
            "m" => 60_000_000_000,
            "s" => 1_000_000_000,
            "ms" => 1_000_000,
            "us" => 1_000,
            "ns" => 1,
            _ => return Err(bad()),
        };
        let part = parse_fixed(number, ns).ok_or_else(bad)?;
        total = total.checked_add(part).ok_or_else(bad)?;
        rest = next;
    }
    Ok(total)
}

/// Whether guest time runs, and how fast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Running(Rate),
    /// Stopped; the rate it resumes at.
    Frozen(Rate),
}

/// What the VMM should do now to realize the model, when a release is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// Program `offset` on every vCPU, then let them run.
    Now { offset: u64 },
    /// Keep holding until the host counter reaches this (a slow rate's hold, or a release that
    /// would otherwise move time backwards).
    At(u64),
    /// Keep holding: time is frozen.
    Frozen,
}

/// Guest time as a function of host time (both in counter ticks).
#[derive(Clone, Debug)]
pub struct GuestTime {
    freq_hz: u64,
    quantum: u64,
    rate: Rate,
    frozen: bool,
    /// Where the schedule starts: guest time `anchor_guest` at host time `anchor_host`.
    anchor_host: u64,
    anchor_guest: u64,
    /// The offset the guest booted with: its counter at host time `h` would read `h - boot_offset`
    /// had nobody touched its clock ([`GuestTime::lead_ns`]).
    boot_offset: u64,
}

impl GuestTime {
    /// Real time for a counter of `freq_hz` that reads `host_now - offset` now.
    pub fn new(freq_hz: u64, host_now: u64, offset: u64) -> GuestTime {
        let freq_hz = freq_hz.max(1);
        GuestTime {
            freq_hz,
            quantum: ns_to_ticks(QUANTUM_NS, freq_hz).max(1),
            rate: Rate::REAL,
            frozen: false,
            anchor_host: host_now,
            anchor_guest: host_now.wrapping_sub(offset),
            boot_offset: offset,
        }
    }

    pub fn freq_hz(&self) -> u64 {
        self.freq_hz
    }

    pub fn mode(&self) -> Mode {
        if self.frozen { Mode::Frozen(self.rate) } else { Mode::Running(self.rate) }
    }

    /// Whether guest time is host time less a fixed offset (running at rate 1): the VMM needs
    /// nothing but the offset to compute it.
    pub fn is_plain(&self) -> bool {
        !self.frozen && self.rate == Rate::REAL
    }

    /// Guest ticks per rate quantum (`rate * quantum`, at least 1).
    fn guest_quantum(&self) -> u64 {
        ((u128::from(self.quantum) * u128::from(self.rate.ppm()) / u128::from(PPM)) as u64).max(1)
    }

    /// (whole quanta since the anchor, host ticks into the current one).
    fn position(&self, host: u64) -> (u64, u64) {
        let elapsed = host.saturating_sub(self.anchor_host);
        (elapsed / self.quantum, elapsed % self.quantum)
    }

    /// The guest's counter at host time `host`.
    pub fn guest_at(&self, host: u64) -> u64 {
        if self.frozen {
            return self.anchor_guest;
        }
        let (k, within) = self.position(host);
        let gq = self.guest_quantum();
        self.anchor_guest.wrapping_add(k.wrapping_mul(gq)).wrapping_add(within.min(gq))
    }

    /// Whether the schedule holds the guest at host time `host`: frozen, or in a slow rate's
    /// held part of a quantum.
    pub fn holds_at(&self, host: u64) -> bool {
        self.frozen || self.position(host).1 >= self.guest_quantum()
    }

    /// The next host time after `host` at which the schedule does something (a jump, the start or
    /// end of a hold), or `None` when nothing will until the next command.
    pub fn next_change(&self, host: u64) -> Option<u64> {
        if self.frozen || self.rate == Rate::REAL {
            return None;
        }
        let (k, within) = self.position(host);
        let start = self.anchor_host.saturating_add(k.saturating_mul(self.quantum));
        let gq = self.guest_quantum();
        Some(start.saturating_add(if gq < self.quantum && within < gq { gq } else { self.quantum }))
    }

    /// The earliest host time at or after `host` when the guest's counter reaches `guest`, or
    /// `None` while frozen (the deadline waits for a resume or a step).
    pub fn host_reaching(&self, guest: u64, host: u64) -> Option<u64> {
        if guest <= self.guest_at(host) {
            return Some(host);
        }
        if self.frozen {
            return None;
        }
        let gq = self.guest_quantum();
        let m = guest - self.anchor_guest;
        let (k, rem) = (m / gq, m % gq);
        let at = if rem == 0 && k > 0 && gq < self.quantum {
            // A whole number of guest quanta: a slow rate reached it at the end of the previous
            // quantum's run, not at the start of this quantum's.
            (k - 1).checked_mul(self.quantum).and_then(|t| t.checked_add(gq))
        } else if rem <= self.quantum {
            k.checked_mul(self.quantum).and_then(|t| t.checked_add(rem))
        } else {
            k.checked_add(1).and_then(|k| k.checked_mul(self.quantum))
        };
        Some(at.and_then(|t| self.anchor_host.checked_add(t)).unwrap_or(u64::MAX).max(host))
    }

    /// Starts a new schedule at host time `host`, from the guest time the guest has reached:
    /// the model's, or `floor` (the counter's value when the vCPUs were held) if that is later.
    fn reanchor(&mut self, host: u64, floor: u64) {
        let now = self.guest_at(host).max(floor);
        self.anchor_host = host;
        self.anchor_guest = now;
    }

    /// Stops guest time at host time `host`; the guest's counter read `floor` when held.
    pub fn freeze(&mut self, host: u64, floor: u64) {
        self.reanchor(host, floor);
        self.frozen = true;
    }

    /// Lets frozen time run again from where it stopped.
    pub fn resume(&mut self, host: u64) {
        if self.frozen {
            self.anchor_host = host;
            self.frozen = false;
        }
    }

    /// Runs guest time at `rate` from now on (frozen time keeps it for its resume).
    pub fn set_rate(&mut self, rate: Rate, host: u64, floor: u64) {
        if !self.frozen {
            self.reanchor(host, floor);
        }
        self.rate = rate;
    }

    /// Moves guest time forward by `ticks` now.
    pub fn advance(&mut self, ticks: u64, host: u64, floor: u64) {
        if self.frozen {
            self.anchor_guest = self.anchor_guest.max(floor);
        } else {
            self.reanchor(host, floor);
        }
        self.anchor_guest = self.anchor_guest.saturating_add(ticks);
    }

    /// What a release of vCPUs held at guest time `held` (their counter's value then) does at
    /// host time `host`. Never lets the counter go backwards: a model behind `held` keeps them
    /// held until it catches up.
    pub fn release(&self, host: u64, held: u64) -> Release {
        if self.frozen {
            return Release::Frozen;
        }
        let now = self.guest_at(host);
        if now < held {
            return Release::At(self.host_reaching(held, host).unwrap_or(u64::MAX));
        }
        if self.holds_at(host) {
            return Release::At(self.next_change(host).unwrap_or(host));
        }
        Release::Now { offset: host.wrapping_sub(now) }
    }

    /// Real time from host time `host` at the counter's actual `offset`, for when a new offset
    /// couldn't be programmed: the model follows what the guest reads. The boot offset stays.
    pub fn rebase(&mut self, host: u64, offset: u64) {
        self.frozen = false;
        self.rate = Rate::REAL;
        self.anchor_host = host;
        self.anchor_guest = host.wrapping_sub(offset);
    }

    /// How far the guest's time is ahead of the host's since boot, in nanoseconds (negative:
    /// behind), what the guest's wall clock moves by.
    pub fn lead_ns(&self, host: u64) -> i64 {
        let guest = self.guest_at(host);
        let unstirred = host.wrapping_sub(self.boot_offset);
        let lead = guest.wrapping_sub(unstirred) as i64;
        let ns = i128::from(lead) * 1_000_000_000 / i128::from(self.freq_hz);
        ns.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    pub fn ticks_to_ns(&self, ticks: u64) -> u64 {
        ticks_to_ns(ticks, self.freq_hz)
    }

    pub fn ns_to_ticks(&self, ns: u64) -> u64 {
        ns_to_ticks(ns, self.freq_hz)
    }

    /// The status a `clock status` reports at host time `host`.
    pub fn status(&self, host: u64, applied: bool) -> Status {
        Status {
            mode: self.mode(),
            guest_ns: self.ticks_to_ns(self.guest_at(host)),
            host_ns: self.ticks_to_ns(host.wrapping_sub(self.boot_offset)),
            lead_ns: self.lead_ns(host),
            applied,
        }
    }
}

pub fn ticks_to_ns(ticks: u64, freq_hz: u64) -> u64 {
    (u128::from(ticks) * 1_000_000_000 / u128::from(freq_hz.max(1))).min(u128::from(u64::MAX)) as u64
}

pub fn ns_to_ticks(ns: u64, freq_hz: u64) -> u64 {
    (u128::from(ns) * u128::from(freq_hz) / 1_000_000_000).min(u128::from(u64::MAX)) as u64
}

/// The armed deadline of an arm64 timer from its `CNTV_CTL_EL0` and `CNTV_CVAL_EL0`: enabled
/// (bit 0) and not masked (bit 1), else `None`.
pub fn vtimer_deadline(ctl: u64, cval: u64) -> Option<u64> {
    (ctl & 0b11 == 0b01).then_some(cval)
}

/// The deadlines in `deadlines` (one per vCPU) due in `(from, to]`, as `(vcpu, deadline)` in
/// the order they fire: by deadline, then vCPU.
pub fn due_in(deadlines: &[Option<u64>], from: u64, to: u64) -> Vec<(usize, u64)> {
    let mut due: Vec<(usize, u64)> =
        deadlines.iter().enumerate().filter_map(|(i, d)| d.filter(|&d| d > from && d <= to).map(|d| (i, d))).collect();
    due.sort_by_key(|&(i, d)| (d, i));
    due
}

/// A step forward of guest time, taken in sub-steps that stop at each timer deadline in the
/// window, so the timers fire in order and each sees its own time; deadlines closer than a
/// granule (`step / MAX_SUBSTEPS`) fire together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepPlan {
    target: u64,
    granule: u64,
}

impl StepPlan {
    /// A step of `by` ticks from guest time `from`.
    pub fn new(from: u64, by: u64) -> StepPlan {
        StepPlan { target: from.saturating_add(by), granule: (by / MAX_SUBSTEPS).max(1) }
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    /// The guest time to advance to next, from `now` with the vCPUs' armed `deadlines`; `None`
    /// once the step is done. Deadlines at or before `now` are the guest's to handle already.
    pub fn next(&self, now: u64, deadlines: &[Option<u64>]) -> Option<u64> {
        if now >= self.target {
            return None;
        }
        let earliest = deadlines.iter().flatten().copied().filter(|&d| d > now).min();
        let floor = now.saturating_add(self.granule);
        Some(earliest.map_or(self.target, |d| d.max(floor)).min(self.target))
    }
}

/// What `clock status` says: one `key=value` line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub mode: Mode,
    /// The guest's counter as nanoseconds since it booted (what `elapsedRealtime` follows).
    pub guest_ns: u64,
    /// Host time since the guest booted.
    pub host_ns: u64,
    /// `guest_ns - host_ns`: how far stepping, freezing and rates moved guest time.
    pub lead_ns: i64,
    /// Whether the VMM applies the model to the guest; `false` without a hypervisor clock.
    pub applied: bool,
}

impl Status {
    pub fn to_line(&self) -> String {
        let (state, rate) = match self.mode {
            Mode::Running(r) => ("running", r),
            Mode::Frozen(r) => ("frozen", r),
        };
        format!(
            "state={state} rate={rate} guest_ns={} host_ns={} lead_ns={} applied={}",
            self.guest_ns,
            self.host_ns,
            self.lead_ns,
            if self.applied { "yes" } else { "no" }
        )
    }

    /// A line [`Status::to_line`] wrote.
    pub fn parse(line: &str) -> Option<Status> {
        let field = |key: &str| line.split_whitespace().find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='));
        let rate = Rate::parse(field("rate")?).ok()?;
        let mode = match field("state")? {
            "running" => Mode::Running(rate),
            "frozen" => Mode::Frozen(rate),
            _ => return None,
        };
        Some(Status {
            mode,
            guest_ns: field("guest_ns")?.parse().ok()?,
            host_ns: field("host_ns")?.parse().ok()?,
            lead_ns: field("lead_ns")?.parse().ok()?,
            applied: match field("applied")? {
                "yes" => true,
                "no" => false,
                _ => return None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apple silicon's counter.
    const HZ: u64 = 24_000_000;
    const MS: u64 = HZ / 1000;
    const S: u64 = HZ;

    fn rate(text: &str) -> Rate {
        Rate::parse(text).expect("a rate")
    }

    #[test]
    fn rates_parse_and_print_as_typed() {
        assert_eq!(rate("10").ppm(), 10 * PPM);
        assert_eq!(rate("0.5").ppm(), PPM / 2);
        assert_eq!(rate("2x").ppm(), 2 * PPM);
        assert_eq!(rate(".25").ppm(), PPM / 4);
        assert_eq!(rate("1.000001").ppm(), PPM + 1);
        for (text, shown) in [("10", "10"), ("0.5", "0.5"), ("1.250", "1.25"), ("0.001", "0.001"), ("1000", "1000")] {
            assert_eq!(rate(text).to_string(), shown);
        }
        for bad in ["", "x", "0", "-1", "1e3", "abc", "0.0000001", "1001", "0.0009", "1.2.3", "."] {
            assert!(Rate::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn durations_parse_with_units_and_combinations() {
        const SEC: u64 = 1_000_000_000;
        assert_eq!(parse_duration("1h"), Ok(3600 * SEC));
        assert_eq!(parse_duration("90s"), Ok(90 * SEC));
        assert_eq!(parse_duration("90"), Ok(90 * SEC));
        assert_eq!(parse_duration("250ms"), Ok(SEC / 4));
        assert_eq!(parse_duration("1h30m"), Ok(5400 * SEC));
        assert_eq!(parse_duration("1.5s"), Ok(3 * SEC / 2));
        assert_eq!(parse_duration("2m500ms"), Ok(120 * SEC + SEC / 2));
        assert_eq!(parse_duration("10us"), Ok(10_000));
        assert_eq!(parse_duration("7ns"), Ok(7));
        for bad in ["", "h", "1x", "1h-1m", "1.5ns", "s1", "-5s", "1 h", "99999999999999999999h"] {
            assert!(parse_duration(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn real_time_is_host_time_less_the_offset() {
        let t = GuestTime::new(HZ, 1000 * S, 1000 * S - 5 * S);
        assert!(t.is_plain());
        assert_eq!(t.guest_at(1000 * S), 5 * S);
        assert_eq!(t.guest_at(1001 * S + 7), 6 * S + 7);
        assert_eq!(t.next_change(1001 * S), None);
        assert_eq!(t.release(1001 * S, 6 * S), Release::Now { offset: 1000 * S - 5 * S });
        assert_eq!(t.host_reaching(10 * S, 1001 * S), Some(1005 * S));
        assert_eq!(t.lead_ns(1234 * S), 0);
    }

    #[test]
    fn freeze_holds_time_and_resume_continues_from_where_it_stopped() {
        let mut t = GuestTime::new(HZ, 0, 0);
        t.freeze(10 * S, 10 * S);
        assert_eq!(t.mode(), Mode::Frozen(Rate::REAL));
        assert_eq!(t.guest_at(50 * S), 10 * S);
        assert_eq!(t.release(50 * S, 10 * S), Release::Frozen);
        assert_eq!(t.host_reaching(11 * S, 50 * S), None, "a frozen guest's timers wait");
        assert_eq!(t.host_reaching(10 * S, 50 * S), Some(50 * S), "one already due is due");
        t.resume(60 * S);
        assert_eq!(t.guest_at(60 * S), 10 * S);
        assert_eq!(t.guest_at(61 * S), 11 * S);
        assert_eq!(t.release(60 * S, 10 * S), Release::Now { offset: 50 * S });
        assert_eq!(t.lead_ns(61 * S), -50_000_000_000);
    }

    #[test]
    fn a_freeze_never_lands_behind_what_the_guest_already_read() {
        let mut t = GuestTime::new(HZ, 0, 0);
        // The vCPUs left the guest a little after the host time the freeze reads.
        t.freeze(10 * S, 10 * S + 3);
        assert_eq!(t.guest_at(10 * S), 10 * S + 3);
    }

    #[test]
    fn steps_move_time_forward_frozen_or_running() {
        let mut t = GuestTime::new(HZ, 0, 0);
        t.advance(3600 * S, 10 * S, 10 * S);
        assert_eq!(t.guest_at(10 * S), 3610 * S);
        assert_eq!(t.guest_at(11 * S), 3611 * S);
        assert_eq!(t.release(10 * S, 10 * S), Release::Now { offset: 0u64.wrapping_sub(3600 * S) });
        t.freeze(20 * S, 0);
        t.advance(5 * S, 30 * S, 0);
        assert_eq!(t.guest_at(40 * S), 3625 * S);
        assert_eq!(t.mode(), Mode::Frozen(Rate::REAL));
        assert_eq!(t.lead_ns(40 * S), 3_585_000_000_000);
    }

    #[test]
    fn a_fast_rate_jumps_forward_at_every_quantum() {
        let mut t = GuestTime::new(HZ, 0, 0);
        t.set_rate(rate("10"), 0, 0);
        let q = t.quantum;
        assert_eq!(q, 10 * MS);
        assert_eq!(t.guest_at(5 * MS), 5 * MS, "within a quantum the counter runs at the host's rate");
        assert_eq!(t.guest_at(10 * MS), 100 * MS);
        assert_eq!(t.guest_at(60 * S), 600 * S);
        assert!(!t.holds_at(5 * MS));
        assert_eq!(t.next_change(5 * MS), Some(10 * MS));
        assert_eq!(t.next_change(10 * MS), Some(20 * MS));
        // A guest timer 60 s out fires 6 s later.
        assert_eq!(t.host_reaching(60 * S, 0), Some(6 * S));
        // One that falls inside a jump fires at the jump.
        assert_eq!(t.host_reaching(50 * MS, 0), Some(10 * MS));
        assert_eq!(t.host_reaching(103 * MS, 0), Some(13 * MS));
    }

    #[test]
    fn a_slow_rate_runs_part_of_each_quantum_and_holds_the_rest() {
        let mut t = GuestTime::new(HZ, 0, 0);
        t.set_rate(rate("0.25"), 0, 0);
        assert_eq!(t.guest_at(2 * MS), 2 * MS);
        assert_eq!(t.guest_at(5 * MS), 5 * MS / 2, "held after 2.5 ms of each 10");
        assert!(!t.holds_at(2 * MS));
        assert!(t.holds_at(5 * MS));
        assert_eq!(t.next_change(MS), Some(5 * MS / 2));
        assert_eq!(t.next_change(5 * MS), Some(10 * MS));
        assert_eq!(t.release(5 * MS, 5 * MS / 2), Release::At(10 * MS));
        assert_eq!(t.release(10 * MS, 5 * MS / 2), Release::Now { offset: 10 * MS - 5 * MS / 2 });
        assert_eq!(t.guest_at(4 * S), S);
        assert_eq!(t.host_reaching(S + MS, 0), Some(4 * S + MS));
        // A value the guest reaches at the end of a quantum's run is reached then, not 7.5 ms
        // later at the next quantum's start.
        assert_eq!(t.host_reaching(5 * MS / 2, 0), Some(5 * MS / 2));
        assert_eq!(t.host_reaching(5 * MS, 0), Some(12 * MS + MS / 2));
        assert_eq!(t.guest_at(12 * MS + MS / 2), 5 * MS);
    }

    #[test]
    fn guest_time_never_goes_backwards_across_any_transition() {
        let mut t = GuestTime::new(HZ, 0, 0);
        let mut last = 0;
        let mut host = 0;
        type Op = dyn Fn(&mut GuestTime, u64, u64);
        let ops: [&Op; 8] = [
            &|t, h, f| t.set_rate(rate("10"), h, f),
            &|t, h, f| t.freeze(h, f),
            &|t, h, f| t.advance(7 * MS, h, f),
            &|t, h, _| t.resume(h),
            &|t, h, f| t.set_rate(rate("0.3"), h, f),
            &|t, h, f| t.set_rate(rate("1"), h, f),
            &|t, h, f| t.set_rate(rate("0.001"), h, f),
            &|t, h, f| t.set_rate(rate("1000"), h, f),
        ];
        for i in 0..4000u64 {
            host += (i * 7919) % (13 * MS) + 1;
            let now = t.guest_at(host);
            assert!(now >= last, "step {i}: {now} < {last}");
            last = now;
            if i % 37 == 0 {
                ops[(i / 37) as usize % ops.len()](&mut t, host, now);
                assert!(t.guest_at(host) >= last, "op at step {i}");
            }
            if let Release::Now { offset } = t.release(host, now) {
                assert_eq!(host.wrapping_sub(offset), t.guest_at(host));
            }
        }
    }

    #[test]
    fn a_release_behind_the_counter_waits_for_the_model() {
        let mut t = GuestTime::new(HZ, 0, 0);
        t.set_rate(rate("0.5"), 0, 0);
        // The hold came late: the guest read 6 ms when the model says 5.
        assert_eq!(t.guest_at(10 * MS), 5 * MS);
        assert_eq!(t.release(10 * MS, 6 * MS), Release::At(11 * MS));
    }

    #[test]
    fn steps_stop_at_each_deadline_in_order_and_end_at_the_target() {
        let plan = StepPlan::new(100, 3600 * S);
        let target = 100 + 3600 * S;
        assert_eq!(plan.target(), target);
        let deadlines = [Some(100 + 1200 * S), None, Some(100 + 30 * S), Some(50)];
        assert_eq!(plan.next(100, &deadlines), Some(100 + 30 * S));
        assert_eq!(plan.next(100 + 30 * S, &deadlines), Some(100 + 1200 * S));
        assert_eq!(plan.next(100 + 1200 * S, &deadlines), Some(target));
        // Within a granule (3600 s / MAX_SUBSTEPS) of now: the stop is a granule out.
        assert_eq!(plan.next(100, &[Some(100 + 5 * S)]), Some(100 + 3600 * S / MAX_SUBSTEPS));
        assert_eq!(plan.next(target, &deadlines), None);
        assert_eq!(plan.next(target, &[Some(target + 1)]), None);
        // Past the window: straight to the target.
        assert_eq!(plan.next(100, &[Some(target + S)]), Some(target));
        assert_eq!(
            due_in(&deadlines, 100, target),
            vec![(2, 100 + 30 * S), (0, 100 + 1200 * S)],
            "in the order they fire; due already and disarmed timers left out"
        );
        assert_eq!(due_in(&[Some(9), Some(9), Some(3)], 0, 9), vec![(2, 3), (0, 9), (1, 9)]);
    }

    #[test]
    fn close_deadlines_coalesce_so_a_step_takes_bounded_sub_steps() {
        let plan = StepPlan::new(0, 3600 * S);
        // A 4 ms tick re-armed after every sub-step.
        let (mut now, mut stops) = (0, 0);
        while let Some(next) = plan.next(now, &[Some(now + 4 * MS)]) {
            assert!(next > now);
            now = next;
            stops += 1;
        }
        assert_eq!(now, 3600 * S);
        assert!(stops <= MAX_SUBSTEPS, "{stops} sub-steps");
    }

    #[test]
    fn the_vtimer_is_armed_only_when_enabled_and_unmasked() {
        assert_eq!(vtimer_deadline(0b001, 7), Some(7));
        assert_eq!(vtimer_deadline(0b101, 7), Some(7), "ISTATUS doesn't matter");
        assert_eq!(vtimer_deadline(0b011, 7), None);
        assert_eq!(vtimer_deadline(0b000, 7), None);
    }

    #[test]
    fn status_round_trips_through_its_line() {
        let s = Status { mode: Mode::Frozen(rate("2.5")), guest_ns: 9, host_ns: 12, lead_ns: -3, applied: false };
        assert_eq!(s.to_line(), "state=frozen rate=2.5 guest_ns=9 host_ns=12 lead_ns=-3 applied=no");
        assert_eq!(Status::parse(&s.to_line()), Some(s));
        let t = GuestTime::new(HZ, 10 * S, 0);
        let line = t.status(10 * S, true).to_line();
        assert_eq!(line, "state=running rate=1 guest_ns=10000000000 host_ns=10000000000 lead_ns=0 applied=yes");
        assert_eq!(Status::parse("state=paused rate=1 guest_ns=0 host_ns=0 lead_ns=0 applied=yes"), None);
    }
}
