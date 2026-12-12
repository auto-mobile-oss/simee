//! The per-(device, bundle) event log: a ring of events with a monotonic cursor (#3323).
//!
//! Capped at [`MAX_EVENTS`] events or [`MAX_BYTES`] of encoded JSON, whichever comes first. A push
//! evicts the oldest events, so a slow reader never holds an ack back; a read reports how many
//! events it missed as `dropped`. Only a batch that can't fit the empty ring is refused. The sizes
//! are a starting point, not measured (docs/design/sdk-channel.md).

use std::collections::VecDeque;

use super::Event;

/// The most events a ring keeps.
pub const MAX_EVENTS: usize = 10_000;
/// The most encoded bytes a ring keeps.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

/// One batch is larger than the whole ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFull;

/// What a read returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    /// The events from the cursor on, oldest first, each with its own cursor.
    pub events: Vec<(u64, Event)>,
    /// The arrival stamp of each event in `events` (see [`Ring::push_batch_at`]).
    pub stamps: Vec<u64>,
    /// Where the next read starts: pass it back.
    pub next: u64,
    /// Events the reader never saw because the ring evicted them first.
    pub dropped: u64,
}

/// A bounded event log.
#[derive(Debug)]
pub struct Ring {
    max_events: usize,
    max_bytes: usize,
    events: VecDeque<(u64, Event, usize, u64)>,
    bytes: usize,
    /// The cursor the next pushed event gets.
    next: u64,
}

impl Default for Ring {
    fn default() -> Self {
        Self::new(MAX_EVENTS, MAX_BYTES)
    }
}

impl Ring {
    pub fn new(max_events: usize, max_bytes: usize) -> Self {
        Self { max_events, max_bytes, events: VecDeque::new(), bytes: 0, next: 0 }
    }

    /// The cursor the next event gets; a reader starting now passes this.
    pub fn cursor(&self) -> u64 {
        self.next
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Store a batch whole, evicting the oldest events to make room. A batch over the ring's own
    /// size is refused and nothing is evicted.
    pub fn push_batch(&mut self, events: Vec<Event>) -> Result<(), QueueFull> {
        self.push_batch_at(events, 0)
    }

    /// [`Ring::push_batch`], stamping each event with `stamp`: a number the caller counts up across
    /// rings, so events of several rings merge in arrival order.
    pub fn push_batch_at(&mut self, events: Vec<Event>, stamp: u64) -> Result<(), QueueFull> {
        let sized: Vec<(Event, usize)> = events
            .into_iter()
            .map(|e| {
                let n = e.encode().len();
                (e, n)
            })
            .collect();
        let total: usize = sized.iter().map(|(_, n)| n).sum();
        if sized.len() > self.max_events || total > self.max_bytes {
            return Err(QueueFull);
        }
        while !self.events.is_empty() && (self.events.len() + sized.len() > self.max_events || self.bytes + total > self.max_bytes) {
            if let Some((_, _, n, _)) = self.events.pop_front() {
                self.bytes -= n;
            }
        }
        for (event, n) in sized {
            self.events.push_back((self.next, event, n, stamp));
            self.next += 1;
            self.bytes += n;
        }
        Ok(())
    }

    /// Up to `limit` events from `cursor`. A cursor behind the oldest kept event reports the gap as
    /// `dropped`; one past the newest (a log that started over) reads from the end.
    pub fn read(&self, cursor: u64, limit: usize) -> Read {
        let oldest = self.events.front().map_or(self.next, |(c, ..)| *c);
        let from = cursor.clamp(oldest, self.next);
        let dropped = oldest.saturating_sub(cursor.min(oldest));
        let kept = self.events.iter().skip((from - oldest) as usize).take(limit);
        let (events, stamps): (Vec<(u64, Event)>, Vec<u64>) = kept.map(|(c, e, _, t)| ((*c, e.clone()), *t)).unzip();
        let next = events.last().map_or(from, |(c, _)| c + 1);
        Read { events, stamps, next, dropped }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn event(n: usize) -> Event {
        Event::decode(&format!(r#"{{"type":"hang","n":{n}}}"#)).unwrap()
    }

    #[test]
    fn reads_from_a_cursor_in_order() {
        let mut ring = Ring::default();
        ring.push_batch((0..3).map(event).collect()).unwrap();
        let first = ring.read(0, 2);
        assert_eq!(first.events.iter().map(|(c, _)| *c).collect::<Vec<_>>(), [0, 1]);
        assert_eq!((first.next, first.dropped), (2, 0));
        let rest = ring.read(first.next, 10);
        assert_eq!(rest.events.len(), 1);
        assert_eq!(rest.next, 3);
        assert!(ring.read(rest.next, 10).events.is_empty());
    }

    #[test]
    fn a_read_after_an_overflow_reports_dropped() {
        let mut ring = Ring::new(4, MAX_BYTES);
        ring.push_batch((0..3).map(event).collect()).unwrap();
        ring.push_batch((3..6).map(event).collect()).unwrap();
        let read = ring.read(0, 10);
        assert_eq!(read.dropped, 2);
        assert_eq!(read.events.first().map(|(c, _)| *c), Some(2));
        assert_eq!(read.next, 6);
        assert_eq!(ring.read(read.next, 10).dropped, 0);
    }

    #[test]
    fn the_byte_cap_evicts_too() {
        let one = event(0).encode().len();
        let mut ring = Ring::new(100, one * 2);
        ring.push_batch(vec![event(0)]).unwrap();
        ring.push_batch(vec![event(1)]).unwrap();
        ring.push_batch(vec![event(2)]).unwrap();
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.read(0, 10).dropped, 1);
    }

    #[test]
    fn a_batch_larger_than_the_ring_is_queue_full_and_evicts_nothing() {
        let mut ring = Ring::new(2, MAX_BYTES);
        ring.push_batch(vec![event(0)]).unwrap();
        assert_eq!(ring.push_batch((0..3).map(event).collect()), Err(QueueFull));
        assert_eq!(ring.len(), 1);
        let one = event(0).encode().len();
        let mut small = Ring::new(100, one - 1);
        assert_eq!(small.push_batch(vec![event(0)]), Err(QueueFull));
    }

    #[test]
    fn a_cursor_past_the_end_reads_from_the_end() {
        let mut ring = Ring::default();
        ring.push_batch(vec![event(0)]).unwrap();
        let read = ring.read(99, 10);
        assert!(read.events.is_empty());
        assert_eq!((read.next, read.dropped), (1, 0));
    }
}
