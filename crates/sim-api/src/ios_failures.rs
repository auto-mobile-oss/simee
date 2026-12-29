//! `failures_watch` on iOS (#4241): the crash reports the host files for a simulator's processes, the
//! ones `crash_reports` lists, as a long poll by cursor ([`sim_core::ips_feed`]). And `crash_reports`
//! itself, whose `wait_ms` waits for the reports still to come ([`sim_core::crash_drain`], #4283).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::app_state::{Clock, HostClock, Poll};
use sim_core::crash_drain;
use sim_core::ips_feed::{Cursor, File, failure, page};

/// The longest one call waits.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting call lists the reports again: one directory read, and a file only once.
const POLL: Duration = Duration::from_millis(500);

/// The app a call is for, if it names one.
fn app(p: &Value) -> Result<Option<&str>, String> {
    match p.get("bundle_id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or_else(|| format!("`bundle_id` must be a string, not {v}")),
    }
}

/// What `crash_reports` refuses by its parameters alone: the app, `details` and the wait.
pub(crate) fn reports_request(p: &Value) -> Result<(Option<&str>, bool, Option<Duration>), String> {
    Ok((app(p)?, crate::params::opt_bool(p, "details")?.unwrap_or(false), crash_drain::wait_ms(p)?))
}

/// What a call asks: where to start, how long to wait and the app.
#[derive(Debug)]
pub(crate) struct Request<'a> {
    cursor: Option<Cursor>,
    wait: Duration,
    app: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub(crate) fn parse(p: &'a Value) -> Result<Self, String> {
        let app = app(p)?;
        let cursor = match p.get("cursor") {
            None | Some(Value::Null) => None,
            Some(v) => Some(Cursor::parse(v.as_str().ok_or_else(|| format!("`cursor` must be a string, not {v}"))?)?),
        };
        let wait = match p.get("wait_ms") {
            None | Some(Value::Null) => Duration::ZERO,
            Some(v) => {
                Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?)
            }
        };
        Ok(Self { cursor, wait: wait.min(MAX_WAIT), app })
    }
}

/// Runs `request` for the simulator `udid`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn watch(udid: &str, request: Request<'_>) -> Result<Value, String> {
    watch_with(udid, request, POLL, &|| files(sim_debug::storage::crash_reports(udid)))
}

/// The files at `paths` with their times; one that is gone since it was listed is left out.
fn files(paths: Vec<String>) -> Vec<File> {
    let written = |path: &str| {
        let time = std::fs::metadata(path).ok()?.modified().ok()?;
        u64::try_from(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()).ok()
    };
    paths.into_iter().filter_map(|path| written(&path).map(|written_ms| File { path, written_ms })).collect()
}

fn watch_with(udid: &str, request: Request<'_>, poll: Duration, list: &dyn Fn() -> Vec<File>) -> Result<Value, String> {
    let deadline = Instant::now() + request.wait;
    let (mut from, mut gap) = (request.cursor, false);
    loop {
        let got = page(list(), from.as_ref());
        gap |= got.gap;
        let failures: Vec<Value> = got.new.iter().filter_map(|f| read(&f.path, udid, request.app)).collect();
        let started = from.is_none();
        let now = Instant::now();
        if started || !failures.is_empty() || now >= deadline {
            let mut out = json!({"cursor": got.cursor.encode(), "failures": failures});
            if gap {
                out["missed_possible"] = Value::Bool(true);
            }
            return Ok(out);
        }
        if crate::progress::call_canceled() {
            return Err("canceled: failures_watch was canceled while it waited".into());
        }
        from = Some(got.cursor);
        std::thread::sleep(poll.min(deadline - now));
    }
}

/// The report at `path` as a failure: None for a host program's that only names the device (#4195),
/// and for another app's than `app`.
fn read(path: &str, udid: &str, app: Option<&str>) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    if !sim_core::device_proc::report_is_device_process(&text, udid) {
        return None;
    }
    let f = failure(path, &text);
    app.is_none_or(|a| f["package"] == a).then_some(f)
}

/// A `failures_watch` entry as `crash_reports {details}` lists it: without the report's text, and
/// null for what the report doesn't say.
fn entry(mut failure: Value) -> Value {
    if let Some(o) = failure.as_object_mut() {
        o.remove("report");
        for v in o.values_mut().filter(|v| v.as_str() == Some("")) {
            *v = Value::Null;
        }
    }
    failure
}

