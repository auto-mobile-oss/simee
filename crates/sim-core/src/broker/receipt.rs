//! Session receipts (#3331): the durable record of one session's acquisition and release, the
//! stats `broker_stats` reads over a window, and retention pruning by kind. Pure: times are
//! milliseconds since the Unix epoch, passed in.
//!
//! A phase that wasn't measured is absent from the JSON and from the stats, never 0. Percentiles
//! interpolate linearly between the two ranks around the position `p/100 * (n - 1)`, the method
//! AutoMobile's broker stats use, so the numbers match for the same samples. `perf::stats`'
//! percentiles are nearest-rank and give different values on small sets (p50 of 1 and 11 is 6
//! here, 1 there), so they aren't reused.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

const DAY_MS: u64 = 86_400_000;

/// The default retention of every kind.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
/// The most receipts one stats call reads.
pub const MAX_LIMIT: usize = 10_000;

/// How a session got its device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Admission {
    Reuse,
    Create,
    EvictThenCreate,
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionOutcome {
    Pending,
    Ready,
    Failed,
}

/// The measured phases of an acquisition. Each is `None` when it wasn't measured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquisitionPhases {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_ms: Option<u64>,
    /// Restoring the requirement's `state` (#5455).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_ms: Option<u64>,
    /// Installing the requirement's `apps` (#2465).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
}

impl AcquisitionPhases {
    /// The measured phases with their names, in order.
    pub fn measured(&self) -> Vec<(&'static str, u64)> {
        [
            ("queue_ms", self.queue_ms),
            ("admission_wait_ms", self.admission_wait_ms),
            ("create_ms", self.create_ms),
            ("boot_ms", self.boot_ms),
            ("settle_ms", self.settle_ms),
            ("ready_ms", self.ready_ms),
            ("restore_ms", self.restore_ms),
            ("apps_ms", self.apps_ms),
            ("total_ms", self.total_ms),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect()
    }
}

/// What a session's device was put at before it was handed out (the requirement's `state`, #5455).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub name: String,
    pub kind: BaselineKind,
    /// The golden's UDID, for a clone of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub golden: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineKind {
    /// A `device_snapshot` of the device.
    Snapshot,
    /// The device is a clone of a golden, as cloned or reset to it.
    Golden,
}

/// The launchd profile the open's boot of an iOS device used (#6186).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootProfile {
    /// The profile's name, or [`NO_PROFILE`] for a boot with none.
    pub name: String,
    pub from: ProfileFrom,
    /// Why the device doesn't run as the profile says: it isn't all in force, or an earlier one is too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The profiles that were on the device before the open and still are, whoever applied them (#6186): never this
/// open's doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierProfiles {
    #[serde(default)]
    pub names: Vec<String>,
    /// What couldn't be read or turned on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The name of a boot without a profile.
pub const NO_PROFILE: &str = "none";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileFrom {
    /// What the golden the device is a clone of was built with.
    Golden,
    /// The open's own `profile`.
    Request,
}

/// The `reset` baseline the session's end puts its device back to (#5570).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetBaseline {
    pub kind: ResetBaselineKind,
    /// The baseline was taken from a device nobody vouches for: whatever was on it is in the baseline.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unverified: bool,
    /// Why there is none, or why it holds no names of the files in shared storage (#5585): those then stay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetBaselineKind {
    /// Taken from the device `session_open` just made.
    Created,
    /// The device had one before this session.
    Recorded,
    /// Taken from an existing device when it was admitted.
    Admission,
    /// It couldn't be taken, so the session's end can't reset the device.
    NoBaseline,
}

/// The acquisition half of a receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acquisition {
    pub admission: Admission,
    /// The host verdict at admission (`admit`, `hold`, `backoff`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub outcome: AcquisitionOutcome,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<u64>,
    #[serde(flatten)]
    pub phases: AcquisitionPhases,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Baseline>,
    /// Absent when the open booted nothing, or neither a golden nor the open named a profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<BootProfile>,
    /// Absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier_profiles: Option<EarlierProfiles>,
    /// The device type or AVD profile the device is of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    /// Android only: its image's API level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_level: Option<u64>,
    /// Absent for a hosted device, which isn't reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_baseline: Option<ResetBaseline>,
}

