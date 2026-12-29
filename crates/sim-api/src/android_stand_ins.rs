//! `stand_ins` on Android (#5473): what the device's apps used that it only stands in for or lacks,
//! once per app and feature, found by [`sim_core::stand_ins`] in the log the device has kept since it
//! booted. The log is read as `logs {backend}` reads it: natively through simee's guest agent, or
//! with `adb logcat -d`. `crash_reports` repeats a crashed app's ([`crate::android_crash`]).

use std::cell::OnceCell;

use serde_json::{Value, json};
use sim_android::Android;
use sim_android::apps::Adb;
use sim_core::log_query::Buffer;
use sim_core::stand_ins::{StandIn, TAGS, date, find};

use crate::android_logs::{Filters, Query, SCAN_ALL, run_native, run_stock};
use crate::android_users::{stock_adb, users_native_check};
use crate::params::str_param;

/// The app asked for: what the call is refused for by its parameters alone ([`crate::android::EARLY`]).
pub(crate) fn app(p: &Value) -> Result<Option<&str>, String> {
    str_param(p, "bundle_id").map(sim_android::apps::package_name).transpose()
}

/// `stand_ins` for the device `d`: every app's, or `bundle_id`'s, oldest first.
pub(crate) fn stand_ins(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let app = app(p)?;
    if d.running.is_none() && !d.info.physical {
        return Err(format!("{} isn't running: stand_ins reads the running device's log, which starts again with each boot", d.info.name));
    }
    let (found, mut read) = read(android, d, p)?;
    let found: Vec<Value> = found.iter().filter(|s| app.is_none_or(|a| a == s.app)).map(StandIn::to_json).collect();
    // The log read's `backend_used` and `fallback_reason` are this call's.
    if let Some(o) = read.as_object_mut() {
        o.retain(|k, _| matches!(k.as_str(), "backend_used" | "fallback_reason"));
    }
    read["stand_ins"] = json!(found);
    Ok(read)
}

/// Every app's stand-ins in the log of `d`, and the log read's result.
pub(crate) fn read(android: &Android, d: &sim_android::Device, p: &Value) -> Result<(Vec<StandIn>, Value), String> {
    let q = query();
    let read = crate::backend::run(
        "stand_ins",
        sim_core::platform::Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (|_: &mut ()| users_native_check(d, android), |_: &mut (), agent| run_native(&agent, &q, None)),
        (|_: &mut ()| stock_adb(d, android), |_: &mut (), adb| run_stock(&adb, &q, None)),
    )?;
    let found = {
        let lines = read["lines"].as_array().into_iter().flatten().filter_map(Value::as_str);
        named(lines, &d.adb(android)?, !d.info.physical)
    };
    Ok((found, read))
}

/// The whole log, to the lines [`find`] reads.
fn query() -> Query {
    Query {
        buffers: vec![Buffer::Main, Buffer::System],
        since_ms: Some(1),
        clear: false,
        last: std::time::Duration::ZERO,
        lines: SCAN_ALL,
        filters: Filters { app: None, tags: TAGS.map(str::to_owned).to_vec(), min_level: 'I' },
    }
}

/// The stand-ins `lines` show, dated by the guest's day, a process whose start the log lost named by
/// the guest's `ps`. Either question is asked only when it is needed, and one that fails leaves out
/// what it would have said.
fn named<'a>(lines: impl Iterator<Item = &'a str>, adb: &Adb, emulated: bool) -> Vec<StandIn> {
    let running = OnceCell::new();
    let mut found = find(lines, emulated, |pid| {
        let running = running.get_or_init(|| adb.processes().unwrap_or_default());
        running.iter().find(|r| u32::try_from(r.pid) == Ok(pid)).and_then(|r| r.package.clone())
    });
    if !found.is_empty()
        && let Ok(day) = adb.exec("date", &["+%Y-%m-%d".to_owned()], &[], sim_android::procs::ExecLimits::default())
    {
        date(&mut found, &day.stdout);
    }
    found
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use crate::android_logs::tests::GuestRig;

    const SERIAL: &str = "emulator-5554";

    /// An app's start and two requests for Play services, then a service asked for by the process
    /// `ps` lists as `com.example.app` (4321), whose start the log lost.
    pub(crate) const LOG: &str = "\
12-26 21:50:47.865   640   671 I ActivityManager: Start proc 2414:com.example.maps/u0a150 for next-top-activity {com.example.maps/com.example.maps.MainActivity}
12-26 21:50:49.000  2414  2440 W GooglePlayServicesUtil: com.example.maps requires Google Play services, but they are missing.
12-26 21:50:50.000  2414  2440 W GooglePlayServicesUtil: com.example.maps requires Google Play services, but they are missing.
12-26 21:50:51.000  4321  4321 W SystemServiceRegistry: No service published for: face
";

    fn found(rig: &GuestRig) -> Vec<StandIn> {
        let adb = rig.adb(SERIAL);
        let read = run_stock(&adb, &query(), None).expect("logcat");
        named(read["lines"].as_array().expect("lines").iter().filter_map(Value::as_str), &adb, true)
    }

    #[test]
    fn the_whole_log_is_read_for_the_tags_alone_and_each_use_told_once() {
        let rig = GuestRig::new("standins");
        rig.guest_file("logcat.txt", LOG);
        rig.guest_program("date", "echo 2026-12-26\n");
        let got = found(&rig);
        let told: Vec<(&str, &str, &str)> = got.iter().map(|s| (s.app.as_str(), s.feature.as_str(), s.at.as_str())).collect();
        assert_eq!(
            told,
            [
                ("com.example.maps", "Google Play services", "2026-12-26 21:50:49.000"),
                ("com.example.app", "system service `face`", "2026-12-26 21:50:51.000"),
            ]
        );
        let calls = rig.guest_calls();
        let logcat = calls.iter().find(|c| c.starts_with("logcat ")).expect("logcat");
        assert!(logcat.contains("-b main -b system") || logcat.contains("-b main,system"), "{logcat}");
        assert!(logcat.ends_with("ActivityManager:I GooglePlayServicesUtil:I SystemServiceRegistry:I CameraService:I *:S"), "{logcat}");
    }

    #[test]
    fn a_log_of_ordinary_apps_gives_nothing_and_asks_nothing_more() {
        let rig = GuestRig::new("standins-none");
        rig.guest_file("logcat.txt", LOG.lines().next().expect("start"));
        assert_eq!(found(&rig), []);
        let calls = rig.guest_calls();
        assert!(!calls.iter().any(|c| c.starts_with("date") || c.starts_with("ps -A") || c.starts_with("pm ")), "{calls:?}");
    }
}
