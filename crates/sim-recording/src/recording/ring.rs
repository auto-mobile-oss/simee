//! The always-on ring (#1049; design: docs/design/record-playback.md section 4, "The always-on
//! ring"): the last `window` of a device in memory, saved on demand.
//!
//! A [`Ring`] holds sealed video segments (`Arc<[u8]>`, each starting at an IDR, about 2 s) with
//! the init segment each one needs, and a [`RingSink`] per track (events, log lines, flows, perf
//! samples) trimmed to the same window. It evicts whole segments from the front while the window
//! spans more than its seconds plus one segment, or while what it holds is over its byte budget
//! (default [`DEFAULT_BUDGET`] per device, video plus tracks); a window therefore always starts at
//! a keyframe, and what is resident is over the budget by at most the one segment it never drops.
//!
//! Times are nanoseconds on the ring's own clock (from when it was armed). [`Ring::snapshot`]
//! clones the segments' `Arc`s and the tracks' lines (no video byte is copied), so the caller
//! holds its lock for a moment and writes the save without it; [`rebase_line`] moves a track line
//! onto the saved recording's clock, whose origin is the oldest retained segment's start.
//!
//! Pure: no I/O, no clock of its own (the caller passes every time), tested on made-up times.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::SEGMENT_NS;
use super::track::{RingSink, TrackSink};

/// A ring's byte budget when `record_ring` names none: video plus tracks, per device.
pub const DEFAULT_BUDGET: u64 = 48 << 20;
/// The shortest and longest window `record_ring {seconds}` arms.
pub const MIN_SECONDS: u64 = 5;
pub const MAX_SECONDS: u64 = 600;
/// The smallest byte budget: a few segments of an idle screen.
pub const MIN_BUDGET: u64 = 1 << 20;
/// What one track may hold, as a share of the budget: four tracks hold at most half of it.
const TRACK_SHARE: u64 = 8;

/// A track the ring keeps beside the video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Track {
    Events,
    Logs,
    Network,
    Perf,
}

impl Track {
    pub const ALL: [Track; 4] = [Track::Events, Track::Logs, Track::Network, Track::Perf];

    /// The name `record_feed` and the manifest use.
    pub fn name(self) -> &'static str {
        match self {
            Track::Events => "events",
            Track::Logs => "logs",
            Track::Network => "network",
            Track::Perf => "perf",
        }
    }

    pub fn parse(name: &str) -> Option<Track> {
        Track::ALL.into_iter().find(|t| t.name() == name)
    }

    fn slot(self) -> usize {
        self as usize
    }
}

/// One sealed video segment: a `moof`+`mdat` whose first sample is an IDR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The first sample's time (the ring's clock).
    pub t_ns: u64,
    /// Where it ends: the next segment's first sample, or the last sample's own span.
    pub end_ns: u64,
    /// Every IDR in it; the first is `t_ns`.
    pub idr_t_ns: Vec<u64>,
    pub samples: u32,
    pub media: Arc<[u8]>,
    /// The init segment it needs. Segments share one `Arc` until the encoder's SPS or PPS change.
    pub init: Arc<[u8]>,
}

/// Why [`Ring::push`] refused a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushError {
    /// Its first sample isn't an IDR: a window that started there would start mid-GOP.
    NotAtIdr { t_ns: u64 },
    /// It starts before the newest segment held.
    OutOfOrder { t_ns: u64, newest_t_ns: u64 },
}

impl fmt::Display for PushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PushError::NotAtIdr { t_ns } => write!(f, "the segment at {t_ns} ns doesn't start at an IDR"),
            PushError::OutOfOrder { t_ns, newest_t_ns } => {
                write!(f, "the segment at {t_ns} ns starts before the newest one held ({newest_t_ns} ns)")
            }
        }
    }
}

impl std::error::Error for PushError {}

/// The last `window` of video and tracks, in at most `budget` bytes (plus one segment).
pub struct Ring {
    window_ns: u64,
    budget: u64,
    segments: VecDeque<Segment>,
    video_bytes: u64,
    tracks: [RingSink; 4],
    evicted: u64,
}

