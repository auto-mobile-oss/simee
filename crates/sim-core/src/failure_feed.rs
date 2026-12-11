//! The cursor of `failures_watch` (#2469): a feed of the crashes, ANRs and native crashes a
//! device's DropBox keeps, as a long poll that holds no state on the host. The cursor is the time
//! of the newest entry a caller has seen and the tags of the entries seen at that time (DropBox
//! times have one-second or millisecond resolution, so several entries can share one, and a later
//! poll can find a new one at the same second as an old one). The next call answers what came
//! after it, oldest first.

use std::collections::BTreeSet;

use crate::dropbox::Entry;

const PREFIX: &str = "f2|";

/// Where a caller's reading of the feed stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The newest entry's time, as DropBox prints it; empty before any entry exists.
    pub time: String,
    /// The tags of the entries with that time that were seen. An entry is its time and its tag.
    pub seen: BTreeSet<String>,
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one `failures_watch` answered; call without a cursor to start");
        let rest = text.strip_prefix(PREFIX).ok_or_else(bad)?;
        let (time, tags) = rest.rsplit_once('|').ok_or_else(bad)?;
        let seen = tags.split(',').filter(|t| !t.is_empty()).map(str::to_owned).collect();
        Ok(Cursor { time: time.to_owned(), seen })
    }

    pub fn encode(&self) -> String {
        format!("{PREFIX}{}|{}", self.time, self.seen.iter().map(String::as_str).collect::<Vec<_>>().join(","))
    }
}

/// One answer: the entries after the caller's cursor, oldest first, and the cursor to pass next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub failures: Vec<Entry>,
    pub cursor: Cursor,
    /// The cursor is older than every entry DropBox still holds, so entries between may have been
    /// rotated out before the caller read them.
    pub gap: bool,
}

/// The entries of `all` (any order) after `cursor`. Without a cursor nothing is answered: the call
/// only says where the feed stands, so a caller sees what happens from now on and reads
/// `crash_reports` for the past. A cursor that is ahead of every entry (DropBox rotated them out)
/// stays where it is.
pub fn page(mut all: Vec<Entry>, cursor: Option<&Cursor>) -> Page {
    all.sort_by(|a, b| a.time.cmp(&b.time).then_with(|| a.tag.cmp(&b.tag)));
    let newest = all.last().map(|e| e.time.clone());
    let tags_at = |time: &str| all.iter().filter(|e| e.time == time).map(|e| e.tag.clone()).collect::<BTreeSet<_>>();
    let Some(from) = cursor else {
        let cursor = newest.map_or(Cursor { time: String::new(), seen: BTreeSet::new() }, |time| Cursor { seen: tags_at(&time), time });
        return Page { failures: Vec::new(), cursor, gap: false };
    };
    let gap = !from.time.is_empty() && all.first().is_some_and(|oldest| oldest.time.as_str() > from.time.as_str());
    let failures: Vec<Entry> = all
        .iter()
        .filter(|e| match e.time.as_str().cmp(from.time.as_str()) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => !from.seen.contains(&e.tag),
        })
        .cloned()
        .collect();
    let cursor = match newest {
        Some(time) if time == from.time => Cursor { seen: from.seen.union(&tags_at(&time)).cloned().collect(), time },
        Some(time) if time.as_str() > from.time.as_str() => Cursor { seen: tags_at(&time), time },
        _ => from.clone(),
    };
    Page { failures, cursor, gap }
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

    fn cursor(time: &str, tags: &[&str]) -> Cursor {
        Cursor { time: time.to_owned(), seen: tags.iter().map(|t| (*t).to_owned()).collect() }
    }

    fn times(p: &Page) -> Vec<(&str, &str)> {
        p.failures.iter().map(|e| (e.time.as_str(), e.tag.as_str())).collect()
    }

    #[test]
    fn a_first_call_only_says_where_the_feed_stands() {
        let first = page(vec![entry("2026-11-29 10:00:00", "a"), entry("2026-11-29 10:00:00", "b")], None);
        assert!(first.failures.is_empty());
        assert_eq!(first.cursor, cursor("2026-11-29 10:00:00", &["a", "b"]));
        assert_eq!(page(Vec::new(), None).cursor, cursor("", &[]));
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
        let ahead = cursor("2026-11-30 00:00:00", &["a"]);
        let got = page(vec![entry("2026-11-29 10:00:00", "a")], Some(&ahead));
        assert!(got.failures.is_empty());
        assert_eq!(got.cursor, ahead);
        assert_eq!(page(Vec::new(), Some(&ahead)).cursor, ahead);
    }

    #[test]
    fn a_cursor_round_trips_and_a_foreign_one_is_refused() {
        let c = cursor("2026-11-29 10:00:00.123", &["SYSTEM_TOMBSTONE", "data_app_crash"]);
        assert_eq!(Cursor::parse(&c.encode()), Ok(c));
        assert_eq!(Cursor::parse("f2||"), Ok(cursor("", &[])));
        for bad in ["", "7", "f2|x", "f1|t|1"] {
            assert!(Cursor::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_new_entry_in_the_boundary_second_with_an_earlier_tag_is_delivered_once() {
        let at = "2026-11-29 10:00:00";
        // The first poll sees only the later-sorting tag.
        let first = page(vec![entry(at, "data_app_native_crash")], None);
        // Then a second failure lands in the same second, sorting before it.
        let both = vec![entry(at, "data_app_native_crash"), entry(at, "SYSTEM_TOMBSTONE")];
        let second = page(both.clone(), Some(&first.cursor));
        assert_eq!(times(&second), [(at, "SYSTEM_TOMBSTONE")]);
        // And neither again, nor the old one resent.
        assert!(page(both, Some(&second.cursor)).failures.is_empty());
    }

    #[test]
    fn a_cursor_older_than_everything_held_says_a_gap_and_a_current_one_doesnt() {
        let old = cursor("2026-11-29 09:00:00", &["a"]);
        let held = vec![entry("2026-11-29 10:00:00", "a")];
        let got = page(held.clone(), Some(&old));
        assert!(got.gap);
        assert_eq!(got.failures.len(), 1);
        assert!(!page(held.clone(), Some(&got.cursor)).gap);
        assert!(!page(held, Some(&cursor("", &[]))).gap, "a feed started on an empty box has no past to lose");
        assert!(!page(Vec::new(), Some(&old)).gap);
    }
}
