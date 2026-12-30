//! Reading a tap's target again until it holds still (#4561): AutoMobile's pre-tap stability
//! (`androidStableTapTarget.ts`, `androidPreTapStablePolicy.ts`), over a [`Reader`] (a device's
//! observe frames and clock) so a test drives it with a fake.
//!
//! The loop follows AutoMobile's:
//!
//! - **Stable** is two reads in a row whose resolved node (the clickable owner a tap reaches)
//!   has every edge within [`BOUNDS_EPSILON_PX`] of the read before. The step's own observe is
//!   the first look and is never one of the two: it only says which node was meant.
//! - **The same node.** When that first look found a node with an id and a later read finds one
//!   with another, the loop stops with [`Failure::Stale`]: the screen changed under the step.
//! - **A read that finds nothing**, or only a node that a window covers, starts the count over.
//!   The tap point is read off the frame that made the node stable, so the visible part and the
//!   covered-window checks are those of that frame.
//! - **Budget.** Polling goes on until both [`MIN_POLLS`] reads and [`BUDGET_MS`] of read time are
//!   spent (not either alone: a slow device would get too few reads, a fast one too little time).
//!   A frame showing a progress bar or shimmer raises them to [`LOADING_MIN_POLLS`] and
//!   [`LOADING_BUDGET_MS`]. At the deadline a run of agreeing reads may finish, at most
//!   [`REQUIRED`] more reads. [`MAX_ITERATIONS`] guards a clock that stands still.
//! - **A read that fails** (the accessibility service not answering) waits [`NO_FRAME_DELAY_MS`],
//!   counts neither time nor a poll, and ends the loop at [`MAX_NO_FRAME`] in a row.
//! - **Cancel** is checked before every read; nothing has been sent by then.
//!
//! Pure over the [`Reader`]: no I/O, no clock of its own.

use std::sync::LazyLock;

use regex::Regex;
use sim_a11y::Bounds;
use sim_a11y::wire::{Node, ObserveFrame};

use super::{Error, Intent, Query, element_id, resolve};

/// Reads that must agree in a row: AutoMobile's `ANDROID_PRE_TAP_STABLE_MATCHES_STRICT`.
pub const REQUIRED: u32 = 2;
/// How far an edge may move between two reads and still agree, in pixels.
pub const BOUNDS_EPSILON_PX: i32 = 3;
/// Read time the loop spends at least, and reads it makes at least (both must pass).
pub const BUDGET_MS: u64 = 2500;
pub const MIN_POLLS: u32 = 8;
/// The same while a progress bar or shimmer shows.
pub const LOADING_BUDGET_MS: u64 = 10_000;
pub const LOADING_MIN_POLLS: u32 = 32;
/// The longest a read may take once the first has been read (AutoMobile's refresh timeout,
/// `ANDROID_PRE_TAP_REFRESH_TIMEOUT_MS`): the reader applies it, and a read cut is a failed read.
pub const READ_LIMIT_MS: u64 = 800;
/// Pause between two reads.
pub const POLL_DELAY_MS: u64 = 150;
/// Pause after a read that failed.
pub const NO_FRAME_DELAY_MS: u64 = 500;
/// Failed reads in a row that end the loop.
pub const MAX_NO_FRAME: u32 = 12;
/// Loop turns at most, whatever the clock says.
pub const MAX_ITERATIONS: u32 = 1000;

/// The device the loop reads: observe frames and a clock, and whether the run was stopped.
pub trait Reader {
    /// The screen now, within [`READ_LIMIT_MS`]. `Err` is a read that gave no frame.
    fn observe(&mut self) -> Result<ObserveFrame, String>;
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
    /// True once the run was asked to stop.
    fn canceled(&mut self) -> bool;
}

/// Where to tap, once the target held still.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stable {
    /// From the last frame read: the center of the node's visible part.
    pub point: (i64, i64),
    /// Reads that found a frame, the step's own observe not counted.
    pub polls: u32,
}

/// Why the loop gave up. None of them sent anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The run's cancel was seen before a read.
    Canceled,
    /// A later read matched a node with another id than the one the step first found.
    Stale { was: String, now: Option<String> },
    /// The selector can't be used, or names several nodes: reading again won't change that.
    Selector(Error),
    /// [`MAX_NO_FRAME`] reads in a row gave no frame; `last` is the error of the last.
    NoFrames { count: u32, last: String },
    /// The budget ran out without two reads agreeing: the target never held still, or was gone.
    /// `last` says why the last read had no node to tap, when it had none (what covers it).
    Unstable { polls: u32, last: Option<String> },
}

/// Reads the target again until it holds still, starting from `first`, the frame the step already
/// has. See the module's rules.
pub fn wait_stable<R: Reader + ?Sized>(reader: &mut R, query: &Query, first: &ObserveFrame) -> Result<Stable, Failure> {
    let done = poll(reader, query, first);
    // A cancel that came during the last read (or the last pause) ends it `canceled`, whatever that
    // read found: the loop's own answer, a failure or a stable target, is not the step's.
    if reader.canceled() { Err(Failure::Canceled) } else { done }
}

