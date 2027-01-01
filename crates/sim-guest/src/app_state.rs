//! An app's lifecycle state (#2442): `app_state`, `wait_for_app_state`, `background_app` and
//! `crash_app` on both platforms. The states are XCUIApplication's (AutoMobile's
//! `AppStateWaiter`): in front ([`State::Foreground`]), running behind another app
//! ([`State::Background`]), kept in memory but not scheduled ([`State::Suspended`]: Android's
//! cached-app freezer froze it; on iOS a process stopped by a signal, since RunningBoard's own
//! suspension can't be read from the host) and not running
//! ([`State::Terminated`]). [`classify`] puts the reads together; [`Want`] is what a wait waits
//! for; [`Poll`] is the polling policy every wait here shares; [`CrashSignal`] is the signal
//! `crash_app` sends, numbered per platform (SIGBUS is 10 on Darwin, 7 on Linux).
//!
//! Each platform's reads are parsed here too: Android's one `adb shell` ([`android_command`]:
//! `pidof`, the process's freezer state and `dumpsys activity activities`' resumed activity,
//! [`android`]), iOS's `launchctl list` job of the app ([`launchd_job`]) and the host's `ps -o
//! stat=` of its process ([`ps_stopped`]); and the crash report a crash left, by its pid (Android's
//! DropBox report, [`android_report_of`]; iOS's `.ips`, [`ips_of`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// An app's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Running and in front (Android: its activity is the resumed one on display 0; iOS: the app
    /// `foreground` names).
    Foreground,
    /// Running, not in front, and scheduled.
    Background,
    /// Running, not in front, and not scheduled: Android's cached-app freezer froze its process;
    /// on iOS its process is stopped by a signal (RunningBoard's suspension isn't readable).
    Suspended,
    /// No process.
    Terminated,
}

impl State {
    pub const fn as_str(self) -> &'static str {
        match self {
            State::Foreground => "foreground",
            State::Background => "background",
            State::Suspended => "suspended",
            State::Terminated => "terminated",
        }
    }

    /// Whether the app has a process.
    pub const fn running(self) -> bool {
        !matches!(self, State::Terminated)
    }
}

/// The state of an app whose process is `pid` (`None`: none was found), in front or not, and whose
/// process is `suspended` (`None`: the read didn't say, which counts as scheduled). An app in front
/// runs, whatever its process is called (#5132).
pub fn classify(pid: Option<i32>, foreground: bool, suspended: Option<bool>) -> State {
    match (pid, foreground, suspended) {
        (_, true, _) => State::Foreground,
        (None, false, _) => State::Terminated,
        (Some(_), false, Some(true)) => State::Suspended,
        (Some(_), false, _) => State::Background,
    }
}

/// `app_state`'s answer: `{bundle_id, state, running, pid, suspended}`; `suspended` is null when
/// the app isn't running or the read didn't say.
pub fn answer(bundle_id: &str, state: State, pid: Option<i32>, suspended: Option<bool>) -> Value {
    json!({
        "bundle_id": bundle_id,
        "state": state.as_str(),
        "running": state.running(),
        "pid": if state.running() { pid } else { None },
        "suspended": if state.running() { suspended } else { None },
    })
}

/// What `wait_for_app_state` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// Any state with a process.
    Running,
    Foreground,
    /// Running and not in front: background or suspended.
    Background,
    Suspended,
    Terminated,
}

impl Want {
    pub const CHOICES: &str = "running|foreground|background|suspended|terminated";

    pub fn parse(text: &str) -> Result<Want, String> {
        Ok(match text {
            "running" => Want::Running,
            "foreground" => Want::Foreground,
            "background" => Want::Background,
            "suspended" => Want::Suspended,
            "terminated" => Want::Terminated,
            other => return Err(format!("unknown state `{other}` ({})", Want::CHOICES)),
        })
    }