/// A track's lines, `(t_ns, line)` in order.
pub type Lines = Vec<(i64, Vec<u8>)>;

/// What [`Ring::snapshot`] took: the segments of the window asked for and every track line held.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub segments: Vec<Segment>,
    /// Per track, its lines `(t_ns, line)` in order, on the ring's clock.
    pub tracks: Vec<(Track, Lines)>,
}

impl Snapshot {
    /// The first segment's start: the saved recording's origin on the ring's clock.
    pub fn t0_ns(&self) -> u64 {
        self.segments.first().map_or(0, |s| s.t_ns)
    }

    /// The last segment's end.
    pub fn t1_ns(&self) -> u64 {
        self.segments.last().map_or(0, |s| s.end_ns)
    }

    pub fn video_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.media.len() as u64).sum()
    }
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

fn track_age(window_ns: u64) -> Duration {
    Duration::from_nanos(window_ns.saturating_add(SEGMENT_NS))
}

fn track_bytes(budget: u64) -> usize {
    usize::try_from(budget / TRACK_SHARE).unwrap_or(usize::MAX)
}

impl Ring {
    pub fn new(window: Duration, budget: u64) -> Ring {
        let window_ns = nanos(window);
        let sink = || RingSink::new(track_age(window_ns), track_bytes(budget));
        Ring { window_ns, budget, segments: VecDeque::new(), video_bytes: 0, tracks: [sink(), sink(), sink(), sink()], evicted: 0 }
    }

    pub fn window(&self) -> Duration {
        Duration::from_nanos(self.window_ns)
    }

    pub fn budget(&self) -> u64 {
        self.budget
    }

    /// Changes the window and the budget, evicting what no longer fits now.
    pub fn resize(&mut self, window: Duration, budget: u64) {
        self.window_ns = nanos(window);
        self.budget = budget;
        for t in &mut self.tracks {
            t.resize(track_age(self.window_ns), track_bytes(budget));
        }
        self.trim();
    }

    /// Adds a sealed segment at the back, then evicts from the front what the window or the
    /// budget no longer holds.
    pub fn push(&mut self, segment: Segment) -> Result<(), PushError> {
        if segment.idr_t_ns.first() != Some(&segment.t_ns) {
            return Err(PushError::NotAtIdr { t_ns: segment.t_ns });
        }
        if let Some(newest) = self.segments.back()
            && segment.t_ns < newest.t_ns
        {
            return Err(PushError::OutOfOrder { t_ns: segment.t_ns, newest_t_ns: newest.t_ns });
        }
        self.video_bytes += segment.media.len() as u64;
        self.segments.push_back(segment);
        self.trim();
        Ok(())
    }

    /// Appends a track line (a JSON object with `t` first) kept by `t_ns`: the line's `t`, or for a
    /// flow (written once it ends) its end, so a long flow stays while it is in the window.
    pub fn append(&mut self, track: Track, t_ns: i64, line: &[u8]) {
        self.tracks[track.slot()].append(t_ns, line);
        self.trim();
    }

    /// The ring's clock has reached `now_ns`: a quiet track's old lines go too.
    pub fn advance(&mut self, now_ns: i64) {
        for t in &mut self.tracks {
            t.advance(now_ns);
        }
    }

    /// Bytes held: segments, the init segments they need (each once), and the tracks' lines.
    pub fn bytes(&self) -> u64 {
        self.video_bytes + self.init_bytes() + self.tracks.iter().map(|t| t.bytes() as u64).sum::<u64>()
    }

    fn init_bytes(&self) -> u64 {
        let mut last: Option<&Arc<[u8]>> = None;
        let mut sum = 0;
        for s in &self.segments {
            if !last.is_some_and(|l| Arc::ptr_eq(l, &s.init)) {
                sum += s.init.len() as u64;
                last = Some(&s.init);
            }
        }
        sum
    }

