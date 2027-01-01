//! `crash_reports {wait_ms}` (#4283): waits for the crash reports that are still to come. macOS files
//! an iOS app's report seconds after the crash (20 s measured, 60 to 90 s on a loaded Mac) and
//! Android's DropBox entry takes a second or two, so a list read right after a crash can miss it.
//!
//! What says that a process crashed is the device's own log, read once as the call starts:
//!
//! - iOS: `launchd_sim`'s line for every process it reaps ([`ios_ended`]), `[user/501/<label>
//!   [<pid>]:] exited due to SIGTRAP | sent by exc handler[<pid>], ran for 1998ms`. A signal that
//!   makes a report counts, and a termination whose context says `reportType:CrashLog`. SIGKILL,
//!   SIGTERM and an exit code don't: macOS files nothing for them.
//! - Android: the `crash` log buffer ([`android_ended`]), where the runtime writes an uncaught
//!   exception and `debuggerd` a native crash, each with its pid. An ANR isn't a process that ended.
//!
//! It is evidence, not proof: macOS stops filing reports for a program that keeps crashing, and Android
//! limits how often DropBox takes one app's, so a process can stay unreported for good. That is why
//! only the last [`WINDOW`] counts and why the answer names the processes.

use std::time::Duration;

use serde_json::{Value, json};

use crate::app_state::{Clock, CrashSignal, Poll, wait};

/// The longest `wait_ms`, as `failures_watch`'s: more is this.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// How far back a crash with no report still counts: a report has taken 90 s on a loaded Mac.
pub const WINDOW: Duration = Duration::from_secs(120);

/// The `log show` predicate for the lines [`ios_ended`] reads.
pub const IOS_PREDICATE: &str =
    r#"process == "launchd_sim" AND (eventMessage CONTAINS "exited due to SIG" OR eventMessage CONTAINS "reportType:CrashLog")"#;

/// A process that crashed, by the device's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub pid: u32,
    /// Its name: an iOS app's bundle id, another program's launchd label, an Android process's name.
    pub process: String,
    /// What the log says of its end.
    pub reason: String,
}

/// `wait_ms` in `p`: `None` when it isn't there.
pub fn wait_ms(p: &Value) -> Result<Option<Duration>, String> {
    match p.get("wait_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let ms = v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?;
            Ok(Some(Duration::from_millis(ms).min(MAX_WAIT)))
        }
    }
}

/// The processes that crashed, from `log show --style compact`'s lines for [`IOS_PREDICATE`]. A
/// message can go on over several lines (a termination context does).
pub fn ios_ended(lines: &[String]) -> Vec<Ended> {
    ios_ended_at(lines).into_iter().map(|(_, _, ended)| ended).collect()
}

/// [`ios_ended`] with the log's stamp of each (`2026-12-31 21:43:11.123 Df`) and whether it is an app.
pub fn ios_ended_at(lines: &[String]) -> Vec<(String, bool, Ended)> {
    let mut messages: Vec<(String, String)> = Vec::new();
    for line in lines {
        match line.split_once(" launchd_sim[").and_then(|(at, rest)| Some((at, rest.split_once("] ")?.1))) {
            Some((at, message)) => messages.push((at.to_owned(), message.to_owned())),
            None => {
                if let Some((_, last)) = messages.last_mut() {
                    last.push('\n');
                    last.push_str(line);
                }
            }
        }
    }
    let app = |m: &str| m.split("]:] ").next().is_some_and(|job| job.contains("UIKitApplication:"));
    messages.into_iter().filter_map(|(at, m)| Some((at, app(&m), ios_message(&m)?))).collect()
}

fn ios_message(message: &str) -> Option<Ended> {
    let (job, why) = message.strip_prefix('[')?.split_once("]:] ")?;
    let (label, pid) = job.rsplit_once(" [")?;
    let signal = why.strip_prefix("exited due to ").and_then(|w| w.split([' ', ',']).next()).unwrap_or("");
    let reported = signal == "SIGSYS" || CrashSignal::parse(&json!({"signal": signal})).is_ok();
    if !reported && !why.contains("reportType:CrashLog") {
        return None;
    }
    let label = label.rsplit_once('/').map_or(label, |(_, name)| name);
    let process = label.strip_prefix("UIKitApplication:").map_or(label, |app| app.split('[').next().unwrap_or(app));
    let reason = why.lines().next().unwrap_or("").split(", ran for ").next().unwrap_or("");
    Some(Ended { pid: pid.parse().ok()?, process: process.to_owned(), reason: reason.to_owned() })
}

