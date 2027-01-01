//! The `device_incident` record of an emulator loss (#3570) and a bounded in-memory store of them.
//! Pure: times are milliseconds since the Unix epoch, passed in.
//!
//! Ported from AutoMobile's emulator-loss incident model and its ledger rules. The record says how
//! the loss was detected, the exit code and signal, a bounded tail of the emulator's output, the
//! last adb state, the session it belonged to, and the recovery attempts and their outcome. The
//! "last frame" of #2469 is a path the caller fills in: the device's last kept frame, copied beside
//! the store by `incident_store`.
//!
//! `recovery::IncidentKind` names why the recovery pass raised an incident (`resume_budget`,
//! `device_lost`). It doesn't say how a loss was seen, so [`Detection`] sits beside it.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// The newest incidents a store keeps.
pub const DEFAULT_MAX_RETAINED: usize = 50;

/// How the loss was detected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detection {
    WatchedProcessExit,
    DiscoveryMiss,
    AdbTransportFailure,
    AdbServerReset,
    SerialReuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOutcome {
    Recovered,
    Exhausted,
    NotAttempted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Recovering,
    Active,
    AwaitingDevice,
    Released,
}

/// Why there is no output tail: the emulator wasn't started by this host (adopted, not yet
/// tracked, or tracking dropped), so there is no output source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputUnavailable {
    Adopted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session: String,
    pub state: SessionState,
    /// Wall epoch milliseconds, the frame every other stamp here is in.
    pub last_heartbeat_ms: u64,
    pub has_received_heartbeat: bool,
    pub heartbeat_timeout_ms: u64,
}

/// How the emulator process ended. Both are absent when it didn't end (a lost transport).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessExit {
    pub code: Option<i32>,
    /// The signal's name, such as `SIGKILL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPolicy {
    pub on_loss: bool,
    pub max_attempts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Failed,
    Succeeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub attempt: u32,
    pub outcome: AttemptOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub policy: RecoveryPolicy,
    pub attempts: Vec<Attempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RecoveryOutcome>,
}

/// A simulator's runtime as its loss was found (#6422).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeThen {
    pub identifier: String,
    /// The folder it had when the device booted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Whether that was still there: `false` when the runtime's image was unmounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_there: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceIncident {
    pub id: String,
    pub observed_at_ms: u64,
    pub updated_at_ms: u64,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avd_name: Option<String>,
    pub detection: Detection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_exit: Option<ProcessExit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_unavailable: Option<OutputUnavailable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adb_state: Option<String>,
    /// A PNG of the device's screen from before the loss, on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeThen>,
    pub recovery: Recovery,
}

/// What opens an incident. Empty strings count as absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub device: String,
    pub avd_name: Option<String>,
    pub detection: Detection,
    pub process_exit: Option<ProcessExit>,
    pub output_tail: Option<String>,
    pub output_unavailable: Option<OutputUnavailable>,
    pub last_adb_state: Option<String>,
    pub last_frame: Option<String>,
    pub session: Option<SessionSnapshot>,
    pub policy: RecoveryPolicy,
    pub runtime: Option<RuntimeThen>,
}

/// What recovery settled to, for the session and the device behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settlement {
    pub replacement_device: Option<String>,
    pub session_state: Option<SessionState>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

/// The newest incidents, oldest evicted first. `incident_store` keeps one on disk.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Store {
    incidents: VecDeque<DeviceIncident>,
    max_retained: usize,
    next_id: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RETAINED)
    }
}

impl Store {
    pub fn new(max_retained: usize) -> Self {
        Self { incidents: VecDeque::new(), max_retained, next_id: 1 }
    }

    /// The id the next incident gets.
    pub fn next_id(&self) -> String {
        format!("emulator-loss-{}", self.next_id)
    }

