//! The cursor of `logs_watch` (#3574): logcat as a long poll that holds no state on the host. The
//! cursor is the newest `threadtime` timestamp a caller has seen and how many lines carried it.
//! logcat's `-T <time>` starts at the first line at or after the time, so those lines come again
//! and are skipped by count. `threadtime` has no year (`MM-DD HH:MM:SS.mmm`): the order of two
//! stamps is the shorter way round the year, so a feed read across New Year's Eve goes on, and
//! [`Cursor::since_arg`] names the year `-T` needs for a cursor from December read in January.
//!
//! The cursor also holds the boot it was read under (#2469). The log is in memory, so after a
//! reboot everything in it is new, whatever its stamps ([`Cursor::start`]).

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A cursor with a boot id, `l2|<boot>|<time>|<seen>`.
const PREFIX: &str = "l2|";

/// A cursor without one, `l1|<time>|<seen>`: from before boot ids, or of a guest whose id can't be read.
const NO_BOOT: &str = "l1|";

/// The length of a stamp, `MM-DD HH:MM:SS.mmm`.
const STAMP_LEN: usize = 18;

/// Where a caller's reading of the log stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The newest stamp seen (`MM-DD HH:MM:SS.mmm`).
    pub time: String,
    /// How many lines with that stamp were seen.
    pub seen: usize,
    /// The guest's boot id when it was read; empty when unknown.
    pub boot: String,
}

/// Where one read of the log starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Where the log stands: no line is answered.
    Now,
    /// The oldest line held.
    Oldest,
    After(Cursor),
}

/// A boot id as a guest prints it, or empty when `text` isn't one.
pub fn boot_id(text: &str) -> &str {
    let id = text.trim();
    if id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') { id } else { "" }
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one `logs_watch` answered; call without a cursor to start");
        let raw = URL_SAFE_NO_PAD.decode(text).map_err(|_| bad())?;
        let raw = String::from_utf8(raw).map_err(|_| bad())?;
        let (boot, rest) = match raw.strip_prefix(PREFIX) {
            Some(rest) => rest.split_once('|').filter(|(boot, _)| !boot.is_empty() && boot_id(boot) == *boot).ok_or_else(bad)?,
            None => ("", raw.strip_prefix(NO_BOOT).ok_or_else(bad)?),
        };
        let (time, seen) = rest.rsplit_once('|').ok_or_else(bad)?;
        key(time).ok_or_else(bad)?;
        Ok(Cursor { time: time.to_owned(), seen: seen.parse().map_err(|_| bad())?, boot: boot.to_owned() })
    }

    pub fn encode(&self) -> String {
        let at = format!("{}|{}", self.time, self.seen);
        URL_SAFE_NO_PAD.encode(if self.boot.is_empty() { format!("{NO_BOOT}{at}") } else { format!("{PREFIX}{}|{at}", self.boot) })
    }

    /// Where a read from this cursor starts on a guest whose boot is `boot` (empty: unknown) and
    /// whose clock says `now`, a stamp cut to the second: the oldest line after a reboot, and where
    /// the log stands when the cursor is ahead of the clock, which was set back.
    pub fn start(self, boot: &str, now: &str) -> Start {
        if !self.boot.is_empty() && !boot.is_empty() && self.boot != boot {
            return Start::Oldest;
        }
        let ahead = key(now).zip(key(&self.time)).is_some_and(|(now, at)| order(until(now, Duration::ZERO), at).is_gt());
        if ahead { Start::Now } else { Start::After(self) }
    }

    /// The argument of `logcat -T` that reads from this cursor, given the guest's `today`
    /// (`(year, month, day)`). A cursor dated after today is from the year before.
    pub fn since_arg(&self, today: (u32, u32, u32)) -> String {
        let (month, day) = month_day(&self.time);
        let year = if (month, day) > (today.1, today.2) { today.0.saturating_sub(1) } else { today.0 };
        format!("{year:04}-{}", self.time)
    }
}

/// One answer: the lines after the caller's cursor, oldest first, and the cursor to pass next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub lines: Vec<String>,
    pub cursor: Option<Cursor>,
}

fn month_day(stamp: &str) -> (u32, u32) {
    let n = |r: std::ops::Range<usize>| stamp.get(r).and_then(|s| s.parse().ok()).unwrap_or(0);
    (n(0..2), n(3..5))
}