fn poll<R: Reader + ?Sized>(reader: &mut R, query: &Query, first: &ObserveFrame) -> Result<Stable, Failure> {
    let was = resolve(first, query, Intent::Tap).ok().and_then(|f| element_id(f.matched).map(str::to_owned));
    let start = reader.now_ms();
    let mut budget_ms = BUDGET_MS;
    let mut min_polls = MIN_POLLS;
    let mut prev: Option<[i32; 4]> = None;
    let mut streak = 0;
    let mut polls = 0;
    let mut no_frame_ms = 0;
    let mut no_frames = 0;
    let mut grace = REQUIRED;
    let mut last_miss: Option<String> = None;
    let mut turn = 0u32;
    loop {
        turn += 1;
        if turn > MAX_ITERATIONS {
            break;
        }
        let spent = reader.now_ms().saturating_sub(start).saturating_sub(no_frame_ms);
        let exhausted = polls >= min_polls && spent >= budget_ms;
        if turn > 1 && no_frames == 0 && exhausted {
            // A run of agreeing reads may be finished, a bounded number of reads more.
            if streak > 0 && streak < REQUIRED && grace > 0 {
                grace -= 1;
            } else {
                break;
            }
        }
        if reader.canceled() {
            return Err(Failure::Canceled);
        }
        if turn > 1 {
            let recovering = no_frames > 0;
            let delay = if recovering { NO_FRAME_DELAY_MS } else { POLL_DELAY_MS };
            reader.sleep_ms(delay);
            if recovering {
                no_frame_ms += delay;
            }
            if reader.canceled() {
                return Err(Failure::Canceled);
            }
        }
        let read_at = reader.now_ms();
        let frame = match reader.observe() {
            Ok(frame) => frame,
            Err(e) => {
                if reader.canceled() {
                    return Err(Failure::Canceled);
                }
                no_frame_ms += reader.now_ms().saturating_sub(read_at);
                no_frames += 1;
                if no_frames >= MAX_NO_FRAME {
                    return Err(Failure::NoFrames { count: no_frames, last: e });
                }
                streak = 0;
                prev = None;
                continue;
            }
        };
        no_frames = 0;
        polls += 1;
        if budget_ms < LOADING_BUDGET_MS && blocking_loading(&frame) {
            budget_ms = LOADING_BUDGET_MS;
            min_polls = LOADING_MIN_POLLS;
        }
        let found = match resolve(&frame, query, Intent::Tap) {
            Ok(found) => found,
            Err(e @ (Error::Invalid(_) | Error::Ambiguous { .. })) => return Err(Failure::Selector(e)),
            Err(e) => {
                // Gone, or under a window for now: the count starts over.
                last_miss = (!matches!(e, Error::NotFound)).then(|| e.to_string());
                streak = 0;
                prev = None;
                continue;
            }
        };
        if let Some(was) = &was {
            let now = element_id(found.matched);
            if now != Some(was.as_str()) {
                return Err(Failure::Stale { was: was.clone(), now: now.map(str::to_owned) });
            }
        }
        let point = match found.tap_point(&frame) {
            Ok(point) => point,
            Err(why) => {
                last_miss = Some(why);
                streak = 0;
                prev = None;
                continue;
            }
        };
        last_miss = None;
        let b = found.bounds;
        let edges = edges(b);
        streak = if prev.is_some_and(|p| agree(p, edges)) { streak + 1 } else { 1 };
        prev = Some(edges);
        if streak >= REQUIRED {
            return Ok(Stable { point, polls });
        }
    }
    Err(Failure::Unstable { polls, last: last_miss })
}

/// A box's left, top, right and bottom.
fn edges(b: Bounds) -> [i32; 4] {
    [b.x, b.y, b.x.saturating_add(b.width), b.y.saturating_add(b.height)]
}

fn agree(a: [i32; 4], b: [i32; 4]) -> bool {
    a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= BOUNDS_EPSILON_PX)
}

/// Whether two reads found the target in one place, as the loop has it.
pub fn same_place(a: Bounds, b: Bounds) -> bool {
    agree(edges(a), edges(b))
}

static LOADING_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)progress_bar|loading_indicator|progress_indicator|shimmer|content_loading").expect("regex"));
static LOADING_CLASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)ProgressBar$|ProgressIndicator|ShimmerFrameLayout|ContentLoadingProgressBar").expect("regex"));

/// Whether the frame likely shows a blocking loading overlay (a spinner, progress bar or shimmer)
/// that can take list rows away for a moment: AutoMobile's
/// `androidViewHierarchyIndicatesLikelyBlockingLoading`, by resource id or class.
pub fn blocking_loading(frame: &ObserveFrame) -> bool {
    let shows = |n: &Node| {
        let text = |k: &str| n.native.get(k).and_then(|v| v.as_str()).unwrap_or("");
        LOADING_ID.is_match(text("resource-id")) || LOADING_CLASS.is_match(text("class"))
    };
    frame.windows.iter().filter_map(|w| w.root.as_ref()).any(|root| root.walk().into_iter().any(shows))
}

#[cfg(test)]
#[path = "stable_tap_tests.rs"]
mod tests;
