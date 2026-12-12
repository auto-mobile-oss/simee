//! The cursor of `logs_watch` (#3574): logcat as a long poll that holds no state on the host. The
//! cursor is the newest `threadtime` timestamp a caller has seen and how many lines carried it.
//! logcat's `-T <time>` starts at the first line at or after the time, so those lines come again
//! and are skipped by count. `threadtime` has no year (`MM-DD HH:MM:SS.mmm`): the order of two
//! stamps is the shorter way round the year, so a feed read across New Year's Eve goes on, and
//! [`Cursor::since_arg`] names the year `-T` needs for a cursor from December read in January.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

const PREFIX: &str = "l1|";

/// The length of a stamp, `MM-DD HH:MM:SS.mmm`.
const STAMP_LEN: usize = 18;

/// Where a caller's reading of the log stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The newest stamp seen (`MM-DD HH:MM:SS.mmm`).
    pub time: String,
    /// How many lines with that stamp were seen.
    pub seen: usize,
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one `logs_watch` answered; call without a cursor to start");
        let raw = URL_SAFE_NO_PAD.decode(text).map_err(|_| bad())?;
        let raw = String::from_utf8(raw).map_err(|_| bad())?;
        let rest = raw.strip_prefix(PREFIX).ok_or_else(bad)?;
        let (time, seen) = rest.rsplit_once('|').ok_or_else(bad)?;
        key(time).ok_or_else(bad)?;
        Ok(Cursor { time: time.to_owned(), seen: seen.parse().map_err(|_| bad())? })
    }

    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{PREFIX}{}|{}", self.time, self.seen))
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

/// A line's stamp, when it is a `threadtime` line (logcat's `--------- beginning of` banners
/// aren't).
pub fn stamp(line: &str) -> Option<&str> {
    let s = line.get(..STAMP_LEN)?;
    key(s).map(|_| s)
}