    pub fn matches(self, s: State) -> bool {
        match self {
            Want::Running => s.running(),
            Want::Foreground => s == State::Foreground,
            Want::Background => matches!(s, State::Background | State::Suspended),
            Want::Suspended => s == State::Suspended,
            Want::Terminated => s == State::Terminated,
        }
    }
}

/// How a wait here polls: every `interval` until `limit` has passed (an `Instant` deadline, never
/// a count of polls), with one last read at the deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Poll {
    pub limit: Duration,
    pub interval: Duration,
}

/// `wait_for_app_state`'s `timeout_ms` when none is given.
pub const WAIT_DEFAULT: Duration = Duration::from_secs(5);
/// The longest `timeout_ms` any wait here takes.
pub const WAIT_MAX: Duration = Duration::from_secs(60);
/// How often a wait reads the state again: an Android read is one `adb shell` of a few tens of
/// milliseconds, an iOS native read a few process-table calls.
pub const INTERVAL: Duration = Duration::from_millis(100);
/// How long `background_app` waits for the app to leave the front after Home.
pub const BACKGROUND_WAIT: Duration = Duration::from_secs(5);
/// How long `crash_app` waits for the process to go and for its crash report: Android's
/// tombstone and DropBox entry take a second or two; the host's ReportCrash writes an iOS app's
/// `.ips` in a few seconds on a quiet Mac, and took 30 to 90 s on a loaded one (iOS 27.2).
pub const CRASH_WAIT: Duration = Duration::from_secs(60);
/// The longest `timeout_ms` `crash_app` takes.
pub const CRASH_MAX: Duration = Duration::from_secs(180);
/// How often `crash_app` looks for the report (a DropBox dump is several adb calls).
pub const REPORT_INTERVAL: Duration = Duration::from_millis(500);

/// The wait `key` in `p` asks for, in milliseconds: `default` when absent, at most `max`.
pub fn timeout(p: &Value, key: &str, default: Duration, max: Duration) -> Result<Duration, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let ms = v.as_u64().ok_or_else(|| format!("`{key}` must be a whole number of milliseconds"))?;
            let max = max.as_millis() as u64;
            if ms > max {
                return Err(format!("`{key}` is at most {max} ms"));
            }
            Ok(Duration::from_millis(ms))
        }
    }
}

/// The time a wait tells and how it sleeps: the host's ([`HostClock`]), or a test's that moves
/// only when the wait sleeps.
pub trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

/// The host's clock.
pub struct HostClock;

impl Clock for HostClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Reads with `read` until `done` holds for what it read or `poll.limit` has passed, sleeping
/// `poll.interval` between reads (never past the deadline, where it reads once more): `Ok((last
/// read, whether done held, time waited))`. A read that fails counts as "not yet": a transition
/// can fail one (iOS's front read names no app mid-launch; one `adb shell` hiccups). At the
/// deadline the last read that worked is the answer, and the last error only when none did.
pub fn wait<C: Clock + ?Sized, T>(
    c: &mut C,
    poll: Poll,
    mut read: impl FnMut(&mut C) -> Result<T, String>,
    done: impl Fn(&T) -> bool,
) -> Result<(T, bool, Duration), String> {
    let start = c.now();
    let deadline = start + poll.limit;
    let mut last: Result<T, String> = Err(String::new());
    loop {
        match read(c) {
            Ok(got) if done(&got) => return Ok((got, true, c.now() - start)),
            Ok(got) => last = Ok(got),
            Err(e) if last.is_err() => last = Err(e),
            Err(_) => {}
        }
        let at = c.now();
        if at >= deadline {
            return last.map(|got| (got, false, at - start));
        }
        c.sleep(poll.interval.min(deadline - at));
    }
}

/// A signal `crash_app` sends: one whose default action writes a crash report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashSignal {
    Abrt,
    Segv,
    Bus,
    Ill,
    Fpe,
    Trap,
}

impl CrashSignal {
    pub const CHOICES: &str = "SIGABRT|SIGSEGV|SIGBUS|SIGILL|SIGFPE|SIGTRAP";