/// `crash_reports` for the simulator `udid`: its reports, newest first, as paths or, with `details`,
/// as [`entry`]s; `bundle_id`'s alone when given (#5588), which a report that names no app isn't.
/// With `wait_ms`, the paths stay under `reports` and the entries go under `details`, once the
/// processes (that app's, with `bundle_id`) that `log` (the device's log lines for [`crash_drain::IOS_PREDICATE`], over
/// [`crash_drain::WINDOW`]) says crashed have theirs, or the wait is over.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn reports(udid: &str, p: &Value, log: impl FnOnce() -> Result<Vec<String>, String>) -> Result<Value, String> {
    let now_ms = u64::try_from(crate::ios_logs::wall_ms()).unwrap_or(0);
    reports_with(&mut HostClock, now_ms, udid, p, log, &|| files(sim_debug::storage::crash_reports(udid)))
}

fn reports_with(
    clock: &mut impl Clock,
    now_ms: u64,
    udid: &str,
    p: &Value,
    log: impl FnOnce() -> Result<Vec<String>, String>,
    list: &dyn Fn() -> Vec<File>,
) -> Result<Value, String> {
    let (app, details, wait) = reports_request(p)?;
    // Only the device's own processes: a host program run in its environment leaves a host report with the UDID in it (#4195).
    // A report is whole once it has its name, so each is read once.
    let mut seen: HashMap<String, Option<(Option<u32>, Value)>> = HashMap::new();
    let since_ms = now_ms.saturating_sub(crash_drain::WINDOW.as_millis() as u64);
    let mut look = || {
        let (mut reports, mut pids) = (Vec::new(), Vec::new());
        for file in list() {
            let report = seen.entry(file.path.clone()).or_insert_with(|| {
                let report = read(&file.path, udid, app)?;
                let pid = report["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
                Some((pid, entry(report)))
            });
            let Some((pid, report)) = report else { continue };
            // An older report can name an earlier process with the same pid.
            pids.extend(pid.filter(|_| file.written_ms >= since_ms));
            reports.push(report.clone());
        }
        Ok((reports, pids))
    };
    let paths = |reports: &[Value]| reports.iter().map(|r| r["path"].clone()).collect::<Vec<_>>();
    let Some(limit) = wait else {
        return look().map(|(reports, _)| if details { json!(reports) } else { json!(paths(&reports)) });
    };
    // An app's process goes by its bundle id there.
    let ours = |e: &crash_drain::Ended| app.is_none_or(|a| e.process == a);
    let ended = log().map(|lines| crash_drain::ios_ended(&lines).into_iter().filter(ours).collect());
    let (reports, mut answer) = crash_drain::drain(clock, Poll { limit, interval: POLL }, ended, look, crate::progress::call_canceled)?;
    // Always paths: a client reads `reports` as a list of strings.
    answer["reports"] = json!(paths(&reports));
    if details {
        answer["details"] = json!(reports);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "6F1C2B7E-0000-4000-8000-000000000001";
    const SETTINGS: &str = include_str!("../../sim-core/testdata/ips-settings-abort-ios27.ips");

    struct Reports(sim_core::scratch::Scratch);

    impl Reports {
        fn file(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).expect("report");
        }
        fn list(&self) -> Vec<File> {
            let mut paths: Vec<String> =
                std::fs::read_dir(self.0.join("")).expect("dir").flatten().map(|e| e.path().to_string_lossy().into_owned()).collect();
            paths.retain(|p| !p.contains("/."));
            paths.sort();
            files(paths)
        }
        fn watch(&self, p: &Value) -> Value {
            watch_with(UDID, Request::parse(p).expect("request"), Duration::from_millis(5), &|| self.list()).expect("watch")
        }
    }

    fn reports(tag: &str) -> Reports {
        Reports(sim_core::scratch::Scratch::new(&format!("simee-ios-failures-{tag}")))
    }

    fn processes(v: &Value) -> Vec<&str> {
        v["failures"].as_array().expect("failures").iter().filter_map(|f| f["process"].as_str()).collect()
    }

    #[test]
    fn a_crash_after_the_cursor_is_answered_once_whole() {
        let r = reports("once");
        r.file("old.ips", SETTINGS);
        let start = r.watch(&json!({}));
        assert_eq!(start["failures"], json!([]), "the first call only says where the feed stands");
        r.file("new.ips", SETTINGS);
        let got = r.watch(&json!({"cursor": start["cursor"]}));
        assert_eq!(processes(&got), ["Preferences"], "{got}");
        assert_eq!((got["failures"][0]["report"].as_str(), got.get("missed_possible")), (Some(SETTINGS), None));
        assert_eq!(r.watch(&json!({"cursor": got["cursor"]}))["failures"], json!([]));
    }

    #[test]
    fn only_the_devices_and_the_named_apps_reports_are_answered() {
        let r = reports("app");
        r.file("old.ips", SETTINGS);
        let cursor = r.watch(&json!({}))["cursor"].clone();
        r.file("maps.ips", &SETTINGS.replace("com.apple.Preferences", "com.apple.Maps").replace("\"Preferences\"", "\"Maps\""));
        r.file("other-device.ips", &SETTINGS.replace(UDID, "6F1C2B7E-0000-4000-8000-000000000002"));
        r.file("host.ips", &SETTINGS.replace("/Volumes/VOLUME/*/Preferences.app/Preferences", "/bin/bash"));
        assert_eq!(processes(&r.watch(&json!({"cursor": cursor}))), ["Maps"]);
        assert_eq!(processes(&r.watch(&json!({"cursor": cursor, "bundle_id": "com.apple.Maps"}))), ["Maps"]);
        assert!(processes(&r.watch(&json!({"cursor": cursor, "bundle_id": "com.apple.Preferences"}))).is_empty());
    }

    #[test]
    fn a_wait_ends_when_a_report_is_filed_and_at_its_limit() {
        let r = reports("wait");
        let cursor = r.watch(&json!({}))["cursor"].clone();
        let none = r.watch(&json!({"cursor": cursor, "wait_ms": 20}));
        assert_eq!((&none["failures"], &none["cursor"]), (&json!([]), &cursor));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                // As ReportCrash does: whole before it has a report's name.
                r.file(".new.ips", SETTINGS);
                std::fs::rename(r.0.join(".new.ips"), r.0.join("new.ips")).expect("rename");
            });
            assert_eq!(processes(&r.watch(&json!({"cursor": cursor, "wait_ms": 30_000}))), ["Preferences"]);
        });
    }

    /// A clock that moves only when a wait sleeps, calling `on` with how long it has slept.
    struct Slept<F: FnMut(Duration)>(Instant, Duration, F);

    impl<F: FnMut(Duration)> Clock for Slept<F> {
        fn now(&self) -> Instant {
            self.0 + self.1
        }
        fn sleep(&mut self, d: Duration) {
            self.1 += d;
            (self.2)(self.1);
        }
    }

    /// The device's log of a crash of Settings as `pid`.
    fn crashed(pid: u32) -> Vec<String> {
        vec![format!(
            "2026-12-27 02:13:27.482 Df launchd_sim[17745:1280a578] [user/501/UIKitApplication:com.apple.Preferences[b50f][rb-legacy] \
             [{pid}]:] exited due to SIGABRT | sent by simee[811], ran for 1998ms"
        )]
    }

    #[test]
    fn crash_reports_waits_for_the_report_of_a_process_that_crashed() {
        let r = reports("drain");
        // A report of an earlier process with the crashed one's pid, written long ago.
        r.file("old.ips", SETTINGS);
        let now = crate::ios_logs::wall_ms() as u64;
        let file = |name: &str, written_ms| File { path: r.0.join(name).to_string_lossy().into_owned(), written_ms };
        let list = || {
            let new = r.0.join("new.ips").exists().then(|| file("new.ips", now + 20_000));
            new.into_iter().chain([file("old.ips", now - 3_600_000)]).collect()
        };
        let mut clock = Slept(Instant::now(), Duration::ZERO, |slept| {
            if slept == Duration::from_secs(20) {
                r.file("new.ips", SETTINGS);
            }
        });
        let ask = json!({"wait_ms": 30_000});
        // As a list, without `wait_ms`: the log isn't read.
        let plain = reports_with(&mut clock, now, UDID, &json!({}), || panic!("the log was read"), &list).expect("list");
        assert_eq!(plain, json!([file("old.ips", 0).path]));
        let got = reports_with(&mut clock, now, UDID, &ask, || Ok(crashed(71368)), &list).expect("drained");
        assert_eq!((&got["pending"], &got["unreported"]), (&json!(false), &json!([])));
        assert_eq!(got["reports"].as_array().map(Vec::len), Some(2), "{got}");
        assert_eq!(clock.1, Duration::from_secs(20));
    }

    /// Two crashed processes and a report that says little: the filter keeps the app's alone, in both forms.
    #[test]
    fn crash_reports_of_one_app_and_with_details() {
        let r = reports("by-app");
        r.file("a.ips", SETTINGS);
        r.file("b.ips", &SETTINGS.replace("com.apple.Preferences", "com.apple.Maps").replace("\"Preferences\"", "\"Maps\""));
        // Only its program's path can be read: the device's, and no app's.
        r.file("c.ips", &format!("cut short\nPath: /x/CoreSimulator/Devices/{UDID}/data/com.apple.Maps/Maps\n"));
        let path = |name: &str| r.0.join(name).to_string_lossy().into_owned();
        let ask = |p: Value| {
            let mut clock = Slept(Instant::now(), Duration::ZERO, |_| {});
            reports_with(&mut clock, 0, UDID, &p, || Ok([crashed(5), crashed(71368)].concat()), &|| r.list()).expect("reports")
        };
        assert_eq!(ask(json!({})), json!([path("a.ips"), path("b.ips"), path("c.ips")]));
        assert_eq!(ask(json!({"bundle_id": "com.apple.Maps"})), json!([path("b.ips")]));
        assert_eq!(ask(json!({"bundle_id": "com.example.none", "details": true})), json!([]));

        let maps = ask(json!({"bundle_id": "com.apple.Maps", "details": true}));
        assert_eq!(maps.as_array().map(Vec::len), Some(1), "{maps}");
        // `failures_watch`'s entry of the same report, but for its text.
        let mut watched = failure(&path("b.ips"), &std::fs::read_to_string(path("b.ips")).expect("report"));
        watched.as_object_mut().expect("entry").remove("report");
        assert_eq!(maps[0], watched);
        for key in ["at", "tag", "process", "pid", "package", "path"] {
            assert!(!maps[0][key].is_null(), "{key}: {maps}");
        }

        let all = ask(json!({"details": true}));
        assert_eq!(all.as_array().map(Vec::len), Some(3), "{all}");
        let little = &all[2];
        assert_eq!(little["path"], json!(path("c.ips")));
        for key in ["at", "tag", "process", "pid", "package"] {
            assert!(little[key].is_null(), "{key}: {little}");
        }

        // `wait_ms` waits for the named app's processes alone, and answers the same entries.
        let drained = ask(json!({"bundle_id": "com.apple.Maps", "details": true, "wait_ms": 5000}));
        assert_eq!((&drained["pending"], &drained["details"]), (&json!(false), &maps), "{drained}");
        assert_eq!(drained["reports"], json!([path("b.ips")]));
        let settings = ask(json!({"bundle_id": "com.apple.Preferences", "wait_ms": 5000}));
        assert_eq!((&settings["pending"], &settings["unreported"][0]["pid"]), (&json!(true), &json!(5)), "{settings}");
        assert!(settings.get("details").is_none(), "{settings}");
    }

    #[test]
    fn a_process_no_report_names_is_answered_as_pending() {
        let r = reports("drain-left");
        r.file("a.ips", SETTINGS);
        let now = crate::ios_logs::wall_ms() as u64;
        let mut clock = Slept(Instant::now(), Duration::ZERO, |_| {});
        let ask = json!({"wait_ms": 5000});
        let got = reports_with(&mut clock, now, UDID, &ask, || Ok(crashed(5)), &|| r.list()).expect("answer");
        assert_eq!((&got["pending"], &got["unreported"][0]["pid"]), (&json!(true), &json!(5)), "{got}");
        assert_eq!(got["unreported"][0]["process"], "com.apple.Preferences");
        assert_eq!(clock.1, Duration::from_secs(5));
        // A device whose log can't be read still answers its reports, at once.
        let got = reports_with(&mut clock, now, UDID, &ask, || Err("not booted".into()), &|| r.list()).expect("answer");
        assert_eq!((&got["pending"], &got["pending_unknown"]), (&Value::Null, &json!("not booted")));
        assert_eq!((got["reports"].as_array().map(Vec::len), clock.1), (Some(1), Duration::from_secs(5)));
    }

    #[test]
    fn a_bad_cursor_wait_or_app_is_refused() {
        for (p, said) in [
            (json!({"cursor": "f2||"}), "`cursor`"),
            (json!({"cursor": 3}), "cursor"),
            (json!({"wait_ms": -1}), "`wait_ms` must be a whole number"),
            (json!({"bundle_id": 3}), "`bundle_id` must be a string"),
        ] {
            assert!(Request::parse(&p).expect_err(said).contains(said), "{p}");
        }
    }
}