/// The lines of `lines` (logcat's output, oldest first) after `cursor`, at most `max`, and the
/// cursor after them. Without a cursor nothing is answered: the call only says where the log
/// stands (the newest stamp of `lines` and how many lines carry it), so a caller sees what is logged
/// from now on and reads `logs` for the past. With no line to move it, the cursor stays as it was.
pub fn page(lines: &[String], cursor: Option<&Cursor>, max: usize) -> Page {
    let stamped = lines.iter().filter_map(|l| stamp(l).map(|s| (s, l)));
    let Some(from) = cursor else {
        let mut newest: Option<Cursor> = None;
        for (s, _) in stamped {
            newest = match newest {
                Some(c) if c.time == s => Some(Cursor { time: c.time, seen: c.seen + 1 }),
                Some(c) if order(key(&c.time).unwrap_or(0), key(s).unwrap_or(0)).is_lt() => Some(c),
                _ => Some(Cursor { time: s.to_owned(), seen: 1 }),
            };
        }
        return Page { lines: Vec::new(), cursor: newest };
    };
    let at = key(&from.time).unwrap_or(0);
    let mut skipped = 0;
    let mut out: Vec<String> = Vec::new();
    let mut last: Option<Cursor> = None;
    for (s, line) in stamped {
        match order(at, key(s).unwrap_or(0)) {
            std::cmp::Ordering::Less => continue,
            std::cmp::Ordering::Equal if s == from.time && skipped < from.seen => {
                skipped += 1;
                continue;
            }
            _ => {}
        }
        if out.len() == max {
            break;
        }
        out.push(line.clone());
        last = match last {
            Some(c) if c.time == s => Some(Cursor { time: c.time, seen: c.seen + 1 }),
            _ => Some(Cursor { time: s.to_owned(), seen: 1 + if s == from.time { from.seen } else { 0 } }),
        };
    }
    Page { lines: out, cursor: Some(last.unwrap_or_else(|| from.clone())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(stamp: &str, msg: &str) -> String {
        format!("{stamp}  1000  1000 I Tag: {msg}")
    }

    fn lines(items: &[(&str, &str)]) -> Vec<String> {
        items.iter().map(|(s, m)| l(s, m)).collect()
    }

    #[test]
    fn cursor_round_trips_and_rejects_others() {
        let c = Cursor { time: "12-31 23:59:59.999".into(), seen: 3 };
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
        assert_eq!(p.cursor, Some(Cursor { time: "11-26 09:00:01.000".into(), seen: 2 }));
        assert_eq!(page(&[], None, 10).cursor, None);
    }

    #[test]
    fn a_same_timestamp_burst_is_delivered_once_across_polls() {
        let t = "11-26 09:00:01.000";
        let first = lines(&[(t, "a"), (t, "b")]);
        let p = page(&first, Some(&Cursor { time: "11-26 09:00:00.000".into(), seen: 0 }), 10);
        assert_eq!(p.lines.len(), 2);
        let cursor = p.cursor.expect("cursor");
        assert_eq!(cursor, Cursor { time: t.into(), seen: 2 });
        // `-T` returns the two again, and a third arrives at the same millisecond, then a later one.
        let second = lines(&[(t, "a"), (t, "b"), (t, "c"), ("11-26 09:00:02.000", "d")]);
        let p = page(&second, Some(&cursor), 10);
        assert_eq!(p.lines, lines(&[(t, "c"), ("11-26 09:00:02.000", "d")]));
        assert_eq!(p.cursor, Some(Cursor { time: "11-26 09:00:02.000".into(), seen: 1 }));
        // Nothing new: the cursor stays and no line comes twice.
        let again = page(&second, p.cursor.as_ref(), 10);
        assert!(again.lines.is_empty());
        assert_eq!(again.cursor, p.cursor);
    }

    #[test]
    fn the_cap_stops_inside_a_burst_and_the_next_read_goes_on() {
        let t = "11-26 09:00:01.000";
        let all = lines(&[(t, "a"), (t, "b"), (t, "c")]);
        let start = Cursor { time: "11-26 09:00:00.000".into(), seen: 0 };
        let p = page(&all, Some(&start), 2);
        assert_eq!(p.lines.len(), 2);
        let rest = page(&all, p.cursor.as_ref(), 2);
        assert_eq!(rest.lines, lines(&[(t, "c")]));
    }

    #[test]
    fn year_rollover_keeps_the_order() {
        let cursor = Cursor { time: "12-31 23:59:59.999".into(), seen: 1 };
        let all = lines(&[
            ("12-31 23:59:59.998", "old"),
            ("12-31 23:59:59.999", "seen"),
            ("12-31 23:59:59.999", "same ms"),
            ("01-01 00:00:00.001", "new"),
        ]);
        let p = page(&all, Some(&cursor), 10);
        assert_eq!(p.lines, lines(&[("12-31 23:59:59.999", "same ms"), ("01-01 00:00:00.001", "new")]));
        assert_eq!(p.cursor, Some(Cursor { time: "01-01 00:00:00.001".into(), seen: 1 }));
        // And from January on, the cursor's `-T` names last year.
        let c = Cursor { time: "12-31 23:59:59.999".into(), seen: 1 };
        assert_eq!(c.since_arg((2027, 1, 1)), "2026-12-31 23:59:59.999");
        assert_eq!(c.since_arg((2026, 12, 31)), "2026-12-31 23:59:59.999");
        assert_eq!(p.cursor.expect("cursor").since_arg((2027, 1, 1)), "2027-01-01 00:00:00.001");
    }

    #[test]
    fn parses_the_real_captures_lines_as_not_threadtime() {
        // The captures are epoch and monotonic printings: they carry no `MM-DD` stamp, so none is a feed line.
        for text in [
            include_str!("../testdata/logcat-threadtime-epoch-usec-api36.txt"),
            include_str!("../testdata/logcat-threadtime-monotonic-usec-api36.txt"),
        ] {
            assert!(text.lines().all(|l| stamp(l).is_none()));
        }
    }
}