/// The processes that crashed, from the lines of `logcat -b crash -v raw`: a Java exception (`Process:
/// <name>, PID: n`, then the exception) or a native signal (`pid: n, …  >>> <name> <<<`, then `signal
/// 11 (SIGSEGV), …`).
pub fn android_ended(log: &str) -> Vec<Ended> {
    let lines: Vec<&str> = log.lines().map(str::trim).collect();
    let of = |(i, line): (usize, &&str)| {
        let mut after = lines[i + 1..].iter();
        let (process, pid, reason) = if let Some((process, pid)) = line.strip_prefix("Process: ").and_then(|l| l.split_once(", PID: ")) {
            (process, pid, after.next())
        } else {
            let (head, tail) = line.split_once(">>> ")?;
            let pid = head.strip_prefix("pid: ")?.split(',').next()?;
            (tail.split_once(" <<<")?.0, pid, after.take(6).find(|l| l.starts_with("signal ")))
        };
        Some(Ended { pid: pid.trim().parse().ok()?, process: process.to_owned(), reason: reason.copied().unwrap_or("").to_owned() })
    };
    lines.iter().enumerate().filter_map(of).collect()
}

/// Reads the reports with `read` (what it read and the pids they name) until they name every process
/// of `ended` or `poll.limit` has passed, and answers `crash_reports {wait_ms}` but for its
/// `reports`: `pending` (null with `pending_unknown` when the log couldn't be read, which waits for
/// nothing) and `unreported`, the processes no report names.
pub fn drain<C: Clock + ?Sized, T>(
    c: &mut C,
    poll: Poll,
    ended: Result<Vec<Ended>, String>,
    mut read: impl FnMut() -> Result<(T, Vec<u32>), String>,
    canceled: impl Fn() -> bool,
) -> Result<(T, Value), String> {
    let (ended, unknown) = match ended {
        Ok(ended) => (ended, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let left = |pids: &[u32]| ended.iter().filter(|e| !pids.contains(&e.pid)).collect::<Vec<_>>();
    let ((reports, pids), ..) = wait(c, poll, |_| read(), |(_, pids)| left(pids).is_empty() || canceled())?;
    if canceled() {
        return Err("canceled: crash_reports was canceled while it waited".into());
    }
    let unreported: Vec<Value> = left(&pids).iter().map(|e| json!({"pid": e.pid, "process": e.process, "reason": e.reason})).collect();
    let mut answer = json!({"pending": !unreported.is_empty(), "unreported": unreported});
    if let Some(why) = unknown {
        answer["pending"] = Value::Null;
        answer["pending_unknown"] = json!(why);
    }
    Ok((reports, answer))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Instant;

    use super::*;

    /// `log show` lines of an iOS 27.2 simulator, the app's name changed; the last two as a termination
    /// with a report is written.
    const LAUNCHD: &str = r"Timestamp               Ty Process[PID:TID]
2026-12-27 02:13:27.482 Df launchd_sim[17745:1280a578] [user/501/UIKitApplication:dev.example.app[b50f][rb-legacy] [76121]:] exited due to SIGTRAP | sent by exc handler[76121], ran for 1998ms
2026-12-25 07:51:25.073 Df launchd_sim[17745:1280a578] [user/501/com.apple.intelligencetasksd [43216]:] exited due to SIGABRT | sent by simee[811], ran for 230ms
2026-12-25 06:45:07.471 Df launchd_sim[17745:1280a578] [pid/51264/com.apple.SettingsServices.SearchReindex [51300]:] exited due to SIGSEGV | sent by exc handler[51300], ran for 10026ms
2026-12-25 07:51:26.000 Df launchd_sim[17745:1280a578] [user/501/com.apple.a [1]:] exited due to SIGKILL | sent by launchd_sim[17745] during system shutdown, ran for 9ms
2026-12-25 07:51:26.000 Df launchd_sim[17745:1280a578] [user/501/com.apple.b [2]:] exited due to SIGTERM | sent by simctl[900], ran for 9ms
2026-12-25 07:51:26.000 Df launchd_sim[17745:1280a578] [user/501/com.apple.c [3]:] exited due to exit(1), ran for 9ms
2026-12-25 07:51:26.000 Df launchd_sim[17745:1280a578] [user/501/UIKitApplication:dev.example.c[aa][rb-legacy] [4]:] exited with exit reason (namespace: 10 code: 0xfbfbfbfb) - OS_REASON_SPRINGBOARD | <RBSTerminateContext| domain:10 code:0xFBFBFBFB explanation:Termination requested
ProcessState: Running reportType:None maxTerminationResistance:Interactive>, ran for 9ms
2026-12-25 07:51:26.000 Df launchd_sim[17745:1280a578] [user/501/UIKitApplication:dev.example.w[aa][rb-legacy] [5]:] exited with exit reason (namespace: 10 code: 0x8badf00d) - OS_REASON_SPRINGBOARD | <RBSTerminateContext| domain:10 code:0x8BADF00D explanation:scene-update watchdog
ProcessState: Running reportType:CrashLog maxTerminationResistance:Interactive>, ran for 9ms";

    fn ended(pid: u32) -> Ended {
        Ended { pid, process: "dev.example.app".into(), reason: "exited due to SIGTRAP".into() }
    }

    #[test]
    fn launchds_lines_name_the_processes_that_make_a_report() {
        let lines: Vec<String> = LAUNCHD.lines().map(str::to_owned).collect();
        let got = ios_ended(&lines);
        let short: Vec<(u32, &str)> = got.iter().map(|e| (e.pid, e.process.as_str())).collect();
        assert_eq!(
            short,
            [
                (76121, "dev.example.app"),
                (43216, "com.apple.intelligencetasksd"),
                (51300, "com.apple.SettingsServices.SearchReindex"),
                (5, "dev.example.w"),
            ]
        );
        assert_eq!(got[0].reason, "exited due to SIGTRAP | sent by exc handler[76121]");
        assert!(got[3].reason.contains("0x8BADF00D") && !got[3].reason.contains('\n'), "{}", got[3].reason);
        assert!(ios_ended(&["Timestamp               Ty Process[PID:TID]".into()]).is_empty());
    }

    #[test]
    fn androids_crash_log_names_java_and_native_crashes() {
        let log = "--------- beginning of crash\nFATAL EXCEPTION: main\nProcess: com.example.app, PID: 9\njava.lang.IllegalStateException: no key\n\
                   \tat a.b(C.java:1)\n*** *** ***\npid: 12, tid: 14, name: worker  >>> com.example.app:ui <<<\nuid: 10123\n\
                   signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0\n";
        let of = |pid, process: &str, reason: &str| Ended { pid, process: process.into(), reason: reason.into() };
        assert_eq!(
            android_ended(log),
            [
                of(9, "com.example.app", "java.lang.IllegalStateException: no key"),
                of(12, "com.example.app:ui", "signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0"),
            ]
        );
        assert!(android_ended("").is_empty());
    }

    #[test]
    fn a_wait_is_whole_milliseconds_and_capped() {
        assert_eq!(wait_ms(&json!({})), Ok(None));
        assert_eq!(wait_ms(&json!({"wait_ms": null})), Ok(None));
        assert_eq!(wait_ms(&json!({"wait_ms": 0})), Ok(Some(Duration::ZERO)));
        assert_eq!(wait_ms(&json!({"wait_ms": 600_000})), Ok(Some(MAX_WAIT)));
        for bad in [json!(-1), json!("5s"), json!(1.5)] {
            assert!(wait_ms(&json!({"wait_ms": bad})).expect_err("bad").contains("`wait_ms` must be a whole number"), "{bad}");
        }
    }

    /// A clock that moves only when the wait sleeps.
    struct Fake {
        t0: Instant,
        slept: Duration,
    }

    impl Clock for Fake {
        fn now(&self) -> Instant {
            self.t0 + self.slept
        }
        fn sleep(&mut self, d: Duration) {
            self.slept += d;
        }
    }

    /// Drains for up to 30 s, the reports of `later` filed on its reads; the answer and the time it took.
    fn run(ended: Result<Vec<Ended>, String>, later: &[&[u32]]) -> (Value, Duration) {
        let mut clock = Fake { t0: Instant::now(), slept: Duration::ZERO };
        let mut reads = later.iter();
        let mut pids = Vec::new();
        let read = || {
            pids.extend_from_slice(reads.next().unwrap_or(&&[][..]));
            Ok(((), pids.clone()))
        };
        let poll = Poll { limit: Duration::from_secs(30), interval: Duration::from_millis(500) };
        let ((), answer) = drain(&mut clock, poll, ended, read, || false).expect("answer");
        (answer, clock.slept)
    }

    #[test]
    fn the_wait_ends_once_every_crash_is_reported() {
        let (answer, took) = run(Ok(vec![ended(7), ended(8)]), &[&[], &[7], &[3], &[8]]);
        assert_eq!(answer, json!({"pending": false, "unreported": []}));
        assert_eq!(took, Duration::from_millis(1500));
        assert_eq!(run(Ok(vec![ended(7)]), &[&[7]]).1, Duration::ZERO, "one that is reported already");
        assert_eq!(run(Ok(Vec::new()), &[]), (json!({"pending": false, "unreported": []}), Duration::ZERO), "no crash");
    }

    #[test]
    fn a_crash_that_stays_unreported_is_named_at_the_limit() {
        let (answer, took) = run(Ok(vec![ended(7), ended(8)]), &[&[7]]);
        let left = json!([{"pid": 8, "process": "dev.example.app", "reason": "exited due to SIGTRAP"}]);
        assert_eq!(answer, json!({"pending": true, "unreported": left}));
        assert_eq!(took, Duration::from_secs(30));
    }

    #[test]
    fn a_log_that_cant_be_read_is_unknown_and_waits_for_nothing() {
        let (answer, took) = run(Err("not booted".into()), &[]);
        assert_eq!(answer, json!({"pending": null, "pending_unknown": "not booted", "unreported": []}));
        assert_eq!(took, Duration::ZERO);
    }

    #[test]
    fn a_canceled_wait_ends_with_an_error() {
        let mut clock = Fake { t0: Instant::now(), slept: Duration::ZERO };
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok(((), Vec::new()))
        };
        let poll = Poll { limit: Duration::from_secs(30), interval: Duration::from_millis(500) };
        let got = drain(&mut clock, poll, Ok(vec![ended(7)]), read, || reads.get() >= 3);
        assert!(got.expect_err("canceled").starts_with("canceled: "));
        assert_eq!(reads.get(), 3);
    }
}
