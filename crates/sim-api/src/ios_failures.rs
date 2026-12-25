//! `failures_watch` on iOS (#4241): the crash reports the host files for a simulator's processes, the
//! ones `crash_reports` lists, as a long poll by cursor ([`sim_core::ips_feed`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::ips_feed::{Cursor, File, failure, page};

/// The longest one call waits.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting call lists the reports again: one directory read, and a file only once.
const POLL: Duration = Duration::from_millis(500);

/// What a call asks: where to start, how long to wait and the app.
#[derive(Debug)]
pub(crate) struct Request<'a> {
    cursor: Option<Cursor>,
    wait: Duration,
    app: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub(crate) fn parse(p: &'a Value) -> Result<Self, String> {
        let app = match p.get("bundle_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().ok_or_else(|| format!("`bundle_id` must be a string, not {v}"))?),
        };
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