    /// `signal` in `p`: a name with or without `SIG`, any case (default SIGABRT, as AutoMobile's
    /// `CrashApp` sends). A number is refused: SIGBUS's differs between the platforms.
    pub fn parse(p: &Value) -> Result<CrashSignal, String> {
        let text = match p.get("signal") {
            None | Some(Value::Null) => return Ok(CrashSignal::Abrt),
            Some(Value::String(s)) => s.to_ascii_uppercase(),
            Some(other) => return Err(format!("`signal` is a name ({}), not {other}", CrashSignal::CHOICES)),
        };
        Ok(match text.strip_prefix("SIG").unwrap_or(&text) {
            "ABRT" => CrashSignal::Abrt,
            "SEGV" => CrashSignal::Segv,
            "BUS" => CrashSignal::Bus,
            "ILL" => CrashSignal::Ill,
            "FPE" => CrashSignal::Fpe,
            "TRAP" => CrashSignal::Trap,
            _ => {
                return Err(format!(
                    "`signal` {text} isn't one that crashes an app with a report ({}); to stop an app use terminate or \
                     background_app {{kill: true}}",
                    CrashSignal::CHOICES
                ));
            }
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            CrashSignal::Abrt => "SIGABRT",
            CrashSignal::Segv => "SIGSEGV",
            CrashSignal::Bus => "SIGBUS",
            CrashSignal::Ill => "SIGILL",
            CrashSignal::Fpe => "SIGFPE",
            CrashSignal::Trap => "SIGTRAP",
        }
    }

    /// Its number on Darwin (an iOS simulator's processes are the host's).
    pub const fn darwin(self) -> i32 {
        match self {
            CrashSignal::Abrt => 6,
            CrashSignal::Segv => 11,
            CrashSignal::Bus => 10,
            CrashSignal::Ill => 4,
            CrashSignal::Fpe => 8,
            CrashSignal::Trap => 5,
        }
    }

    /// Its number on Linux (an Android guest).
    pub const fn linux(self) -> i32 {
        match self {
            CrashSignal::Bus => 7,
            other => other.darwin(),
        }
    }
}

/// The marker line before the activity dump in [`android_command`]'s output.
const MARK: &str = "@@simee-app-state:activities";
/// The marker line before the pid of a process that isn't named for the package.
const OTHER: &str = "@@simee-app-state:other";
/// The marker line before the freezer state.
const FROZEN: &str = "@@simee-app-state:frozen";

/// Shell words that print the pids of `package`'s other processes (`com.example.app:search`), which
/// `pidof` doesn't match by the package's name.
fn other_pids(package: &str) -> String {
    format!("ps -A -o PID,NAME 2>/dev/null | sed -n 's/^ *\\([0-9][0-9]*\\)  *{}:.*/\\1/p'", package.replace('.', "[.]"))
}

/// The one `adb shell` [`android`] reads for `package` (a checked package name): `pidof -s`, else
/// the first of the package's other processes (`other_pids`), the
/// `cgroup.freeze` of the process's cgroup v2 group (its `0::` line in `/proc/<pid>/cgroup`:
/// `/apps/uid_<uid>/pid_<pid>` on API 36, `/uid_<uid>/pid_<pid>` before; the cached-app freezer's,
/// API 30+; nothing where there is none), then `dumpsys activity activities`. Every part runs
/// whatever the one before did, and it ends with the dump.
pub fn android_command(package: &str) -> String {
    format!(
        "p=$(pidof -s {package}); [ -n \"$p\" ] || {{ p=$({} | head -n 1); echo {OTHER}; }}; echo \"$p\"; echo {FROZEN}; [ -n \"$p\" ] && c=$(sed -n 's/^0:://p' /proc/\"$p\"/cgroup \
         2>/dev/null) && [ -n \"$c\" ] && cat /sys/fs/cgroup\"$c\"/cgroup.freeze 2>/dev/null; echo {MARK}; dumpsys -t 3 \
         activity activities",
        other_pids(package)
    )
}

/// An Android app's state from [`android_command`]'s output: its pid, whether it is in front
/// (the resumed activity of display 0 is one of its), and whether its process is frozen. An
/// output without the dump's marker (the shell didn't run) is an error that quotes it. An app in front
/// with no process of its own name is the process its activity runs in, not the first of the others.
pub fn android(out: &str, package: &str) -> Result<(State, Option<i32>, Option<bool>), String> {
    let Some((head, activities)) = out.split_once(MARK) else {
        return Err(format!("reading {package}'s state: {}", out.trim()));
    };
    let (pid_text, frozen_text) = head.split_once(FROZEN).unwrap_or((head, ""));
    let pid = pid_text.split_whitespace().last().and_then(|w| w.parse::<i32>().ok());
    let frozen = match frozen_text.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    };
    let front = sim_core::foreground::resumed(activities, 0).filter(|r| r.package == package);
    let mut suspended = pid.and(frozen);
    let mut pid = pid;
    if let Some(r) = &front
        && pid_text.contains(OTHER)
        && let Some(own) = sim_core::foreground::process_of(activities, &r.record)
        && pid != Some(own)
    {
        (pid, suspended) = (Some(own), None);
    }
    Ok((classify(pid, front.is_some(), suspended), pid, suspended))
}

