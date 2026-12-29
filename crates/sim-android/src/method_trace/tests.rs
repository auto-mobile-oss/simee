use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;
use crate::apps::Deadlines;
use crate::testing::{FAKE_METHOD_TRACE_ADB, write_script};

struct Rig {
    dir: PathBuf,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = PathBuf::from("/tmp").join(format!("sa-mt-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("rig dir");
        write_script(&dir.join("adb"), FAKE_METHOD_TRACE_ADB);
        std::fs::write(dir.join("pid"), "4321\n").expect("pid");
        Rig { dir }
    }

    fn set(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.dir.join(name), bytes).expect("answer");
    }

    fn fixture(&self) {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-trace/testdata/art-trace/compose-tiny.trace");
        std::fs::copy(&from, self.dir.join("trace")).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    }

    fn adb(&self) -> Adb {
        Adb {
            adb: self.dir.join("adb"),
            serial: "emulator-5712".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: Deadlines::default(),
            native: None,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("adb.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.replacen("-s emulator-5712 ", "", 1))
            .collect()
    }

    fn trace(&self, package: &str) -> Result<Captured, String> {
        self.adb().method_trace(package, Duration::from_millis(10))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_window_starts_stops_reads_and_removes_the_device_copy() {
    let rig = Rig::new("ok");
    rig.fixture();
    let got = rig.trace("com.example.app").expect("trace");
    assert_eq!(got.pid, 4321);
    assert_eq!((got.profile.entries, got.profile.threads.len(), got.cut), (5, 2, false));
    assert!(got.bytes > 100);
    let calls = rig.calls();
    let at = |prefix: &str| calls.iter().position(|c| c.starts_with(prefix)).unwrap_or_else(|| panic!("{prefix}: {calls:?}"));
    let start = at("shell am profile start --streaming com.example.app '/data/local/tmp/simee-method-trace-");
    let stop = at("shell am profile stop com.example.app");
    let read = at("exec-out cat '/data/local/tmp/simee-method-trace-");
    let rm = at("shell rm -f '/data/local/tmp/simee-method-trace-");
    assert!(start < stop && stop < read && read < rm, "{calls:?}");
}

#[test]
fn an_app_that_isnt_running_is_refused_before_anything_starts() {
    let rig = Rig::new("gone");
    std::fs::remove_file(rig.dir.join("pid")).expect("no pid");
    assert!(rig.trace("com.example.app").is_err_and(|e| e.contains("isn't running")));
    assert!(!rig.calls().iter().any(|c| c.contains("profile")), "{:?}", rig.calls());
    assert!(rig.trace("com.example.app; reboot").is_err());
}

#[test]
fn a_header_sized_file_means_the_app_isnt_profileable() {
    let rig = Rig::new("empty");
    rig.set("trace", &[0u8; 64]);
    let e = rig.trace("com.example.app").expect_err("nothing recorded");
    assert!(e.contains("debuggable") && e.contains("profileable"), "{e}");
    assert!(rig.calls().iter().any(|c| c.starts_with("shell rm -f")), "the copy is removed on a failure too");
}

#[test]
fn a_refused_start_says_why_and_still_cleans_up() {
    let rig = Rig::new("refused");
    rig.set("start-said", b"Error: Unknown package: com.example.app\n");
    let e = rig.trace("com.example.app").expect_err("refused");
    assert!(e.contains("Unknown package"), "{e}");
    let calls = rig.calls();
    assert!(calls.iter().any(|c| c.starts_with("shell am profile stop")), "{calls:?}");
    assert!(calls.iter().any(|c| c.starts_with("shell rm -f")), "{calls:?}");
    assert!(!calls.iter().any(|c| c.starts_with("exec-out cat")), "{calls:?}");
}

#[test]
fn a_missing_file_is_reported() {
    let rig = Rig::new("nofile");
    assert!(rig.trace("com.example.app").is_err_and(|e| e.contains("No such file")));
}

/// #5894: without the end mark the file didn't come whole, and that isn't the read's cap.
#[test]
fn a_trace_that_adb_cut_short_is_an_error() {
    let rig = Rig::new("cut");
    rig.fixture();
    rig.set("cut", b"");
    let e = rig.trace("com.example.app").expect_err("cut");
    assert!(e.contains("ended early") && e.contains("adb lost its connection"), "{e}");
}

#[test]
fn another_trace_version_is_named() {
    let rig = Rig::new("version");
    let mut bytes =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-trace/testdata/art-trace/compose-tiny.trace")).expect("fixture");
    bytes[4] = 0x05;
    rig.set("trace", &bytes);
    assert!(rig.trace("com.example.app").is_err_and(|e| e.contains("version 0xf05") || e.contains("version")));
}

#[test]
fn profile_errors_are_told_from_noise() {
    assert_eq!(profile_error(""), None);
    assert_eq!(profile_error("Starting profiler\n"), None);
    assert!(profile_error("Error: bad\n").is_some());
    assert!(profile_error("java.lang.SecurityException: x\n").is_some());
}
