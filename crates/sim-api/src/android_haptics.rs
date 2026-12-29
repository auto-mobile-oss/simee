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
    "the dump prints no year or UTC offset: the year is the latest one that puts an event no later than the read, and a zone or DST change since start is corrected by the offset at start",
];

/// What an API 30 answer adds when its times are the text dump's.
const TO_THE_SECOND: &str = "these times are to the second: at_ms is rounded down to it, and an event in the mark's own second counts";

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
    let mut limits: Vec<String> = LIMITS.iter().map(|l| (*l).to_owned()).collect();
    let (now, dump) = if api <= 30 {
        let (now, timed) = with_exact_times(sh, &out)?;
        if timed.is_none() {
            limits.push(TO_THE_SECOND.to_owned());
        }
        (now, timed.unwrap_or_else(|| haptics::parse_dump(&out)))
    } else {
        // Read after the dump, so no event in it is later than this clock.
        (guest_now(sh)?, haptics::parse_dump(&out))
    };
    if dump.unparsed > 0 {
        let first = dump.unparsed_lines.join(" // ");
        if dump.events.is_empty() {
            return Err(format!(
                "haptics: `{source}` has {} history line(s) this reader doesn't recognize at API level {api}, so no vibration could be read (first: {first})",
                dump.unparsed
            ));
        }
        limits.push(format!(
            "{} history line(s) of `{source}` were not recognized at API level {api} and are left out (see unparsed_lines)",
            dump.unparsed
        ));
    }
    let kept: Vec<_> =
        mark.since(&dump.events, &now).into_iter().filter(|(_, e)| app.is_none_or(|a| e.package.as_deref() == Some(a))).collect();
    let collapsed: u64 = kept.iter().map(|(_, e)| e.collapsed_before).sum();
    if collapsed > 0 {
        limits.push(format!(
            "the vibrator service collapsed {collapsed} repeated vibration(s) to a number, on the event that ends each run (collapsed_before): \
             they are not in events or count, and a run that began before start counts its earlier ones too"
        ));
    }
    let events: Vec<Value> = kept.into_iter().map(|(at, e)| e.json(at)).collect();
    if action == Action::Stop {
        std::fs::remove_file(record).map_err(|e| format!("haptics: can't remove {}: {e}", record.display()))?;
    }
    let mut answer = json!({
        "recording": action == Action::Read,
        "count": events.len(),
        "collapsed": collapsed,
        "events": events,
        "unparsed": dump.unparsed,
        "source": source,
        "limits": limits,
    });
    if dump.unparsed > 0 {
        answer["unparsed_lines"] = json!(dump.unparsed_lines);
    }
    Ok(answer)
}

/// API 30's history `text` with the exact times of the service's binary dump, and the guest's clock
/// after both; None when the service has no such dump or vibrated in between.
fn with_exact_times(sh: &impl Shell, text: &str) -> Result<(Mark, Option<haptics::Parsed>), String> {
    let (out, code) = sh.run(&["sh".to_owned(), "-c".to_owned(), haptics::TIMES_SCRIPT.to_owned()])?;
    let now = guest_now(sh)?;
    let times = haptics::exact_times(&out).filter(|_| code == Some(0));
    Ok((now, times.and_then(|t| haptics::parse_timed(text, &t, &now))))
}