    pub fn open(&mut self, input: Open, now_ms: u64) -> DeviceIncident {
        let incident = DeviceIncident {
            id: self.next_id(),
            observed_at_ms: now_ms,
            updated_at_ms: now_ms,
            device: input.device,
            avd_name: non_empty(input.avd_name),
            detection: input.detection,
            process_exit: input.process_exit,
            output_tail: non_empty(input.output_tail),
            output_unavailable: input.output_unavailable,
            last_adb_state: non_empty(input.last_adb_state),
            last_frame: non_empty(input.last_frame),
            session: input.session,
            replacement_device: None,
            runtime: input.runtime,
            recovery: Recovery { policy: input.policy, attempts: Vec::new(), outcome: None },
        };
        self.next_id += 1;
        self.incidents.push_back(incident.clone());
        while self.incidents.len() > self.max_retained {
            self.incidents.pop_front();
        }
        incident
    }

    fn find(&mut self, id: &str) -> Option<&mut DeviceIncident> {
        self.incidents.iter_mut().find(|i| i.id == id)
    }

    /// Adds an attempt; an id the store no longer holds is ignored.
    pub fn record_attempt(&mut self, id: &str, attempt: Attempt, now_ms: u64) {
        if let Some(i) = self.find(id) {
            i.recovery.attempts.push(attempt);
            i.updated_at_ms = now_ms;
        }
    }

    /// Settles the recovery; an id the store no longer holds is ignored.
    pub fn complete(&mut self, id: &str, outcome: RecoveryOutcome, s: Settlement, now_ms: u64) {
        if let Some(i) = self.find(id) {
            i.recovery.outcome = Some(outcome);
            if let Some(d) = non_empty(s.replacement_device) {
                i.replacement_device = Some(d);
            }
            if let (Some(session), Some(state)) = (i.session.as_mut(), s.session_state) {
                session.state = state;
            }
            i.updated_at_ms = now_ms;
        }
    }

    /// Names the session that held `device` on the device's newest incident since `since_ms` that
    /// names none.
    pub fn attach_session(&mut self, device: &str, session: SessionSnapshot, since_ms: u64, now_ms: u64) -> Option<DeviceIncident> {
        let i = self.incidents.iter_mut().rev().find(|i| i.device == device && i.observed_at_ms >= since_ms)?;
        if i.session.is_some() {
            return None;
        }
        i.session = Some(session);
        i.updated_at_ms = now_ms;
        Some(i.clone())
    }

    pub fn get(&self, id: &str) -> Option<DeviceIncident> {
        self.incidents.iter().find(|i| i.id == id).cloned()
    }

    /// Newest first; `limit` 0 returns nothing, `None` everything kept.
    pub fn list(&self, limit: Option<usize>) -> Vec<DeviceIncident> {
        let n = limit.unwrap_or(self.max_retained);
        self.incidents.iter().rev().take(n).cloned().collect()
    }
}

/// The output of a tracked emulator: the final read once the process has exited, and what the
/// buffer holds now. `None` is an empty read, or one that failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailSource {
    pub finalized: Option<String>,
    pub snapshot: Option<String>,
}

/// The tail and its marker for an incident. The tail is finalized when the process exited and
/// snapshotted otherwise; no source at all is `adopted`, an empty one has neither.
pub fn capture_output(detection: Detection, source: Option<&TailSource>) -> (Option<String>, Option<OutputUnavailable>) {
    let Some(source) = source else {
        return (None, Some(OutputUnavailable::Adopted));
    };
    let tail = if detection == Detection::WatchedProcessExit { &source.finalized } else { &source.snapshot };
    (non_empty(tail.clone()), None)
}

/// The names a pooled device is known by.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeviceNames<'a> {
    pub avd_name: Option<&'a str>,
    /// The stable id from before quarantine hid it from discovery.
    pub pre_quarantine_id: Option<&'a str>,
    pub name: &'a str,
}

