//! The release disposition ladder (#3326, part of #2464): from a snapshot of a device and the
//! outcome of the rung just run, which rung runs next, and when the release is over.
//!
//! The rungs, in order: `journal` (revert every entry), `clean_apps`, `baseline` (clone the
//! golden over the member) and `destroy`. The ladder goes past `journal` only for a device the
//! broker created. A forced release stops at `journal` and defers. A broker device that isn't
//! booted starts at `baseline`; a member past its `max_uses` starts at `baseline` at the
//! earliest. A device that fails `baseline` twice in a row is quarantined, and a third attempt
//! is never made. The clock is the caller's: `now_ms` is only recorded on a quarantine.

/// One step of the ladder, in the order they are tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rung {
    Journal,
    CleanApps,
    Baseline,
    Destroy,
}

impl Rung {
    /// The name `reset`'s `to` and the pool's `reset` use.
    pub fn name(self) -> &'static str {
        match self {
            Rung::Journal => "journal",
            Rung::CleanApps => "clean_apps",
            Rung::Baseline => "baseline",
            Rung::Destroy => "destroy",
        }
    }

    pub fn parse(s: &str) -> Option<Rung> {
        match s {
            "journal" => Some(Rung::Journal),
            "clean_apps" => Some(Rung::CleanApps),
            "baseline" => Some(Rung::Baseline),
            "destroy" => Some(Rung::Destroy),
            _ => None,
        }
    }

    fn above(self) -> Option<Rung> {
        match self {
            Rung::Journal => Some(Rung::CleanApps),
            Rung::CleanApps => Some(Rung::Baseline),
            Rung::Baseline => Some(Rung::Destroy),
            Rung::Destroy => None,
        }
    }
}

/// How a rung ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The device is clean and healthy (`settle` passed, readiness probes answered).
    Clean,
    /// The rung ran but left the device dirty (an entry not reverted).
    Dirty,
    /// The rung itself failed.
    Failed,
}

/// What the broker knows about the device at release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// A diverged entry, a failed revert or a `Dirty` setter.
    pub dirty: bool,
    /// Journal entries not reverted, for the release report.
    pub unreverted: Vec<String>,
    /// The `created_by` tag: `broker:<pool>` for a device the broker made.
    pub created_by: Option<String>,
    pub booted: bool,
    pub forced: bool,
    /// The rung the pool's `reset` starts the ladder at.
    pub start: Rung,
    pub max_uses: Option<u32>,
    pub uses: u32,
    /// `baseline` failures in a row from earlier releases; this ladder's own are counted by
    /// `Ladder`.
    pub baseline_failures: u32,
    pub now_ms: u64,
}

