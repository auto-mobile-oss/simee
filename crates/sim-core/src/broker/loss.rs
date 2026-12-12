//! Device loss over discovery sweeps (#3569, docs/design/session-broker.md "Pool"). Pure: the
//! tracker's [`State`], one discovery [`Sweep`] and `now_ms` (milliseconds on any clock the caller
//! keeps) go in, and the new state and the [`Loss`]es it confirms come out. Nothing here sleeps,
//! polls or reads a clock, so tests run on a simulated one.
//!
//! Ported from AutoMobile's disconnect monitor (`src/daemon/disconnectMonitor.ts`,
//! `deviceLossMisses.ts` and `deviceLossState.ts` at `9064fa8e98`). The rules, per candidate (a
//! device a session or pool holds):
//!
//! 1. A candidate in the sweep's `booted` set is present: its miss count, its transitional
//!    episode and any earlier loss are forgotten.
//! 2. A candidate whose discovery source failed this sweep is no evidence either way: the miss
//!    count is held, neither advanced nor reset. Only an iOS simulator that already missed once
//!    keeps a clock ([`MISSING_SIMULATOR_BUDGET_MS`] from that first miss), so a run of failed
//!    `simctl` sweeps still ends.
//! 3. A candidate listed in a transitional state (adb `offline` or `unauthorized`, simctl
//!    `Booting` or `Shutting Down`) is held, not counted, until its episode has run
//!    [`OFFLINE_BUDGET_MS`]. The episode survives sweeps where the device is absent, so flapping
//!    stays bounded.
//! 4. A physical USB Android device absent from a successful `adb devices` listing in every state
//!    is lost on its first miss. An emulator or wireless transport keeps the debounce.
//! 5. Any other miss counts; [`MISS_THRESHOLD`] misses in a row confirm the loss. Presence resets
//!    the count, and a new incarnation of the device (a new boot) clears it.
//!
//! A device the broker is stopping itself is in the sweep's `intentional` set: its misses are
//! counted but the loss is withheld, so the kill in flight isn't reported as a disappearance.
//! Once the caller releases the reservation, the very next miss confirms the loss if the device
//! is still gone. A confirmed loss is reported once; it is forgotten when the device leaves the
//! candidates, is seen again, or names a new incarnation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Missed sweeps in a row that confirm a device is gone (`MISSING_DEVICE_MISS_THRESHOLD`).
pub const MISS_THRESHOLD: u32 = 3;
/// How long a candidate may stay in a transitional state before it counts as lost
/// (`OFFLINE_DEVICE_DISCONNECT_BUDGET_MS`).
pub const OFFLINE_BUDGET_MS: u64 = 60_000;
/// The bound on an iOS simulator's absence from its first successful miss, even if later sweeps
/// fail (`MISSING_SIMULATOR_DISCONNECT_BUDGET_MS`).
pub const MISSING_SIMULATOR_BUDGET_MS: u64 = 60_000;

/// One discovery mechanism. A source that failed can't call a device missing, and one source's
/// success proves nothing about another's devices (a failed `simctl` sweep must not age out a
/// physical iPhone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Android,
    IosSimulator,
    IosPhysical,
    WatchosSimulator,
    TvosSimulator,
    VisionosSimulator,
}

/// A device a session or pool holds, as this sweep sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub source: Source,
    /// Names this boot of the device. A change means a new device behind the same id.
    pub incarnation: Option<String>,
    /// A USB-attached physical Android device: not an `emulator-<port>` serial and not a TCP or
    /// mDNS transport address.
    pub usb_physical: bool,
    /// The caller is restarting this serial's adbd (`adb root`, `unroot`, plus a short grace).
    pub adb_restarting: bool,
}

impl Candidate {
    pub fn new(id: impl Into<String>, source: Source) -> Self {
        Candidate { id: id.into(), source, incarnation: None, usb_physical: false, adb_restarting: false }
    }

    pub fn incarnation(mut self, incarnation: impl Into<String>) -> Self {
        self.incarnation = Some(incarnation.into());
        self
    }

    pub fn usb_physical(mut self) -> Self {
        self.usb_physical = true;
        self
    }
}

