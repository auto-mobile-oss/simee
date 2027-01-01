//! A device's live log sources and its guest clock pair (#1043; design:
//! docs/design/record-playback.md, "One clock", section 2): what the recorder starts for a take or
//! ring that wants its logs, in place of #1042's empty default.
//!
//! - Android: `logcat -v threadtime,monotonic,usec` over adb (simee's own client on a device its
//!   emu runs, else the binary), stamped on the guest's
//!   `CLOCK_MONOTONIC`, and the guest pair that maps those stamps onto the recording clock: the
//!   tightest of [`DEFAULT_GUEST_READS`] reads in one persistent shell
//!   (`sim_android::guest_clock`), taken at start and again at `record_stop`. KVM has no counter
//!   offset to refine it with: the pair is all a KVM host has.
//! - iOS: `log stream --style ndjson` in the device's launchd namespace (as `logs {stream}` runs
//!   `log`), stamped in host continuous ticks (`machTimestamp`) and mapped exactly.
//!
//! A source that can't start is the caller's warning; the take records without it.

use std::io::BufReader;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sim_android::apps::Adb;
use sim_core::clock::{DEFAULT_GUEST_READS, MonotonicPair};
use sim_core::logline::LogcatFormat;
use sim_core::platform::Platform;

use super::logs::{Format, LogSource};
use crate::stream::Target;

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

