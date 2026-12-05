//! A device's live log sources and its guest clock pair (#1043; design:
//! docs/design/record-playback.md, "One clock", section 2): what the recorder starts for a take or
//! ring that wants its logs, in place of #1042's empty default.
//!
//! - Android: `adb logcat -v threadtime,monotonic,usec`, stamped on the guest's
//!   `CLOCK_MONOTONIC`, and the guest pair that maps those stamps onto the recording clock: the
//!   tightest of [`DEFAULT_GUEST_READS`] reads in one persistent `adb shell`
//!   (`sim_android::guest_clock`), taken at start and again at `record_stop`. KVM has no counter
//!   offset to refine it with: the pair is all a KVM host has.
//! - iOS: `log stream --style ndjson` in the device's launchd namespace (as `logs {stream}` runs
//!   `log`), stamped in host continuous ticks (`machTimestamp`) and mapped exactly.
//!
//! A source that can't start is the caller's warning; the take records without it.

use std::io::BufReader;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use sim_android::apps::Adb;
use sim_core::clock::{DEFAULT_GUEST_READS, MonotonicPair};
use sim_core::logline::LogcatFormat;
use sim_core::platform::Platform;

use super::logs::{Format, LogSource};

/// What reads a device's guest clock pair, by its id and platform: `None` for a device whose log
/// stamps need none (iOS's are the host's own clock).
pub type GuestPairs = dyn Fn(&str, Platform) -> Result<Option<MonotonicPair>, String> + Send + Sync;

/// `adb logcat`'s arguments after `-s <serial>`: every buffer's lines stamped with the guest's
/// `CLOCK_MONOTONIC` in microseconds, from the newest line on (the recorder leaves out a line
/// from before the take began anyway).
pub(crate) const LOGCAT_ARGS: [&str; 5] = ["logcat", "-v", "threadtime,monotonic,usec", "-T", "1"];

/// The guest's `CLOCK_MONOTONIC` in nanoseconds: `ktime_get()` from the kernel's timer list,
/// which the shell user can't read, so through `su 0` (google_apis images have it) when the
/// direct read fails. A guest with neither prints no number and the pair is an error: the take's
/// logcat lines are then written on arrival with a `clock_unmapped:logcat` warning.
pub(crate) const GUEST_CLOCK_COMMAND: &str = "{ sed -n 's/^now at \\([0-9]*\\) nsecs.*/\\1/p' /proc/timer_list 2>/dev/null \
     || su 0 sed -n 's/^now at \\([0-9]*\\) nsecs.*/\\1/p' /proc/timer_list 2>/dev/null; } | head -n 1";

/// No guest pair (tests that give no fake).
pub(crate) fn no_guest_pair(_: &str, _: Platform) -> Result<Option<MonotonicPair>, String> {
    Ok(None)
}

/// adb bound to the running Android device `device` (an AVD name or adb serial).
fn adb_of(device: &str) -> Result<Adb, String> {
    let android = sim_android::Android::from_env();
    android.device(device)?.adb(&android)
}

/// The host's log sources for `device`.
pub(crate) fn host_sources(device: &str, platform: Platform) -> Result<Vec<LogSource>, String> {
    match platform {
        Platform::Android => Ok(vec![logcat(&adb_of(device)?)?]),
        Platform::Ios => ios::sources(device),
    }
}

/// The host's guest pair for `device`: Android's over adb, none for iOS.
pub(crate) fn host_guest_pair(device: &str, platform: Platform) -> Result<Option<MonotonicPair>, String> {
    match platform {
        Platform::Android => guest_pair(&adb_of(device)?).map(Some),
        Platform::Ios => Ok(None),
    }
}

/// The guest pair over one persistent `adb shell`.
pub(crate) fn guest_pair(adb: &Adb) -> Result<MonotonicPair, String> {
    adb.guest_pair(GUEST_CLOCK_COMMAND, DEFAULT_GUEST_READS, &[], &sim_hostclock::mono_ns)
}