/// The AVD an incident names. A reused serial records the old runtime, including discovery-only
/// identities hidden by quarantine: the identity its restart release uses.
pub fn incident_avd_name(detection: Detection, names: DeviceNames<'_>) -> Option<String> {
    if detection == Detection::SerialReuse {
        return Some(names.avd_name.or(names.pre_quarantine_id).unwrap_or(names.name).to_string());
    }
    names.avd_name.map(str::to_string)
}

/// A serial now answering as another AVD is `serial_reuse`.
pub fn is_serial_reuse(known_avd: Option<&str>, observed_avd: &str) -> bool {
    known_avd.is_some_and(|known| known != observed_avd)
}

/// What the session and device became once recovery ended: a session still held gets `active`
/// when recovered or not attempted and stays `recovering` when exhausted, and one that is gone is
/// `released` unless the caller says it awaits a device. An incident with no session settles
/// nothing.
pub fn settle(
    incident: &DeviceIncident,
    outcome: RecoveryOutcome,
    current: Option<&CurrentSession>,
    released_state: Option<SessionState>,
) -> Settlement {
    if incident.session.is_none() {
        return Settlement::default();
    }
    match current {
        Some(c) => Settlement {
            replacement_device: Some(c.assigned_device.clone()).filter(|d| *d != incident.device),
            session_state: Some(match outcome {
                RecoveryOutcome::Recovered | RecoveryOutcome::NotAttempted => SessionState::Active,
                RecoveryOutcome::Exhausted => SessionState::Recovering,
            }),
        },
        None => Settlement { replacement_device: None, session_state: Some(released_state.unwrap_or(SessionState::Released)) },
    }
}

