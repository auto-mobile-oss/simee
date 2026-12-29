//! The feed of `session_watch` (#5461): what happened to broker sessions, as a long poll that holds no
//! state on the host. A session's record keeps its own events, each with a number that is the
//! time it was written in Unix ms, or one past the newest event's when that is later: one that is written
//! later always has a greater number, whichever process writes it, so a cursor is the last number read.

use serde::{Deserialize, Serialize};

const PREFIX: &str = "s1|";

/// An event numbered longer ago than this has reached the store.
const SETTLED_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Opened,
    /// By `session_close`.
    Closed,
    /// Released for its idle window or its owner's missing heartbeats.
    Lapsed,
    DeviceLost,
    /// Its device lease was gone (the lease table restarted) and was taken again.
    Recovered,
}

/// An event as its session's record keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub seq: u64,
    pub event: Kind,
}

/// The number of an event written at `now` after one numbered `last`.
pub fn next_seq(last: u64, now: u64) -> u64 {
    now.max(last + 1)
}

/// The number of the last event a caller has seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor(pub u64);

/// One answer: what came after the caller's cursor, oldest first, and the cursor to pass next.
#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub events: Vec<(Noted, T)>,
    pub cursor: Cursor,
    /// The answer is full: call again for the rest.
    pub more: bool,
}

impl Cursor {
    /// Where a feed whose newest event is `newest` stands at `now`.
    pub fn at(newest: u64, now: u64) -> Cursor {
        Cursor(newest.max(now.saturating_sub(SETTLED_MS)))
    }

    pub fn parse(text: &str) -> Result<Cursor, String> {
        let read = || text.strip_prefix(PREFIX)?.parse().ok().map(Cursor);
        read().ok_or_else(|| format!("`cursor` {text:?} isn't one `session_watch` answered; call without a cursor to start"))
    }

    pub fn encode(self) -> String {
        format!("{PREFIX}{}", self.0)
    }

    /// Whether events after it may be gone: sessions that ended `keep_ms` ago are dropped with theirs. A
    /// cursor ahead of every event and of `now` is one from before the host's clock was set back.
    pub fn missed(self, newest: u64, now: u64, keep_ms: u64) -> bool {
        self.0 < now.saturating_sub(keep_ms) || self.0 > newest.max(now)
    }

    /// The answer from `events`, every event kept that the caller asks for, in any order; `newest` is
    /// the number of the newest of all.
    pub fn page<T>(self, events: impl Iterator<Item = (Noted, T)>, max: usize, newest: u64, now: u64) -> Page<T> {
        let mut events: Vec<_> = events.filter(|(e, _)| e.seq > self.0).collect();
        events.sort_by_key(|(e, _)| e.seq);
        let more = events.len() > max;
        events.truncate(max);
        let cursor = match events.last() {
            Some((last, _)) if more => Cursor(last.seq),
            _ => Cursor(Cursor::at(newest, now).0.max(self.0)),
        };
        Page { events, cursor, more }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_700_000_000_000;

    fn events(seqs: &[u64]) -> Vec<(Noted, u64)> {
        seqs.iter().map(|s| (Noted { seq: T + s, event: Kind::Opened }, *s)).collect()
    }

    fn page(c: Cursor, seqs: &[u64], max: usize, now: u64) -> Page<u64> {
        c.page(events(seqs).into_iter(), max, seqs.iter().max().map_or(0, |s| T + s), now)
    }

    #[test]
    fn a_later_event_has_a_greater_number_even_when_the_clock_went_back() {
        assert_eq!(next_seq(0, T), T);
        assert_eq!(next_seq(T, T), T + 1);
        assert_eq!(next_seq(T + 9_000, T), T + 9_001);
    }

    #[test]
    fn each_event_is_answered_once_oldest_first() {
        let first = page(Cursor(T), &[3, 1, 2], 2, T + 10);
        assert_eq!((first.events.iter().map(|e| e.1).collect::<Vec<_>>(), first.cursor, first.more), (vec![1, 2], Cursor(T + 2), true));
        let rest = page(first.cursor, &[3, 1, 2], 2, T + 10);
        assert_eq!((rest.events.len(), rest.cursor, rest.more), (1, Cursor(T + 3), false));
        assert!(page(rest.cursor, &[3, 1, 2], 2, T + 10).events.is_empty());
    }

    #[test]
    fn a_quiet_feeds_cursor_stays_fresh_and_never_passes_an_event_still_being_written() {
        let now = T + 3_600_000;
        assert_eq!(page(Cursor(T), &[], 9, now).cursor, Cursor(now - SETTLED_MS));
        assert_eq!(page(Cursor(now), &[], 9, now).cursor, Cursor(now), "never back");
        assert_eq!(Cursor::at(T, T + 5), Cursor(T));
    }

    #[test]
    fn a_cursor_past_what_is_kept_or_ahead_of_the_clock_says_so() {
        assert!(!Cursor(T).missed(T, T + 1_000, 1_000));
        assert!(Cursor(T).missed(T, T + 1_001, 1_000));
        assert!(!Cursor(T + 5).missed(T + 5, T, 1_000), "the newest event's own number");
        assert!(Cursor(T + 6).missed(T + 5, T, 1_000));
    }

    #[test]
    fn a_cursor_round_trips_and_a_foreign_one_is_refused() {
        assert_eq!(Cursor::parse(&Cursor(T).encode()), Ok(Cursor(T)));
        for bad in ["", "s1|", "s1|x", "p1|7|", "7"] {
            assert!(Cursor::parse(bad).expect_err(bad).contains("session_watch"), "{bad}");
        }
    }
}
