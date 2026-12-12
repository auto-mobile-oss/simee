//! Which of a device's `launchctl` calls the helper answers, and when a broken helper is tried
//! again (#2740): the pure part of `launchctl_helper`, so its tests run on every host.

use std::time::{Duration, Instant};

/// How long after a failed start or a timeout the device's helper isn't tried again (each try may
/// build it).
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(30);

/// A helper: `sim_coresim::LaunchctlHelper`, or a test's stand-in.
pub(crate) trait Ask {
    /// Whether it can still be asked (it hasn't exited).
    fn alive(&mut self) -> bool;
    /// `launchctl`'s output for `args`; `Ok(None)` when it leaves the call to `launchctl`.
    fn ask(&mut self, args: &[String], within: Duration) -> Result<Option<(String, String)>, Failure>;
}

/// Why a call on a helper failed. Either way the helper is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// It didn't answer in time, so it may be wedged with its device: a new helper would time out
    /// too, so the slot backs off like after a failed start.
    Timeout,
    /// It exited or broke: the next call starts a new one.
    Exited,
}

/// One device's helper, if one runs, and when its last start failed or it last timed out.
pub(crate) struct Slot<H> {
    pub(crate) helper: Option<H>,
    pub(crate) failed_at: Option<Instant>,
}

impl<H> Default for Slot<H> {
    fn default() -> Self {
        Slot { helper: None, failed_at: None }
    }
}

/// `args` on `slot`'s helper, started with `start` when there is none (or it has exited) and no
/// start failed in the last [`RETRY_AFTER`] before `now`. `None`: the call is `launchctl`'s.
pub(crate) fn through<H: Ask>(
    slot: &mut Slot<H>,
    start: impl FnOnce() -> Result<H, String>,
    args: &[String],
    within: Duration,
    now: Instant,
) -> Option<(String, String)> {
    if slot.helper.as_mut().is_some_and(|h| !h.alive()) {
        slot.helper = None;
    }
    if slot.helper.is_none() {
        if slot.failed_at.is_some_and(|at| now.saturating_duration_since(at) < RETRY_AFTER) {
            return None;
        }
        match start() {
            Ok(h) => {
                slot.helper = Some(h);
                slot.failed_at = None;
            }
            Err(_) => {
                slot.failed_at = Some(now);
                return None;
            }
        }
    }
    match slot.helper.as_mut()?.ask(args, within) {
        Ok(answer) => answer,
        // The helper broke (it is killed). After an exit the next call starts a new one; after a
        // timeout it waits out `RETRY_AFTER`, as after a failed start.
        Err(failure) => {
            slot.helper = None;
            if failure == Failure::Timeout {
                slot.failed_at = Some(now);
            }
            None
        }
    }
}

