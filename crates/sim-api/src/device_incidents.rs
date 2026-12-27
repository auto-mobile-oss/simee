//! `device_incidents` (#2469): the devices this host lost, newest first, from the incidents
//! `simee-android`'s `loss` writes. An iOS simulator has no process of simee's to lose; one is here
//! when a broker session lost it ([`session_lost`]).

use serde_json::{Value, json};
use sim_core::broker::incident::{Detection, Open, RecoveryPolicy, SessionSnapshot};
use sim_core::broker::incident_store::IncidentDir;

use crate::Session;
use crate::params::{err, opt_whole, str_param};

/// Reads the incidents, after reporting emulators found gone now: nothing else may have listed
/// the devices since.
pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let limit = opt_whole(p, "limit")?.map(|n| usize::try_from(n).unwrap_or(usize::MAX));
    let android = s.android.backend();
    android.sweep_lost(&android.listed_devices());
    let dir = android.incidents().ok_or("no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
    Ok(json!({"incidents": dir.list(str_param(p, "device"), limit).map_err(err)?}))
}

/// Records that a broker session, held since `since_ms`, lost `device`: on the incident its
/// emulator's exit left, or on one of its own when there is none (a simulator, an emulator simee
/// didn't boot).
#[cfg_attr(not(test), expect(dead_code, reason = "for `session_broker::fail`, where a session ends with `device_lost`"))]
pub(crate) fn session_lost(dir: &IncidentDir, device: &str, session: SessionSnapshot, since_ms: u64, now_ms: u64) -> std::io::Result<()> {
    if dir.attach_session(device, session.clone(), since_ms, now_ms)?.is_some() {
        return Ok(());
    }
    let open = Open {
        device: device.to_owned(),
        avd_name: None,
        detection: Detection::DiscoveryMiss,
        process_exit: None,
        output_tail: None,
        output_unavailable: None,
        last_adb_state: None,
        last_frame: None,
        session: Some(session),
        policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
    };
    dir.open(open, None, now_ms).map(drop)
}

#[cfg(test)]
mod tests {
    use sim_core::broker::incident::SessionState;
    use sim_core::scratch::Scratch;

    use super::*;

    fn session(name: &str) -> SessionSnapshot {
        SessionSnapshot {
            session: name.into(),
            state: SessionState::Released,
            last_heartbeat_ms: 1,
            has_received_heartbeat: true,
            heartbeat_timeout_ms: 4_000,
        }
    }

    /// A backend whose AVD home is empty and whose incidents are in `root`.
    fn host(root: &Scratch) -> Session {
        let mut s = Session::default();
        let mut android = crate::host_android();
        android.incident_dir = Some(root.join("incidents"));
        s.android = crate::android::Session::with(android);
        s
    }

    #[test]
    fn a_lost_session_is_on_its_devices_incident_or_opens_one() {
        let root = Scratch::new("device-incidents");
        let mut s = host(&root);
        assert_eq!(call(&mut s, &json!({})), Ok(json!({"incidents": []})));
        let dir = IncidentDir::new(root.join("incidents"));
        session_lost(&dir, "sim", session("s1"), 5, 10).expect("no incident yet: one is opened");
        let lost = Open {
            device: "phone".into(),
            avd_name: Some("phone".into()),
            detection: Detection::WatchedProcessExit,
            process_exit: None,
            output_tail: Some("killed".into()),
            output_unavailable: None,
            last_adb_state: None,
            last_frame: None,
            session: None,
            policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
        };
        dir.open(lost, None, 20).expect("open");
        session_lost(&dir, "phone", session("s2"), 15, 21).expect("attached");
        let all = call(&mut s, &json!({})).expect("list");
        let rows: Vec<_> = all["incidents"].as_array().expect("rows").iter().map(|i| (&i["device"], &i["session"]["session"])).collect();
        assert_eq!(rows, [(&json!("phone"), &json!("s2")), (&json!("sim"), &json!("s1"))]);
        let phone = call(&mut s, &json!({"device": "phone", "limit": 5})).expect("list");
        assert_eq!((phone["incidents"].as_array().map(Vec::len), &phone["incidents"][0]["output_tail"]), (Some(1), &json!("killed")));
        assert_eq!(call(&mut s, &json!({"limit": 0})), Ok(json!({"incidents": []})));
        assert!(call(&mut s, &json!({"limit": -1})).expect_err("refused").contains("limit"));
    }
}