/// What a release reverted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertCounts {
    #[serde(default)]
    pub reverted: u32,
    #[serde(default)]
    pub diverged: u32,
    #[serde(default)]
    pub revert_failed: u32,
}

/// The release half of a receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// The disposition asked for (`journal`, `baseline`, ...).
    pub disposition: String,
    /// `clean`, `pending`, `destroyed` or `fallback:<disposition that ran instead>`.
    pub outcome: String,
    #[serde(default)]
    pub revert: RevertCounts,
    /// Measured phases by name (the disposition's steps); unmeasured ones are absent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub phases: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    /// The device was retired (destroyed or taken out of its pool) by this release.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<u64>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Release {
    pub fn is_fallback(&self) -> bool {
        self.outcome.starts_with("fallback:")
    }

    fn is_retirement(&self) -> bool {
        self.retired || self.outcome == "destroyed"
    }
}

/// One session's receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReceipt {
    pub session: String,
    /// The profile key stats group by.
    pub profile: String,
    /// What the client named the session by (#5516).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acquisition: Option<Acquisition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<Release>,
}

impl SessionReceipt {
    /// When the receipt became terminal: its release's end, else its acquisition's end if that
    /// failed. `None` while the session is live (a live receipt is never pruned).
    pub fn ended_at_ms(&self) -> Option<u64> {
        if let Some(done) = self.release.as_ref().and_then(|r| r.completed_at_ms) {
            return Some(done);
        }
        let a = self.acquisition.as_ref()?;
        (a.outcome == AcquisitionOutcome::Failed && self.release.is_none()).then_some(a.completed_at_ms).flatten()
    }
}

/// Count, p50 and p90 of one phase.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhaseStats {
    pub count: usize,
    pub p50: f64,
    pub p90: f64,
}

/// A profile's stats over a window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileStats {
    pub profile: String,
    pub acquisitions: usize,
    pub releases: usize,
    /// Reuse acquisitions over ready acquisitions; 0 with none.
    pub reuse_hit_rate: f64,
    /// Fallback releases over releases; 0 with none.
    pub fallback_rate: f64,
    pub retirements: usize,
    pub acquisition_phases: BTreeMap<String, PhaseStats>,
    pub release_phases: BTreeMap<String, PhaseStats>,
}

/// `broker_stats`' result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub since_ms: u64,
    pub until_ms: u64,
    pub limit: usize,
    /// More receipts matched than `limit`; the oldest beyond it were left out.
    pub truncated: bool,
    pub groups: Vec<ProfileStats>,
}

/// The percentile `p` (0 to 100) of ascending `sorted`, interpolating linearly; 0 for none.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = p / 100.0 * (sorted.len() - 1) as f64;
    let (lower, upper) = (index.floor() as usize, index.ceil() as usize);
    if lower == upper {
        return sorted[lower];
    }
    sorted[lower] + (sorted[upper] - sorted[lower]) * (index - lower as f64)
}

fn summarize(values: BTreeMap<String, Vec<f64>>) -> BTreeMap<String, PhaseStats> {
    values
        .into_iter()
        .map(|(phase, mut v)| {
            v.sort_by(f64::total_cmp);
            (phase, PhaseStats { count: v.len(), p50: percentile(&v, 50.0), p90: percentile(&v, 90.0) })
        })
        .collect()
}