/// A stamp as milliseconds into a leap year, or `None` when `s` isn't one.
fn key(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != STAMP_LEN {
        return None;
    }
    let shape = b"dd-dd dd:dd:dd.ddd";
    if !b.iter().zip(shape).all(|(c, p)| if *p == b'd' { c.is_ascii_digit() } else { c == p }) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<u64>().ok();
    let (month, day, h, m, sec, ms) = (n(0..2)?, n(3..5)?, n(6..8)?, n(9..11)?, n(12..14)?, n(15..18)?);
    const BEFORE: [u64; 12] = [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335];
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    let days = BEFORE[usize::try_from(month - 1).ok()?] + day - 1;
    Some((((days * 24 + h) * 60 + m) * 60 + sec) * 1000 + ms)
}

const YEAR_MS: u64 = 366 * 86_400_000;

/// How `b` stands to `a`: after (`Greater`) when it is up to half a year ahead, even, or before.
fn order(a: u64, b: u64) -> std::cmp::Ordering {
    match (b + YEAR_MS - a) % YEAR_MS {
        0 => std::cmp::Ordering::Equal,
        d if d < YEAR_MS / 2 => std::cmp::Ordering::Greater,
        _ => std::cmp::Ordering::Less,
    }
}

/// The latest a line can be stamped `elapsed` after the clock said `now` (cut to the second).
fn until(now: u64, elapsed: Duration) -> u64 {
    (now + 1000 + u64::try_from(elapsed.as_millis()).unwrap_or(0)) % YEAR_MS
}

/// A line's stamp, when it is a `threadtime` line (logcat's `--------- beginning of` banners
/// aren't).
pub fn stamp(line: &str) -> Option<&str> {
    let s = line.get(..STAMP_LEN)?;
    key(s).map(|_| s)
}

