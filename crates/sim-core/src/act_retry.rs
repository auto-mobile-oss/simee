//! What a tap's `retry_if_no_change` does once the tap is sent (#4639), as AutoMobile's
//! `retryIfNoChange` does (`androidGhostTapRetry.ts`, `tapGhostRetryProbe.ts`,
//! `TapGestureDispatcher.ts`): the one place the rules live, for a single tap (`sim-api`'s
//! `act_around`) and for `plan_run`'s double tap, which retries the pair. The caller sends; this
//! decides, over a [`TapIo`] that is the device or a test's fake with its own clock.
//!
//! - One read, [`act_settle::RETRY_AFTER_MS`] after the tap (`androidGhostTapRetry.ts:11,29`),
//!   with [`READ_LIMIT_MS`] to answer (`:12,33`). It is judged against the fingerprint taken
//!   before (`:51-60`): changed means no retry, and so does a read that failed, ran out or can't be
//!   fingerprinted (`tapGhostRetryProbe.ts:50-60`). Whether the screen is still changing later
//!   doesn't matter: a screen that changes 400 ms after the tap is unchanged here, as there.
//! - An unchanged tree is tapped once more, [`act_settle::PRE_RETRY_DELAY_MS`] later
//!   (`TapGestureDispatcher.ts:597`), never twice. An unchanged tree means the point is still on
//!   the element; a target that went has changed the tree and so isn't retried.
//! - Android XR: AutoMobile skips the retry there because its XR taps are node clicks (`tapGhostRetryProbe.ts:34-39`).
//!   simee's taps on an XR device are touches (the display socket, or `adb input`), never node clicks, so an
//!   unchanged tree does mean the touch missed and the retry applies.
//! - A cancel at any point after the tap sends nothing more, and says the tap was sent.
//! - With `wait_settled`, the wait comes after the last tap sent. When the tap isn't retried, the
//!   judging read is the wait's first read (no lead: it is already [`act_settle::RETRY_AFTER_MS`]
//!   after the tap), so the wait costs what it did when it also judged; after a retry it starts
//!   over with its own lead. A judging read that failed or ran out (not a frame it couldn't
//!   fingerprint) doesn't end the wait (#4657): the wait reads on its own inside its own `timeout_ms`,
//!   which that read's time is part of, and `error` says the judging read didn't finish.

use std::cell::RefCell;

use serde_json::{Value, json};

use crate::a11y::wire::ObserveFrame;
use crate::act_settle::{self, Judgment, Options, Outcome, PRE_RETRY_DELAY_MS, RETRY_AFTER_MS, Snapshot};

/// The pause between the two taps of a double tap, from the end of the first to the start of the second.
/// Android's `GestureDetector` takes a second down less than 40 ms after the first up for another
/// single tap (`ViewConfiguration.getDoubleTapMinTime`) and none after 300 ms; AutoMobile spaces them
/// 200 ms start to start (`tapAtGesture.ts:8`, `DOUBLE_TAP_GAP_MS`), simee 100 ms up to down.
pub const DOUBLE_TAP_GAP_MS: u64 = 100;

/// What is left to wait before the second tap of a double tap, `since_first_ms` after the first one
/// ended: nothing when the gap has already passed (a slow first call or a lookup between them), so the
/// second tap never lands past the 300 ms window because of the wait.
pub fn double_tap_wait_ms(since_first_ms: u64) -> u64 {
    DOUBLE_TAP_GAP_MS.saturating_sub(since_first_ms)
}

/// How long the judging read may take (`POST_TAP_REFRESH_TIMEOUT_MS`, `androidGhostTapRetry.ts:12`).
pub const READ_LIMIT_MS: u64 = 1500;

/// Time, so a test runs on a clock it moves.
pub trait Clock {
    /// Milliseconds on a monotonic clock.
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
}

/// The device side of a retry.
pub trait TapIo: Clock {
    /// One read of the tree. `limit_ms` is how long it may take (`None`: the reader's own limit);
    /// a read that runs out is an `Err`.
    fn read(&mut self, limit_ms: Option<u64>) -> Result<Value, String>;
    /// Whether the caller's cancel has been asked for.
    fn canceled(&mut self) -> bool;
    /// Sends the tap again (a double tap: both taps, nothing between them).
    fn resend(&mut self) -> Result<(), String>;
}

/// What the retry did.
#[derive(Debug, PartialEq)]
pub struct Retry {
    pub judged: Judgment,
    /// The tap was sent again (even when that failed: `error` says).
    pub retried: bool,
    /// Why the second tap failed, or that a cancel stopped it.
    pub error: Option<String>,
    /// The wait after the last tap sent, when `wait_settled` asked for one.
    pub settled: Option<Outcome>,
    /// From just after the tap to the end, on the caller's clock.
    pub waited_ms: u64,
}

