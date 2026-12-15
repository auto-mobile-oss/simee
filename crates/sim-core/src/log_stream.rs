//! An iOS device's kept `log stream --style compact` (`logs {stream: true}`, #117, #139): the
//! `last` windows it answers, the compact lines' own timestamps, the ring of lines it keeps under
//! a byte budget, and which `--predicate` the in-device stream carries. Pure: the caller spawns
//! the stream, reads its lines and the host's clock, and passes times in as Unix milliseconds.

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The `last` windows a stream can answer: `<n>s`, `<n>m`, `<n>h` or `<n>d`.
pub fn window(last: &str) -> Option<Duration> {
    let unit = match last.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        _ => return None,
    };
    // `log show --last 0s` prints the whole store, not an empty window.
    let n: u64 = last[..last.len() - 1].parse().ok().filter(|&n| n > 0)?;
    Some(Duration::from_secs(n.checked_mul(unit)?))
}

/// A compact line's own timestamp (`2026-11-26 21:35:04.478 Df ...`): the device's local time,
/// in milliseconds as if it were UTC. `None` for a line that doesn't start with one (the header, a
/// continuation line of a multi-line message).
pub fn stamp(line: &str) -> Option<i64> {
    let b = line.as_bytes();
    if b.len() < 23 || b.get(23).is_some_and(|&c| c != b' ') {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        b[from..to].iter().try_fold(0i64, |n, &c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')))
    };
    let seps = [(4, b'-'), (7, b'-'), (10, b' '), (13, b':'), (16, b':'), (19, b'.')];
    if seps.iter().any(|&(at, c)| b[at] != c) {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, s, ms) = (num(11, 13)?, num(14, 16)?, num(17, 19)?, num(20, 23)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86_400 + h * 3_600 + mi * 60 + s) * 1_000 + ms)
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// One kept line: its text, exactly allocated, and the time it is windowed by (its own, or its
/// message's first line's for a continuation line; [`NO_STAMP`] before any line had one).
#[derive(Debug)]
struct Entry {
    stamp: i64,
    text: Box<str>,
}

const NO_STAMP: i64 = i64::MIN;

/// How far a line's `arrival - stamp` may be from the least seen before it is taken for a step
/// of the device's local clock rather than a slow delivery. Every UTC offset change is at least
/// 30 minutes; a line is never that late.
///
/// A line delivered exactly this late is still windowed at its logged time. One later than that
/// is taken for a step: it is windowed at its arrival, and the lines before it move back with the
/// old skew, out of the short windows. That can't empty a window, since the late line itself is
/// in every window that reaches its arrival (#1750).
pub const CLOCK_STEP: Duration = Duration::from_secs(25 * 60);
const CLOCK_STEP_MS: u64 = CLOCK_STEP.as_secs() * 1_000;

/// The most lines kept from before the column header: a stream that prints something else (an
/// error) and no header never answers, and doesn't grow.
const PREAMBLE: usize = 8;

/// What a kept line costs the budget: its entry in the ring and its text as the allocator hands
/// it out (macOS's and glibc's small allocations come in 16-byte steps). At ~120-byte lines this is
/// ~1.3x the text alone, which is what the budget used to count (#139).
pub fn entry_cost(text: &str) -> usize {
    std::mem::size_of::<Entry>() + text.len().next_multiple_of(16)
}

/// The lines a stream has read, up to a byte budget ([`entry_cost`] each), in the order they
/// arrived. A window is cut at each line's own timestamp, as `log show --last` cuts it, so a line
/// delivered late lands in the window of when it was logged, and a continuation line goes with
/// its first line, into a window and out of the ring. The device's clock is read off the lines:
/// the host's time minus the least `arrival - stamp` seen (the device's UTC offset plus the
/// quickest delivery, a millisecond or so). The stamps carry no offset, so a line whose skew is
/// more than [`CLOCK_STEP`] away from it means the device's local clock stepped (a DST change, a
/// new time zone): the skew is learned again from that line, and the kept lines' times move by
/// the step, so they stay in the windows of when they were logged (#1720).
#[derive(Debug)]
pub struct Ring {
    lines: VecDeque<Entry>,
    bytes: usize,
    capacity: usize,
    /// The host time the stream started: no window reaches back before it.
    started: i64,
    /// What the stream printed before its column header (`Filtering the log data using ...` for
    /// a predicate) and the header itself, which every answer starts with, as `log show`'s does.
    preamble: Vec<String>,
    header: bool,
    /// The latest timestamp of a dropped line: a window must start after it.
    dropped: Option<i64>,
    /// The least `arrival - stamp` of any line.
    skew: Option<i64>,
    /// How many lines after the header have arrived: the next line's number. The kept lines are
    /// the newest `lines.len()` of them, in arrival order.
    arrived: u64,
}

impl Ring {
    pub fn new(capacity: usize, started_ms: i64) -> Self {
        Self {
            lines: VecDeque::new(),
            bytes: 0,
            capacity,
            started: started_ms,
            preamble: Vec::new(),
            header: false,
            dropped: None,
            skew: None,
            arrived: 0,
        }
    }

    /// Keeps a line the stream printed (without its newline), dropping the oldest messages past
    /// the budget.
    pub fn push(&mut self, arrived_ms: i64, line: &str) {
        if !self.header {
            self.header = line.starts_with("Timestamp ");
            if self.header || self.preamble.len() < PREAMBLE - 1 {
                self.preamble.push(line.to_owned());
            }
            return;
        }
        let at = match stamp(line) {
            Some(at) => {
                let skew = arrived_ms.saturating_sub(at);
                self.skew = Some(match self.skew {
                    Some(s) if skew.abs_diff(s) > CLOCK_STEP_MS => {
                        self.rebase(s.saturating_sub(skew));
                        skew
                    }
                    Some(s) => s.min(skew),
                    None => skew,
                });
                at
            }
            None => self.lines.back().map_or(NO_STAMP, |e| e.stamp),
        };
        self.bytes += entry_cost(line);
        self.lines.push_back(Entry { stamp: at, text: line.into() });
        self.arrived += 1;
        while self.bytes > self.capacity {
            let Some(first) = self.lines.pop_front() else { break };
            self.forget(&first);
            // Its continuation lines go with it.
            while self.lines.front().is_some_and(|e| stamp(&e.text).is_none()) {
                let more = self.lines.pop_front().expect("a front line");
                self.forget(&more);
            }
        }
    }

    /// The device's local clock stepped, and the skew with it: `by` is the old skew less the new
    /// one. Moves every kept time by it, so the lines read before the step keep, under the new
    /// skew, the host times they were logged at.
    fn rebase(&mut self, by: i64) {
        for e in self.lines.iter_mut().filter(|e| e.stamp != NO_STAMP) {
            e.stamp = e.stamp.saturating_add(by);
        }
        self.dropped = self.dropped.map(|d| d.saturating_add(by));
    }

    /// The stream printed its column header.
    pub fn header(&self) -> bool {
        self.header
    }

    fn forget(&mut self, entry: &Entry) {
        self.bytes -= entry_cost(&entry.text);
        if entry.stamp != NO_STAMP {
            self.dropped = Some(self.dropped.map_or(entry.stamp, |d| d.max(entry.stamp)));
        }
    }

    /// The lines of the `last` before `now_ms` (host time) by their own timestamps, after the
    /// preamble, in time order (lines of the same millisecond as they arrived); `None` before the
    /// stream printed its header or when the window reaches back before it started or past a
    /// line the ring dropped.
    pub fn window(&self, now_ms: i64, last: Duration) -> Option<Vec<String>> {
        if !self.header {
            return None;
        }
        let last = i64::try_from(last.as_millis()).ok()?;
        if now_ms.checked_sub(last)? < self.started {
            return None;
        }
        let mut lines: Vec<&Entry> = match self.skew {
            Some(skew) => {
                let since = now_ms.saturating_sub(skew).saturating_sub(last);
                if self.dropped.is_some_and(|d| d >= since) {
                    return None;
                }
                self.lines.iter().filter(|e| e.stamp >= since).collect()
            }
            // No line has a time yet: whatever arrived came after the start.
            None => self.lines.iter().collect(),
        };
        lines.sort_by_key(|e| e.stamp);
        Some(self.preamble.iter().cloned().chain(lines.into_iter().map(|e| e.text.to_string())).collect())
    }

    /// The number the next line to arrive gets: where a follower that has read everything stands.
    pub fn arrived(&self) -> u64 {
        self.arrived
    }

    /// The kept lines from number `from` on, in the order they arrived, at most `max` (#4020).
    /// Unlike a window, this is by arrival, so a line delivered late is never skipped. `None` for a
    /// number the stream hasn't reached. `missed` says lines from `from` were dropped before they
    /// were read (the budget, or the stream ended).
    pub fn read(&self, from: u64, max: usize) -> Option<Read> {
        if from > self.arrived {
            return None;
        }
        let first = self.arrived - self.lines.len() as u64;
        let start = from.max(first);
        let skip = usize::try_from(start - first).ok()?;
        let lines: Vec<String> = self.lines.iter().skip(skip).take(max).map(|e| e.text.to_string()).collect();
        let next = start + lines.len() as u64;
        Some(Read { lines, next, missed: from < first, more: next < self.arrived })
    }

    /// The budget used.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The line that arrived last.
    pub fn last(&self) -> Option<&str> {
        self.lines.back().map(|e| &*e.text)
    }

    /// Lets go of every line (the stream ended).
    pub fn clear(&mut self) {
        self.lines = VecDeque::new();
        self.bytes = 0;
    }
}

/// What [`Ring::read`] answers: lines after a number, and the number to read from next.
#[derive(Debug, PartialEq, Eq)]
pub struct Read {
    pub lines: Vec<String>,
    pub next: u64,
    pub missed: bool,
    pub more: bool,
}

const CURSOR_PREFIX: &str = "i1|";

/// Where a follower of a kept stream stands (`logs_watch`, #4020): which stream, and the number
/// of the next line to read. A stream's lines are numbered as they arrive, not by time, since
/// the ring sorts windows by time and a late line would land behind a time cursor. The stream id
/// tells a cursor from an earlier stream (or boot, or process) apart from one of this stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub stream: u64,
    pub next: u64,
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one an iOS `logs_watch` answered; call without a cursor to start");
        let raw = String::from_utf8(URL_SAFE_NO_PAD.decode(text).map_err(|_| bad())?).map_err(|_| bad())?;
        let (stream, next) = raw.strip_prefix(CURSOR_PREFIX).and_then(|r| r.split_once('|')).ok_or_else(bad)?;
        Ok(Cursor { stream: stream.parse().map_err(|_| bad())?, next: next.parse().map_err(|_| bad())? })
    }

    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{CURSOR_PREFIX}{}|{}", self.stream, self.next))
    }
}

