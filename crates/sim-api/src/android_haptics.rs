//! `haptics` on Android (#2954): records the vibrations apps ask for and reads them back. The
//! vibrator service keeps each vibration (an emulator's vibrator HAL accepts every effect, so the
//! framework records it as a phone would), and `dumpsys` prints them ([`sim_core::haptics`]).
//!
//! `start` reads the guest's clock (`date`) and keeps it as the recording's mark in the AVD's
//! simee state (`haptics.json`); `read` answers the vibrations since the mark; `stop` answers them
//! too and drops the mark. Both paths run the same commands: native over simee's own adb client,
//! stock over the `adb` binary.

use std::path::Path;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::haptics::{self, Mark};
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::{need_str, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["haptics"];

/// The recording's mark, in the AVD's simee state directory.
const RECORD_FILE: &str = "haptics.json";

/// What a recording can't see, on every image.
const LIMITS: &[&str] = &[
    "the vibrator service keeps a bounded history (per usage from API 31), so a long recording loses its oldest events",
    "API 30 prints times to the second: at_ms is rounded down to it, and an event in the mark's own second counts",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Start,
    Read,
    Stop,
}

/// A call's action and app filter, checked before the device is touched.
pub(crate) fn parse(p: &Value) -> Result<(Action, Option<String>), String> {
    let action = match need_str(p, "action")? {
        "start" => Action::Start,
        "read" => Action::Read,
        "stop" => Action::Stop,
        other => return Err(format!("haptics: unknown action `{other}` (start, read or stop)")),
    };
    let app = str_param(p, "bundle_id").map(sim_android::apps::package_name).transpose()?.map(str::to_owned);
    Ok((action, app))
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let (action, app) = parse(p)?;
    let record = d.state_dir().ok_or("haptics: this device has no AVD directory to keep the recording in")?.join(RECORD_FILE);
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    crate::backend::run(
        "haptics",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| apply(&adb, api, action, app.as_deref(), &record)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| apply(&adb, api, action, app.as_deref(), &record)),
    )
}

/// Runs `action` on the guest behind `sh`, keeping the mark in `record`.
pub(crate) fn apply(sh: &impl Shell, api: Option<u32>, action: Action, app: Option<&str>, record: &Path) -> Result<Value, String> {
    let api = match api {
        Some(api) => api,
        None => api_level(sh)?,
    };
    let [program, service] = haptics::command(api);
    let source = format!("{program} {service}");
    if action == Action::Start {
        let (out, code) = sh.run(&["date".to_owned(), haptics::DATE_FORMAT.to_owned()])?;
        if code != Some(0) {
            return Err(format!("haptics: the guest's `date` failed: {}", out.trim()));
        }
        let mark = Mark::parse(&out)?;
        write_record(record, mark)?;
        return Ok(json!({"recording": true, "since": out.trim(), "events": [], "source": source, "limits": LIMITS}));
    }
    let mark = read_record(record)?;
    let (out, code) = sh.run(&[program.to_owned(), service.to_owned()])?;
    if code.is_some_and(|c| c != 0) || out.starts_with("Can't find service") {
        return Err(format!("haptics: `{source}` failed: {}", out.lines().next().unwrap_or("").trim()));
    }
    let all = haptics::parse(&out);
    let events: Vec<Value> = mark
        .since(&all)
        .into_iter()
        .filter(|(_, e)| app.is_none_or(|a| e.package.as_deref() == Some(a)))
        .map(|(at, e)| e.json(at))
        .collect();
    if action == Action::Stop {
        std::fs::remove_file(record).map_err(|e| format!("haptics: can't remove {}: {e}", record.display()))?;
    }
    Ok(json!({
        "recording": action == Action::Read,
        "count": events.len(),
        "events": events,
        "source": source,
        "limits": LIMITS,
    }))
}