/// The host's log sources for `target`.
pub(crate) fn host_sources(target: &Target) -> Result<Vec<LogSource>, String> {
    match target.platform {
        Platform::Android => Ok(vec![logcat(&adb_of(&target.udid)?)?]),
        Platform::Ios => ios::sources(&target.udid, target.set.as_deref()),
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

/// A running logcat as a log source: its output, and a stop that ends it.
pub(crate) fn logcat(adb: &Adb) -> Result<LogSource, String> {
    let source = |lines, stop| LogSource {
        name: "logcat".into(),
        clock: "guest-monotonic".into(),
        format: Format::Logcat(LogcatFormat::Monotonic),
        timebase: None,
        lines,
        stop,
    };
    if let Some(stream) = adb.native_logcat(&LOGCAT_ARGS)? {
        let lines = stream.try_clone().map_err(|e| format!("logcat: {e}"))?;
        // Dropped uncalled, it closes with the reader's end, which ends the guest's logcat too.
        let stop = move || drop(stream.shutdown(std::net::Shutdown::Both));
        return Ok(source(Box::new(BufReader::new(lines)), Box::new(stop)));
    }
    let child = Command::new(adb.binary()?)
        .args(["-s", &adb.serial])
        .args(LOGCAT_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run {}: {e}", adb.adb.display()))?;
    let mut child = Reaped(Some(child));
    let out = child.0.as_mut().and_then(|c| c.stdout.take()).ok_or("adb logcat has no output to read")?;
    // Owned by the stop: called, it ends adb; dropped uncalled (a sink that couldn't open, a reader
    // thread that couldn't start), `Reaped`'s drop does.
    let stop = move || child.reap();
    Ok(source(Box::new(BufReader::new(out)), Box::new(stop)))
}

/// How long ending a source's process waits for it to exit before a thread of its own waits on.
const REAP_WAIT: Duration = Duration::from_secs(1);

/// A source's process, ended and waited for by [`Reaped::reap`] or, if that never runs, on drop:
/// no source leaves adb running, or a zombie.
pub(crate) struct Reaped(pub(crate) Option<Child>);

impl Reaped {
    /// Kills the process and waits up to [`REAP_WAIT`] for it; one that hasn't exited by then is
    /// waited for on a detached thread, so the caller never blocks longer.
    pub(crate) fn reap(&mut self) {
        let Some(mut child) = self.0.take() else { return };
        let _ = child.kill();
        let deadline = Instant::now() + REAP_WAIT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Ok(None) => break,
            }
        }
        let _ = std::thread::Builder::new().name("simee-record-reap".into()).spawn(move || {
            let _ = child.wait();
        });
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        self.reap();
    }
}

#[cfg(target_os = "macos")]
mod ios {
    use std::io::BufReader;

    use sim_core::clock::Timebase;

    use super::{Format, LogSource};

    /// `log stream --style ndjson` in the launchd namespace of the simulator `udid` of the device set
    /// `set` (`None`: the default one).
    pub(super) fn sources(udid: &str, set: Option<&str>) -> Result<Vec<LogSource>, String> {
        let ctx = sim_coresim::Context::open(set).map_err(|e| e.to_string())?;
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

    pub(super) fn sources(_: &str, _: Option<&str>) -> Result<Vec<LogSource>, String> {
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

    use sim_android::testing::write_script;

    use super::*;

    /// A fresh directory of this test's own.
    fn tmp(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("record-live-{tag}"))
    }

    fn fake_adb(dir: &Path, body: &str) -> Adb {
        let path = dir.join("adb");
        write_script(&path, &format!("{body}\n"));
        Adb {
            adb: path,
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines { query: Duration::from_secs(5), ..Default::default() },
            native: None,
        }
    }

    #[test]
    fn the_fake_adb_is_written_by_write_script() {
        let dir = tmp("probe");
        let adb = fake_adb(&dir, "echo hi");
        let text = std::fs::read_to_string(&adb.adb).unwrap();
        assert!(text.contains("SIMEE_FAKE_PROBE"), "no probe guard: {text}");
        assert_eq!(text.matches("#!/bin/sh").count(), 1, "one shebang: {text}");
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

    /// #6350: the reader looked every simulator up in the default device set. A set that isn't there is
    /// refused by its path before the simulator service is asked, so this needs no simulator.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_simulators_log_is_read_in_its_own_device_set() {
        let set = tmp("set").join("not-made").display().to_string();
        let target = Target {
            platform: Platform::Ios,
            udid: "00000000-0000-0000-0000-000000006350".into(),
            name: "phone".into(),
            state: sim_core::device::DeviceState::Booted,
            avd_dir: None,
            screen: None,
            set: Some(set.clone()),
            external: false,
        };
        let err = host_sources(&target).err().unwrap();
        assert!(err.contains(&set), "looked in the device's set: {err}");
    }

    #[test]
    fn a_missing_adb_is_an_error_not_a_panic() {
        let adb = Adb {
            adb: "/nonexistent/adb".into(),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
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
    fn the_guest_pair_falls_back_to_su_when_the_shell_cannot_read_the_timer_list() {
        // The timer list is unreadable to the shell user (mode 000); the fake `su 0` is what a
        // google_apis guest's su does: it reads it as root (here: makes it readable, then runs).
        let dir = tmp("su");
        let timer_list = dir.join("timer_list");
        std::fs::write(&timer_list, "Timer List Version: v0.9\nnow at 515151 nsecs\n").unwrap();
        std::fs::set_permissions(&timer_list, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&timer_list).is_ok() {
            eprintln!("SKIP: running as root, the direct read can't fail");
            return;
        }
        let marker = dir.join("su-ran");
        let su = dir.join("su");
        write_script(
            &su,
            &format!(
                "[ \"$1\" = 0 ] || exit 1\nshift\ntouch \"{}\"\nfor a; do last=$a; done\nchmod 600 \"$last\"\nexec \"$@\"\n",
                marker.display()
            ),
        );
        let adb = fake_adb(&dir, &format!(r#"[ "$3" = shell ] && PATH="{}:$PATH" exec sh"#, dir.display()));
        let command = GUEST_CLOCK_COMMAND.replace("/proc/timer_list", &timer_list.display().to_string());
        assert!(command.contains("|| su 0 sed"), "the fallback is the command's own: {command}");
        let pair = adb.guest_pair(&command, 2, &[], &sim_hostclock::mono_ns).unwrap();
        assert_eq!(pair.guest_ns, 515_151);
        assert!(marker.exists(), "read through su");
    }

    /// Whether `pid` is still a process (running or a zombie not yet waited for).
    fn alive(pid: &str) -> bool {
        Command::new("kill").args(["-0", pid]).stderr(Stdio::null()).status().unwrap().success()
    }

    #[test]
    fn a_logcat_dropped_without_its_stop_is_killed_and_reaped() {
        let dir = tmp("drop");
        let pidfile = dir.join("pid");
        let adb = fake_adb(&dir, &format!(r#"echo $$ > "{}"; exec sleep 30"#, pidfile.display()));
        let source = logcat(&adb).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Ok(pid) = std::fs::read_to_string(&pidfile)
                && !pid.trim().is_empty()
            {
                break pid.trim().to_owned();
            }
            assert!(Instant::now() < deadline, "the fake adb never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(alive(&pid));
        // As a take does when the log file can't open: the source goes, its stop never called.
        drop(source);
        assert!(!alive(&pid), "killed and waited for, no zombie left");
    }

    #[test]
    fn reaping_a_child_twice_or_after_its_stop_is_harmless() {
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id().to_string();
        let mut reaped = Reaped(Some(child));
        reaped.reap();
        assert!(!alive(&pid));
        reaped.reap();
        drop(reaped);
    }

    #[test]
    fn ios_has_no_guest_pair_and_no_fake_means_none() {
        assert_eq!(host_guest_pair("any", Platform::Ios), Ok(None));
        assert_eq!(no_guest_pair("any", Platform::Android), Ok(None));
    }
}