/// One discovery sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub candidates: Vec<Candidate>,
    /// Devices discovery lists as booted (`adb` state `device`, simctl `Booted`).
    pub booted: BTreeSet<String>,
    /// Candidates listed in a transitional state this sweep. Empty when the probe failed.
    pub transitional: BTreeSet<String>,
    /// Serials `adb devices` lists in any state but `device`; `None` when the listing is unknown
    /// (the probe failed or was skipped), which disables the first-miss rule.
    pub listed_non_device: Option<BTreeSet<String>>,
    /// The sources whose listing completed.
    pub succeeded: BTreeSet<Source>,
    /// Devices the broker is stopping on purpose.
    pub intentional: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LossReason {
    /// [`MISS_THRESHOLD`] missed sweeps in a row.
    Misses,
    /// A physical USB device absent from a complete adb listing, on its first miss.
    Immediate,
    /// A transitional state that outlasted [`OFFLINE_BUDGET_MS`].
    OfflineBudget,
    /// A simulator absent past [`MISSING_SIMULATOR_BUDGET_MS`] from its first successful miss.
    MissingBudget,
}

/// A device confirmed gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loss {
    pub device_id: String,
    pub misses: u32,
    pub reason: LossReason,
}

/// A candidate's clocks: when its transitional episode and, for a simulator, its absence began.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Episode {
    since_ms: Option<u64>,
    missing_since_ms: Option<u64>,
    incarnation: Option<String>,
}

/// What the tracker keeps between sweeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    misses: BTreeMap<String, u32>,
    /// The incarnation each miss streak was counted against.
    miss_incarnations: BTreeMap<String, Option<String>>,
    episodes: BTreeMap<String, Episode>,
    /// Reported losses, with the incarnation they were reported for.
    confirmed: BTreeMap<String, Option<String>>,
}

impl State {
    pub fn new() -> Self {
        State::default()
    }

    /// The miss streak held for `id`, if any.
    pub fn misses(&self, id: &str) -> Option<u32> {
        self.misses.get(id).copied()
    }

    /// How many devices hold a miss streak.
    pub fn miss_count(&self) -> usize {
        self.misses.len()
    }

    /// How many devices hold a transitional or absence clock.
    pub fn episode_count(&self) -> usize {
        self.episodes.len()
    }

    /// Whether a loss was reported for `id` and not yet forgotten.
    pub fn is_confirmed(&self, id: &str) -> bool {
        self.confirmed.contains_key(id)
    }

    /// Forgets everything about `id`, as when the broker retired it.
    pub fn forget(&mut self, id: &str) {
        self.clear_miss(id);
        self.episodes.remove(id);
        self.confirmed.remove(id);
    }

    fn clear_miss(&mut self, id: &str) {
        self.misses.remove(id);
        self.miss_incarnations.remove(id);
    }
}

/// Folds one sweep into `state` and returns the new state with the losses it confirms.
pub fn observe(mut state: State, sweep: &Sweep, now_ms: u64) -> (State, Vec<Loss>) {
    let ids: BTreeSet<&str> = sweep.candidates.iter().map(|c| c.id.as_str()).collect();
    state.confirmed.retain(|id, _| ids.contains(id.as_str()));
    let gone: Vec<String> = state.misses.keys().filter(|id| !ids.contains(id.as_str())).cloned().collect();
    for id in gone {
        state.clear_miss(&id);
    }
    for c in &sweep.candidates {
        let counted_elsewhere = state.miss_incarnations.get(&c.id).is_some_and(|counted| counted.is_some() && *counted != c.incarnation);
        if counted_elsewhere {
            state.clear_miss(&c.id);
        }
        if sweep.booted.contains(&c.id) {
            state.clear_miss(&c.id);
            state.confirmed.remove(&c.id);
        }
        if state.confirmed.get(&c.id).is_some_and(|at| *at != c.incarnation) {
            state.confirmed.remove(&c.id);
        }
    }
    // Episodes end for a device that left, is booted again, or names another incarnation. Absent
    // sweeps don't end one.
    let by_id: BTreeMap<&str, &Candidate> = sweep.candidates.iter().map(|c| (c.id.as_str(), c)).collect();
    state.episodes.retain(|id, ep| by_id.get(id.as_str()).is_some_and(|c| !sweep.booted.contains(id) && ep.incarnation == c.incarnation));

    let mut losses = Vec::new();
    for c in &sweep.candidates {
        if let Some(loss) = evaluate(&mut state, sweep, c, now_ms) {
            state.confirmed.insert(c.id.clone(), c.incarnation.clone());
            losses.push(loss);
        }
    }
    (state, losses)
}