/// A session that still exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentSession {
    pub assigned_device: String,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const POLICY: RecoveryPolicy = RecoveryPolicy { on_loss: true, max_attempts: 2 };

    fn open(device: &str, detection: Detection) -> Open {
        Open {
            device: device.into(),
            avd_name: None,
            detection,
            process_exit: None,
            output_tail: None,
            output_unavailable: None,
            last_adb_state: None,
            last_frame: None,
            session: None,
            policy: POLICY,
            runtime: None,
        }
    }

    fn session() -> SessionSnapshot {
        SessionSnapshot {
            session: "s".into(),
            state: SessionState::Recovering,
            last_heartbeat_ms: 5,
            has_received_heartbeat: true,
            heartbeat_timeout_ms: 30_000,
        }
    }

    #[test]
    fn retains_a_correlated_recovery_record() {
        let mut store = Store::default();
        let mut input = open("emulator-5554", Detection::WatchedProcessExit);
        input.avd_name = Some("Pixel_9_Pro".into());
        input.process_exit = Some(ProcessExit { code: Some(1), signal: None });
        input.output_tail = Some("token=[REDACTED]\nqemu exited".into());
        input.last_adb_state = Some("device".into());
        let incident = store.open(input, 10);
        store.record_attempt(&incident.id, Attempt { attempt: 1, outcome: AttemptOutcome::Failed }, 11);
        store.record_attempt(&incident.id, Attempt { attempt: 2, outcome: AttemptOutcome::Succeeded }, 12);
        store.complete(&incident.id, RecoveryOutcome::Recovered, Settlement::default(), 13);

        let mut want = incident.clone();
        want.updated_at_ms = 13;
        want.recovery = Recovery {
            policy: POLICY,
            attempts: vec![
                Attempt { attempt: 1, outcome: AttemptOutcome::Failed },
                Attempt { attempt: 2, outcome: AttemptOutcome::Succeeded },
            ],
            outcome: Some(RecoveryOutcome::Recovered),
        };
        assert_eq!(store.get(&incident.id), Some(want));
    }

    #[test]
    fn keeps_only_the_configured_newest() {
        let mut store = Store::new(2);
        let first = store.open(open("emulator-5554", Detection::DiscoveryMiss), 1);
        let second = store.open(open("emulator-5556", Detection::DiscoveryMiss), 2);
        let third = store.open(open("emulator-5558", Detection::AdbTransportFailure), 3);
        assert_eq!(store.get(&first.id), None);
        let ids: Vec<_> = store.list(None).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, [third.id, second.id]);
    }

    #[test]
    fn default_store_keeps_fifty() {
        let mut store = Store::default();
        for n in 0..60 {
            store.open(open(&format!("emulator-{n}"), Detection::AdbServerReset), n);
        }
        let all = store.list(None);
        assert_eq!(all.len(), 50);
        assert_eq!(all[0].device, "emulator-59");
        assert_eq!(all[49].device, "emulator-10");
    }

    #[test]
    fn list_zero_returns_nothing() {
        let mut store = Store::default();
        store.open(open("emulator-5554", Detection::DiscoveryMiss), 1);
        assert!(store.list(Some(0)).is_empty());
        assert_eq!(store.list(Some(5)).len(), 1);
    }

    #[test]
    fn adopted_output_round_trips() {
        let mut store = Store::default();
        let mut input = open("emulator-5554", Detection::DiscoveryMiss);
        input.output_unavailable = Some(OutputUnavailable::Adopted);
        let incident = store.open(input, 1);
        assert_eq!(incident.output_unavailable, Some(OutputUnavailable::Adopted));
        assert_eq!(store.get(&incident.id).unwrap().output_unavailable, incident.output_unavailable);
        assert_eq!(store.list(None)[0].output_unavailable, incident.output_unavailable);
    }

    #[test]
    fn empty_strings_are_absent() {
        let mut store = Store::default();
        let mut input = open("emulator-5554", Detection::DiscoveryMiss);
        input.avd_name = Some(String::new());
        input.output_tail = Some(String::new());
        input.last_adb_state = Some(String::new());
        let i = store.open(input, 1);
        assert_eq!((i.avd_name, i.output_tail, i.last_adb_state), (None, None, None));
    }

    #[test]
    fn unknown_ids_are_ignored() {
        let mut store = Store::default();
        store.record_attempt("nope", Attempt { attempt: 1, outcome: AttemptOutcome::Failed }, 1);
        store.complete("nope", RecoveryOutcome::Exhausted, Settlement::default(), 1);
        assert!(store.list(None).is_empty());
    }

    #[test]
    fn serializes_in_snake_case_without_absent_fields() {
        let mut store = Store::default();
        let i = store.open(open("emulator-5554", Detection::WatchedProcessExit), 7);
        let json = serde_json::to_value(&i).unwrap();
        assert_eq!(json["detection"], "watched_process_exit");
        assert_eq!(json["recovery"]["policy"]["max_attempts"], 2);
        assert!(json.get("output_tail").is_none());
        assert!(json["recovery"].get("outcome").is_none());
        let back: DeviceIncident = serde_json::from_value(json).unwrap();
        assert_eq!(back, i);
        let kinds = ["watched_process_exit", "discovery_miss", "adb_transport_failure", "adb_server_reset", "serial_reuse"];
        for k in kinds {
            let d: Detection = serde_json::from_value(k.into()).unwrap();
            assert_eq!(serde_json::to_value(d).unwrap(), k);
        }
    }

    #[test]
    fn completion_settles_the_session_and_replacement() {
        let mut store = Store::default();
        let mut input = open("emulator-5554", Detection::DiscoveryMiss);
        input.session = Some(session());
        let i = store.open(input, 1);
        let s = Settlement { replacement_device: Some("emulator-5556".into()), session_state: Some(SessionState::Active) };
        store.complete(&i.id, RecoveryOutcome::Recovered, s, 2);
        let got = store.get(&i.id).unwrap();
        assert_eq!(got.replacement_device.as_deref(), Some("emulator-5556"));
        assert_eq!(got.session.unwrap().state, SessionState::Active);
    }

    #[test]
    fn output_tail_is_finalized_on_exit_and_snapshotted_otherwise() {
        let src = TailSource { finalized: Some("final tail".into()), snapshot: Some("snapshot tail".into()) };
        for d in [Detection::WatchedProcessExit, Detection::DiscoveryMiss] {
            let want = if d == Detection::WatchedProcessExit { "final tail" } else { "snapshot tail" };
            assert_eq!(capture_output(d, Some(&src)), (Some(want.into()), None));
        }
    }

    #[test]
    fn untracked_output_is_adopted_and_an_empty_tail_has_no_marker() {
        assert_eq!(capture_output(Detection::DiscoveryMiss, None), (None, Some(OutputUnavailable::Adopted)));
        let empty = TailSource::default();
        for d in [Detection::WatchedProcessExit, Detection::DiscoveryMiss] {
            assert_eq!(capture_output(d, Some(&empty)), (None, None));
        }
        // A failed finalize reads as empty.
        let failed = TailSource { finalized: None, snapshot: None };
        assert_eq!(capture_output(Detection::WatchedProcessExit, Some(&failed)), (None, None));
    }

    #[test]
    fn serial_reuse_names_the_old_runtime() {
        let names = DeviceNames { avd_name: None, pre_quarantine_id: Some("stable"), name: "Pixel" };
        assert_eq!(incident_avd_name(Detection::SerialReuse, names).as_deref(), Some("stable"));
        let names = DeviceNames { name: "Pixel", ..Default::default() };
        assert_eq!(incident_avd_name(Detection::SerialReuse, names).as_deref(), Some("Pixel"));
        let names = DeviceNames { avd_name: Some("avd"), pre_quarantine_id: Some("stable"), name: "Pixel" };
        assert_eq!(incident_avd_name(Detection::SerialReuse, names).as_deref(), Some("avd"));
        assert_eq!(incident_avd_name(Detection::DiscoveryMiss, names).as_deref(), Some("avd"));
        let names = DeviceNames { pre_quarantine_id: Some("stable"), name: "Pixel", ..Default::default() };
        assert_eq!(incident_avd_name(Detection::DiscoveryMiss, names), None);
    }

    #[test]
    fn a_serial_reused_by_another_avd_is_serial_reuse() {
        assert!(is_serial_reuse(Some("Pixel_8"), "Pixel_9"));
        assert!(!is_serial_reuse(Some("Pixel_8"), "Pixel_8"));
        assert!(!is_serial_reuse(None, "Pixel_9"));
    }

    #[test]
    fn settlement_follows_the_session() {
        let mut store = Store::default();
        let plain = store.open(open("emulator-5554", Detection::DiscoveryMiss), 1);
        let mut input = open("emulator-5554", Detection::DiscoveryMiss);
        input.session = Some(session());
        let held = store.open(input, 1);

        assert_eq!(settle(&plain, RecoveryOutcome::Recovered, None, None), Settlement::default());

        let moved = CurrentSession { assigned_device: "emulator-5556".into() };
        let got = settle(&held, RecoveryOutcome::Recovered, Some(&moved), None);
        assert_eq!(got.replacement_device.as_deref(), Some("emulator-5556"));
        assert_eq!(got.session_state, Some(SessionState::Active));

        let same = CurrentSession { assigned_device: "emulator-5554".into() };
        let got = settle(&held, RecoveryOutcome::Exhausted, Some(&same), None);
        assert_eq!(got.replacement_device, None);
        assert_eq!(got.session_state, Some(SessionState::Recovering));
        let got = settle(&held, RecoveryOutcome::NotAttempted, Some(&same), None);
        assert_eq!(got.session_state, Some(SessionState::Active));

        let got = settle(&held, RecoveryOutcome::Exhausted, None, None);
        assert_eq!(got.session_state, Some(SessionState::Released));
        let got = settle(&held, RecoveryOutcome::Exhausted, None, Some(SessionState::AwaitingDevice));
        assert_eq!(got.session_state, Some(SessionState::AwaitingDevice));
    }
}
