//! A `doubleTap`'s retry (#4639): the step's two `tap` calls are one gesture, so with the retry on
//! (`ensureTap` or `retryIfNoChange` on the step, or `retry_if_no_change` on the call) the runner
//! judges the pair, not one tap of it, and sends the whole pair again when nothing changed.
//! `tap`'s own retry sends one tap, so neither call carries the key; this module is
//! `sim_core::act_retry` over the run's reads, clock and cancel:
//!
//! - Before the pair: the fingerprint of the frame the first tap's element was found in (#4649), or one
//!   read when the lookup left none: what the pair is judged against.
//! - Between the two taps: the second element read as always, and a pause so that the second tap
//!   comes [`act_retry::DOUBLE_TAP_GAP_MS`] after the first one ended (#4655: Android's
//!   `GestureDetector` takes a second down under 40 ms after the first up for another single tap),
//!   less what has passed already, on the run's clock and cancel. The wait after the pair (`wait_settled`) is not asked of the second tap, which would settle before
//!   the pair is judged, but run after the last pair sent.
//! - After the second tap: the judging read 300 ms later, within 1.5 s, and an unchanged tree has
//!   both taps sent again at the points they went to, the same gap between them and nothing else. A failed first tap, a failed second tap, a failed or cut read, and a cancel are
//!   never retried.

use sim_core::act_retry::{self, TapIo};
use sim_core::act_settle::Options;

use super::*;

/// What the second tap of a pair needs from the first.
#[derive(Clone)]
pub(super) struct Pair {
    /// The first tap's call, as it was sent.
    first: Map<String, Value>,
    /// The screen before the pair, `None` when it could not be read.
    before: Option<Found>,
    /// The wait after the last tap sent, when the run asks one of its taps.
    settle: Option<Options>,
}

impl Port<'_> {
    /// Called with every call before it is sent: when it is the first tap of a pair that asks for the
    /// retry, takes the key off, reads the screen and keeps what the second tap needs.
    pub(super) fn pair_start(&mut self, method: &str, args: &mut Value) -> Result<(), PortError> {
        let first = method == "tap" && self.neighbors.1.as_deref() == Some("tap") && self.neighbors.0.as_deref() != Some("tap");
        let Value::Object(call) = args else { return Ok(()) };
        if !first {
            return Ok(());
        }
        self.pair = None;
        if self.dispatch.platform() != Some(PlanPlatform::Android) {
            return Ok(());
        }
        // The resolver put the key on the call for an `ensureTap` or `retryIfNoChange` step; the call's own
        // parameter is the run's. Either way `tap` never gets it: it would send one tap again.
        let asked = call.remove("retry_if_no_change").or_else(|| self.around.get("retry_if_no_change").cloned());
        if asked != Some(Value::Bool(true)) {
            return Ok(());
        }
        // The pair is judged against the screen its first element was found in (#4649), as AutoMobile does; when
        // the lookup left none (no element, or a frame that isn't comparable), one read before.
        let before = match self.target.take() {
            Some(found) => Some(found),
            None => self.send_bounded("observe", json!({}), None).ok().as_ref().and_then(Found::of),
        };
        // A cancel that came during the read sends no tap.
        if self.watch.poll() {
            self.stopped_wait = true;
            return Err(PortError::Interrupted(format!("canceled before tap: it was not sent{}", self.sent.earlier())));
        }
        let settle = self.around.get("wait_settled").and_then(|v| Options::parse(Some(v), false).ok().flatten());
        self.pair = Some(Pair { first: call.clone(), before, settle });
        Ok(())
    }

    /// Whether the call is a tap of an Android tap sequence (a double tap), and which of its two.
    fn in_pair(&mut self, method: &str) -> (bool, bool) {
        let android = self.dispatch.platform() == Some(PlanPlatform::Android);
        let before = self.neighbors.0.as_deref() == Some("tap");
        let after = self.neighbors.1.as_deref() == Some("tap");
        (android && method == "tap" && after && !before, android && method == "tap" && before)
    }

    /// Before the second tap of a double tap: waits out what is left of the gap since the first ended
    /// (#4655), and gives way to a cancel (the second tap is then not sent).
    pub(super) fn pair_gap(&mut self, method: &str) -> Result<(), PortError> {
        if !self.in_pair(method).1 {
            return Ok(());
        }
        let Some(end) = self.first_tap_end.take() else { return Ok(()) };
        let wait = act_retry::double_tap_wait_ms(self.clock.now_ms().saturating_sub(end));
        if wait > 0 {
            self.clock.sleep_ms(wait);
        }
        if self.watch.poll() {
            self.stopped_wait = true;
            return Err(PortError::Interrupted(format!("canceled before {method}: it was not sent{}", self.sent.earlier())));
        }
        Ok(())
    }

    /// After the first tap of a double tap answered: when it ended.
    pub(super) fn pair_first_sent(&mut self, method: &str, sent: bool) {
        if sent && self.in_pair(method).0 {
            self.first_tap_end = Some(self.clock.now_ms());
        }
    }

    /// Whether `method` is the second tap of a pair whose first asked for the retry.
    pub(super) fn is_pair_second(&self, method: &str) -> bool {
        method == "tap" && self.neighbors.0.as_deref() == Some("tap") && self.pair.is_some()
    }

    /// The second tap of a pair, and then the judgment, the retry and the wait: one answer.
    pub(super) fn pair_second(&mut self, args: Value) -> Result<Value, String> {
        let Some(pair) = self.pair.clone() else { return self.send_bounded("tap", args, None) };
        let second = args.as_object().cloned().unwrap_or_default();
        let sent = self.send_bounded("tap", args, None);
        let mut result = match sent {
            Ok(r) => r,
            Err(e) => {
                self.pair = None;
                return Err(e);
            }
        };
        let before_stock = pair.before.map(|f| f.stock);
        let mut io = PairIo { port: self, first: pair.first, second, answer: None, before_stock };
        let mut done = act_retry::after_tap(pair.before.map(|f| f.print), pair.settle, &mut io);
        if let Some(again) = io.answer.take() {
            result = again;
        }
        self.pair = None;
        if let Value::Object(o) = &mut result {
            if let Some(settled) = done.settled.take() {
                o.insert("settle".into(), settled.to_json("observe"));
            }
            o.insert("retry".into(), done.to_json());
        }
        Ok(result)
    }
}