/// The guest's clock and UTC offset now.
fn guest_now(sh: &impl Shell) -> Result<Mark, String> {
    let (out, code) = sh.run(&["date".to_owned(), haptics::DATE_FORMAT.to_owned()])?;
    if code != Some(0) {
        return Err(format!("haptics: the guest's `date` failed: {}", out.trim()));
    }
    Mark::parse(&out)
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
    std::fs::write(&tmp, json!({"mark_ms": mark.ms, "mark_offset_min": mark.offset_min}).to_string())
        .map_err(|e| format!("haptics: can't write {}: {e}", tmp.display()))?;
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
    v["mark_ms"]
        .as_i64()
        .map(|ms| Mark::new(ms, v["mark_offset_min"].as_i64().and_then(|o| i32::try_from(o).ok())))
        .ok_or_else(|| format!("haptics: {} has no mark_ms", record.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A guest whose `date` prints `now` (then `later` on every call after the first) and whose
    /// dump prints `dump`.
    struct Guest {
        seen: RefCell<Vec<String>>,
        now: &'static str,
        later: &'static str,
        dump: &'static str,
        /// API 30's binary dump.
        times: &'static str,
    }

    impl Guest {
        fn new(now: &'static str, later: &'static str, dump: &'static str) -> Guest {
            Guest { seen: RefCell::default(), now, later, dump, times: "" }
        }
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.seen.borrow_mut().push(argv.join(" "));
            match argv[0].as_str() {
                "date" => {
                    let first = self.seen.borrow().iter().filter(|a| a.starts_with("date")).count() == 1;
                    Ok((format!("{}\n", if first { self.now } else { self.later }), Some(0)))
                }
                "dumpsys" => Ok((self.dump.to_owned(), Some(0))),
                "getprop" => Ok(("36\n".into(), Some(0))),
                "sh" => Ok((self.times.to_owned(), Some(0))),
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
        let g = Guest::new("2026-12-10T16:54:47.000-0600", "2026-12-10T16:55:00.000-0600", DUMP);
        let started = apply(&g, Some(36), Action::Start, None, &record).expect("start");
        assert_eq!(started["recording"], true);
        assert_eq!(started["since"], "2026-12-10T16:54:47.000-0600");
        let read = apply(&g, Some(36), Action::Read, None, &record).expect("read");
        assert_eq!(read["count"], 2);
        let first = &read["events"][0];
        assert_eq!(
            (first["at_ms"].as_i64(), first["kind"].as_str(), first["duration_ms"].as_u64()),
            (Some(132), Some("oneshot"), Some(50))
        );
        assert_eq!(read["events"][1]["effect"], "click");
        assert_eq!(read["source"], "dumpsys vibrator_manager");
        assert_eq!(read["unparsed"], 0);
        assert!(read.get("unparsed_lines").is_none());
        assert_eq!(*g.seen.borrow(), ["date +%Y-%m-%dT%H:%M:%S.%3N%z", "dumpsys vibrator_manager", "date +%Y-%m-%dT%H:%M:%S.%3N%z"]);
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
        let g = Guest::new("2026-12-10T17:00:00.000-0600", "2026-12-10T17:01:00.000-0600", DUMP);
        apply(&g, None, Action::Start, None, &record).expect("start");
        assert_eq!(apply(&g, Some(36), Action::Read, None, &record).expect("read")["count"], 0);
        assert_eq!(g.seen.borrow()[0], "getprop ro.build.version.sdk", "an unknown API level is read first");
        let read = apply(&g, Some(30), Action::Read, None, &record).expect("read");
        assert_eq!(read["source"], "dumpsys vibrator");
    }

    #[test]
    fn api_30_reads_a_guest_in_french_to_the_millisecond() {
        let d = dir("french");
        let record = d.join(RECORD_FILE);
        let (dump, rest) = include_str!("../../sim-core/testdata/dumpsys-vibrator-api30-fr.txt").split_once("--proto\n").expect("dumps");
        let times = rest.lines().next().expect("times");
        let start = "2026-12-25T09:27:20.000-0600";
        let g = Guest { times, ..Guest::new(start, "2026-12-25T09:40:00.000-0600", dump) };
        apply(&g, Some(30), Action::Start, None, &record).expect("start");
        let read = apply(&g, Some(30), Action::Read, None, &record).expect("read");
        assert_eq!((read["count"].as_u64(), read["unparsed"].as_u64()), (Some(2), Some(0)), "{read}");
        assert!(read["events"][0]["at_ms"].as_u64().is_some_and(|ms| (3000..4000).contains(&ms) && ms != 3000), "{read}");
        assert!(!read["limits"].to_string().contains("to the second"));
        // Without the binary dump the text is all there is, and it can't be read.
        let g = Guest { times: "", ..Guest::new(start, "2026-12-25T09:40:00.000-0600", dump) };
        apply(&g, Some(30), Action::Start, None, &record).expect("start");
        let err = apply(&g, Some(30), Action::Read, None, &record).expect_err("not count: 0");
        assert!(err.contains("3 history line"), "{err}");
    }

    #[test]
    fn an_unknown_action_is_refused_before_anything_runs() {
        assert!(parse(&json!({"device": "x"})).is_err());
        assert!(parse(&json!({"action": "clear"})).expect_err("clear").contains("start, read or stop"));
        assert_eq!(parse(&json!({"action": "read", "bundle_id": "com.example.app"})).expect("read").1.as_deref(), Some("com.example.app"));
    }

    #[test]
    fn a_dump_in_a_format_nothing_reads_is_not_an_empty_success() {
        let d = dir("unparsed");
        let record = d.join(RECORD_FILE);
        // An API 31 style line the reader doesn't know (`startTime: MM-dd HH:mm:ss.SSS ...` with
        // an effect it can't place), from the Android source and not a capture.
        let odd = "  Previous vibrations:\n    startTime: 12-10 16:57:43 PM?, nope\n    startTime: 12-10 16:57:44 PM?, nope\n";
        let g = Guest::new("2026-12-10T16:00:00.000-0600", "2026-12-10T17:00:00.000-0600", odd);
        apply(&g, Some(31), Action::Start, None, &record).expect("start");
        let err = apply(&g, Some(31), Action::Read, None, &record).expect_err("not count: 0");
        assert!(err.contains("2 history line") && err.contains("API level 31") && err.contains("startTime"), "{err}");
        assert!(record.exists(), "a failed read keeps the recording");
    }

    #[test]
    fn repeats_the_service_collapsed_are_counted_for_the_app_that_played_them() {
        let d = dir("collapsed");
        let record = d.join(RECORD_FILE);
        let row = |t: &str, app: &str| {
            format!(
                "      12-10 {t} |   effect |  finished | duration: 1ms | usage: TOUCH | {app} (uid=1, deviceId=0) | played: Step=1ms(amplitude=1.00)\n"
            )
        };
        let dump = format!(
            "  Aggregated vibration history:\n    TOUCH:\n{}      -> Skipping 98 aggregated entries, latest:\n{}{}",
            row("16:54:48.000", "com.example.app"),
            row("16:54:49.000", "com.example.app"),
            row("16:54:50.000", "com.example.other")
        );
        let g = Guest::new("2026-12-10T16:54:47.000-0600", "2026-12-10T16:55:00.000-0600", Box::leak(dump.into_boxed_str()));
        apply(&g, Some(35), Action::Start, None, &record).expect("start");
        let read = |app| apply(&g, Some(35), Action::Read, app, &record).expect("read");
        let all = read(None);
        assert_eq!((all["count"].as_u64(), all["collapsed"].as_u64()), (Some(3), Some(98)), "{all}");
        assert_eq!(all["events"][1]["collapsed_before"], 98);
        assert!(all["limits"].to_string().contains("collapsed 98"), "{all}");
        assert_eq!(read(Some("com.example.app"))["collapsed"], 98);
        let other = read(Some("com.example.other"));
        assert_eq!((other["count"].as_u64(), other["collapsed"].as_u64()), (Some(1), Some(0)));
        assert!(!other["limits"].to_string().contains("collapsed_before"), "{other}");
    }

    #[test]
    fn unread_lines_are_counted_beside_the_events_that_did_read() {
        let d = dir("mixed");
        let record = d.join(RECORD_FILE);
        let dump: &'static str = Box::leak(format!("{DUMP}      13-99 nonsense | effect | x\n").into_boxed_str());
        let g = Guest::new("2026-12-10T16:54:47.000-0600", "2026-12-10T16:55:00.000-0600", dump);
        apply(&g, Some(36), Action::Start, None, &record).expect("start");
        let read = apply(&g, Some(36), Action::Read, None, &record).expect("read");
        assert_eq!((read["count"].as_u64(), read["unparsed"].as_u64()), (Some(2), Some(1)));
        assert_eq!(read["unparsed_lines"][0], "13-99 nonsense | effect | x");
        assert!(
            read["limits"]
                .as_array()
                .expect("limits")
                .iter()
                .any(|l| l.as_str().is_some_and(|l| l.contains("not recognized at API level 36")))
        );
    }

    #[test]
    fn a_zone_change_and_a_new_year_between_start_and_read_keep_the_old_history_out() {
        let d = dir("zone");
        let record = d.join(RECORD_FILE);
        // Started 23:59:50 on Dec 31 at UTC-6, which is 05:59:50 on Jan 1 UTC; read at 06:00:10
        // UTC, where the dump prints its times. Only the 06:00:00 event is new: Dec 31 23:59:55
        // UTC and May are before the mark (not "next year"), and Jan 5 is after the read.
        let row = |t: &str| {
            format!(
                "      {t} |   effect |  finished | duration: 1ms | usage: TOUCH | com.example.app (uid=1, deviceId=0) | played: Step=1ms(amplitude=1.00)\n"
            )
        };
        let dump = format!(
            "  Recent vibrations:\n    TOUCH:\n{}{}{}{}",
            row("12-31 23:59:55.000"),
            row("06-01 08:00:00.000"),
            row("01-01 06:00:00.000"),
            row("01-05 09:00:00.000")
        );
        let dump: &'static str = Box::leak(dump.into_boxed_str());
        let g = Guest::new("2026-12-31T23:59:50.000-0600", "2027-01-01T06:00:10.000+0000", dump);
        apply(&g, Some(36), Action::Start, None, &record).expect("start");
        let read = apply(&g, Some(36), Action::Read, None, &record).expect("read");
        assert_eq!((read["count"].as_u64(), read["events"][0]["at_ms"].as_i64()), (Some(1), Some(10_000)), "{read}");
    }
}
