//! The bounded queue a process feeds another process's recorder through (`record_feed`, design:
//! "Ownership": flows and events from any process): a full queue drops its **oldest** line and
//! counts it, and the count travels with the next line sent so the owner can write
//! `gap:<track>` in the manifest's warnings.

use std::collections::VecDeque;

/// Lines held for one track of one device.
#[derive(Debug)]
pub struct FeedQueue<T> {
    cap: usize,
    lines: VecDeque<T>,
    /// Dropped since the last line taken.
    dropped: u64,
}

/// One line taken, and how many were dropped before it (since the previous line taken).
#[derive(Debug, PartialEq, Eq)]
pub struct Fed<T> {
    pub line: T,
    pub dropped: u64,
}

impl<T> FeedQueue<T> {
    /// A queue holding at most `cap` lines (at least one).
    pub fn new(cap: usize) -> FeedQueue<T> {
        FeedQueue { cap: cap.max(1), lines: VecDeque::new(), dropped: 0 }
    }

    /// Adds `line`; when the queue is full the oldest line goes. Whether one did.
    pub fn push(&mut self, line: T) -> bool {
        let full = self.lines.len() >= self.cap;
        if full {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back(line);
        full
    }

    /// The oldest line, with the drops that happened since the last one taken.
    pub fn pop(&mut self) -> Option<Fed<T>> {
        let line = self.lines.pop_front()?;
        Some(Fed { line, dropped: std::mem::take(&mut self.dropped) })
    }

    /// Counts `n` lines lost after they left the queue (a send that failed), to be reported with
    /// the next one.
    pub fn lose(&mut self, n: u64) {
        self.dropped += n;
    }

    /// Drops and failed sends not yet reported with a line.
    pub fn unreported(&self) -> u64 {
        self.dropped
    }

    /// Empties the queue; how many lines were lost: the ones discarded and the drops not yet reported.
    pub fn abandon(&mut self) -> u64 {
        let lost = self.lines.len() as u64 + std::mem::take(&mut self.dropped);
        self.lines.clear();
        lost
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// The warning a track's lost lines leave in a manifest.
pub fn gap_warning(track: &str) -> String {
    format!("gap:{track}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abandoning_counts_the_lines_and_the_unreported_drops() {
        let mut q = FeedQueue::new(2);
        for n in 0..5 {
            q.push(n);
        }
        assert_eq!(q.abandon(), 5, "two held and three dropped");
        assert!(q.is_empty());
        assert_eq!(q.abandon(), 0);
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_says_how_many() {
        let mut q = FeedQueue::new(3);
        let pushed: Vec<bool> = (0..5u8).map(|i| q.push(vec![i])).collect();
        q.lose(1);
        assert_eq!(pushed, [false, false, false, true, true]);
        assert_eq!(q.len(), 3);
        assert_eq!(
            q.pop(),
            Some(Fed { line: vec![2], dropped: 3 }),
            "the two oldest went and one send failed, and the first line out says so"
        );
        assert_eq!(q.pop(), Some(Fed { line: vec![3], dropped: 0 }));
        assert_eq!(q.pop(), Some(Fed { line: vec![4], dropped: 0 }));
        assert_eq!(q.pop(), None);
        assert_eq!(gap_warning("events"), "gap:events");
    }

    #[test]
    fn a_queue_never_holds_less_than_one() {
        let mut q = FeedQueue::new(0);
        q.push(vec![1]);
        assert!(q.push(vec![2]));
        assert_eq!(q.pop(), Some(Fed { line: vec![2], dropped: 1 }));
    }
}