/// The marker [`android_signal_command`] prints once its `kill` succeeded.
const SIGNALED: &str = "@@simee-crash:signaled";
/// The marker it prints when the pid is no longer the package's.
const REUSED: &str = "@@simee-crash:reused";

/// The one `adb shell` line that sends `signal` (its Linux number) to `pid` only while `pid` is
/// still one of `package`'s (a checked package name) processes: the look and `kill` in one shell,
/// so a pid that exited and was reused between `crash_app`'s read and its signal (by another app,
/// a HAL, a daemon) is never signaled. Wrapped in `su 0 sh -c` for root, the check runs as root
/// too. [`android_signal_outcome`] reads what it printed.
pub fn android_signal_command(package: &str, pid: i32, signal: i32) -> String {
    format!(
        "case \" $(echo $(pidof {package}; {})) \" in *\" {pid} \"*) kill -{signal} {pid} && echo {SIGNALED};; *) echo {REUSED};; esac",
        other_pids(package)
    )
}

/// What [`android_signal_command`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signaled {
    Sent,
    /// The pid isn't the package's any more: nothing was signaled.
    Reused,
    /// The shell user may not signal it (the app's uid isn't the shell's): root may. The output.
    NotPermitted(String),
    /// Anything else: the output.
    Failed(String),
}

/// Reads [`android_signal_command`]'s exit status and output.
pub fn android_signal_outcome(ok: bool, out: &str) -> Signaled {
    if out.contains(REUSED) {
        Signaled::Reused
    } else if ok && out.contains(SIGNALED) {
        Signaled::Sent
    } else if out.contains("not permitted") {
        Signaled::NotPermitted(out.trim().to_owned())
    } else {
        Signaled::Failed(out.trim().to_owned())
    }
}

/// The error for a pid that stopped being `bundle_id`'s between the read and the signal.
pub fn reused(bundle_id: &str, pid: i32) -> String {
    format!(
        "pid {pid} is no longer {bundle_id}'s process (it exited, and the pid may have been reused, between the read and \
         the signal): nothing was signaled; read app_state again"
    )
}

