//! Crash recovery decisions (#3340, docs/design/session-broker.md "Crash recovery"). Pure: a
//! snapshot of the store's rows and `now` (milliseconds since the Unix epoch) go in, a list of
//! actions comes out, and the store applies each in one transaction. There is no I/O and no clock.
//!
//! Recovery never publishes a device `idle` (there is no such action: a device that may return
//! to its pool is followed by a [`Action::HealthCheck`], and the store publishes it only if that
//! passes) and never promotes an interrupted device to clean (there is no such action either).

use serde::{Deserialize, Serialize};

use super::liveness::Lapse;

/// A `releasing` lease resumed this many times is not resumed again. Tied to
/// `docs/specs/BrokerLeaseNoResumeBudget.cfg`, the model check that shows the loop without it.
pub const MAX_RESUMES: u32 = 3;

/// A rung of the reset ladder. Until the ladder types land (#3326) this is the minimal copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    Journal,
    CleanApps,
    Baseline,
    Destroy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Active,
    Acquiring,
    Releasing,
    Resetting,
    Destroying,
}

impl LeaseState {
    fn claimed(self) -> bool {
        !matches!(self, Self::Active)
    }
}

/// How a lease ends; the final receipt's `outcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseOutcome {
    SessionClose,
    OwnerLapsed,
    OwnerExited,
    IdleTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Intent,
    Applied,
    Failed,
    Reverted,
    Diverged,
    Deferred,
}