impl Snapshot {
    pub fn broker_created(&self) -> bool {
        self.created_by.as_deref().is_some_and(|t| t.starts_with("broker:"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuarantineReason {
    BaselineFailedTwice,
    DestroyFailed,
}

/// A device kept, leased to `quarantine`, and listed with its reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quarantine {
    pub reason: QuarantineReason,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Run(Rung),
    /// The release is over. `clean: false` lists the entries left unreverted.
    Done {
        clean: bool,
        unreverted: Vec<String>,
    },
    Quarantine(Quarantine),
    /// A forced release that couldn't finish at `journal`: kept for later, with these entries.
    Defer(Vec<String>),
}

/// How many `baseline` failures in a row quarantine a device.
pub const BASELINE_FAILURE_LIMIT: u32 = 2;

/// Where one ladder run stands: the rung just run and how it ended, and how many `baseline`
/// attempts failed in this run. Start from `Ladder::default()` and `record` each rung's outcome,
/// so the count can't be forgotten.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ladder {
    last: Option<(Rung, Outcome)>,
    baseline_failed: u32,
}

impl Ladder {
    pub fn record(self, rung: Rung, outcome: Outcome) -> Ladder {
        let failed = rung == Rung::Baseline && outcome == Outcome::Failed;
        Ladder { last: Some((rung, outcome)), baseline_failed: self.baseline_failed + u32::from(failed) }
    }
}

/// The next step, given the ladder so far.
pub fn next(s: &Snapshot, ladder: &Ladder) -> Step {
    let Some((rung, outcome)) = ladder.last else {
        return first(s);
    };
    if outcome == Outcome::Clean {
        return Step::Done { clean: true, unreverted: Vec::new() };
    }
    if rung == Rung::Baseline && outcome == Outcome::Failed {
        // This run's failures plus those of earlier releases; a third attempt is never made.
        if s.baseline_failures + ladder.baseline_failed >= BASELINE_FAILURE_LIMIT {
            return quarantine(s, QuarantineReason::BaselineFailedTwice);
        }
        return Step::Run(Rung::Baseline);
    }
    if s.forced && rung == Rung::Journal {
        return Step::Defer(s.unreverted.clone());
    }
    if !s.broker_created() {
        return Step::Done { clean: false, unreverted: s.unreverted.clone() };
    }
    match rung.above() {
        Some(r) => Step::Run(r),
        None => quarantine(s, QuarantineReason::DestroyFailed),
    }
}

fn first(s: &Snapshot) -> Step {
    if !s.broker_created() || s.forced {
        return Step::Run(Rung::Journal);
    }
    if s.baseline_failures >= BASELINE_FAILURE_LIMIT {
        return quarantine(s, QuarantineReason::BaselineFailedTwice);
    }
    let mut rung = s.start;
    if s.dirty {
        rung = rung.max(Rung::CleanApps);
    }
    if !s.booted || s.max_uses.is_some_and(|m| s.uses >= m) {
        rung = rung.max(Rung::Baseline);
    }
    Step::Run(rung)
}

fn quarantine(s: &Snapshot, reason: QuarantineReason) -> Step {
    Step::Quarantine(Quarantine { reason, at_ms: s.now_ms })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Outcome::*;
    use Rung::*;

    fn at(rung: Rung, outcome: Outcome) -> Ladder {
        Ladder::default().record(rung, outcome)
    }

    fn snap() -> Snapshot {
        Snapshot {
            dirty: false,
            unreverted: vec![],
            created_by: Some("broker:p".into()),
            booted: true,
            forced: false,
            start: Journal,
            max_uses: Some(20),
            uses: 1,
            baseline_failures: 0,
            now_ms: 7,
        }
    }

    fn quarantined(reason: QuarantineReason) -> Step {
        Step::Quarantine(Quarantine { reason, at_ms: 7 })
    }

    #[test]
    fn first_step_table() {
        let mut foreign = snap();
        foreign.created_by = None;
        foreign.dirty = true;
        foreign.start = Baseline;
        foreign.booted = false;
        let mut forced = snap();
        forced.forced = true;
        forced.dirty = true;
        forced.start = Baseline;
        let mut down = snap();
        down.booted = false;
        let mut worn = snap();
        worn.uses = 20;
        let mut worn_destroy = worn.clone();
        worn_destroy.start = Destroy;
        let mut dirty = snap();
        dirty.dirty = true;
        let mut tagged_other = snap();
        tagged_other.created_by = Some("person".into());
        let mut quarantined_before = snap();
        quarantined_before.baseline_failures = 2;
        let mut pool_start = snap();
        pool_start.start = CleanApps;
        let rows = [
            ("clean broker device", snap(), Step::Run(Journal)),
            ("not broker created stops at journal", foreign, Step::Run(Journal)),
            ("foreign created_by tag", tagged_other, Step::Run(Journal)),
            ("forced stops at journal", forced, Step::Run(Journal)),
            ("not booted starts at baseline", down, Step::Run(Baseline)),
            ("max_uses goes to baseline", worn, Step::Run(Baseline)),
            ("max_uses keeps a destroy start", worn_destroy, Step::Run(Destroy)),
            ("dirty passes over journal", dirty, Step::Run(CleanApps)),
            ("pool start rung", pool_start, Step::Run(CleanApps)),
            ("two earlier baseline failures", quarantined_before, quarantined(QuarantineReason::BaselineFailedTwice)),
        ];
        for (name, s, want) in rows {
            assert_eq!(next(&s, &Ladder::default()), want, "{name}");
        }
    }

    #[test]
    fn clean_journal_ends_the_ladder() {
        assert_eq!(next(&snap(), &at(Journal, Clean)), Step::Done { clean: true, unreverted: vec![] });
    }

    #[test]
    fn broker_device_climbs_the_rungs() {
        let s = snap();
        assert_eq!(next(&s, &at(Journal, Dirty)), Step::Run(CleanApps));
        assert_eq!(next(&s, &at(Journal, Failed)), Step::Run(CleanApps));
        assert_eq!(next(&s, &at(CleanApps, Dirty)), Step::Run(Baseline));
        assert_eq!(next(&s, &at(Baseline, Dirty)), Step::Run(Destroy));
        assert_eq!(next(&s, &at(CleanApps, Clean)), Step::Done { clean: true, unreverted: vec![] });
        assert_eq!(next(&s, &at(Destroy, Failed)), quarantined(QuarantineReason::DestroyFailed));
    }

    #[test]
    fn foreign_device_is_released_dirty_with_its_entries() {
        let mut s = snap();
        s.created_by = None;
        s.unreverted = vec!["setting:a".into(), "app:b".into()];
        assert_eq!(next(&s, &at(Journal, Dirty)), Step::Done { clean: false, unreverted: s.unreverted.clone() });
        assert_eq!(next(&s, &at(Journal, Clean)), Step::Done { clean: true, unreverted: vec![] });
    }

    #[test]
    fn forced_release_defers_with_its_entries() {
        let mut s = snap();
        s.forced = true;
        s.unreverted = vec!["x".into()];
        assert_eq!(next(&s, &at(Journal, Failed)), Step::Defer(vec!["x".into()]));
        assert_eq!(next(&s, &at(Journal, Clean)), Step::Done { clean: true, unreverted: vec![] });
    }

    /// Feeds `next`'s steps back with every baseline failing; returns the steps `next` gave.
    fn run_failing(s: &Snapshot) -> Vec<Step> {
        let mut ladder = Ladder::default();
        let mut steps = vec![];
        for _ in 0..10 {
            let step = next(s, &ladder);
            steps.push(step.clone());
            match step {
                Step::Run(r) => ladder = ladder.record(r, Failed),
                _ => break,
            }
        }
        steps
    }

    #[test]
    fn baseline_failing_twice_quarantines_and_never_a_third_try() {
        let mut s = snap();
        s.booted = false;
        let q = quarantined(QuarantineReason::BaselineFailedTwice);
        assert_eq!(run_failing(&s), vec![Step::Run(Baseline), Step::Run(Baseline), q.clone()]);
        // One failure in an earlier release leaves a single attempt.
        s.baseline_failures = 1;
        assert_eq!(run_failing(&s), vec![Step::Run(Baseline), q]);
    }

    #[test]
    fn rung_names_round_trip() {
        for r in [Journal, CleanApps, Baseline, Destroy] {
            assert_eq!(Rung::parse(r.name()), Some(r));
        }
        assert_eq!(Rung::parse("golden"), None);
    }
}