fn evaluate(state: &mut State, sweep: &Sweep, c: &Candidate, now_ms: u64) -> Option<Loss> {
    if sweep.booted.contains(&c.id) {
        state.clear_miss(&c.id);
        return None;
    }
    if state.confirmed.contains_key(&c.id) {
        state.clear_miss(&c.id);
        return None;
    }
    // Only the source that would have listed this device can call it missing.
    if !sweep.succeeded.contains(&c.source) {
        if absence_budget_exhausted(state, c, now_ms, false) {
            return conclude(state, sweep, c, MISS_THRESHOLD, LossReason::MissingBudget);
        }
        return None;
    }
    if sweep.transitional.contains(&c.id) {
        let ep = state.episodes.entry(c.id.clone()).or_insert_with(|| Episode { incarnation: c.incarnation.clone(), ..Episode::default() });
        let since = *ep.since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) < OFFLINE_BUDGET_MS {
            return None;
        }
        return conclude(state, sweep, c, MISS_THRESHOLD, LossReason::OfflineBudget);
    }
    if absence_budget_exhausted(state, c, now_ms, true) {
        return conclude(state, sweep, c, MISS_THRESHOLD, LossReason::MissingBudget);
    }
    let immediate = c.usb_physical
        && c.source == Source::Android
        && !c.adb_restarting
        && sweep.listed_non_device.as_ref().is_some_and(|listed| !listed.contains(&c.id));
    let misses = if immediate { MISS_THRESHOLD } else { (state.misses.get(&c.id).copied().unwrap_or(0) + 1).min(MISS_THRESHOLD) };
    state.misses.insert(c.id.clone(), misses);
    match &c.incarnation {
        Some(_) => state.miss_incarnations.insert(c.id.clone(), c.incarnation.clone()),
        None => state.miss_incarnations.remove(&c.id),
    };
    if misses < MISS_THRESHOLD {
        return None;
    }
    conclude(state, sweep, c, misses, if immediate { LossReason::Immediate } else { LossReason::Misses })
}

/// A confirmed loss, unless the broker is stopping the device itself: then the streak stays at
/// the threshold and the loss waits for the reservation to be released.
fn conclude(state: &mut State, sweep: &Sweep, c: &Candidate, misses: u32, reason: LossReason) -> Option<Loss> {
    state.misses.insert(c.id.clone(), MISS_THRESHOLD);
    if sweep.intentional.contains(&c.id) {
        return None;
    }
    Some(Loss { device_id: c.id.clone(), misses, reason })
}