/// A running `adb logcat` as a log source: its output, and a stop that ends the process.
pub(crate) fn logcat(adb: &Adb) -> Result<LogSource, String> {
    let mut child = Command::new(&adb.adb)
        .args(["-s", &adb.serial])
        .args(LOGCAT_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run {}: {e}", adb.adb.display()))?;
    let out = child.stdout.take().ok_or("adb logcat has no output to read")?;
    let child: Arc<Mutex<Child>> = Arc::new(Mutex::new(child));
    let stop = move || {
        let mut child = child.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = child.kill();
        let _ = child.wait();
    };
    Ok(LogSource {
        name: "logcat".into(),
        clock: "guest-monotonic".into(),
        format: Format::Logcat(LogcatFormat::Monotonic),
        timebase: None,
        lines: Box::new(BufReader::new(out)),
        stop: Box::new(stop),
    })
}

#[cfg(target_os = "macos")]
mod ios {
    use std::io::BufReader;

    use sim_core::clock::Timebase;

    use super::{Format, LogSource};

    /// `log stream --style ndjson` in the device's launchd namespace.
    pub(super) fn sources(udid: &str) -> Result<Vec<LogSource>, String> {
        let ctx = sim_coresim::Context::open(None).map_err(|e| e.to_string())?;
        let device = ctx.device(udid).map_err(|e| e.to_string())?;
        let args: Vec<String> = ["stream", "--style", "ndjson"].iter().map(|a| (*a).to_owned()).collect();
        let (pid, reader) = device.exec_stream("log", &args, &[]).map_err(|e| e.to_string())?;
        // As the kept log streams stop theirs: a signal, only while the output is open (#139).
        let stop = move || {
            let _ = sim_coresim::procs::terminate(pid);
        };
        let (numer, denom) = sim_hostclock::mach_timebase();
        Ok(vec![LogSource {
            name: "unified-log".into(),
            clock: "host-ticks".into(),
            format: Format::Ndjson,
            timebase: Some(Timebase { numer, denom }),
            lines: Box::new(BufReader::new(reader)),
            stop: Box::new(stop),
        }])
    }
}

#[cfg(not(target_os = "macos"))]
mod ios {
    use super::LogSource;

    pub(super) fn sources(_: &str) -> Result<Vec<LogSource>, String> {
        Err("unsupported: an iOS device's log is read only on macOS".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::BufRead;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use super::*;

    /// A fresh directory of this test's own.
    fn tmp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-record-live-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_adb(dir: &Path, body: &str) -> Adb {
        let path = dir.join("adb");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Adb {
            adb: path,
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines { query: Duration::from_secs(5), ..Default::default() },
        }
    }

    #[test]
    fn logcat_runs_adb_on_the_serial_with_monotonic_stamps_and_stops() {
        let dir = tmp("logcat");
        let args = dir.join("args");
        let adb = fake_adb(&dir, &format!(r#"echo "$*" > "{}"; echo "  1001.000000  10  11 I T: hello"; exec sleep 30"#, args.display()));
        let mut source = logcat(&adb).unwrap();
        assert_eq!((source.name.as_str(), source.clock.as_str()), ("logcat", "guest-monotonic"));
        assert_eq!(source.format, Format::Logcat(LogcatFormat::Monotonic));
        let mut line = String::new();
        source.lines.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "1001.000000  10  11 I T: hello");
        assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), "-s emulator-5554 logcat -v threadtime,monotonic,usec -T 1");
        // Stopping ends the process, so the reader sees the end of its output.
        (source.stop)();
        let mut rest = String::new();
        assert_eq!(source.lines.read_line(&mut rest).unwrap(), 0);
    }

    #[test]
    fn a_missing_adb_is_an_error_not_a_panic() {
        let adb = Adb {
            adb: "/nonexistent/adb".into(),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
        };
        assert!(logcat(&adb).err().unwrap().contains("couldn't run /nonexistent/adb"));
    }

    #[test]
    fn the_guest_pair_reads_the_clock_command_through_a_persistent_shell() {
        // The fake adb's `shell` is `sh`, and the guest's timer list is a file the fake's `sed`
        // can read: what a rooted guest prints.
        let dir = tmp("pair");
        let adb = fake_adb(&dir, r#"[ "$3" = shell ] && exec sh"#);
        let command = GUEST_CLOCK_COMMAND.replace("/proc/timer_list", &dir.join("timer_list").display().to_string()).replace("su 0 ", "");
        std::fs::write(dir.join("timer_list"), "Timer List Version: v0.9\nHRTIMER_MAX_CLOCK_BASES: 8\nnow at 424242 nsecs\n").unwrap();
        let pair = adb.guest_pair(&command, DEFAULT_GUEST_READS, &[], &sim_hostclock::mono_ns).unwrap();
        assert_eq!((pair.guest_ns, pair.reads), (424_242, DEFAULT_GUEST_READS));
        // A guest whose shell can read neither directly nor through su: no number, an error.
        // (`su 0` becomes plain `sed`: this host's `su` isn't the guest's.)
        let unreadable = GUEST_CLOCK_COMMAND.replace("/proc/timer_list", "/nonexistent/timer_list").replace("su 0 ", "");
        assert!(adb.guest_pair(&unreadable, 2, &[], &sim_hostclock::mono_ns).unwrap_err().contains("printed no number"));
    }

    #[test]
    fn ios_has_no_guest_pair_and_no_fake_means_none() {
        assert_eq!(host_guest_pair("any", Platform::Ios), Ok(None));
        assert_eq!(no_guest_pair("any", Platform::Android), Ok(None));
    }
}
