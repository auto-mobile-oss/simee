//! The cursor of `failures_watch` (#2469): a feed of the crashes, ANRs and native crashes a
//! device's DropBox keeps, as a long poll that holds no state on the host. The cursor is the time
//! of the newest entry a caller has seen and how many entries carried that time (DropBox times
//! have one-second or millisecond resolution, so several entries can share one); the next call
//! answers what came after it, oldest first.

use crate::dropbox::Entry;

const PREFIX: &str = "f1|";

/// Where a caller's reading of the feed stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The newest entry's time, as DropBox prints it; empty before any entry exists.
    pub time: String,
    /// How many entries (in [`page`]'s order) have that time and were seen.
    pub seen: usize,
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one `failures_watch` answered; call without a cursor to start");
        let rest = text.strip_prefix(PREFIX).ok_or_else(bad)?;
        let (time, seen) = rest.rsplit_once('|').ok_or_else(bad)?;
        Ok(Cursor { time: time.to_owned(), seen: seen.parse().map_err(|_| bad())? })
    }

    pub fn encode(&self) -> String {
        format!("{PREFIX}{}|{}", self.time, self.seen)
    }
}

/// One answer: the entries after the caller's cursor, oldest first, and the cursor to pass next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub failures: Vec<Entry>,
    pub cursor: Cursor,
}

/// The entries of `all` (any order) after `cursor`. Without a cursor nothing is answered: the call
/// only says where the feed stands, so a caller sees what happens from now on and reads
/// `crash_reports` for the past. A cursor that is ahead of every entry (DropBox rotated them out)
/// stays where it is.
pub fn page(mut all: Vec<Entry>, cursor: Option<&Cursor>) -> Page {
    all.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.tag.cmp(&b.tag)));
    let newest = all.last().map(|e| e.time.clone());
    let at_newest = |time: &str| all.iter().filter(|e| e.time == time).count();
    let Some(from) = cursor else {
        let cursor = newest.map_or(Cursor { time: String::new(), seen: 0 }, |time| Cursor { seen: at_newest(&time), time });
        return Page { failures: Vec::new(), cursor };
    };
    let mut skipped = 0;
    let failures: Vec<Entry> = all
        .iter()
        .filter(|e| match e.time.as_str().cmp(from.time.as_str()) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => {
                skipped += 1;
                skipped > from.seen
            }
        })
        .cloned()
        .collect();
    let cursor = match newest {
        Some(time) if time.as_str() >= from.time.as_str() => Cursor { seen: at_newest(&time), time },
        _ => from.clone(),
    };
    Page { failures, cursor }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dropbox::Kind;

    fn entry(time: &str, tag: &str) -> Entry {
        Entry {
            time: time.to_owned(),
            tag: tag.to_owned(),
            kind: Kind::Crash,
            process: Some("com.example.app".into()),
            pid: Some(1),
            package: None,
            summary: None,
            text: String::new(),
        }
    }

    fn times(p: &Page) -> Vec<(&str, &str)> {
        p.failures.iter().map(|e| (e.time.as_str(), e.tag.as_str())).collect()
    }

    #[test]
    fn a_first_call_only_says_where_the_feed_stands() {
        let first = page(vec![entry("2026-11-29 10:00:00", "a"), entry("2026-11-29 10:00:00", "b")], None);
        assert!(first.failures.is_empty());
        assert_eq!(first.cursor, Cursor { time: "2026-11-29 10:00:00".into(), seen: 2 });
        assert_eq!(page(Vec::new(), None).cursor, Cursor { time: String::new(), seen: 0 });
    }

    #[test]
    fn a_cursor_gets_what_came_after_it_oldest_first() {
        let start = page(vec![entry("2026-11-29 10:00:00", "a")], None).cursor;
        let now = vec![entry("2026-11-29 10:05:00", "c"), entry("2026-11-29 10:00:00", "a"), entry("2026-11-29 10:01:00", "b")];
        let got = page(now.clone(), Some(&start));
        assert_eq!(times(&got), [("2026-11-29 10:01:00", "b"), ("2026-11-29 10:05:00", "c")]);
        // Nothing twice.
        assert!(page(now, Some(&got.cursor)).failures.is_empty());
    }

    #[test]
    fn entries_sharing_the_cursors_time_are_delivered_once_each() {
        let start = page(vec![entry("2026-11-29 10:00:00", "a")], None).cursor;
        let now = vec![entry("2026-11-29 10:00:00", "a"), entry("2026-11-29 10:00:00", "b")];
        let got = page(now.clone(), Some(&start));
        assert_eq!(times(&got), [("2026-11-29 10:00:00", "b")]);
        assert!(page(now, Some(&got.cursor)).failures.is_empty());
    }

    #[test]
    fn a_cursor_ahead_of_every_entry_stays_put() {
        let ahead = Cursor { time: "2026-11-30 00:00:00".into(), seen: 1 };
        let got = page(vec![entry("2026-11-29 10:00:00", "a")], Some(&ahead));
        assert!(got.failures.is_empty());
        assert_eq!(got.cursor, ahead);
        assert_eq!(page(Vec::new(), Some(&ahead)).cursor, ahead);
    }

    #[test]
    fn a_cursor_round_trips_and_a_foreign_one_is_refused() {
        let c = Cursor { time: "2026-11-29 10:00:00.123".into(), seen: 3 };
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        assert_eq!(Cursor::parse("f1||0"), Ok(Cursor { time: String::new(), seen: 0 }));
        for bad in ["", "7", "f1|x", "f1|t|n", "f2|t|1"] {
            assert!(Cursor::parse(bad).is_err(), "{bad}");
        }
    }
}