/// Starts or reads an iOS simulator's absence clock. A successful miss starts it; a failed sweep
/// only reads it, so unavailable-only sweeps never begin one.
fn absence_budget_exhausted(state: &mut State, c: &Candidate, now_ms: u64, source_succeeded: bool) -> bool {
    if c.source != Source::IosSimulator {
        return false;
    }
    let ep = if source_succeeded {
        state.episodes.entry(c.id.clone()).or_insert_with(|| Episode { incarnation: c.incarnation.clone(), ..Episode::default() })
    } else {
        match state.episodes.get_mut(&c.id) {
            Some(ep) => ep,
            None => return false,
        }
    };
    if source_succeeded {
        ep.missing_since_ms.get_or_insert(now_ms);
    }
    ep.missing_since_ms.is_some_and(|since| now_ms.saturating_sub(since) >= MISSING_SIMULATOR_BUDGET_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLL_MS: u64 = 5_000;
    const EMULATOR: &str = "emulator-5554";
    const PHONE: &str = "R5CT10ABCDE";
    const SIM: &str = "sim-held";

    /// A tracker on a simulated clock, one sweep per `step`.
    struct Run {
        state: State,
        now: u64,
        candidates: Vec<Candidate>,
    }

    /// What a sweep saw of the candidates.
    #[derive(Clone, Default)]
    struct Seen {
        booted: Vec<&'static str>,
        transitional: Vec<&'static str>,
        listed_non_device: Option<Vec<&'static str>>,
        failed: Vec<Source>,
        intentional: Vec<&'static str>,
    }

    impl Run {
        fn new(candidates: Vec<Candidate>) -> Self {
            Run { state: State::new(), now: 0, candidates }
        }

        fn step(&mut self, advance_ms: u64, seen: &Seen) -> Vec<Loss> {
            self.now += advance_ms;
            let all = [Source::Android, Source::IosSimulator, Source::IosPhysical, Source::TvosSimulator];
            let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
            let sweep = Sweep {
                candidates: self.candidates.clone(),
                booted: set(&seen.booted),
                transitional: set(&seen.transitional),
                listed_non_device: seen.listed_non_device.as_deref().map(set),
                succeeded: all.into_iter().filter(|s| !seen.failed.contains(s)).collect(),
                intentional: set(&seen.intentional),
            };
            let (state, losses) = observe(std::mem::take(&mut self.state), &sweep, self.now);
            self.state = state;
            losses
        }

        fn poll(&mut self, seen: &Seen) -> Vec<Loss> {
            self.step(POLL_MS, seen)
        }

        /// Sweeps every `POLL_MS` for `ms`, returning the losses in order.
        fn poll_for(&mut self, ms: u64, seen: &Seen) -> Vec<Loss> {
            (0..ms / POLL_MS).flat_map(|_| self.poll(seen)).collect()
        }
    }

    fn seen() -> Seen {
        Seen::default()
    }

    fn gone() -> Seen {
        Seen { listed_non_device: Some(vec![]), ..Seen::default() }
    }

    fn booted(id: &'static str) -> Seen {
        Seen { booted: vec![id], ..Seen::default() }
    }

    fn transitional(id: &'static str) -> Seen {
        Seen { transitional: vec![id], listed_non_device: Some(vec![id]), ..Seen::default() }
    }

    fn failed(source: Source) -> Seen {
        Seen { failed: vec![source], ..Seen::default() }
    }

    fn ids(losses: &[Loss]) -> Vec<&str> {
        losses.iter().map(|l| l.device_id.as_str()).collect()
    }

    fn emulator() -> Candidate {
        Candidate::new(EMULATOR, Source::Android)
    }

    fn phone() -> Candidate {
        Candidate::new(PHONE, Source::Android).usb_physical()
    }

    fn sim() -> Candidate {
        Candidate::new(SIM, Source::IosSimulator).incarnation("1")
    }

    // The miss rule (deviceLossMisses.ts, and the "a serial absent from the listing keeps the
    // three-miss rule" case of offlineBudget.test.ts).

    #[test]
    fn three_misses_in_a_row_confirm_the_loss() {
        let mut run = Run::new(vec![emulator()]);
        assert!(run.poll(&seen()).is_empty());
        assert!(run.poll(&seen()).is_empty());
        let losses = run.poll(&seen());
        assert_eq!(losses, vec![Loss { device_id: EMULATOR.into(), misses: 3, reason: LossReason::Misses }]);
    }

    #[test]
    fn seeing_the_device_again_resets_the_count() {
        let mut run = Run::new(vec![emulator()]);
        run.poll(&seen());
        run.poll(&seen());
        run.poll(&booted(EMULATOR));
        assert_eq!(run.state.misses(EMULATOR), None);
        assert!(run.poll(&seen()).is_empty());
        assert!(run.poll(&seen()).is_empty());
        assert_eq!(ids(&run.poll(&seen())), vec![EMULATOR]);
    }

    #[test]
    fn a_confirmed_loss_is_reported_once() {
        let mut run = Run::new(vec![emulator()]);
        assert_eq!(run.poll_for(3 * POLL_MS, &seen()).len(), 1);
        assert!(run.poll_for(3 * POLL_MS, &seen()).is_empty());
        assert!(run.state.is_confirmed(EMULATOR));
    }

    #[test]
    fn a_device_that_leaves_the_candidates_is_forgotten() {
        let mut run = Run::new(vec![emulator()]);
        run.poll_for(2 * POLL_MS, &seen());
        run.candidates.clear();
        run.poll(&seen());
        assert_eq!(run.state.miss_count(), 0);
        run.candidates.push(emulator());
        assert!(run.poll(&seen()).is_empty());
        assert_eq!(run.state.misses(EMULATOR), Some(1));
    }

    // sourceUnavailable.test.ts

    /// "missing, missing, source-unavailable, missing confirms loss with FakeTimer"
    #[test]
    fn source_failure_holds_the_count_between_misses() {
        let mut run = Run::new(vec![sim()]);
        let steps = [seen(), seen(), failed(Source::IosSimulator), seen()];
        let mut lost_at = vec![];
        for s in &steps {
            if !run.poll(s).is_empty() {
                lost_at.push(run.now);
            }
        }
        assert_eq!(lost_at, vec![20_000]);
    }

    /// "source failure holds the miss incarnation, other source success=%s"
    #[test]
    fn a_failed_sweep_counts_no_miss_whether_or_not_another_source_succeeded() {
        for other_succeeded in [false, true] {
            let mut run = Run::new(vec![sim()]);
            run.poll(&seen());
            run.poll(&seen());
            let mut unknown = failed(Source::IosSimulator);
            if !other_succeeded {
                unknown.failed.extend([Source::Android, Source::IosPhysical, Source::TvosSimulator]);
            }
            assert!(run.poll(&unknown).is_empty());
            assert_eq!(run.state.misses(SIM), Some(2));
            assert_eq!(run.state.miss_incarnations.get(SIM), Some(&Some("1".to_string())));
            assert_eq!(ids(&run.poll(&seen())), vec![SIM]);
        }
    }

    /// "the injected simulator budget resolves even on an unknown sweep"
    #[test]
    fn a_simulator_that_missed_once_is_lost_at_the_budget_through_failed_sweeps() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        assert!(run.step(MISSING_SIMULATOR_BUDGET_MS - 1, &failed(Source::IosSimulator)).is_empty());
        assert_eq!(run.state.misses(SIM), Some(1));
        let losses = run.step(1, &failed(Source::IosSimulator));
        assert_eq!(losses, vec![Loss { device_id: SIM.into(), misses: 3, reason: LossReason::MissingBudget }]);
    }

    /// "a missing simulator followed by failed sweeps resolves at the time bound"
    #[test]
    fn the_time_bound_holds_across_poll_sized_failed_sweeps() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        assert!(run.poll_for(MISSING_SIMULATOR_BUDGET_MS - POLL_MS, &failed(Source::IosSimulator)).is_empty());
        assert_eq!(ids(&run.poll(&failed(Source::IosSimulator))), vec![SIM]);
    }

    /// "a successful missing sweep also resolves at the budget boundary"
    #[test]
    fn a_successful_miss_at_the_budget_boundary_is_a_loss() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        let losses = run.step(MISSING_SIMULATOR_BUDGET_MS, &seen());
        assert_eq!(losses[0].reason, LossReason::MissingBudget);
    }

    /// "unavailable-only sweeps cannot start the absence clock"
    #[test]
    fn failed_sweeps_alone_never_start_a_clock() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&failed(Source::IosSimulator));
        assert!(run.step(10 * MISSING_SIMULATOR_BUDGET_MS, &failed(Source::IosSimulator)).is_empty());
        assert_eq!(run.state.episode_count(), 0);
        assert_eq!(run.state.miss_count(), 0);
    }

    /// "present clears held misses, incarnation and budget before a new absence"
    #[test]
    fn presence_clears_the_count_the_incarnation_and_the_clock() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        run.poll(&failed(Source::IosSimulator));
        run.step(MISSING_SIMULATOR_BUDGET_MS - POLL_MS, &booted(SIM));
        assert_eq!(run.state.miss_count(), 0);
        assert!(run.state.miss_incarnations.is_empty());
        assert_eq!(run.state.episode_count(), 0);
        assert!(run.poll(&seen()).is_empty());
        assert!(run.poll(&failed(Source::IosSimulator)).is_empty());
    }

    /// "a replacement incarnation cannot inherit misses or an expired absence budget"
    #[test]
    fn a_new_boot_inherits_neither_misses_nor_an_expired_clock() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        run.poll(&seen());
        run.candidates = vec![Candidate::new(SIM, Source::IosSimulator).incarnation("2")];
        run.step(MISSING_SIMULATOR_BUDGET_MS, &failed(Source::IosSimulator));
        assert_eq!(run.state.miss_count(), 0);
        assert_eq!(run.state.episode_count(), 0);
        assert!(run.poll(&seen()).is_empty());
        assert_eq!(run.state.misses(SIM), Some(1));
        assert!(run.poll_for(2 * POLL_MS, &seen()).len() == 1);
    }

    /// A loss reported for one boot isn't held against the next.
    #[test]
    fn a_new_boot_clears_a_reported_loss() {
        let mut run = Run::new(vec![sim()]);
        assert_eq!(run.poll_for(3 * POLL_MS, &seen()).len(), 1);
        run.candidates = vec![Candidate::new(SIM, Source::IosSimulator).incarnation("2")];
        assert!(!run.state.confirmed.is_empty());
        assert!(run.poll_for(2 * POLL_MS, &seen()).is_empty());
        assert_eq!(ids(&run.poll(&seen())), vec![SIM]);
    }

    /// "leaving the candidate set retires the absence budget"
    #[test]
    fn leaving_the_candidates_retires_the_clock() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        run.candidates.clear();
        run.poll(&seen());
        assert_eq!(run.state.episode_count(), 0);
        run.candidates = vec![sim()];
        assert!(run.step(MISSING_SIMULATOR_BUDGET_MS, &failed(Source::IosSimulator)).is_empty());
    }

    /// "Android holds unknown misses without acquiring the simulator time bound"
    #[test]
    fn android_has_no_time_bound() {
        let mut run = Run::new(vec![emulator()]);
        run.poll(&seen());
        assert!(run.step(10 * MISSING_SIMULATOR_BUDGET_MS, &failed(Source::Android)).is_empty());
        assert_eq!(run.state.misses(EMULATOR), Some(1));
        assert_eq!(run.state.episode_count(), 0);
    }

    /// "the shared observer holds unknown evidence but only presence resets it"
    #[test]
    fn only_presence_resets_a_held_count() {
        let mut run = Run::new(vec![emulator()]);
        run.poll_for(2 * POLL_MS, &seen());
        run.poll_for(4 * POLL_MS, &failed(Source::Android));
        assert_eq!(run.state.misses(EMULATOR), Some(2));
        run.poll(&booted(EMULATOR));
        assert_eq!(run.state.misses(EMULATOR), None);
    }

    /// A failed source says nothing about another source's device.
    #[test]
    fn one_sources_failure_leaves_another_sources_devices_counting() {
        let iphone = Candidate::new("00008110-AAAA", Source::IosPhysical);
        let mut run = Run::new(vec![sim(), iphone]);
        run.poll_for(2 * POLL_MS, &failed(Source::IosSimulator));
        assert_eq!(run.state.misses(SIM), None);
        assert_eq!(run.state.misses("00008110-AAAA"), Some(2));
    }

    // offlineBudget.test.ts and transitionalSimulator.test.ts

    /// "an emulator offline for 30 s then back to device keeps its session"
    #[test]
    fn an_emulator_offline_for_30s_then_back_is_kept() {
        let mut run = Run::new(vec![emulator()]);
        run.poll(&booted(EMULATOR));
        assert!(run.poll_for(30_000, &transitional(EMULATOR)).is_empty());
        assert_eq!(run.state.misses(EMULATOR), None);
        assert!(run.poll(&booted(EMULATOR)).is_empty());
        assert_eq!(run.state.episode_count(), 0);
        assert!(!run.state.is_confirmed(EMULATOR));
    }

    /// "an emulator offline beyond the budget is released as before"
    #[test]
    fn an_emulator_offline_past_the_budget_is_lost() {
        let mut run = Run::new(vec![emulator()]);
        assert!(run.poll_for(OFFLINE_BUDGET_MS, &transitional(EMULATOR)).is_empty());
        let losses = run.poll(&transitional(EMULATOR));
        assert_eq!(losses, vec![Loss { device_id: EMULATOR.into(), misses: 3, reason: LossReason::OfflineBudget }]);
    }

    /// "a phone unauthorized beyond the budget is released"
    #[test]
    fn a_phone_unauthorized_past_the_budget_is_lost() {
        let mut run = Run::new(vec![phone()]);
        assert!(run.poll_for(OFFLINE_BUDGET_MS, &transitional(PHONE)).is_empty());
        assert_eq!(ids(&run.poll(&transitional(PHONE))), vec![PHONE]);
    }

    /// "a phone unauthorized for 30 s then back to device keeps its session"
    #[test]
    fn a_phone_unauthorized_for_30s_then_back_is_kept() {
        let mut run = Run::new(vec![phone()]);
        run.poll(&booted(PHONE));
        assert!(run.poll_for(30_000, &transitional(PHONE)).is_empty());
        assert_eq!(run.state.misses(PHONE), None);
        assert!(run.poll(&booted(PHONE)).is_empty());
        assert_eq!(run.state.episode_count(), 0);
    }

    /// "a phone in recovery is not transitional and keeps the three-miss rule": listed in a
    /// non-`device` state, so not an immediate loss, and not in the transitional set either.
    #[test]
    fn a_phone_in_recovery_keeps_the_three_miss_rule() {
        let mut run = Run::new(vec![phone()]);
        let recovery = Seen { listed_non_device: Some(vec![PHONE]), ..Seen::default() };
        assert!(run.poll_for(2 * POLL_MS, &recovery).is_empty());
        assert_eq!(ids(&run.poll(&recovery)), vec![PHONE]);
    }

    /// "offline sweeps hold the absent miss streak instead of advancing or resetting it"
    #[test]
    fn transitional_sweeps_hold_the_miss_streak() {
        let mut run = Run::new(vec![emulator()]);
        run.poll_for(2 * POLL_MS, &seen());
        let losses = run.step(0, &transitional(EMULATOR));
        assert!(losses.is_empty());
        assert_eq!(run.state.misses(EMULATOR), Some(2));
        assert_eq!(ids(&run.poll(&seen())), vec![EMULATOR]);
    }

    /// "the episode survives interleaved absent sweeps so flapping stays bounded"
    #[test]
    fn flapping_between_transitional_and_absent_stays_bounded() {
        let mut run = Run::new(vec![emulator()]);
        run.step(0, &transitional(EMULATOR));
        run.step(5_000, &seen());
        run.state.misses.remove(EMULATOR);
        let losses = run.step(OFFLINE_BUDGET_MS - 5_000, &transitional(EMULATOR));
        assert_eq!(ids(&losses), vec![EMULATOR]);
    }

    /// "a held simulator Booting for 20 s then Booted keeps its session"
    #[test]
    fn a_simulator_booting_for_20s_then_booted_is_kept() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&booted(SIM));
        assert!(run.poll_for(20_000, &transitional(SIM)).is_empty());
        assert_eq!(run.state.misses(SIM), None);
        assert!(run.poll(&booted(SIM)).is_empty());
        assert_eq!(run.state.episode_count(), 0);
    }

    /// "a restart through Shutting Down, a brief Shutdown and Booting keeps its session"
    #[test]
    fn a_simulator_restart_through_shutdown_is_kept() {
        let mut run = Run::new(vec![sim()]);
        assert!(run.poll_for(2 * POLL_MS, &transitional(SIM)).is_empty());
        assert!(run.poll_for(2 * POLL_MS, &seen()).is_empty());
        assert!(run.poll_for(20_000, &transitional(SIM)).is_empty());
        assert!(run.poll(&booted(SIM)).is_empty());
        assert_eq!(run.state.episode_count(), 0);
    }

    /// "a held simulator still Booting when the budget runs out is released as a device loss"
    #[test]
    fn a_simulator_still_booting_at_the_budget_is_lost() {
        let mut run = Run::new(vec![sim()]);
        assert!(run.poll_for(OFFLINE_BUDGET_MS, &transitional(SIM)).is_empty());
        let losses = run.poll(&transitional(SIM));
        assert_eq!(losses[0].reason, LossReason::OfflineBudget);
    }

    /// "Shutting Down that reaches Shutdown is released on the absent debounce, not a second
    /// budget"
    #[test]
    fn shutting_down_then_shutdown_is_released_on_the_debounce() {
        let mut run = Run::new(vec![sim()]);
        assert!(run.poll_for(2 * POLL_MS, &transitional(SIM)).is_empty());
        assert!(run.poll_for(2 * POLL_MS, &seen()).is_empty());
        assert_eq!(ids(&run.poll(&seen())), vec![SIM]);
    }

    /// "a failed simctl sweep neither holds nor counts the simulator"
    #[test]
    fn a_failed_sweep_neither_holds_nor_counts_a_booting_simulator() {
        let mut run = Run::new(vec![sim()]);
        let unknown = Seen { transitional: vec![SIM], ..failed(Source::IosSimulator) };
        assert!(run.poll_for(30_000, &unknown).is_empty());
        assert_eq!(run.state.episode_count(), 0);
        assert_eq!(run.state.miss_count(), 0);
    }

    /// "an unheld pooled simulator that is Booting keeps the three-miss rule": a sweep that doesn't
    /// list it as transitional counts it as absent.
    #[test]
    fn a_device_not_listed_as_transitional_keeps_the_three_miss_rule() {
        let mut run = Run::new(vec![sim()]);
        assert!(run.poll_for(2 * POLL_MS, &seen()).is_empty());
        assert_eq!(ids(&run.poll(&seen())), vec![SIM]);
    }

    // physicalImmediate.test.ts

    /// "one miss disconnects the phone while the emulator only counts a miss"
    #[test]
    fn a_phone_absent_from_a_complete_listing_is_lost_on_the_first_miss() {
        let mut run = Run::new(vec![phone(), emulator()]);
        let losses = run.poll(&gone());
        assert_eq!(losses, vec![Loss { device_id: PHONE.into(), misses: 3, reason: LossReason::Immediate }]);
        assert_eq!(run.state.misses(EMULATOR), Some(1));
    }

    /// "a phone gone from the listing is still released on the first sweep"
    #[test]
    fn a_phone_unplugged_after_being_seen_is_lost_on_the_next_sweep() {
        let mut run = Run::new(vec![phone()]);
        run.poll(&booted(PHONE));
        assert_eq!(ids(&run.poll(&gone())), vec![PHONE]);
    }

    /// "selects nothing for a present or ADB-offline phone"
    #[test]
    fn a_phone_listed_in_another_state_keeps_the_debounce() {
        let mut run = Run::new(vec![phone()]);
        let listed = Seen { listed_non_device: Some(vec![PHONE]), ..Seen::default() };
        assert!(run.poll(&listed).is_empty());
        assert_eq!(run.state.misses(PHONE), Some(1));
        assert!(run.poll(&booted(PHONE)).is_empty());
    }

    /// "skips a phone whose adbd AutoMobile is restarting"
    #[test]
    fn a_phone_whose_adbd_is_restarting_keeps_the_debounce() {
        let mut restarting = phone();
        restarting.adb_restarting = true;
        let mut run = Run::new(vec![restarting]);
        assert!(run.poll(&gone()).is_empty());
        assert_eq!(run.state.misses(PHONE), Some(1));
    }

    /// "selects nothing when the offline probe result is unknown"
    #[test]
    fn an_unknown_listing_never_fast_paths_a_phone() {
        let mut run = Run::new(vec![phone()]);
        assert!(run.poll(&seen()).is_empty());
        assert_eq!(run.state.misses(PHONE), Some(1));
    }

    /// "a failed Android listing never fast-paths the phone"
    #[test]
    fn a_failed_android_listing_never_fast_paths_a_phone() {
        let mut run = Run::new(vec![phone()]);
        let failed_listing = Seen { listed_non_device: Some(vec![]), ..failed(Source::Android) };
        assert!(run.poll(&failed_listing).is_empty());
        assert_eq!(run.state.misses(PHONE), None);
    }

    /// Only an Android USB serial is fast-pathed.
    #[test]
    fn only_android_usb_serials_are_fast_pathed() {
        let mut run = Run::new(vec![emulator(), Candidate::new("192.168.1.9:5555", Source::Android)]);
        assert!(run.poll(&gone()).is_empty());
    }

    // androidDualTransport.test.ts: the caller folds a held phone's alias serials into one
    // candidate. A Wi-Fi alias listed `offline` or `authorizing` keeps the canonical serial held
    // when the USB transport drops.

    /// "USB unplugged while the Wi-Fi alias is %s keeps the session on the first sweep"
    #[test]
    fn a_phone_with_a_listed_alias_is_kept_on_the_first_sweep() {
        // `offline`: transitional, so held with no miss.
        let mut run = Run::new(vec![phone()]);
        assert!(run.poll(&transitional(PHONE)).is_empty());
        assert_eq!(run.state.misses(PHONE), None);
        // `authorizing`: listed in another state, so one miss, not the first-miss rule.
        let mut run = Run::new(vec![phone()]);
        let authorizing = Seen { listed_non_device: Some(vec![PHONE]), ..Seen::default() };
        assert!(run.poll(&authorizing).is_empty());
        assert_eq!(run.state.misses(PHONE), Some(1));
        assert!(!run.state.is_confirmed(PHONE));
    }

    // intentionalShutdown.test.ts

    /// "shutdown reservation protects an in-flight kill at the third miss"
    #[test]
    fn a_reserved_kill_is_not_a_loss_at_the_third_miss() {
        let mut run = Run::new(vec![emulator()]);
        let reserved = Seen { intentional: vec![EMULATOR], ..Seen::default() };
        assert!(run.poll_for(5 * POLL_MS, &reserved).is_empty());
        assert_eq!(run.state.misses(EMULATOR), Some(MISS_THRESHOLD));
        assert!(!run.state.is_confirmed(EMULATOR));
    }

    /// "releasing a failed kill's reservation lets the very next miss cancel and clean up"
    #[test]
    fn releasing_the_reservation_lets_the_next_miss_report_the_loss() {
        let mut run = Run::new(vec![emulator()]);
        let reserved = Seen { intentional: vec![EMULATOR], ..Seen::default() };
        run.poll_for(3 * POLL_MS, &reserved);
        assert_eq!(ids(&run.poll(&seen())), vec![EMULATOR]);
    }

    /// "a surviving device quarantines on the next discovery after a failed kill releases its
    /// reservation": the device comes back, so nothing is reported.
    #[test]
    fn a_device_that_survives_the_kill_is_not_a_loss() {
        let mut run = Run::new(vec![emulator()]);
        let reserved = Seen { intentional: vec![EMULATOR], ..Seen::default() };
        run.poll_for(3 * POLL_MS, &reserved);
        assert!(run.poll(&booted(EMULATOR)).is_empty());
        assert_eq!(run.state.misses(EMULATOR), None);
    }

    /// "an absent device with neither shutdown signal is cancelled and cleaned up"
    #[test]
    fn an_absent_device_with_no_reservation_is_lost() {
        let mut run = Run::new(vec![emulator()]);
        assert_eq!(run.poll_for(3 * POLL_MS, &seen()).len(), 1);
    }

    /// "successful retirement ... preserves its successor": once the broker forgets a retired
    /// device, a new one under the same id starts from zero.
    #[test]
    fn a_retired_device_leaves_no_state_for_its_successor() {
        let mut run = Run::new(vec![emulator()]);
        let reserved = Seen { intentional: vec![EMULATOR], ..Seen::default() };
        run.poll_for(3 * POLL_MS, &reserved);
        run.state.forget(EMULATOR);
        assert!(run.poll(&seen()).is_empty());
        assert_eq!(run.state.misses(EMULATOR), Some(1));
    }

    #[test]
    fn state_round_trips_through_json() {
        let mut run = Run::new(vec![sim()]);
        run.poll(&seen());
        let json = serde_json::to_string(&run.state).expect("serializes");
        assert_eq!(serde_json::from_str::<State>(&json).expect("parses"), run.state);
    }
}