/// An app's job in a simulator's `launchctl list` (`PID\tStatus\tLabel`): its label
/// (`UIKitApplication:<bundle id>[<hash>][...]`) and pid, `None` for a job that isn't running.
/// A running job wins over one left behind with no pid.
pub fn launchd_job(out: &str, bundle_id: &str) -> Option<(String, Option<i32>)> {
    let mut found: Option<(String, Option<i32>)> = None;
    for line in out.lines() {
        let mut cols = line.split('\t');
        let (Some(pid), Some(_), Some(label)) = (cols.next(), cols.next(), cols.next()) else { continue };
        let label = label.trim();
        let Some(rest) = label.strip_prefix("UIKitApplication:") else { continue };
        if rest.split('[').next() != Some(bundle_id) {
            continue;
        }
        let pid = pid.trim().parse::<i32>().ok();
        if found.as_ref().is_none_or(|(_, p)| p.is_none()) {
            found = Some((label.to_owned(), pid));
        }
    }
    found
}

/// Whether `ps -o stat=` says the process is stopped by a signal (`T`): `Some(true)`, else `None`,
/// since a process that isn't stopped may still be suspended in a way `ps` doesn't show
/// (RunningBoard's task suspension on iOS reads `S` or `R`).
pub fn ps_stopped(stat: &str) -> Option<bool> {
    stat.trim().starts_with('T').then_some(true)
}

/// The report among `reports` (Android's `crash_reports` strings, newest first) whose first line
/// names process `pid` (`... pid <pid>` or `... pid <pid>: ...`).
pub fn android_report_of(reports: &[String], pid: i32) -> Option<&String> {
    let tag = format!(" pid {pid}");
    reports.iter().find(|r| {
        let head = r.lines().next().unwrap_or("");
        head.find(&tag).is_some_and(|at| head[at + tag.len()..].chars().next().is_none_or(|c| c == ':'))
    })
}

