//! `crash_reports` on Android: the crashes the device's DropBoxManager kept (an app's Java crash,
//! ANR and native crash, a system app's, an old image's native tombstone), read with one guest
//! shell loop of `dumpsys dropbox --print` ([`sim_core::dropbox`]) and answered in iOS's shape: a
//! list of strings, newest first, each a report whose first line says when, what and where.

use std::time::Duration;

use serde_json::Value;
use sim_android::Android;

use crate::params::str_param;

/// How long the dump may run, and how much of it is read (an ANR's entry holds every thread's
/// stack, so a few can be megabytes).
const DUMP: sim_android::procs::ExecLimits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(30), max_bytes: 16 << 20 };

/// `crash_reports` for the running device `d`: every crash report, or `bundle_id`'s app's.
pub(crate) fn crash_reports(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let app = str_param(p, "bundle_id").map(sim_android::apps::package_name).transpose()?;
    reports(&d.adb(android)?, app)
}

/// The device's crash reports over `adb`, newest first; `app`'s alone when given.
fn reports(adb: &sim_android::apps::Adb, app: Option<&str>) -> Result<Value, String> {
    let ran = adb.exec("sh", &["-c".to_owned(), sim_core::dropbox::command()], &[], DUMP)?;
    if ran.exit_code.is_some_and(|c| c != 0) && ran.stdout.trim().is_empty() {
        return Err(format!("dumpsys dropbox failed: {}", ran.stderr.trim()));
    }
    let reports =
        sim_core::dropbox::parse(&ran.stdout).into_iter().filter(|e| app.is_none_or(|a| e.is_of(a))).map(|e| Value::String(e.report()));
    Ok(Value::Array(reports.collect()))
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::android_logs::tests::GuestRig;

    const SERIAL: &str = "emulator-5554";

    /// One app crash per tag the loop asks for, as each `dumpsys dropbox --print <tag>` prints it.
    fn dropbox(rig: &GuestRig) {
        let entry = |time: &str, tag: &str, process: &str, pid: u32, what: &str| {
            format!(
                "Drop box contents: 3 entries\nMax entries: 1000\nSearching for: {tag}\n\n========================================\n\
                 {time} {tag} (text, 300 bytes)\nProcess: {process}\nPID: {pid}\nPackage: {process} v1 (1.0)\n\n{what}\n\tat a.b.C.d(C.kt:1)\n\n"
            )
        };
        rig.guest_file(
            "dropbox.data_app_crash",
            &entry("2026-11-29 10:15:42", "data_app_crash", "com.example.app", 4321, "java.lang.RuntimeException: boom"),
        );
        rig.guest_file(
            "dropbox.system_app_crash",
            &entry("2026-11-29 10:16:00", "system_app_crash", "com.android.systemui", 900, "java.lang.Error: ui"),
        );
        let anr = "Drop box contents: 3 entries\nMax entries: 1000\nSearching for: data_app_anr\n\n========================================\n\
                   2026-11-29 09:00:00 data_app_anr (text, 100 bytes)\nProcess: com.example.app\nPID: 4000\nSubject: Broadcast of Intent\n\nCPU usage\n";
        rig.guest_file("dropbox.data_app_anr", anr);
    }

    #[test]
    fn every_crash_comes_back_newest_first_as_a_report() {
        let rig = GuestRig::new("crash-all");
        dropbox(&rig);
        let got = reports(&rig.adb(SERIAL), None).expect("reports");
        let firsts: Vec<&str> =
            got.as_array().expect("list").iter().map(|r| r.as_str().expect("string").lines().next().unwrap_or("")).collect();
        assert_eq!(
            firsts,
            [
                "2026-11-29 10:16:00 system_app_crash com.android.systemui pid 900: java.lang.Error: ui",
                "2026-11-29 10:15:42 data_app_crash com.example.app pid 4321: java.lang.RuntimeException: boom",
                "2026-11-29 09:00:00 data_app_anr com.example.app pid 4000: Broadcast of Intent",
            ]
        );
        // One dumpsys per crash tag, in one adb call.
        let asked = rig.guest_calls();
        let dumps: Vec<&String> = asked.iter().filter(|c| c.starts_with("dumpsys ")).collect();
        assert_eq!(dumps.len(), sim_core::dropbox::TAGS.len(), "{asked:?}");
        assert!(dumps.iter().all(|c| c.starts_with("dumpsys dropbox --print ")), "{asked:?}");
        assert_eq!(rig.adb_calls().len(), 1, "{:?}", rig.adb_calls());
    }

    #[test]
    fn an_app_gets_its_own_crashes_and_a_device_with_none_an_empty_list() {
        let rig = GuestRig::new("crash-app");
        dropbox(&rig);
        let mine = reports(&rig.adb(SERIAL), Some("com.example.app")).expect("reports");
        assert_eq!(mine.as_array().map(Vec::len), Some(2), "{mine}");
        assert!(mine.as_array().expect("list").iter().all(|r| r.as_str().is_some_and(|r| r.contains(" com.example.app pid "))), "{mine}");
        let empty = GuestRig::new("crash-none");
        assert_eq!(reports(&empty.adb(SERIAL), None), Ok(json!([])));
    }
}
