//! The event log as a cursor feed (#3337): what `sdk_events` answers from one or more bundles' rings.
//!
//! Pure. The cursor is opaque to callers: the log's generation (a host that started over has a new
//! one, and its old cursors are refused) and, per bundle, the ring cursor to read from. Events of
//! several bundles merge in arrival order by the stamp each batch got from the host.

use std::collections::BTreeMap;
use std::fmt;

use super::Event;
use super::ring::Read;

/// The kinds `sdk_events` serves, as its `kinds` filter names them. `custom` is every event type
/// that isn't one of the others; the kinds a host reads itself (`DROPPED_KINDS`) never appear.
pub const KINDS: [&str; 8] = ["navigation", "interaction", "handled_exception", "crash", "anr", "hang", "notification_action", "custom"];

/// The most events one answer carries; the cursor says where the rest starts.
pub const MAX_PAGE: usize = 1000;

/// Why a cursor or a filter was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Not a cursor this feed made.
    Malformed(String),
    /// A cursor of an older log: the host started over since.
    Stale { have: String, now: String },
    /// A `kinds` entry that isn't one of [`KINDS`].
    Kind(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(c) => write!(f, "`{c}` isn't a cursor of sdk_events: call again without `cursor` to start"),
            Self::Stale { have, now } => write!(
                f,
                "the cursor is from an older log (generation {have}, now {now}): the device's SDK channel started over, so call \
                 again without `cursor` to read what the new log holds"
            ),
            Self::Kind(k) => write!(f, "`{k}` isn't an event kind: use {}", KINDS.join(", ")),
        }
    }
}

impl std::error::Error for Refused {}

/// Validate a `kinds` filter. Empty means every kind.
pub fn parse_kinds<S: AsRef<str>>(kinds: &[S]) -> Result<Vec<&'static str>, Refused> {
    kinds.iter().map(|k| KINDS.iter().copied().find(|c| *c == k.as_ref()).ok_or_else(|| Refused::Kind(k.as_ref().to_owned()))).collect()
}

/// The kind an event is served as; `None` for the kinds a host drops.
pub fn kind_of(event: &Event) -> Option<&'static str> {
    match event {
        Event::Dropped { .. } => None,
        other => Some(other.kind().and_then(|k| KINDS.iter().copied().find(|c| *c == k && *c != "custom")).unwrap_or("custom")),
    }
}

/// Where a reader is in the logs of one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    generation: String,
    at: BTreeMap<String, u64>,
}

fn escape(s: &str) -> String {
    s.replace('%', "%25").replace('~', "%7E").replace('=', "%3D")
}

fn unescape(s: &str) -> String {
    s.replace("%3D", "=").replace("%7E", "~").replace("%25", "%")
}

impl Cursor {
    /// A reader at the start of every log of `generation`.
    pub fn start(generation: &str) -> Self {
        Self { generation: generation.to_owned(), at: BTreeMap::new() }
    }

    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Where to read `bundle` from: 0 (the oldest kept) for one the cursor hasn't seen.
    pub fn position(&self, bundle: &str) -> u64 {
        self.at.get(bundle).copied().unwrap_or(0)
    }

    pub fn set(&mut self, bundle: &str, position: u64) {
        self.at.insert(bundle.to_owned(), position);
    }

    pub fn encode(&self) -> String {
        let mut out = self.generation.clone();
        for (bundle, n) in &self.at {
            out.push('~');
            out.push_str(&escape(bundle));
            out.push('=');
            out.push_str(&n.to_string());
        }
        out
    }

    /// Read a cursor, refusing one of another generation than `generation`.
    pub fn decode(text: &str, generation: &str) -> Result<Self, Refused> {
        let bad = || Refused::Malformed(text.to_owned());
        let mut parts = text.split('~');
        let have = parts.next().filter(|g| !g.is_empty()).ok_or_else(bad)?;
        let mut at = BTreeMap::new();
        for part in parts {
            let (bundle, n) = part.split_once('=').ok_or_else(bad)?;
            at.insert(unescape(bundle), n.parse().map_err(|_| bad())?);
        }
        if have != generation {
            return Err(Refused::Stale { have: have.to_owned(), now: generation.to_owned() });
        }
        Ok(Self { generation: have.to_owned(), at })
    }
}

/// One event of an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub bundle_id: String,
    pub kind: &'static str,
    /// The event's cursor in its bundle's ring.
    pub seq: u64,
    pub event: Event,
}

/// What one read of the feed returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub events: Vec<Item>,
    pub cursor: Cursor,
    /// Events the rings evicted before the reader got to them.
    pub dropped: u64,
}

/// Merge `reads` (each bundle's ring read from the cursor's position for it) into one page: events
/// of `kinds` (all when empty), oldest arrival first, at most `limit`. Everything scanned past the
/// last event returned counts as seen only for a bundle with nothing left over, so a cut page
/// never skips an event.
pub fn page(from: &Cursor, reads: Vec<(String, Read)>, kinds: &[&str], limit: usize) -> Page {
    let mut cursor = from.clone();
    let mut dropped = 0;
    let mut scanned: Vec<(u64, String, u64, &'static str, Event)> = Vec::new();
    // Each bundle's position once everything it returned is taken.
    let mut ends: BTreeMap<String, u64> = BTreeMap::new();
    for (bundle, read) in reads {
        dropped += read.dropped;
        let first = read.events.first().map_or(read.next, |(c, _)| *c);
        cursor.set(&bundle, first);
        ends.insert(bundle.clone(), read.next);
        for ((seq, event), stamp) in read.events.into_iter().zip(read.stamps) {
            if let Some(kind) = kind_of(&event) {
                scanned.push((stamp, bundle.clone(), seq, kind, event));
            }
        }
    }
    scanned.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
    let mut events = Vec::new();
    let mut cut = false;
    for (_, bundle, seq, kind, event) in scanned {
        if kinds.is_empty() || kinds.contains(&kind) {
            if events.len() == limit {
                cut = true;
                break;
            }
            events.push(Item { bundle_id: bundle.clone(), kind, seq, event });
        }
        cursor.set(&bundle, seq + 1);
    }
    if !cut {
        for (bundle, end) in ends {
            cursor.set(&bundle, end);
        }
    }
    Page { events, cursor, dropped }
}

#[cfg(test)]
mod tests;