/// How many readers' predicates a device remembers.
pub const READERS: usize = 16;

/// Which predicates a device's readers asked for lately, to pass one to the in-device
/// `log stream --predicate` when every reader asks for the same one: the device filters before
/// the pipe, rather than the host reading every line (about 0.8% of a core per stream on an idle
/// device, far more on one that has just booted; #139).
#[derive(Debug, Default)]
pub struct Readers {
    /// Each predicate (or none) asked for, with when it was last.
    asks: VecDeque<(Option<String>, i64)>,
}

impl Readers {
    /// A read asking for `predicate` at `now_ms`; asks older than `idle` are forgotten (the
    /// stream itself stops after `idle` unread).
    pub fn ask(&mut self, predicate: Option<&str>, now_ms: i64, idle: Duration) {
        let idle = i64::try_from(idle.as_millis()).unwrap_or(i64::MAX);
        self.asks.retain(|(p, at)| p.as_deref() != predicate && now_ms.saturating_sub(*at) < idle);
        if self.asks.len() == READERS {
            self.asks.pop_front();
        }
        self.asks.push_back((predicate.map(str::to_owned), now_ms));
    }

    /// The predicate the stream should carry: the one every recent read asked for, else none
    /// (the stream reads everything, and a read with a predicate goes to `log show`).
    pub fn filter(&self) -> Option<&str> {
        match self.asks.as_slices() {
            ([(Some(p), _)], []) | ([], [(Some(p), _)]) => Some(p),
            _ => None,
        }
    }