fn api_level(sh: &impl Shell) -> Result<u32, String> {
    let (out, _) = sh.run(&["getprop".to_owned(), "ro.build.version.sdk".to_owned()])?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

fn write_record(record: &Path, mark: Mark) -> Result<(), String> {
    if let Some(dir) = record.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("haptics: can't create {}: {e}", dir.display()))?;
    }
    // Written beside and renamed, so a reader never sees half a record.
    let tmp = record.with_extension("json.tmp");
    std::fs::write(&tmp, json!({"mark_ms": mark.ms}).to_string()).map_err(|e| format!("haptics: can't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, record).map_err(|e| format!("haptics: can't write {}: {e}", record.display()))
}

fn read_record(record: &Path) -> Result<Mark, String> {
    let text = match std::fs::read_to_string(record) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("haptics: nothing is recording on this device: call haptics {action: \"start\"} first".into());
        }
        Err(e) => return Err(format!("haptics: can't read {}: {e}", record.display())),
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("haptics: {} is corrupt: {e}", record.display()))?;
    v["mark_ms"].as_i64().map(Mark::from_ms).ok_or_else(|| format!("haptics: {} has no mark_ms", record.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A guest whose `date` prints `now` and whose dump prints `dump`.
    struct Guest {
        seen: RefCell<Vec<String>>,
        now: &'static str,
        dump: &'static str,
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.seen.borrow_mut().push(argv.join(" "));
            match argv[0].as_str() {
                "date" => Ok((format!("{}\n", self.now), Some(0))),
                "dumpsys" => Ok((self.dump.to_owned(), Some(0))),
                "getprop" => Ok(("36\n".into(), Some(0))),
                other => Err(format!("unexpected {other}")),
            }
        }
    }

    const DUMP: &str = "  Recent vibrations:\n    COMMUNICATION_REQUEST:\n      \
        12-10 16:54:47.132 |   effect |             finished | duration:    54ms | start: 16:54:47.133 | end: 16:54:47.186 | scale:     NONE (adaptive=1.00) | flags:    0 | usage: COMMUNICATION_REQUEST | com.android.shell (uid=2000, deviceId=0) | reason: test | played: Step=50ms(amplitude=1.00) | original: null\n      \
        12-10 16:54:48.775 |   effect |             finished | duration:   102ms | start: 16:54:48.776 | end: 16:54:48.877 | scale:     NONE (adaptive=1.00) | flags:    0 | usage: TOUCH | com.example.app (uid=10123, deviceId=0) | reason: tap | played: Prebaked=CLICK(MEDIUM, no fallback) | original: null\n";

    fn dir(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-haptics-{tag}"))
    }

    #[test]
    fn start_then_read_answers_the_vibrations_since_the_mark() {
        let d = dir("read");
        let record = d.join("simee").join(RECORD_FILE);
        let g = Guest { seen: RefCell::default(), now: "2026-12-10T16:54:47.000", dump: DUMP };
        let started = apply(&g, Some(36), Action::Start, None, &record).expect("start");
        assert_eq!(started["recording"], true);
        assert_eq!(started["since"], "2026-12-10T16:54:47.000");
        let read = apply(&g, Some(36), Action::Read, None, &record).expect("read");
        assert_eq!(read["count"], 2);
        let first = &read["events"][0];
        assert_eq!(
            (first["at_ms"].as_i64(), first["kind"].as_str(), first["duration_ms"].as_u64()),
            (Some(132), Some("oneshot"), Some(50))
        );
        assert_eq!(read["events"][1]["effect"], "click");
        assert_eq!(read["source"], "dumpsys vibrator_manager");
        assert_eq!(*g.seen.borrow(), ["date +%Y-%m-%dT%H:%M:%S.%3N", "dumpsys vibrator_manager"]);
        // One app's alone; stop answers them and ends the recording.
        let stopped = apply(&g, Some(36), Action::Stop, Some("com.example.app"), &record).expect("stop");
        assert_eq!((stopped["recording"].as_bool(), stopped["count"].as_u64()), (Some(false), Some(1)));
        assert!(!record.exists(), "stop left the mark");
        let err = apply(&g, Some(36), Action::Read, None, &record).expect_err("nothing recording");
        assert!(err.contains("start"), "{err}");
    }

    #[test]
    fn a_mark_after_the_vibrations_reads_none_and_api_30_reads_the_old_service() {
        let d = dir("later");
        let record = d.join(RECORD_FILE);
        let g = Guest { seen: RefCell::default(), now: "2026-12-10T17:00:00.000", dump: DUMP };
        apply(&g, None, Action::Start, None, &record).expect("start");
        assert_eq!(apply(&g, Some(36), Action::Read, None, &record).expect("read")["count"], 0);
        assert_eq!(g.seen.borrow()[0], "getprop ro.build.version.sdk", "an unknown API level is read first");
        let read = apply(&g, Some(30), Action::Read, None, &record).expect("read");
        assert_eq!(read["source"], "dumpsys vibrator");
    }

    #[test]
    fn an_unknown_action_is_refused_before_anything_runs() {
        assert!(parse(&json!({"device": "x"})).is_err());
        assert!(parse(&json!({"action": "clear"})).expect_err("clear").contains("start, read or stop"));
        assert_eq!(parse(&json!({"action": "read", "bundle_id": "com.example.app"})).expect("read").1.as_deref(), Some("com.example.app"));
    }
}