/// Stats over `receipts` (newest first, as the store returns them) between `since_ms` and
/// `until_ms`. Reads the first `limit` receipts only. Acquisitions count when ready and completed
/// in the window; releases when completed in it. Groups keep the order their profile first
/// appears in, and a profile with nothing in the window has no group.
pub fn stats(receipts: &[SessionReceipt], since_ms: u64, until_ms: u64, limit: usize) -> Stats {
    let used = &receipts[..receipts.len().min(limit)];
    let inside = |t: Option<u64>| t.is_some_and(|t| t >= since_ms && t <= until_ms);
    let mut order: Vec<&str> = Vec::new();
    for r in used {
        if !order.contains(&r.profile.as_str()) {
            order.push(&r.profile);
        }
    }
    let groups = order
        .into_iter()
        .map(|profile| {
            let mine = used.iter().filter(|r| r.profile == profile);
            let acqs: Vec<&Acquisition> = mine
                .clone()
                .filter_map(|r| r.acquisition.as_ref())
                .filter(|a| a.outcome == AcquisitionOutcome::Ready && inside(a.completed_at_ms))
                .collect();
            let rels: Vec<&Release> = mine.clone().filter_map(|r| r.release.as_ref()).filter(|r| inside(r.completed_at_ms)).collect();
            let retirements = mine
                .filter_map(|r| r.release.as_ref())
                .filter(|r| r.is_retirement() && inside(r.completed_at_ms.or(Some(r.started_at_ms))))
                .count();
            let mut acq_values: BTreeMap<String, Vec<f64>> = BTreeMap::new();
            for a in &acqs {
                for (k, v) in a.phases.measured() {
                    acq_values.entry(k.to_string()).or_default().push(v as f64);
                }
            }
            let mut rel_values: BTreeMap<String, Vec<f64>> = BTreeMap::new();
            for r in &rels {
                for (k, v) in &r.phases {
                    rel_values.entry(k.clone()).or_default().push(*v as f64);
                }
                if let Some(t) = r.total_ms {
                    rel_values.entry("total_ms".into()).or_default().push(t as f64);
                }
            }
            let rate = |n: usize, of: usize| if of == 0 { 0.0 } else { n as f64 / of as f64 };
            ProfileStats {
                profile: profile.to_string(),
                acquisitions: acqs.len(),
                releases: rels.len(),
                reuse_hit_rate: rate(acqs.iter().filter(|a| a.admission == Admission::Reuse).count(), acqs.len()),
                fallback_rate: rate(rels.iter().filter(|r| r.is_fallback()).count(), rels.len()),
                retirements,
                acquisition_phases: summarize(acq_values),
                release_phases: summarize(rel_values),
            }
        })
        .filter(|g| g.acquisitions > 0 || g.releases > 0 || g.retirements > 0)
        .collect();
    Stats { since_ms, until_ms, limit, truncated: receipts.len() > limit, groups }
}

/// Checks `broker_stats`' parameters against `retention`: a window of 0 to the receipts' retention
/// and a limit of 1 to [`MAX_LIMIT`].
pub fn check_query(window_ms: u64, limit: usize, retention: &Retention) -> Result<(), String> {
    let max = retention.ms(Kind::Receipts);
    if window_ms > max || limit == 0 || limit > MAX_LIMIT {
        return Err(format!("broker stats needs a window of 0 to {} days and a limit of 1 to {MAX_LIMIT}", max / DAY_MS));
    }
    Ok(())
}

/// What retention applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Receipts,
    Journal,
    PlanRuns,
    Incidents,
}

/// Days each kind is kept after it ends (`broker_config {retention_days}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    pub receipts: u32,
    pub journal: u32,
    pub plan_runs: u32,
    pub incidents: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            receipts: DEFAULT_RETENTION_DAYS,
            journal: DEFAULT_RETENTION_DAYS,
            plan_runs: DEFAULT_RETENTION_DAYS,
            incidents: DEFAULT_RETENTION_DAYS,
        }
    }
}

impl Retention {
    pub fn days(&self, kind: Kind) -> u32 {
        match kind {
            Kind::Receipts => self.receipts,
            Kind::Journal => self.journal,
            Kind::PlanRuns => self.plan_runs,
            Kind::Incidents => self.incidents,
        }
    }

    pub fn ms(&self, kind: Kind) -> u64 {
        u64::from(self.days(kind)) * DAY_MS
    }

    /// Whether something of `kind` that ended at `ended_ms` is past its retention at `now_ms`.
    /// Exactly the retention old is kept.
    pub fn expired(&self, kind: Kind, ended_ms: u64, now_ms: u64) -> bool {
        now_ms.saturating_sub(ended_ms) > self.ms(kind)
    }