    /// Segments held.
    pub fn segments(&self) -> usize {
        self.segments.len()
    }

    /// Segments evicted since the ring was made.
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Lines held in `track`.
    pub fn lines(&self, track: Track) -> usize {
        self.tracks[track.slot()].lines()
    }

    /// The oldest segment's start and the newest one's end.
    pub fn span(&self) -> Option<(u64, u64)> {
        Some((self.segments.front()?.t_ns, self.segments.back()?.end_ns))
    }

    fn trim(&mut self) {
        // The newest segment always stays: the budget is over by at most it.
        while self.segments.len() > 1 {
            let (Some(front), Some(back)) = (self.segments.front(), self.segments.back()) else { break };
            let span = back.end_ns.saturating_sub(front.t_ns);
            if span <= self.window_ns.saturating_add(SEGMENT_NS) && self.bytes() <= self.budget {
                break;
            }
            if let Some(gone) = self.segments.pop_front() {
                self.video_bytes -= gone.media.len() as u64;
                self.evicted += 1;
            }
        }
    }

    /// The last `seconds` (the whole window when `None`): the segments from the newest one that
    /// starts at or before `seconds` from the end, and every track line held. `None` when no
    /// segment is held yet.
    pub fn snapshot(&self, seconds: Option<Duration>) -> Option<Snapshot> {
        let (_, t1) = self.span()?;
        let first = match seconds {
            None => 0,
            Some(s) => {
                let from = t1.saturating_sub(nanos(s));
                self.segments.iter().rposition(|seg| seg.t_ns <= from).unwrap_or(0)
            }
        };
        let segments = self.segments.iter().skip(first).cloned().collect();
        let tracks =
            Track::ALL.into_iter().map(|t| (t, self.tracks[t.slot()].iter().map(|(at, line)| (at, line.to_vec())).collect())).collect();
        Some(Snapshot { segments, tracks })
    }
}

/// Splits `{"t":<int>` off the front of `line`: the value and the rest after it.
fn leading_int<'a>(line: &'a [u8], key: &[u8]) -> Option<(i64, &'a [u8])> {
    let rest = line.strip_prefix(key)?;
    let sign = usize::from(rest.first() == Some(&b'-'));
    let digits = sign + rest[sign..].iter().take_while(|b| b.is_ascii_digit()).count();
    let value = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
    Some((value, &rest[digits..]))
}

/// `line` (a track line: `{"t":…` first, and for a flow `,"end":…` next) on a clock whose origin is
/// `origin_ns` of the line's clock, and up to `until_ns`: its new `t` and text. A line before the
/// origin is dropped, except a flow still open at it, which starts at 0 and is marked
/// `"clipped":true`; a line after `until_ns` is dropped. `None` for a dropped line or one that
/// doesn't start with `{"t":`.
pub fn rebase_line(line: &[u8], origin_ns: i64, until_ns: i64) -> Option<(i64, Vec<u8>)> {
    let (t, rest) = leading_int(line, b"{\"t\":")?;
    let end = leading_int(rest, b",\"end\":");
    if t > until_ns {
        return None;
    }
    let mut out = Vec::with_capacity(line.len() + 16);
    match end {
        Some((end, after)) => {
            if end < origin_ns {
                return None;
            }
            let clipped = t < origin_ns;
            let t = (t - origin_ns).max(0);
            out.extend_from_slice(format!("{{\"t\":{t},\"end\":{}", end - origin_ns).as_bytes());
            if clipped && !after.windows(10).any(|w| w == b"\"clipped\":") {
                out.extend_from_slice(b",\"clipped\":true");
            }
            out.extend_from_slice(after);
            Some((t, out))
        }
        None => {
            if t < origin_ns {
                return None;
            }
            out.extend_from_slice(format!("{{\"t\":{}", t - origin_ns).as_bytes());
            out.extend_from_slice(rest);
            Some((t - origin_ns, out))
        }
    }
}

#[cfg(test)]
mod tests;
