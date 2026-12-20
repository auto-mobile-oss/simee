//! A `doubleTap`'s retry (#4639): the step's two `tap` calls are one gesture, so with the retry on
//! (`ensureTap` or `retryIfNoChange` on the step, or `retry_if_no_change` on the call) the runner
//! judges the pair, not one tap of it, and sends the whole pair again when nothing changed.
//! `tap`'s own retry sends one tap, so neither call carries the key; this module is
//! `sim_core::act_retry` over the run's reads, clock and cancel:
//!
//! - Before the pair: one read, the fingerprint the pair is judged against.
//! - Between the two taps: what was there before (the second element read, nothing else). The
//!   wait after the pair (`wait_settled`) is not asked of the second tap, which would settle before
//!   the pair is judged, but run after the last pair sent.
//! - After the second tap: the judging read 300 ms later, within 1.5 s, and an unchanged tree has
//!   both taps sent again at the points they went to, with nothing between them but the call's own
//!   dispatch. A failed first tap, a failed second tap, a failed or cut read, and a cancel are
//!   never retried.

use sim_core::act_retry::{self, TapIo};
use sim_core::act_settle::Options;

use super::*;

/// What the second tap of a pair needs from the first.
#[derive(Clone)]
pub(super) struct Pair {
    /// The first tap's call, as it was sent.
    first: Map<String, Value>,
    /// The fingerprint of the screen before the pair, `None` when it could not be read.
    before: Option<u64>,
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
        let before = self.send_bounded("observe", json!({}), None).ok().as_ref().and_then(act_retry::fingerprint_of);
        // A cancel that came during the read sends no tap.
        if self.watch.poll() {
            self.stopped_wait = true;
            return Err(PortError::Interrupted(format!("canceled before tap: it was not sent{}", self.sent.earlier())));
        }
        let settle = self.around.get("wait_settled").and_then(|v| Options::parse(Some(v), false).ok().flatten());
        self.pair = Some(Pair { first: call.clone(), before, settle });
        Ok(())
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
        let mut io = PairIo { port: self, first: pair.first, second, answer: None };
        let mut done = act_retry::after_tap(pair.before, pair.settle, &mut io);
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
        match limit_ms {
            Some(ms) => sim_android::ui::with_answer_limit(Duration::from_millis(ms), || port.send_bounded("observe", json!({}), None)),
            None => port.send_bounded("observe", json!({}), None),
        }
    }

    fn canceled(&mut self) -> bool {
        self.port.watch.poll()
    }

    fn resend(&mut self) -> Result<(), String> {
        // Both taps, one after the other with nothing between: the pair stays inside the double-tap window.
        self.port.send_bounded("tap", Value::Object(self.first.clone()), None)?;
        self.answer = Some(self.port.send_bounded("tap", Value::Object(self.second.clone()), None)?);
        Ok(())
    }
}