    /// How many distinct predicates (or none) are remembered.
    pub fn asks(&self) -> usize {
        self.asks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Timestamp               Ty Process[PID:TID]";
    /// 2026-11-26 21:35:04.000 as milliseconds.
    const T: i64 = 1_795_728_904_000;

    /// A compact line logged at `ms` (on 2026-11-26).
    fn line(ms: i64, text: &str) -> String {
        let of_day = (ms - (T - 77_704_000)).rem_euclid(86_400_000);
        let (h, m, s, milli) = (of_day / 3_600_000, of_day / 60_000 % 60, of_day / 1_000 % 60, of_day % 1_000);
        format!("2026-11-26 {h:02}:{m:02}:{s:02}.{milli:03} Df a[1:2] {text}")
    }

    /// A ring started at `T` (host and device clocks agree) that has read the header.
    fn started(capacity: usize) -> Ring {
        let mut ring = Ring::new(capacity, T);
        ring.push(T, HEADER);
        ring
    }

    #[test]
    fn a_window_is_a_count_and_a_unit() {
        assert_eq!(window("10s"), Some(Duration::from_secs(10)));
        assert_eq!(window("1m"), Some(Duration::from_secs(60)));
        assert_eq!(window("2h"), Some(Duration::from_secs(7_200)));
        assert_eq!(window("1d"), Some(Duration::from_secs(86_400)));
        for other in ["boot", "10", "", "m", "0s", "1.5m", "-1s", "99999999999999999999d", "1é"] {
            assert_eq!(window(other), None, "{other}: log show answers");
        }
    }

    #[test]
    fn a_compact_line_carries_its_own_time() {
        assert_eq!(stamp("2026-11-26 21:35:04.478 Df a[1:2] one"), Some(T + 478));
        assert_eq!(stamp("1970-01-01 00:00:00.000 E  kernel[0:1] x"), Some(0));
        assert_eq!(stamp("2024-02-29 00:00:00.001"), Some(1_709_164_800_001), "a leap day, and nothing after it");
        assert_eq!(stamp("2026-12-31 23:59:59.999 Df"), Some(1_798_761_599_999));
        for other in [
            HEADER,
            "  continued",
            "",
            "Filtering the log data using \"process == \\\"a\\\"\"",
            "2026-11-26 21:35:04 Df no millis",
            "2026-11-26 21:35:04.47 Df",
            "2026-13-26 21:35:04.478 Df",
            "2026-11-26 24:35:04.478 Df",
            "2026-11-26T21:35:04.478 Df",
            "2026-11-26 21:35:04.478Df",
            "２０２６-11-26 21:35:04.478",
        ] {
            assert_eq!(stamp(other), None, "{other:?}");
        }
    }

    #[test]
    fn windows_are_cut_at_each_lines_own_time_not_when_it_arrived() {
        let mut ring = started(1 << 20);
        // `b` was written at 2 s but delivered at 3.5 s, after `c`: `log show --last` puts it by
        // its own time.
        ring.push(T + 1_000, &line(T + 1_000, "a"));
        ring.push(T + 3_000, &line(T + 3_000, "c"));
        ring.push(T + 3_500, &line(T + 2_000, "b"));
        let now = T + 3_500;
        assert_eq!(
            ring.window(now, Duration::from_millis(1_600)),
            Some(vec![HEADER.into(), line(T + 2_000, "b"), line(T + 3_000, "c")]),
            "b is in the window by its own time, and in time order"
        );
        assert_eq!(ring.window(now, Duration::from_millis(1_400)), Some(vec![HEADER.into(), line(T + 3_000, "c")]));
        assert_eq!(ring.window(now, Duration::from_secs(4)), None, "reaches back before the stream started");
        assert_eq!(ring.window(now, Duration::from_millis(3_500)).map(|l| l.len()), Some(4));
    }

    #[test]
    fn the_device_clock_is_learned_from_the_lines_that_arrive_soonest() {
        // The device's local time is the host's UTC + 1 h; lines take 0-2 ms to arrive.
        let hour = 3_600_000;
        let mut ring = Ring::new(1 << 20, T);
        ring.push(T, HEADER);
        ring.push(T + 1_002, &line(T + hour + 1_000, "a"));
        ring.push(T + 2_000, &line(T + hour + 2_000, "b"));
        ring.push(T + 3_001, &line(T + hour + 3_000, "c"));
        let lines = ring.window(T + 3_100, Duration::from_millis(1_500)).expect("answered");
        assert_eq!(lines, [HEADER.to_owned(), line(T + hour + 2_000, "b"), line(T + hour + 3_000, "c")]);
    }

    #[test]
    fn a_step_of_the_devices_clock_keeps_short_windows_filled() {
        // The device's local time is the host's UTC until a DST fall-back at 3 s sets it back an
        // hour (#1720).
        let hour = 3_600_000;
        let mut ring = started(1 << 20);
        let (a, b) = (line(T + 1_000, "a"), line(T + 2_000, "b"));
        let (c, more, d) = (line(T + 3_000 - hour, "c"), "  more", line(T + 4_000 - hour, "d"));
        ring.push(T + 1_000, &a);
        ring.push(T + 2_000, &b);
        ring.push(T + 3_000, &c);
        ring.push(T + 3_000, more);
        ring.push(T + 4_001, &d);
        let now = T + 4_100;
        assert_eq!(
            ring.window(now, Duration::from_millis(1_500)),
            Some(vec![HEADER.into(), c.clone(), more.into(), d.clone()]),
            "the lines after the step are in the window of when they were logged"
        );
        assert_eq!(
            ring.window(now, Duration::from_millis(2_500)),
            Some(vec![HEADER.into(), b.clone(), c.clone(), more.into(), d.clone()]),
            "and so are the ones before it, in the order they were logged"
        );
        assert_eq!(ring.window(now, Duration::from_millis(4_100)).map(|l| l.len()), Some(6));

        // A spring-forward or an eastward time zone sets it ahead again: the lines from before
        // stay in the windows of when they were logged too.
        let e = line(T + 5_000, "e");
        ring.push(T + 5_000, &e);
        assert_eq!(ring.window(T + 5_100, Duration::from_millis(1_500)), Some(vec![HEADER.into(), d.clone(), e.clone()]));
        assert_eq!(ring.window(T + 5_100, Duration::from_millis(500)), Some(vec![HEADER.into(), e]));
    }

    #[test]
    fn a_line_later_than_the_clock_step_is_windowed_at_its_arrival() {
        let step = i64::try_from(CLOCK_STEP.as_millis()).expect("ms");
        // Delivered exactly CLOCK_STEP late: a slow delivery, windowed at its logged time.
        let mut ring = started(1 << 20);
        let a = line(T + 1_000, "a");
        ring.push(T + 1_000, &a);
        let late = line(T + 2_000, "late");
        let now = T + 2_000 + step;
        ring.push(now, &late);
        assert_eq!(ring.window(now, CLOCK_STEP), Some(vec![HEADER.into(), late.clone()]), "by its logged time");
        assert_eq!(ring.window(now, Duration::from_secs(60)), Some(vec![HEADER.into()]));
        // A millisecond later: taken for a step, windowed at its arrival.
        let mut ring = started(1 << 20);
        ring.push(T + 1_000, &a);
        let now = now + 1;
        ring.push(now, &late);
        assert_eq!(ring.window(now, Duration::from_millis(1)), Some(vec![HEADER.into(), late.clone()]), "at its arrival");
        assert_eq!(
            ring.window(now, Duration::from_secs(60)),
            Some(vec![HEADER.into(), late.clone()]),
            "and the line before it moved back with the old skew"
        );
        assert_eq!(ring.window(now, CLOCK_STEP).map(|l| l.len()), Some(2), "the window still holds the late line");
    }

    #[test]
    fn a_slow_delivery_is_not_a_clock_step() {
        let mut ring = started(1 << 20);
        ring.push(T + 1_000, &line(T + 1_000, "a"));
        // Delivered 20 minutes late: still logged at 2 s.
        let late = line(T + 2_000, "late");
        ring.push(T + 2_000 + 1_200_000, &late);
        let now = T + 2_000 + 1_200_000;
        assert_eq!(ring.window(now, Duration::from_millis(1_200_001)), Some(vec![HEADER.into(), late]));
        assert_eq!(ring.window(now, Duration::from_secs(60)), Some(vec![HEADER.into()]));
    }

    #[test]
    fn a_continuation_line_stays_with_its_first_line() {
        let mut ring = started(1 << 20);
        ring.push(T + 1_000, &line(T + 1_000, "one"));
        ring.push(T + 1_000, "  continued");
        ring.push(T + 3_000, &line(T + 3_000, "two"));
        // A late line with the time of `one` arrives after the whole message.
        ring.push(T + 3_100, &line(T + 1_000, "late"));
        assert_eq!(
            ring.window(T + 3_100, Duration::from_millis(2_100)),
            Some(vec![HEADER.into(), line(T + 1_000, "one"), "  continued".into(), line(T + 1_000, "late"), line(T + 3_000, "two")])
        );
        assert_eq!(ring.window(T + 3_100, Duration::from_millis(1_000)), Some(vec![HEADER.into(), line(T + 3_000, "two")]));
    }

    #[test]
    fn nothing_is_answered_before_the_header_and_the_preamble_comes_first() {
        let mut ring = Ring::new(1 << 20, T);
        assert_eq!(ring.window(T, Duration::ZERO), None, "the stream hasn't printed its header");
        let filtering = "Filtering the log data using \"process == \\\"a\\\"\"";
        ring.push(T, filtering);
        assert_eq!(ring.window(T, Duration::ZERO), None);
        ring.push(T, HEADER);
        assert_eq!(ring.window(T + 10, Duration::from_millis(10)), Some(vec![filtering.into(), HEADER.into()]));
        ring.push(T + 20, &line(T + 20, "a"));
        assert_eq!(ring.window(T + 30, Duration::from_millis(30)), Some(vec![filtering.into(), HEADER.into(), line(T + 20, "a")]));
        assert_eq!(ring.len(), 1, "the preamble isn't a kept line");
    }

    #[test]
    fn a_stream_that_never_prints_its_header_keeps_a_bounded_preamble_and_never_answers() {
        let mut ring = Ring::new(1 << 20, T);
        for i in 0..10_000 {
            ring.push(T + i, &format!("log: something went wrong {i}"));
        }
        assert!(ring.preamble.len() <= PREAMBLE, "{}", ring.preamble.len());
        assert_eq!(ring.window(T + 10_000, Duration::from_secs(1)), None, "log show answers");
    }

    #[test]
    fn the_budget_counts_each_lines_overhead_and_drops_the_oldest_message_whole() {
        let (a, more, b, c) = (line(T + 1_000, "a"), "  more", line(T + 2_000, "b"), line(T + 3_000, "c"));
        let cost = |l: &str| entry_cost(l);
        assert!(cost(&a) > a.len(), "a line costs more than its text");
        let mut ring = started(cost(&a) + cost(more) + cost(&b) + cost(&c) - 1);
        ring.push(T + 1_000, &a);
        ring.push(T + 1_000, more);
        ring.push(T + 2_000, &b);
        assert_eq!(ring.bytes(), cost(&a) + cost(more) + cost(&b));
        ring.push(T + 3_000, &c);
        assert_eq!(ring.len(), 2, "a went, and its continuation with it");
        assert_eq!(ring.bytes(), cost(&b) + cost(&c));
        let now = T + 3_000;
        assert_eq!(ring.window(now, Duration::from_millis(2_000)), None, "would include the dropped line's time");
        assert_eq!(ring.window(now, Duration::from_millis(1_999)), Some(vec![HEADER.into(), b, c.clone()]));
        assert_eq!(ring.last(), Some(c.as_str()));
        ring.clear();
        assert_eq!((ring.len(), ring.bytes(), ring.is_empty()), (0, 0, true));
    }

    /// The heap a full ring of ~120-byte lines really holds, against its 16 MiB budget: counted
    /// on this thread by the test binaries' allocator (`allocation-counter`), which sees what is
    /// asked of the allocator (not its own rounding or headers).
    #[test]
    fn a_full_ring_holds_about_its_budget() {
        const BUDGET: usize = 16 << 20;
        let text = format!("{} {}", line(T, "com.apple.example"), "x".repeat(68));
        assert_eq!(text.len(), 120);
        let mut held = 0;
        let counted = allocation_counter::measure(|| {
            let mut ring = started(BUDGET);
            for i in 0..400_000 {
                ring.push(T + i / 100, &text);
            }
            held = ring.len();
            std::hint::black_box(&ring);
        });
        let real = usize::try_from(counted.bytes_max).expect("fits");
        eprintln!(
            "a full 16 MiB ring of 120-byte lines: {held} lines, {real} bytes at most ({:.3} of the budget)",
            real as f64 / BUDGET as f64
        );
        assert!(held > 100_000, "{held}");
        assert!(real <= BUDGET * 115 / 100, "{real} bytes for a {BUDGET}-byte budget");
    }

    #[test]
    fn a_cursor_round_trips_and_refuses_what_isnt_one() {
        let c = Cursor { stream: 1_795_728_904_001, next: 42 };
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        for other in
            ["", "x", "bDF8MTIzfDQ", &URL_SAFE_NO_PAD.encode("i1|7"), &URL_SAFE_NO_PAD.encode("i1|a|1"), &URL_SAFE_NO_PAD.encode("i1|1|-1")]
        {
            assert!(Cursor::parse(other).is_err(), "{other:?}");
        }
    }

    #[test]
    fn lines_are_followed_by_arrival_not_by_time() {
        let mut ring = started(1 << 20);
        assert_eq!(ring.read(0, 10), Some(Read { lines: vec![], next: 0, missed: false, more: false }), "the header isn't a line");
        ring.push(T + 1_000, &line(T + 1_000, "a"));
        ring.push(T + 3_000, &line(T + 3_000, "c"));
        let first = ring.read(0, 10).expect("read");
        assert_eq!(first.lines, [line(T + 1_000, "a"), line(T + 3_000, "c")]);
        assert_eq!(first.next, 2);
        // `b` was logged before `c` but arrives after it: a time cursor at `c` would skip it.
        ring.push(T + 3_500, &line(T + 2_000, "b"));
        let more = ring.read(first.next, 10).expect("read");
        assert_eq!(more, Read { lines: vec![line(T + 2_000, "b")], next: 3, missed: false, more: false });
        assert_eq!(ring.read(3, 10), Some(Read { lines: vec![], next: 3, missed: false, more: false }));
        assert_eq!(ring.read(4, 10), None, "ahead of the stream");
        assert_eq!(ring.arrived(), 3);
    }

    #[test]
    fn a_read_stops_at_max_and_says_more() {
        let mut ring = started(1 << 20);
        for i in 0..5 {
            ring.push(T + i, &line(T + i, &i.to_string()));
        }
        let page = ring.read(1, 2).expect("read");
        assert_eq!((page.lines.len(), page.next, page.more, page.missed), (2, 3, true, false));
        let rest = ring.read(page.next, 2).expect("read");
        assert_eq!((rest.lines.len(), rest.next, rest.more), (2, 5, false));
    }

    #[test]
    fn lines_dropped_before_they_were_read_are_said() {
        let cost = entry_cost(&line(T, "0"));
        let mut ring = started(cost * 2);
        for i in 0..5 {
            ring.push(T + i, &line(T + i, &i.to_string()));
        }
        assert_eq!(ring.len(), 2);
        let got = ring.read(1, 10).expect("read");
        assert!(got.missed, "lines 1 and 2 are gone");
        assert_eq!((got.lines.len(), got.next), (2, 5));
        assert!(!ring.read(3, 10).expect("read").missed, "line 3 is still kept");
        ring.clear();
        assert_eq!(ring.read(5, 10), Some(Read { lines: vec![], next: 5, missed: false, more: false }));
        assert!(ring.read(2, 10).expect("read").missed, "an ended stream keeps nothing");
    }

    #[test]
    fn one_predicate_every_reader_asks_for_is_the_streams_filter() {
        let idle = Duration::from_secs(300);
        let mut readers = Readers::default();
        readers.ask(Some("process == \"a\""), T, idle);
        assert_eq!(readers.filter(), Some("process == \"a\""), "the stream starts for the first reader's predicate");
        readers.ask(Some("process == \"a\""), T + 1_000, idle);
        assert_eq!(readers.filter(), Some("process == \"a\""));
        readers.ask(None, T + 2_000, idle);
        assert_eq!(readers.filter(), None, "another reader wants everything: the stream is unfiltered");
        readers.ask(Some("process == \"a\""), T + 3_000, idle);
        assert_eq!(readers.filter(), None, "while the unfiltered reader is recent");
        readers.ask(Some("process == \"a\""), T + 2_000 + 300_000, idle);
        assert_eq!(readers.filter(), Some("process == \"a\""), "it hasn't asked for the idle time");
        readers.ask(Some("process == \"b\""), T + 302_001, idle);
        assert_eq!(readers.filter(), None, "two predicates: unfiltered");
    }

    #[test]
    fn readers_without_a_predicate_keep_the_stream_unfiltered() {
        let idle = Duration::from_secs(300);
        let mut readers = Readers::default();
        readers.ask(None, T, idle);
        readers.ask(None, T + 1, idle);
        assert_eq!(readers.filter(), None);
    }

    #[test]
    fn readers_remember_a_bounded_number_of_predicates() {
        let idle = Duration::from_secs(300);
        let mut readers = Readers::default();
        readers.ask(None, T, idle);
        for i in 0..10_000 {
            readers.ask(Some(&format!("process == \"{i}\"")), T + i, idle);
        }
        assert!(readers.asks() <= READERS, "{}", readers.asks());
        assert_eq!(readers.filter(), None);
    }
}