impl Retry {
    /// The result's `retry {judged, retried, error?}`.
    pub fn to_json(&self) -> Value {
        let judged = match self.judged {
            Judgment::Changed => "changed",
            Judgment::Unchanged => "unchanged",
            Judgment::Unavailable => "unavailable",
        };
        let mut out = json!({"judged": judged, "retried": self.retried});
        if let Some(e) = &self.error {
            out["error"] = json!(e);
        }
        out
    }
}

/// One frame as a fingerprint, `None` when it isn't a frame.
pub fn fingerprint_of(frame: &Value) -> Option<u64> {
    ObserveFrame::from_value(frame).ok().map(|f| fingerprint_of_frame(&f))
}

/// A typed frame as the fingerprint [`fingerprint_of`] gives its JSON: the one place that says how a
/// tap is judged, so a frame found earlier and the judging read are compared like with like.
pub fn fingerprint_of_frame(frame: &ObserveFrame) -> u64 {
    Snapshot::of(frame).fingerprint()
}

/// Reads until the tree holds still, taking `first` as the first read when there is one.
fn settle(io: &mut dyn TapIo, options: Options, first: Option<Result<Value, String>>) -> Outcome {
    let io = RefCell::new(io);
    let mut first = first;
    act_settle::wait(
        options,
        || first.take().unwrap_or_else(|| io.borrow_mut().read(None)),
        || io.borrow_mut().now_ms(),
        |ms| io.borrow_mut().sleep_ms(ms),
    )
}

/// The wait after a judging read that failed (#4657): no lead (the read was already
/// [`RETRY_AFTER_MS`] after the tap), `spent_ms` (what that read took) counted against
/// `options.timeout_ms`, and every read of the wait cut at what is left of it, so the wait never
/// runs longer than the caller allowed. With nothing left it reads no more and says why.
fn settle_after_cut(io: &mut dyn TapIo, options: Options, spent_ms: u64, why: &str) -> Outcome {
    let left = options.timeout_ms.saturating_sub(spent_ms);
    if left == 0 {
        return Outcome {
            settled: false,
            polls: 0,
            waited_ms: 0,
            volatile_nodes: 0,
            unsettled_by: Vec::new(),
            frame: None,
            error: Some(why.to_owned()),
            fingerprint: None,
        };
    }
    let io = RefCell::new(io);
    let started = io.borrow_mut().now_ms();
    act_settle::wait(
        Options { lead_ms: 0, timeout_ms: left, ..options },
        || {
            let mut io = io.borrow_mut();
            let remaining = left.saturating_sub(io.now_ms().saturating_sub(started)).max(1);
            io.read(Some(remaining))
        },
        || io.borrow_mut().now_ms(),
        |ms| io.borrow_mut().sleep_ms(ms),
    )
}

/// Judges the tap just sent against `before` (the fingerprint of the tree it was aimed at) and
/// taps once more when nothing changed. `settle_options` is the wait after the last tap, if asked.
pub fn after_tap(before: Option<u64>, settle_options: Option<Options>, io: &mut dyn TapIo) -> Retry {
    let started = io.now_ms();
    let mut out = Retry { judged: Judgment::Unavailable, retried: false, error: None, settled: None, waited_ms: 0 };
    let stopped = "canceled: the tap was sent, nothing more was";
    io.sleep_ms(RETRY_AFTER_MS);
    if io.canceled() {
        out.error = Some(stopped.into());
    } else {
        let judging_from = io.now_ms();
        let read = io.read(Some(READ_LIMIT_MS));
        out.judged = act_settle::judge(before, read.as_ref().ok().and_then(fingerprint_of));
        if out.judged != Judgment::Unchanged {
            out.settled = match (&read, settle_options) {
                (Err(e), Some(o)) => {
                    // A read that was only slow doesn't end the wait the caller asked for (#4657): the wait
                    // reads on its own, inside its own timeout, which the judging read's time is part of.
                    out.error = Some(format!("the judging read didn't finish: {e}"));
                    let spent = io.now_ms().saturating_sub(judging_from);
                    Some(settle_after_cut(io, o, spent, e))
                }
                (Err(e), None) => {
                    out.error = Some(format!("the judging read didn't finish: {e}"));
                    None
                }
                (Ok(_), o) => o.map(|o| settle(io, Options { lead_ms: 0, ..o }, Some(read))),
            };
        } else if io.canceled() {
            out.error = Some(stopped.into());
        } else {
            io.sleep_ms(PRE_RETRY_DELAY_MS);
            if io.canceled() {
                out.error = Some(stopped.into());
            } else {
                out.retried = true;
                out.error = io.resend().err();
                out.settled = settle_options.map(|o| settle(io, o, None));
            }
        }
    }
    out.waited_ms = io.now_ms().saturating_sub(started);
    out
}

#[cfg(test)]
#[path = "act_retry_tests.rs"]
mod tests;