/// `args` with `env` added: through `helper` when the helper serves the call and no variables
/// are passed, else (or when `helper` leaves it) through `spawn`.
pub(crate) fn route(
    args: &[String],
    env: &[(String, String)],
    helper: impl FnOnce(&[String]) -> Option<(String, String)>,
    spawn: impl FnOnce() -> Result<(String, String), String>,
) -> Result<(String, String), String> {
    if env.is_empty()
        && sim_core::launchctl_helper::served(args)
        && let Some(out) = helper(args)
    {
        return Ok(out);
    }
    spawn()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    type Answers = fn(&[String]) -> Result<Option<(String, String)>, Failure>;

    /// A stand-in helper: `answer` for each call, alive until `dies_after` calls.
    struct Fake {
        calls: usize,
        dies_after: usize,
        answer: Answers,
    }

    impl Ask for Fake {
        fn alive(&mut self) -> bool {
            self.calls < self.dies_after
        }

        fn ask(&mut self, args: &[String], _: Duration) -> Result<Option<(String, String)>, Failure> {
            self.calls += 1;
            (self.answer)(args)
        }
    }

    fn fake(answer: Answers) -> Fake {
        Fake { calls: 0, dies_after: usize::MAX, answer }
    }

    fn out(s: &str) -> Option<(String, String)> {
        Some((s.to_owned(), String::new()))
    }

    const WITHIN: Duration = Duration::from_secs(5);

    #[test]
    fn a_served_call_without_variables_never_spawns() {
        let got = route(&args(&["getenv", "A"]), &[], |_| out("a1\n"), || panic!("spawned"));
        assert_eq!(got, Ok(("a1\n".into(), String::new())));
    }

    #[test]
    fn a_load_check_an_unserved_call_or_a_helper_that_declines_spawns_launchctl() {
        let spawned = || Ok(("stock".to_owned(), String::new()));
        let env = [("DYLD_INSERT_LIBRARIES".to_owned(), "/x.dylib".to_owned())];
        // The library-load check passes variables: only a new process loads the library.
        assert_eq!(route(&args(&["getenv", "A"]), &env, |_| panic!("helper"), spawned).unwrap().0, "stock");
        assert_eq!(route(&args(&["kickstart", "-k", "system/x"]), &[], |_| panic!("helper"), spawned).unwrap().0, "stock");
        assert_eq!(route(&args(&["list"]), &[], |_| None, spawned).unwrap().0, "stock");
        // A spawn's error is the call's, as before.
        assert_eq!(route(&args(&["list"]), &[], |_| None, || Err("wedged".into())), Err("wedged".into()));
    }

    #[test]
    fn one_helper_is_started_and_kept_for_every_call() {
        let mut slot = Slot::default();
        let mut starts = 0;
        for _ in 0..3 {
            let got = through(
                &mut slot,
                || {
                    starts += 1;
                    Ok(fake(|a| Ok(out(&a.join(" ")))))
                },
                &args(&["list"]),
                WITHIN,
                Instant::now(),
            );
            assert_eq!(got, out("list"));
        }
        assert_eq!(starts, 1);
        assert_eq!(slot.helper.as_ref().map(|h| h.calls), Some(3));
    }

    #[test]
    fn a_call_the_helper_declines_falls_back_and_keeps_the_helper() {
        let mut slot = Slot::default();
        let got = through(&mut slot, || Ok(fake(|_| Ok(None))), &args(&["list"]), WITHIN, Instant::now());
        assert_eq!(got, None);
        assert!(slot.helper.is_some());
    }

    #[test]
    fn a_call_that_fails_on_the_helper_falls_back_and_the_next_starts_a_new_one() {
        let mut slot = Slot::default();
        let now = Instant::now();
        assert_eq!(through(&mut slot, || Ok(fake(|_| Err(Failure::Exited))), &args(&["list"]), WITHIN, now), None);
        assert!(slot.helper.is_none() && slot.failed_at.is_none(), "a broken helper is dropped, and isn't a failed start");
        assert_eq!(through(&mut slot, || Ok(fake(|_| Ok(out("ok")))), &args(&["list"]), WITHIN, now), out("ok"));
    }

    #[test]
    fn a_call_that_times_out_falls_back_and_the_helper_isnt_started_again_until_retry_after() {
        let mut slot = Slot::default();
        let t0 = Instant::now();
        assert_eq!(through(&mut slot, || Ok(fake(|_| Err(Failure::Timeout))), &args(&["list"]), WITHIN, t0), None);
        assert!(slot.helper.is_none() && slot.failed_at == Some(t0), "a wedged helper is dropped and backs off");
        let soon = t0 + RETRY_AFTER / 2;
        assert_eq!(through(&mut slot, || panic!("started again too soon"), &args(&["list"]), WITHIN, soon), None);
        let later = t0 + RETRY_AFTER;
        assert_eq!(through(&mut slot, || Ok(fake(|_| Ok(out("ok")))), &args(&["list"]), WITHIN, later), out("ok"));
        assert!(slot.failed_at.is_none());
    }

    #[test]
    fn a_helper_found_dead_is_restarted_before_the_call() {
        let mut slot = Slot { helper: Some(Fake { calls: 0, dies_after: 0, answer: |_| panic!("asked a dead helper") }), failed_at: None };
        let got = through(&mut slot, || Ok(fake(|_| Ok(out("restarted")))), &args(&["list"]), WITHIN, Instant::now());
        assert_eq!(got, out("restarted"));
    }

    #[test]
    fn a_failed_start_falls_back_and_isnt_retried_until_retry_after() {
        let mut slot: Slot<Fake> = Slot::default();
        let t0 = Instant::now();
        assert_eq!(through(&mut slot, || Err("no simulator SDK".into()), &args(&["list"]), WITHIN, t0), None);
        let soon = t0 + RETRY_AFTER / 2;
        assert_eq!(through(&mut slot, || panic!("started again too soon"), &args(&["list"]), WITHIN, soon), None);
        let later = t0 + RETRY_AFTER;
        assert_eq!(through(&mut slot, || Ok(fake(|_| Ok(out("ok")))), &args(&["list"]), WITHIN, later), out("ok"));
        assert!(slot.failed_at.is_none());
    }
}