/// Whether an `.ips` report's text is the crash of `bundle_id`'s process `pid`: its header names
/// the bundle (`"bundleID":"<id>"`) and its body the pid (`"pid" : <pid>`).
pub fn ips_of(text: &str, bundle_id: &str, pid: i32) -> bool {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains(&format!("\"bundleID\":\"{bundle_id}\"")) && compact.contains(&format!("\"pid\":{pid},"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_follows_from_the_pid_the_front_and_the_freezer() {
        assert_eq!(classify(None, false, None), State::Terminated);
        assert_eq!(classify(None, true, None), State::Foreground, "its process has a name the read didn't look for");
        assert_eq!(classify(Some(7), true, Some(true)), State::Foreground);
        assert_eq!(classify(Some(7), false, Some(true)), State::Suspended);
        assert_eq!(classify(Some(7), false, Some(false)), State::Background);
        assert_eq!(classify(Some(7), false, None), State::Background);
    }

    #[test]
    fn the_answer_nulls_the_pid_of_an_app_that_isnt_running() {
        assert_eq!(
            answer("com.example", State::Suspended, Some(9), Some(true)),
            json!({"bundle_id": "com.example", "state": "suspended", "running": true, "pid": 9, "suspended": true})
        );
        assert_eq!(
            answer("com.example", State::Terminated, Some(9), Some(true)),
            json!({"bundle_id": "com.example", "state": "terminated", "running": false, "pid": null, "suspended": null})
        );
    }

    #[test]
    fn each_wanted_state_matches_its_states() {
        use State::*;
        let all = [Foreground, Background, Suspended, Terminated];
        let hits = |w: Want| all.iter().copied().filter(|s| w.matches(*s)).collect::<Vec<_>>();
        assert_eq!(hits(Want::Running), [Foreground, Background, Suspended]);
        assert_eq!(hits(Want::Foreground), [Foreground]);
        assert_eq!(hits(Want::Background), [Background, Suspended]);
        assert_eq!(hits(Want::Suspended), [Suspended]);
        assert_eq!(hits(Want::Terminated), [Terminated]);
        assert_eq!(Want::parse("background"), Ok(Want::Background));
        assert!(Want::parse("paused").expect_err("unknown").contains(Want::CHOICES));
    }

    #[test]
    fn timeout_defaults_and_is_capped() {
        assert_eq!(timeout(&json!({}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX), Ok(WAIT_DEFAULT));
        assert_eq!(timeout(&json!({"timeout_ms": 0}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX), Ok(Duration::ZERO));
        assert_eq!(timeout(&json!({"timeout_ms": 1500}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX), Ok(Duration::from_millis(1500)));
        assert!(timeout(&json!({"timeout_ms": 60_001}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX).is_err());
        assert!(timeout(&json!({"timeout_ms": -1}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX).is_err());
        assert!(timeout(&json!({"timeout_ms": "5s"}), "timeout_ms", WAIT_DEFAULT, WAIT_MAX).is_err());
        assert_eq!(timeout(&json!({"timeout_ms": 120_000}), "timeout_ms", CRASH_WAIT, CRASH_MAX), Ok(Duration::from_secs(120)));
    }

    /// A clock that moves only when the wait sleeps, counting reads.
    struct Fake {
        t0: Instant,
        elapsed: Duration,
        reads: u32,
    }

    impl Clock for Fake {
        fn now(&self) -> Instant {
            self.t0 + self.elapsed
        }
        fn sleep(&mut self, d: Duration) {
            self.elapsed += d;
        }
    }

    fn fake() -> Fake {
        Fake { t0: Instant::now(), elapsed: Duration::ZERO, reads: 0 }
    }

    fn count(c: &mut Fake) -> Result<u32, String> {
        c.reads += 1;
        Ok(c.reads)
    }

    #[test]
    fn a_wait_ends_at_the_first_read_that_matches() {
        let poll = Poll { limit: Duration::from_secs(5), interval: Duration::from_millis(100) };
        let got = wait(&mut fake(), poll, count, |n| *n == 3).expect("wait");
        assert_eq!(got, (3, true, Duration::from_millis(200)));
    }

    #[test]
    fn a_wait_reads_once_more_at_its_deadline_then_gives_up() {
        let poll = Poll { limit: Duration::from_millis(250), interval: Duration::from_millis(100) };
        // Reads at 0, 100, 200 and the deadline (250): never past it.
        assert_eq!(wait(&mut fake(), poll, count, |_| false).expect("wait"), (4, false, Duration::from_millis(250)));
        // A zero limit reads once and never sleeps.
        let poll = Poll { limit: Duration::ZERO, interval: Duration::from_millis(100) };
        assert_eq!(wait(&mut fake(), poll, count, |_| false).expect("wait"), (1, false, Duration::ZERO));
    }

    #[test]
    fn a_failed_read_is_read_again_until_the_deadline() {
        let poll = Poll { limit: Duration::from_secs(1), interval: Duration::from_millis(100) };
        // A transition (iOS: foreground names no app; Android: one adb shell's hiccup) then the state.
        let flaky = |c: &mut Fake| {
            c.reads += 1;
            if c.reads < 3 { Err(format!("read {} failed", c.reads)) } else { Ok(c.reads) }
        };
        assert_eq!(wait(&mut fake(), poll, flaky, |n| *n == 3), Ok((3, true, Duration::from_millis(200))));
        // Nothing ever read: the last error, at the deadline.
        let mut c = fake();
        let r = wait(&mut c, poll, |c| count(c).and_then(|n| Err::<u8, _>(format!("adb: device offline ({n})"))), |_| true);
        assert_eq!((r, c.elapsed), (Err("adb: device offline (11)".into()), Duration::from_secs(1)));
        // A read that worked before the failures is the answer, unmatched.
        let then_fails = |c: &mut Fake| {
            c.reads += 1;
            if c.reads == 1 { Ok(c.reads) } else { Err("gone".to_owned()) }
        };
        assert_eq!(wait(&mut fake(), poll, then_fails, |n| *n == 2), Ok((1, false, Duration::from_secs(1))));
    }

    #[test]
    fn the_android_signal_runs_only_while_the_pid_is_still_the_packages() {
        let c = android_signal_command("com.example.app", 4321, 6);
        assert_eq!(
            c,
            "case \" $(echo $(pidof com.example.app; ps -A -o PID,NAME 2>/dev/null | sed -n \
             's/^ *\\([0-9][0-9]*\\)  *com[.]example[.]app:.*/\\1/p')) \" in *\" 4321 \"*) kill -6 4321 && echo \
             @@simee-crash:signaled;; *) echo @@simee-crash:reused;; esac"
        );
        assert_eq!(android_signal_outcome(true, "@@simee-crash:signaled\n"), Signaled::Sent);
        assert_eq!(android_signal_outcome(true, "@@simee-crash:reused\n"), Signaled::Reused);
        assert_eq!(
            android_signal_outcome(false, "/system/bin/sh: kill: 4321: Operation not permitted\n"),
            Signaled::NotPermitted("/system/bin/sh: kill: 4321: Operation not permitted".into())
        );
        assert_eq!(android_signal_outcome(false, "su: not found\n"), Signaled::Failed("su: not found".into()));
        // A zero exit without the marker (the line didn't run as written) isn't a signal sent.
        assert_eq!(android_signal_outcome(true, ""), Signaled::Failed(String::new()));
        let e = reused("com.example.app", 4321);
        assert!(e.contains("pid 4321") && e.contains("reused") && e.contains("nothing was signaled"), "{e}");
    }

    #[test]
    fn crash_signals_are_names_numbered_per_platform() {
        assert_eq!(CrashSignal::parse(&json!({})), Ok(CrashSignal::Abrt));
        assert_eq!(CrashSignal::parse(&json!({"signal": "segv"})), Ok(CrashSignal::Segv));
        assert_eq!(CrashSignal::parse(&json!({"signal": "SIGBUS"})), Ok(CrashSignal::Bus));
        let bus = CrashSignal::Bus;
        assert_eq!((bus.darwin(), bus.linux()), (10, 7));
        assert_eq!((CrashSignal::Abrt.darwin(), CrashSignal::Abrt.linux()), (6, 6));
        assert!(CrashSignal::parse(&json!({"signal": 6})).expect_err("number").contains("name"));
        assert!(CrashSignal::parse(&json!({"signal": "SIGKILL"})).expect_err("no report").contains("terminate"));
    }

    #[test]
    fn the_android_command_quotes_nothing_it_was_not_given() {
        let c = android_command("com.example.app");
        assert!(c.starts_with("p=$(pidof -s com.example.app); "), "{c}");
        assert!(c.ends_with("dumpsys -t 3 activity activities"), "{c}");
    }

    fn activities(package: &str) -> String {
        format!(
            "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\nDisplay #0 (activities from top to bottom):\n  \
             topResumedActivity=ActivityRecord{{a1b2 u0 {package}/.Main t12}}\n"
        )
    }

    #[test]
    fn android_reads_the_pid_the_freezer_and_the_front() {
        let out = format!("4321\n{FROZEN}\n0\n{MARK}\n{}", activities("com.example.app"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Foreground, Some(4321), Some(false))));
        let out = format!("4321\n{FROZEN}\n1\n{MARK}\n{}", activities("com.google.android.apps.nexuslauncher"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Suspended, Some(4321), Some(true))));
        // No freezer file (an image without the cached-app freezer): running behind is background.
        let out = format!("4321\n{FROZEN}\n{MARK}\n{}", activities("com.google.android.apps.nexuslauncher"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Background, Some(4321), None)));
        // No process found: terminated behind another app, but in front whatever its process is called.
        let out = format!("\n{FROZEN}\n{MARK}\n{}", activities("com.google.android.apps.nexuslauncher"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Terminated, None, None)));
        let out = format!("{OTHER}\n\n{FROZEN}\n{MARK}\n{}", activities("com.example.app"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Foreground, None, None)));
        // The Google app (API 35): `:interactor` is the first of its processes, and `:search` is on screen.
        let front = format!(
            "{}    * Hist  #0: ActivityRecord{{a1b2 u0 com.example.app/.Main t12}}\n      app=ProcessRecord{{85c4 1573:com.example.app:search/u0a143}}\n",
            activities("com.example.app")
        );
        let out = format!("{OTHER}\n1436\n{FROZEN}\n0\n{MARK}\n{front}");
        assert_eq!(android(&out, "com.example.app"), Ok((State::Foreground, Some(1573), None)));
        let out = format!("{OTHER}\n1436\n{FROZEN}\n0\n{MARK}\n{}", activities("com.google.android.apps.nexuslauncher"));
        assert_eq!(android(&out, "com.example.app"), Ok((State::Background, Some(1436), Some(false))));
        // A process named for the package stays the app's.
        let out = format!("4321\n{FROZEN}\n0\n{MARK}\n{front}");
        assert_eq!(android(&out, "com.example.app"), Ok((State::Foreground, Some(4321), Some(false))));
        assert!(android("/system/bin/sh: pidof: inaccessible", "com.example.app").expect_err("no mark").contains("pidof"));
    }

    const LAUNCHCTL: &str = "PID\tStatus\tLabel\n\
        -\t0\tUIKitApplication:com.example.app[5d1e][rb-legacy]\n\
        812\t0\tUIKitApplication:com.example.app[9a3f][rb-legacy]\n\
        640\t0\tUIKitApplication:com.example.application[1111][rb-legacy]\n\
        77\t0\tcom.apple.SpringBoard\n\
        -\t-9\tUIKitApplication:com.example.gone[2222][rb-legacy]\n";

    #[test]
    fn launchd_job_finds_the_running_job_of_the_bundle() {
        assert_eq!(
            launchd_job(LAUNCHCTL, "com.example.app"),
            Some(("UIKitApplication:com.example.app[9a3f][rb-legacy]".into(), Some(812)))
        );
        assert_eq!(launchd_job(LAUNCHCTL, "com.example.gone"), Some(("UIKitApplication:com.example.gone[2222][rb-legacy]".into(), None)));
        assert_eq!(launchd_job(LAUNCHCTL, "com.example"), None);
        assert_eq!(launchd_job(LAUNCHCTL, "com.apple.SpringBoard"), None);
    }

    #[test]
    fn ps_stat_t_is_stopped_and_anything_else_unknown() {
        assert_eq!(ps_stopped("T\n"), Some(true));
        assert_eq!(ps_stopped("Ts"), Some(true));
        assert_eq!(ps_stopped("Ss"), None);
        assert_eq!(ps_stopped("Rs"), None);
        assert_eq!(ps_stopped(""), None);
    }

    #[test]
    fn an_android_report_is_found_by_its_pid() {
        let reports = vec![
            "2026-12-09 10:00:02 data_app_native_crash com.example.app pid 43210: signal 6 (SIGABRT)\nmore".to_owned(),
            "2026-12-09 10:00:01 data_app_crash com.example.app pid 4321: java.lang.Error\n".to_owned(),
            "2026-12-09 10:00:00 SYSTEM_TOMBSTONE com.example.app pid 99".to_owned(),
        ];
        assert_eq!(android_report_of(&reports, 4321), Some(&reports[1]));
        assert_eq!(android_report_of(&reports, 43210), Some(&reports[0]));
        assert_eq!(android_report_of(&reports, 99), Some(&reports[2]));
        assert_eq!(android_report_of(&reports, 432), None);
    }

    #[test]
    fn an_ips_is_the_crash_of_its_bundle_and_pid() {
        let ips = "{\"app_name\":\"Tiny\",\"bundleID\":\"dev.simee.tiny\",\"bug_type\":\"309\"}\n{\n  \"pid\" : 51234,\n  \"procName\" : \"Tiny\"\n}";
        assert!(ips_of(ips, "dev.simee.tiny", 51234));
        assert!(!ips_of(ips, "dev.simee.tiny", 5123));
        assert!(!ips_of(ips, "dev.simee", 51234));
    }
}