/// The lines of `lines` (logcat's output, oldest first) from `start`, at most `max`, and the
/// cursor after them (its boot left empty). [`Start::Now`] answers no line: the call only says where
/// the log stands (the newest stamp of `lines` and how many lines carry it), so a caller sees what is
/// logged from now on and reads `logs` for the past. With no line to move it, the cursor stays as it
/// was. `now` is the guest's clock and how long ago it was read: a line stamped later is from before
/// the clock was set back, and is left out until the clock reaches it, so that no cursor is ahead of the clock.
pub fn page(lines: &[String], start: &Start, max: usize, now: (&str, Duration)) -> Page {
    let latest = key(now.0).map(|k| until(k, now.1));
    let past = |s: &str| latest.is_none_or(|latest| order(latest, key(s).unwrap_or(0)).is_le());
    let stamped = lines.iter().filter_map(|l| stamp(l).map(|s| (s, l))).filter(|(s, _)| past(s));
    let cursor = |time: &str, seen| Cursor { time: time.to_owned(), seen, boot: String::new() };
    let from = match start {
        Start::Now => {
            let mut newest: Option<Cursor> = None;
            for (s, _) in stamped {
                newest = match newest {
                    Some(c) if c.time == s => Some(Cursor { seen: c.seen + 1, ..c }),
                    Some(c) if order(key(&c.time).unwrap_or(0), key(s).unwrap_or(0)).is_lt() => Some(c),
                    _ => Some(cursor(s, 1)),
                };
            }
            return Page { lines: Vec::new(), cursor: newest };
        }
        Start::Oldest => None,
        Start::After(from) => Some((from, key(&from.time).unwrap_or(0))),
    };
    let mut skipped = 0;
    let mut out: Vec<String> = Vec::new();
    let mut last: Option<Cursor> = None;
    for (s, line) in stamped {
        // How many lines with this stamp were seen before this page.
        let mut seen = 0;
        if let Some((from, at)) = from {
            match order(at, key(s).unwrap_or(0)) {
                std::cmp::Ordering::Less => continue,
                std::cmp::Ordering::Equal if skipped < from.seen => {
                    skipped += 1;
                    continue;
                }
                std::cmp::Ordering::Equal => seen = from.seen,
                std::cmp::Ordering::Greater => {}
            }
        }
        if out.len() == max {
            break;
        }
        out.push(line.clone());
        last = match last {
            Some(c) if c.time == s => Some(Cursor { seen: c.seen + 1, ..c }),
            _ => Some(cursor(s, seen + 1)),
        };
    }
    Page { lines: out, cursor: last.or_else(|| from.map(|(from, _)| from.clone())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read under a clock later than every line of these tests' logs, or without one.
    fn page(lines: &[String], cursor: Option<&Cursor>, max: usize) -> Page {
        super::page(lines, &cursor.map_or(Start::Now, |c| Start::After(c.clone())), max, ("", Duration::ZERO))
    }

    fn at(time: &str, seen: usize) -> Cursor {
        Cursor { time: time.into(), seen, boot: String::new() }
    }

    fn l(stamp: &str, msg: &str) -> String {
        format!("{stamp}  1000  1000 I Tag: {msg}")
    }

    fn lines(items: &[(&str, &str)]) -> Vec<String> {
        items.iter().map(|(s, m)| l(s, m)).collect()
    }

    #[test]
    fn cursor_round_trips_and_rejects_others() {
        let c = at("12-31 23:59:59.999", 3);
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        for bad in ["", "f2|x|1", "bm90IGEgY3Vyc29y", "!!"] {
            assert!(Cursor::parse(bad).expect_err(bad).contains("logs_watch"), "{bad}");
        }
        let wrong_time = URL_SAFE_NO_PAD.encode("l1|yesterday|1");
        assert!(Cursor::parse(&wrong_time).is_err());
    }

    #[test]
    fn starts_where_the_log_stands() {
        let all = lines(&[("11-26 09:00:00.100", "a"), ("11-26 09:00:01.000", "b"), ("11-26 09:00:01.000", "c")]);
        let mut with_banner = vec!["--------- beginning of main".to_owned()];
        with_banner.extend(all);
        let p = page(&with_banner, None, 10);
        assert!(p.lines.is_empty());
        assert_eq!(p.cursor, Some(at("11-26 09:00:01.000", 2)));
        assert_eq!(page(&[], None, 10).cursor, None);
    }

    #[test]
    fn a_same_timestamp_burst_is_delivered_once_across_polls() {
        let t = "11-26 09:00:01.000";
        let first = lines(&[(t, "a"), (t, "b")]);
        let p = page(&first, Some(&at("11-26 09:00:00.000", 0)), 10);
        assert_eq!(p.lines.len(), 2);
        let cursor = p.cursor.expect("cursor");
        assert_eq!(cursor, at(t, 2));
        // `-T` returns the two again, and a third arrives at the same millisecond, then a later one.
        let second = lines(&[(t, "a"), (t, "b"), (t, "c"), ("11-26 09:00:02.000", "d")]);
        let p = page(&second, Some(&cursor), 10);
        assert_eq!(p.lines, lines(&[(t, "c"), ("11-26 09:00:02.000", "d")]));
        assert_eq!(p.cursor, Some(at("11-26 09:00:02.000", 1)));
        // Nothing new: the cursor stays and no line comes twice.
        let again = page(&second, p.cursor.as_ref(), 10);
        assert!(again.lines.is_empty());
        assert_eq!(again.cursor, p.cursor);
    }

    #[test]
    fn the_cap_stops_inside_a_burst_and_the_next_read_goes_on() {
        let t = "11-26 09:00:01.000";
        let all = lines(&[(t, "a"), (t, "b"), (t, "c")]);
        let start = at("11-26 09:00:00.000", 0);
        let p = page(&all, Some(&start), 2);
        assert_eq!(p.lines.len(), 2);
        let rest = page(&all, p.cursor.as_ref(), 2);
        assert_eq!(rest.lines, lines(&[(t, "c")]));
    }

    #[test]
    fn year_rollover_keeps_the_order() {
        let cursor = at("12-31 23:59:59.999", 1);
        let all = lines(&[
            ("12-31 23:59:59.998", "old"),
            ("12-31 23:59:59.999", "seen"),
            ("12-31 23:59:59.999", "same ms"),
            ("01-01 00:00:00.001", "new"),
        ]);
        let p = page(&all, Some(&cursor), 10);
        assert_eq!(p.lines, lines(&[("12-31 23:59:59.999", "same ms"), ("01-01 00:00:00.001", "new")]));
        assert_eq!(p.cursor, Some(at("01-01 00:00:00.001", 1)));
        // And from January on, the cursor's `-T` names last year.
        let c = at("12-31 23:59:59.999", 1);
        assert_eq!(c.since_arg((2027, 1, 1)), "2026-12-31 23:59:59.999");
        assert_eq!(c.since_arg((2026, 12, 31)), "2026-12-31 23:59:59.999");
        assert_eq!(p.cursor.expect("cursor").since_arg((2027, 1, 1)), "2027-01-01 00:00:00.001");
    }

    #[test]
    fn parses_the_real_captures_lines_as_not_threadtime() {
        // The captures are epoch and monotonic printings: they carry no `MM-DD` stamp, so none is a feed line.
        for text in [
            include_str!("../../sim-core/testdata/logcat-threadtime-epoch-usec-api36.txt"),
            include_str!("../../sim-core/testdata/logcat-threadtime-monotonic-usec-api36.txt"),
        ] {
            assert!(text.lines().all(|l| stamp(l).is_none()));
        }
    }

    #[test]
    fn a_cursor_holds_its_boot_and_one_from_before_still_reads() {
        let c = Cursor { boot: "5a1c0f3e-0001".into(), ..at("12-09 09:00:01.000", 2) };
        assert_eq!(Cursor::parse(&c.encode()), Ok(c.clone()));
        // The format from before boot ids, which is also what an unknown boot is written as.
        let old = URL_SAFE_NO_PAD.encode("l1|12-09 09:00:01.000|2");
        assert_eq!(Cursor::parse(&old), Ok(at("12-09 09:00:01.000", 2)));
        assert_eq!(at("12-09 09:00:01.000", 2).encode(), old);
        for bad in ["l2|12-09 09:00:01.000|2", "l2||12-09 09:00:01.000|2", "l2|no id|12-09 09:00:01.000|2"] {
            assert!(Cursor::parse(&URL_SAFE_NO_PAD.encode(bad)).is_err(), "{bad}");
        }
        assert_eq!((boot_id(" 5a1c-0f\n"), boot_id("cat: no such file"), boot_id("")), ("5a1c-0f", "", ""));
    }

    #[test]
    fn a_new_boot_reads_from_the_oldest_line_and_a_clock_set_back_from_now() {
        let c = Cursor { boot: "b1".into(), ..at("12-09 09:00:01.900", 1) };
        let now = "12-09 09:00:05.000";
        assert_eq!(c.clone().start("b2", now), Start::Oldest);
        assert_eq!(c.clone().start("b1", now), Start::After(c.clone()));
        assert_eq!(c.clone().start("", now), Start::After(c.clone()), "a boot that can't be read is no reboot");
        assert_eq!(at(&c.time, 1).start("b2", now), Start::After(at(&c.time, 1)), "nor is a cursor without one");
        assert_eq!(c.clone().start("b1", "12-09 09:00:01.000"), Start::After(c.clone()), "the same second");
        assert_eq!(c.start("b1", "12-09 09:00:00.000"), Start::Now);
        let december = at("12-31 23:59:59.999", 1);
        assert_eq!(december.clone().start("", "01-01 00:00:00.000"), Start::After(december), "a new year isn't a step back");
        let january = at("01-01 00:00:03.000", 1);
        assert_eq!(january.start("", "12-31 23:59:00.000"), Start::Now, "a step back across it is");
    }

    #[test]
    fn a_new_boots_log_is_answered_from_its_oldest_line_a_page_at_a_time() {
        let t = "12-09 09:00:01.000";
        let all = lines(&[("12-09 09:00:00.000", "a"), (t, "b"), (t, "c")]);
        let clock = ("12-09 09:00:05.000", Duration::ZERO);
        let p = super::page(&all, &Start::Oldest, 2, clock);
        assert_eq!((p.lines, p.cursor.clone()), (all[..2].to_vec(), Some(at(t, 1))));
        assert_eq!(super::page(&all, &Start::After(p.cursor.expect("cursor")), 2, clock).lines, all[2..]);
        assert_eq!(super::page(&[], &Start::Oldest, 2, clock), Page { lines: Vec::new(), cursor: None });
    }

    #[test]
    fn lines_from_before_a_clock_was_set_back_never_put_a_cursor_ahead_of_it() {
        // Logged at 10:00, then the clock went back to 09:00.
        let all = lines(&[("12-09 10:00:00.000", "before"), ("12-09 09:00:01.000", "after")]);
        let clock = ("12-09 09:00:05.000", Duration::ZERO);
        let now = super::page(&all, &Start::Now, 10, clock).cursor.expect("cursor");
        assert_eq!(now, at("12-09 09:00:01.000", 1));
        let next = super::page(&all, &Start::After(now.clone()), 10, clock);
        assert_eq!((next.lines, next.cursor), (Vec::new(), Some(now)));
        // A line logged while a call waits is later than the clock it read, by at most the wait.
        let later = lines(&[("12-09 09:00:08.500", "new")]);
        let from = Start::After(at("12-09 09:00:01.000", 1));
        assert!(super::page(&later, &from, 10, clock).lines.is_empty());
        assert_eq!(super::page(&later, &from, 10, (clock.0, Duration::from_secs(3))).lines, later);
    }
}