    /// Drops the items of `kind` past retention and returns how many went. `ended` gives when an
    /// item ended; `None` (still live) is never dropped.
    pub fn prune<T>(&self, kind: Kind, items: &mut Vec<T>, now_ms: u64, ended: impl Fn(&T) -> Option<u64>) -> usize {
        let before = items.len();
        items.retain(|i| ended(i).is_none_or(|e| !self.expired(kind, e, now_ms)));
        before - items.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn acq(admission: Admission, done: u64, create: Option<u64>, total: u64) -> Acquisition {
        Acquisition {
            admission,
            verdict: Some("admit".into()),
            reasons: vec![],
            outcome: AcquisitionOutcome::Ready,
            started_at_ms: done - total,
            completed_at_ms: Some(done),
            phases: AcquisitionPhases { create_ms: create, total_ms: Some(total), ..Default::default() },
            baseline: None,
            profile: None,
            earlier_profiles: None,
            device_type: None,
            api_level: None,
            reset_baseline: None,
        }
    }

    fn rel(outcome: &str, done: u64, phase: u64, total: u64) -> Release {
        Release {
            disposition: "baseline".into(),
            outcome: outcome.into(),
            revert: RevertCounts::default(),
            phases: BTreeMap::from([("erase".to_string(), phase)]),
            total_ms: Some(total),
            retired: false,
            fallback_reason: outcome.starts_with("fallback:").then(|| "snapshot missing".to_string()),
            started_at_ms: done - total,
            completed_at_ms: Some(done),
        }
    }

    fn receipt(profile: &str, a: Option<Acquisition>, r: Option<Release>) -> SessionReceipt {
        SessionReceipt { session: "s".into(), profile: profile.into(), owner: None, label: None, acquisition: a, release: r }
    }

    #[test]
    fn percentiles_interpolate_like_the_broker_stats_tests() {
        // The same sample sets and expectations as AutoMobile's brokerTiming.test.ts.
        assert_eq!((percentile(&[0.0, 11.0], 50.0), percentile(&[0.0, 11.0], 90.0)), (5.5, 9.9));
        let (p50, p90) = (percentile(&[5.0, 9.0], 50.0), percentile(&[5.0, 9.0], 90.0));
        assert_eq!(p50, 7.0);
        assert!((p90 - 8.6).abs() < 1e-9);
        assert_eq!(percentile(&[], 50.0), 0.0);
        assert_eq!(percentile(&[4.0], 90.0), 4.0);
        let v: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(percentile(&v, 50.0), 5.5);
        assert!((percentile(&v, 90.0) - 9.1).abs() < 1e-9);
        assert_eq!(percentile(&v, 100.0), 10.0);
    }

    #[test]
    fn an_unmeasured_phase_is_absent_not_zero() {
        let a = acq(Admission::Reuse, 1000, None, 20);
        let json = serde_json::to_value(&a).unwrap();
        assert!(json.get("create_ms").is_none() && json.get("boot_ms").is_none());
        assert_eq!(json["total_ms"], 20);
        let s = stats(&[receipt("p", Some(a), None)], 0, 2000, 10);
        let phases = &s.groups[0].acquisition_phases;
        assert_eq!(phases.keys().collect::<Vec<_>>(), ["total_ms"]);
    }

    #[test]
    fn rates_over_a_mixed_window() {
        let rs = vec![
            receipt("p", Some(acq(Admission::Reuse, 900, None, 2)), Some(rel("clean", 950, 7, 8))),
            receipt("p", Some(acq(Admission::Create, 800, Some(1), 100)), Some(rel("fallback:erase", 850, 5, 6))),
            receipt("p", Some(acq(Admission::Create, 700, Some(11), 100)), Some(rel("destroyed", 750, 9, 10))),
            receipt("p", Some(acq(Admission::Reuse, 600, None, 3)), Some(rel("clean", 650, 9, 10))),
            // Failed and out-of-window acquisitions don't count.
            receipt("p", Some(Acquisition { outcome: AcquisitionOutcome::Failed, ..acq(Admission::Create, 500, None, 5) }), None),
            receipt("p", Some(acq(Admission::Reuse, 5, None, 1)), Some(rel("clean", 6, 1, 1))),
            receipt("q", Some(acq(Admission::Create, 400, None, 50)), None),
        ];
        let s = stats(&rs, 10, 1000, 100);
        assert!(!s.truncated);
        let p = &s.groups[0];
        assert_eq!((p.profile.as_str(), p.acquisitions, p.releases, p.retirements), ("p", 4, 4, 1));
        assert_eq!(p.reuse_hit_rate, 0.5);
        assert_eq!(p.fallback_rate, 0.25);
        assert_eq!(p.acquisition_phases["create_ms"], PhaseStats { count: 2, p50: 6.0, p90: 10.0 });
        assert_eq!(p.release_phases["erase"].count, 4);
        assert_eq!(s.groups[1].profile, "q");
        assert_eq!((s.groups[1].reuse_hit_rate, s.groups[1].fallback_rate), (0.0, 0.0));
    }

    #[test]
    fn limit_truncates_and_empty_groups_drop() {
        let rs = vec![
            receipt("p", Some(acq(Admission::Reuse, 900, None, 2)), None),
            receipt("q", Some(acq(Admission::Reuse, 800, None, 2)), None),
        ];
        let s = stats(&rs, 0, 1000, 1);
        assert!(s.truncated);
        assert_eq!(s.groups.len(), 1);
        assert!(stats(&rs, 2000, 3000, 10).groups.is_empty());
    }

    #[test]
    fn query_bounds() {
        let r = Retention::default();
        assert!(check_query(30 * DAY_MS, MAX_LIMIT, &r).is_ok());
        assert!(check_query(30 * DAY_MS + 1, 1, &r).is_err());
        assert!(check_query(0, 0, &r).is_err());
        assert!(check_query(0, MAX_LIMIT + 1, &r).is_err());
    }

    #[test]
    fn pruning_drops_only_receipts_past_their_kinds_retention() {
        let now = 100 * DAY_MS;
        let ret = Retention { receipts: 30, journal: 7, ..Default::default() };
        let mk = |end: Option<u64>| {
            let mut r = receipt("p", None, Some(rel("clean", end.unwrap_or(1), 1, 1)));
            if end.is_none() {
                r.release = None;
            }
            r
        };
        let mut items = vec![mk(Some(now - 31 * DAY_MS)), mk(Some(now - 30 * DAY_MS)), mk(Some(now - 10 * DAY_MS)), mk(None)];
        let mut journal = items.clone();
        assert_eq!(ret.prune(Kind::Receipts, &mut items, now, SessionReceipt::ended_at_ms), 1);
        assert_eq!(items.len(), 3);
        // The same entries under the journal's shorter retention.
        assert_eq!(ret.prune(Kind::Journal, &mut journal, now, SessionReceipt::ended_at_ms), 3);
        assert_eq!(journal.len(), 1);
        assert!(items.iter().any(|r| r.ended_at_ms().is_none()));
    }

    #[test]
    fn retention_defaults_to_30_days_and_reads_partial_config() {
        assert_eq!(Retention::default().days(Kind::PlanRuns), 30);
        let r: Retention = serde_json::from_str(r#"{"incidents":90}"#).unwrap();
        assert_eq!((r.incidents, r.receipts), (90, 30));
    }

    #[test]
    fn json_round_trip() {
        let mut release = rel("fallback:snapshot", 950, 7, 8);
        release.revert = RevertCounts { reverted: 3, diverged: 1, revert_failed: 0 };
        release.retired = true;
        let mut a = acq(Admission::EvictThenCreate, 900, Some(5), 100);
        a.reasons = vec!["memory pressure".into()];
        let r = receipt("p", Some(a), Some(release));
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains(r#""admission":"evict-then-create""#), "{json}");
        assert!(json.contains(r#""outcome":"ready""#) && json.contains(r#""diverged":1"#), "{json}");
        assert_eq!(serde_json::from_str::<SessionReceipt>(&json).unwrap(), r);
        let s = stats(&[r], 0, 1000, 10);
        let back: Stats = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
