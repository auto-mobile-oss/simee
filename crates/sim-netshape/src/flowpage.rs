//! What a `network_flows` read says about the flow ring: where the log starts, how many flows
//! fell out of it before the caller's cursor, and which flows a host or process filter keeps.
//! Pure, so the ring's arithmetic is tested without a proxy.

use crate::proxy::Flow;

/// The seqs a flow ring holds: `first` is the oldest still logged, `next` the one the next flow
/// will take (so the newest logged is `next - 1`). An empty ring has `first == next`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub first: u64,
    pub next: u64,
}

/// What a lookup by seq finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The flow is in the ring.
    Held,
    /// The flow was logged and has since fallen out of the ring.
    Dropped,
    /// No flow has this seq yet (0 is never one).
    NotYet,
}

impl Window {
    /// How many flows after `since` fell out of the ring unseen: the seqs from `since + 1` up to
    /// the oldest one still held.
    pub fn dropped_since(&self, since: u64) -> u64 {
        self.first.saturating_sub(since.saturating_add(1))
    }

    /// Whether `seq` is in the ring, was dropped from it, or is not logged yet.
    pub fn lookup(&self, seq: u64) -> Lookup {
        if seq == 0 || seq >= self.next {
            Lookup::NotYet
        } else if seq < self.first {
            Lookup::Dropped
        } else {
            Lookup::Held
        }
    }

    /// The error for a `seq` that is not in the ring, or `None` when it is.
    pub fn missing(&self, seq: u64) -> Option<String> {
        match self.lookup(seq) {
            Lookup::Held => None,
            Lookup::Dropped => Some(format!(
                "flow {seq} was dropped: the log keeps the newest flows and now starts at seq {} (network_flows without seq lists them)",
                self.first
            )),
            Lookup::NotYet if self.next <= 1 => Some(format!("no flow {seq}: nothing is logged yet")),
            Lookup::NotYet => Some(format!("no flow {seq} yet: the newest is seq {}", self.next - 1)),
        }
    }
}

/// Which listed flows to keep: `host` matches a flow's host exactly or as a parent domain
/// (`example.com` keeps `api.example.com`), `process` a process name that contains it, both
/// ignoring case. An unset field keeps everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub host: Option<String>,
    pub process: Option<String>,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.host.is_none() && self.process.is_none()
    }

    pub fn keeps(&self, f: &Flow) -> bool {
        let host_ok = self.host.as_ref().is_none_or(|want| {
            let (h, w) = (f.host.to_ascii_lowercase(), want.to_ascii_lowercase());
            h == w || h.strip_suffix(&w).is_some_and(|rest| rest.ends_with('.'))
        });
        let process_ok = self
            .process
            .as_ref()
            .is_none_or(|want| f.process.as_ref().is_some_and(|p| p.to_ascii_lowercase().contains(&want.to_ascii_lowercase())));
        host_ok && process_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(host: &str, process: Option<&str>) -> Flow {
        Flow { host: host.into(), process: process.map(str::to_owned), ..Flow::default() }
    }

    #[test]
    fn drops_are_the_seqs_between_the_cursor_and_the_oldest_held() {
        let w = Window { first: 101, next: 601 };
        assert_eq!(w.dropped_since(0), 100);
        assert_eq!(w.dropped_since(60), 40);
        assert_eq!(w.dropped_since(100), 0);
        assert_eq!(w.dropped_since(400), 0);
        assert_eq!(w.dropped_since(u64::MAX), 0);
        assert_eq!(Window { first: 1, next: 1 }.dropped_since(0), 0);
    }

    #[test]
    fn a_seq_is_held_dropped_or_not_yet() {
        let w = Window { first: 101, next: 601 };
        assert_eq!(w.lookup(100), Lookup::Dropped);
        assert_eq!(w.lookup(101), Lookup::Held);
        assert_eq!(w.lookup(600), Lookup::Held);
        assert_eq!(w.lookup(601), Lookup::NotYet);
        assert_eq!(w.lookup(0), Lookup::NotYet);
        assert_eq!(w.missing(300), None);
        assert!(w.missing(5).is_some_and(|e| e.contains("dropped") && e.contains("101")));
        assert!(w.missing(700).is_some_and(|e| e.contains("yet") && e.contains("600")));
        assert!(Window { first: 1, next: 1 }.missing(1).is_some_and(|e| e.contains("nothing is logged")));
    }

    #[test]
    fn the_host_filter_matches_the_host_and_its_subdomains() {
        let f = Filter { host: Some("Example.com".into()), process: None };
        assert!(f.keeps(&flow("example.com", None)));
        assert!(f.keeps(&flow("API.example.com", None)));
        assert!(!f.keeps(&flow("badexample.com", None)));
        assert!(!f.keeps(&flow("example.org", None)));
    }

    #[test]
    fn the_process_filter_needs_a_named_process() {
        let f = Filter { host: None, process: Some("safari".into()) };
        assert!(f.keeps(&flow("a.test", Some("MobileSafari"))));
        assert!(!f.keeps(&flow("a.test", Some("nsurlsessiond"))));
        assert!(!f.keeps(&flow("a.test", None)));
        assert!(Filter::default().keeps(&flow("a.test", None)));
        assert!(Filter::default().is_empty() && !f.is_empty());
    }
}