impl EntryState {
    /// Still needs a revert: `reverted`, `diverged` and `deferred` entries are skipped.
    fn pending(self) -> bool {
        matches!(self, Self::Intent | Self::Applied | Self::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub seq: u64,
    pub state: EntryState,
    /// Needs a booted device to revert (settings, apps, permissions, locale); a boot-volatile
    /// entry is undone by the reboot.
    pub persistent: bool,
}

/// What ends a lease whose client may be gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Liveness {
    /// Lapses at `expires_at`.
    Ttl { expires_at: u64 },
    /// Ends when its holder is gone.
    Connection { holder_alive: bool },
    /// A session's (#5119): ends when `liveness::lapse` says so.
    Session { lapse: Option<Lapse> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRow {
    pub id: String,
    pub device: String,
    pub state: LeaseState,
    pub liveness: Liveness,
    /// Whether the process that claimed the row is still running (only read for a claimed row).
    pub op_holder_alive: bool,
    /// Resumes already counted on the row.
    pub resumes: u32,
    /// How the lease ends once it is releasing.
    pub outcome: ReleaseOutcome,
    /// A forced release defers persistent entries even for a broker-created device.
    pub forced: bool,
    /// The rung a `resetting` row was on.
    pub rung: Option<Rung>,
    pub entries: Vec<JournalEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub id: String,
    pub exists: bool,
    pub booted: bool,
    /// An emulator that exited without a shutdown.
    pub exited_unclean: bool,
    /// Made by a broker pool (its `created_by` tag names one).
    pub broker_created: bool,
    pub pool: Option<String>,
    pub session: Option<String>,
}

impl DeviceRow {
    fn lost(&self) -> bool {
        !self.exists || self.exited_unclean
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Done,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRun {
    pub id: String,
    pub state: RunState,
    pub runner_alive: bool,
    pub last_step: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub leases: Vec<LeaseRow>,
    pub devices: Vec<DeviceRow>,
    pub runs: Vec<PlanRun>,
}

/// The work a resumed claimed row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ResumeOp {
    /// Check the device (exists, booted, settled), then finish or fail the acquisition.
    CheckDevice,
    /// Continue the revert from this entry, in reverse `seq` order.
    RevertFrom { seq: u64 },
    /// Restart the current rung.
    RestartRung { rung: Rung },
    /// Delete again; absence is success.
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentKind {
    /// A revert that keeps killing its process.
    ResumeBudget,
    DeviceLost,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Claim the row again (its `resumes` goes up by one) and do `op` under the device lock.
    Resume {
        lease: String,
        op: ResumeOp,
    },
    /// Start a lease's release; the next pass resumes it if its claimer dies.
    BeginRelease {
        lease: String,
        outcome: ReleaseOutcome,
    },
    /// Complete the release and report; the lease ends with `outcome`.
    FinishRelease {
        lease: String,
        outcome: ReleaseOutcome,
    },
    /// Complete a destroy: the device is gone.
    FinishDestroy {
        lease: String,
    },
    FinishAcquire {
        lease: String,
    },
    FailAcquire {
        lease: String,
    },
    /// Persistent entries go to `deferred`, to revert on the device's next booted incarnation.
    Defer {
        lease: String,
        entries: Vec<u64>,
    },
    MarkDirty {
        device: String,
    },
    Incident {
        device: String,
        kind: IncidentKind,
        /// The entry whose revert keeps killing its process.
        entry: Option<u64>,
    },
    /// Run the reset ladder on the device from `start_at`; a broker member that isn't booted
    /// starts at `baseline`, which skips `journal` and `clean_apps`.
    Ladder {
        device: String,
        start_at: Rung,
    },
    /// The store publishes the device `idle` only if this passes.
    HealthCheck {
        device: String,
    },
    FailSession {
        session: String,
        reason: FailReason,
    },
    ReplaceMember {
        pool: String,
        device: String,
    },
    EndRun {
        run: String,
        state: RunState,
        last_step: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    DeviceLost,
}

/// Decide what to do with every row recovery owns. The order follows the snapshot: leases, then
/// lost devices, then plan runs.
pub fn decide(snapshot: &Snapshot, now: u64) -> Vec<Action> {
    let mut out = Vec::new();
    for lease in &snapshot.leases {
        let device = snapshot.devices.iter().find(|d| d.id == lease.device);
        decide_lease(lease, device, now, &mut out);
    }
    for d in &snapshot.devices {
        if d.lost() && !destroying(snapshot, &d.id) {
            lost(d, &mut out);
        }
    }
    for run in &snapshot.runs {
        if run.state == RunState::Running && !run.runner_alive {
            out.push(Action::EndRun { run: run.id.clone(), state: RunState::Interrupted, last_step: run.last_step });
        }
    }
    out
}

fn destroying(snapshot: &Snapshot, device: &str) -> bool {
    snapshot.leases.iter().any(|l| l.device == device && l.state == LeaseState::Destroying)
}

fn lost(d: &DeviceRow, out: &mut Vec<Action>) {
    out.push(Action::Incident { device: d.id.clone(), kind: IncidentKind::DeviceLost, entry: None });
    if let Some(session) = &d.session {
        out.push(Action::FailSession { session: session.clone(), reason: FailReason::DeviceLost });
    }
    if let Some(pool) = &d.pool {
        out.push(Action::ReplaceMember { pool: pool.clone(), device: d.id.clone() });
    }
}

fn decide_lease(lease: &LeaseRow, device: Option<&DeviceRow>, now: u64, out: &mut Vec<Action>) {
    if lease.state.claimed() {
        if lease.op_holder_alive {
            return;
        }
        resume(lease, device, out);
        return;
    }
    let outcome = match lease.liveness {
        Liveness::Ttl { expires_at } if expires_at <= now => ReleaseOutcome::OwnerLapsed,
        Liveness::Connection { holder_alive: false } => ReleaseOutcome::OwnerExited,
        Liveness::Session { lapse: Some(Lapse::Idle) } => ReleaseOutcome::IdleTimeout,
        Liveness::Session { lapse: Some(Lapse::OwnerGone) } => ReleaseOutcome::OwnerLapsed,
        _ => return,
    };
    out.push(Action::BeginRelease { lease: lease.id.clone(), outcome });
}

fn resume(lease: &LeaseRow, device: Option<&DeviceRow>, out: &mut Vec<Action>) {
    let id = lease.id.clone();
    // A destroy whose device is already gone is done.
    let gone = device.is_none_or(|d| !d.exists);
    if lease.state == LeaseState::Destroying {
        out.push(if gone { Action::FinishDestroy { lease: id } } else { Action::Resume { lease: id, op: ResumeOp::Delete } });
        return;
    }
    // A lost device is handled once, with the device rows.
    let Some(device) = device.filter(|d| !d.lost()) else { return };
    match lease.state {
        LeaseState::Acquiring => {
            if device.booted {
                out.push(Action::Resume { lease: id, op: ResumeOp::CheckDevice });
            } else {
                out.push(Action::FailAcquire { lease: id });
                out.push(Action::HealthCheck { device: device.id.clone() });
            }
        }
        LeaseState::Releasing => resume_release(lease, device, out),
        LeaseState::Resetting => {
            out.push(Action::Resume { lease: id, op: ResumeOp::RestartRung { rung: lease.rung.unwrap_or(Rung::Journal) } })
        }
        LeaseState::Destroying | LeaseState::Active => {}
    }
}

fn resume_release(lease: &LeaseRow, device: &DeviceRow, out: &mut Vec<Action>) {
    let mut pending: Vec<&JournalEntry> = lease.entries.iter().filter(|e| e.state.pending()).collect();
    pending.sort_by_key(|e| std::cmp::Reverse(e.seq));
    let id = lease.id.clone();
    let Some(first) = pending.first() else {
        out.push(Action::FinishRelease { lease: id, outcome: lease.outcome });
        out.push(Action::HealthCheck { device: device.id.clone() });
        return;
    };
    if lease.resumes >= MAX_RESUMES {
        out.push(Action::MarkDirty { device: device.id.clone() });
        out.push(Action::Incident { device: device.id.clone(), kind: IncidentKind::ResumeBudget, entry: Some(first.seq) });
        out.push(Action::FinishRelease { lease: id, outcome: lease.outcome });
        return;
    }
    if device.booted {
        out.push(Action::Resume { lease: id, op: ResumeOp::RevertFrom { seq: first.seq } });
        return;
    }
    // Never boot a device only to revert it.
    if device.broker_created && !lease.forced {
        out.push(Action::MarkDirty { device: device.id.clone() });
        out.push(Action::FinishRelease { lease: id, outcome: lease.outcome });
        out.push(Action::Ladder { device: device.id.clone(), start_at: Rung::Baseline });
    } else {
        let entries = pending.iter().filter(|e| e.persistent).map(|e| e.seq).collect();
        out.push(Action::Defer { lease: id.clone(), entries });
        out.push(Action::FinishRelease { lease: id, outcome: lease.outcome });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, state: EntryState) -> JournalEntry {
        JournalEntry { seq, state, persistent: true }
    }

    fn lease(state: LeaseState) -> LeaseRow {
        LeaseRow {
            id: "l1".into(),
            device: "d1".into(),
            state,
            liveness: Liveness::Ttl { expires_at: u64::MAX },
            op_holder_alive: false,
            resumes: 0,
            outcome: ReleaseOutcome::SessionClose,
            forced: false,
            rung: None,
            entries: vec![],
        }
    }

    fn device() -> DeviceRow {
        DeviceRow { id: "d1".into(), exists: true, booted: true, exited_unclean: false, broker_created: false, pool: None, session: None }
    }

    fn snap(l: LeaseRow, d: DeviceRow) -> Snapshot {
        Snapshot { leases: vec![l], devices: vec![d], runs: vec![] }
    }

    fn resumes(op: ResumeOp) -> Action {
        Action::Resume { lease: "l1".into(), op }
    }

    #[test]
    fn live_holder_is_left_alone() {
        for state in [LeaseState::Acquiring, LeaseState::Releasing, LeaseState::Resetting, LeaseState::Destroying] {
            let mut l = lease(state);
            l.op_holder_alive = true;
            assert!(decide(&snap(l, device()), 0).is_empty(), "{state:?}");
        }
    }

    #[test]
    fn acquiring_checks_the_device_or_fails() {
        let s = snap(lease(LeaseState::Acquiring), device());
        assert_eq!(decide(&s, 0), vec![resumes(ResumeOp::CheckDevice)]);
        let mut d = device();
        d.booted = false;
        let acts = decide(&snap(lease(LeaseState::Acquiring), d), 0);
        assert_eq!(acts, vec![Action::FailAcquire { lease: "l1".into() }, Action::HealthCheck { device: "d1".into() }]);
    }

    #[test]
    fn releasing_continues_from_the_first_unreverted_entry() {
        let mut l = lease(LeaseState::Releasing);
        l.entries = vec![
            entry(1, EntryState::Applied),
            entry(2, EntryState::Applied),
            entry(3, EntryState::Reverted),
            entry(4, EntryState::Diverged),
            entry(5, EntryState::Deferred),
        ];
        assert_eq!(decide(&snap(l, device()), 0), vec![resumes(ResumeOp::RevertFrom { seq: 2 })]);
    }

    #[test]
    fn releasing_with_nothing_pending_finishes_and_checks_health() {
        let mut l = lease(LeaseState::Releasing);
        l.entries = vec![entry(1, EntryState::Reverted)];
        assert_eq!(
            decide(&snap(l, device()), 0),
            vec![
                Action::FinishRelease { lease: "l1".into(), outcome: ReleaseOutcome::SessionClose },
                Action::HealthCheck { device: "d1".into() },
            ]
        );
    }

    #[test]
    fn resetting_restarts_the_current_rung() {
        let mut l = lease(LeaseState::Resetting);
        l.rung = Some(Rung::Baseline);
        assert_eq!(decide(&snap(l, device()), 0), vec![resumes(ResumeOp::RestartRung { rung: Rung::Baseline })]);
    }

    #[test]
    fn destroying_deletes_again_and_absence_is_success() {
        let l = lease(LeaseState::Destroying);
        assert_eq!(decide(&snap(l.clone(), device()), 0), vec![resumes(ResumeOp::Delete)]);
        let mut d = device();
        d.exists = false;
        assert_eq!(decide(&snap(l, d), 0), vec![Action::FinishDestroy { lease: "l1".into() }]);
    }

    #[test]
    fn third_resume_still_runs_and_the_fourth_marks_dirty() {
        let mut l = lease(LeaseState::Releasing);
        l.entries = vec![entry(1, EntryState::Applied), entry(2, EntryState::Applied)];
        l.resumes = MAX_RESUMES - 1;
        assert_eq!(decide(&snap(l.clone(), device()), 0), vec![resumes(ResumeOp::RevertFrom { seq: 2 })]);
        l.resumes = MAX_RESUMES;
        let acts = decide(&snap(l, device()), 0);
        assert_eq!(
            acts,
            vec![
                Action::MarkDirty { device: "d1".into() },
                Action::Incident { device: "d1".into(), kind: IncidentKind::ResumeBudget, entry: Some(2) },
                Action::FinishRelease { lease: "l1".into(), outcome: ReleaseOutcome::SessionClose },
            ]
        );
        assert!(!acts.iter().any(|a| matches!(a, Action::Resume { .. } | Action::HealthCheck { .. })));
    }

    #[test]
    fn lapsed_ttl_and_gone_connection_holders_release() {
        let mut ttl = lease(LeaseState::Active);
        ttl.liveness = Liveness::Ttl { expires_at: 100 };
        assert!(decide(&snap(ttl.clone(), device()), 99).is_empty());
        assert_eq!(
            decide(&snap(ttl, device()), 100),
            vec![Action::BeginRelease { lease: "l1".into(), outcome: ReleaseOutcome::OwnerLapsed }]
        );
        let mut conn = lease(LeaseState::Active);
        conn.liveness = Liveness::Connection { holder_alive: true };
        assert!(decide(&snap(conn.clone(), device()), 0).is_empty());
        conn.liveness = Liveness::Connection { holder_alive: false };
        assert_eq!(
            decide(&snap(conn, device()), 0),
            vec![Action::BeginRelease { lease: "l1".into(), outcome: ReleaseOutcome::OwnerExited }]
        );
    }

    fn unbooted_release(broker_created: bool, forced: bool) -> Vec<Action> {
        let mut l = lease(LeaseState::Releasing);
        l.forced = forced;
        l.entries = vec![
            entry(1, EntryState::Applied),
            JournalEntry { seq: 2, state: EntryState::Applied, persistent: false },
            entry(3, EntryState::Applied),
        ];
        let mut d = device();
        d.booted = false;
        d.broker_created = broker_created;
        decide(&snap(l, d), 0)
    }

    #[test]
    fn unbooted_broker_member_starts_at_baseline() {
        assert_eq!(
            unbooted_release(true, false),
            vec![
                Action::MarkDirty { device: "d1".into() },
                Action::FinishRelease { lease: "l1".into(), outcome: ReleaseOutcome::SessionClose },
                Action::Ladder { device: "d1".into(), start_at: Rung::Baseline },
            ]
        );
    }

    #[test]
    fn unbooted_foreign_or_forced_device_defers_persistent_entries() {
        let want = vec![
            Action::Defer { lease: "l1".into(), entries: vec![3, 1] },
            Action::FinishRelease { lease: "l1".into(), outcome: ReleaseOutcome::SessionClose },
        ];
        assert_eq!(unbooted_release(false, false), want);
        assert_eq!(unbooted_release(true, true), want);
    }

    #[test]
    fn lost_device_fails_the_session_and_replaces_the_member() {
        let mut d = device();
        d.exists = false;
        d.pool = Some("p".into());
        d.session = Some("s".into());
        let acts = decide(&snap(lease(LeaseState::Releasing), d), 0);
        assert_eq!(
            acts,
            vec![
                Action::Incident { device: "d1".into(), kind: IncidentKind::DeviceLost, entry: None },
                Action::FailSession { session: "s".into(), reason: FailReason::DeviceLost },
                Action::ReplaceMember { pool: "p".into(), device: "d1".into() },
            ]
        );
        let mut d = device();
        d.exited_unclean = true;
        let acts = decide(&Snapshot { leases: vec![], devices: vec![d], runs: vec![] }, 0);
        assert_eq!(acts.len(), 1);
    }

    #[test]
    fn plan_runs_without_a_runner_end_interrupted() {
        let run = |id: &str, state, alive| PlanRun { id: id.into(), state, runner_alive: alive, last_step: Some(4) };
        let s = Snapshot {
            leases: vec![],
            devices: vec![],
            runs: vec![run("a", RunState::Running, false), run("b", RunState::Running, true), run("c", RunState::Done, false)],
        };
        assert_eq!(decide(&s, 0), vec![Action::EndRun { run: "a".into(), state: RunState::Interrupted, last_step: Some(4) }]);
    }

    #[test]
    fn recovery_never_emits_an_idle_or_clean_action() {
        let json = serde_json::to_string(&Action::HealthCheck { device: "d".into() }).expect("serializes");
        assert!(json.contains("health_check") && !json.contains("idle"));
    }
}