/// The pair's retry over the run: the `observe` method for reads, the run's clock and cancel, and
/// the two calls sent again.
struct PairIo<'p, 'a> {
    port: &'p mut Port<'a>,
    first: Map<String, Value>,
    second: Map<String, Value>,
    /// The second tap's answer of the pair sent again.
    answer: Option<Value>,
    /// Until the judging read: the path (`true`: `uiautomator`) of the screen it is compared with.
    before_stock: Option<bool>,
}

impl act_retry::Clock for PairIo<'_, '_> {
    fn now_ms(&mut self) -> u64 {
        self.port.clock.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.port.clock.sleep_ms(ms);
    }
}

impl TapIo for PairIo<'_, '_> {
    fn read(&mut self, limit_ms: Option<u64>) -> Result<Value, String> {
        let port = &mut *self.port;
        let read = match limit_ms {
            Some(ms) => sim_android::ui::with_answer_limit(Duration::from_millis(ms), || port.send_bounded("observe", json!({}), None)),
            None => port.send_bounded("observe", json!({}), None),
        };
        match self.before_stock.take() {
            Some(stock) => read.and_then(|frame| crate::act_around::same_path(frame, stock)),
            None => read,
        }
    }

    fn canceled(&mut self) -> bool {
        self.port.watch.poll()
    }

    fn resend(&mut self) -> Result<(), String> {
        // Both taps, the gap of a first pair between them (and not more: it is counted from the first tap's
        // end), so the pair is a double tap to the detector and stays inside its window.
        self.port.send_bounded("tap", Value::Object(self.first.clone()), None)?;
        self.port.clock.sleep_ms(act_retry::DOUBLE_TAP_GAP_MS);
        if self.port.watch.poll() {
            return Err("canceled between the two taps of the pair: the first was sent, the second was not".into());
        }
        self.answer = Some(self.port.send_bounded("tap", Value::Object(self.second.clone()), None)?);
        Ok(())
    }
}
