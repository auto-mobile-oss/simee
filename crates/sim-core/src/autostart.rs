//! Starting `simee serve` for the CLI on demand (`SIMEE_AUTOSTART=1`, #116): a script of repeated
//! commands then pays the simulator service's connect (`Context::new`, about 107 ms) once, in the
//! server, instead of once per command.
//!
//! The pure half: whether to start one ([`plan`]), the record of the started server ([`Record`])
//! and whether a process is that server ([`is_serve_of`]), and the time limits ([`Deadline`]).
//! The CLI's `autostart.rs` does the file I/O: the lock, the record, the spawn and the wait.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The environment variable that turns auto-start on (set, not empty, not `0`).
pub const ENV: &str = "SIMEE_AUTOSTART";

/// How long a command waits, all told, for the lock, the start and the new server's answer,
/// the handshakes included.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);

/// The lock file, in the auto-start directory.
pub const LOCK_FILE: &str = "autostart.lock";
/// The record of the started server: `pid=<pid>` and `socket=<path>` lines.
pub const RECORD_FILE: &str = "autostart.pid";
/// Where the started server's stderr goes.
pub const LOG_FILE: &str = "serve.log";

/// Where the started server's stderr goes: [`LOG_FILE`] in the log directory (`SIMEE_LOG_DIR`,
/// #4242) when one is given, else in the auto-start directory.
pub fn log_file(dir: &Path, log_dir: Option<&Path>) -> PathBuf {
    log_dir.filter(|d| !d.as_os_str().is_empty()).unwrap_or(dir).join(LOG_FILE)
}

/// Whether a command starts a server when none answers: asked for (`--autostart` or
/// [`ENV`]) and not overruled by `--in-process` / `SIMEE_IN_PROCESS`.
pub fn wanted(in_process: bool, flag: bool, env_on: bool) -> bool {
    !in_process && (flag || env_on)
}

/// What a handshake with the server on the socket found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// A server of this build and environment answered.
    Ready,
    /// Nothing serves the socket (no file, or a stale one nobody listens on).
    Absent(String),
    /// Something serves it but can't be used: another build or environment, or it didn't answer
    /// in time. Never replaced: the command runs as it would without auto-start.
    Refused(String),
}

/// What to do about the socket, under the lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// A matching server answers: use it.
    Use,
    /// The server answering can't be used: don't start another.
    Refuse(String),
    /// The recorded server (still running, still `simee serve` on this socket) hasn't answered
    /// yet: wait for it, for at most [`Deadline::share`] of the limit.
    Wait(u32),
    /// Start one.
    Start,
}

/// The started server, as its record says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub pid: u32,
    pub socket: PathBuf,
}

impl Record {
    /// The record's text.
    pub fn to_text(&self) -> String {
        format!("pid={}\nsocket={}\n", self.pid, self.socket.display())
    }

    /// A record read back; `None` for anything else (an empty or torn file is stale).
    pub fn parse(text: &str) -> Option<Record> {
        let (mut pid, mut socket) = (None, None);
        for line in text.lines() {
            match line.split_once('=') {
                Some(("pid", v)) => pid = v.trim().parse().ok().filter(|p| *p > 0),
                Some(("socket", v)) if !v.is_empty() => socket = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        Some(Record { pid: pid?, socket: socket? })
    }

    /// The record, when it is for `socket`.
    pub fn of_socket<'a>(record: Option<&'a Record>, socket: &Path) -> Option<&'a Record> {
        record.filter(|r| r.socket == socket)
    }
}

/// Whether a process whose command line is `args` (as `ps -o args=` prints it) is the
/// `simee serve --socket <socket>` auto-start runs: a PID the system gave to another program
/// since, or a server on another socket, isn't.
pub fn is_serve_of(args: &str, socket: &Path) -> bool {
    args.trim_end().ends_with(&format!(" serve --socket {}", socket.display()))
}

/// Whether to start a server, given what the socket answered and the record of the last one
/// started. A record for another socket, or whose process isn't that server any more
/// (`is_server` says), is stale.
pub fn plan(probe: Probe, record: Option<&Record>, socket: &Path, is_server: impl Fn(u32) -> bool) -> Plan {
    match probe {
        Probe::Ready => Plan::Use,
        Probe::Refused(why) => Plan::Refuse(why),
        Probe::Absent(_) => match Record::of_socket(record, socket) {
            Some(r) if is_server(r.pid) => Plan::Wait(r.pid),
            _ => Plan::Start,
        },
    }
}

/// A time limit as an `Instant`, polled with a growing step (5 ms doubling to 100 ms, never past
/// the limit), so a server that answers in 20 ms is seen within a few ms and a slow one isn't
/// asked hundreds of times.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    until: Instant,
    limit: Duration,
}

impl Deadline {
    const FIRST: Duration = Duration::from_millis(5);
    const MOST: Duration = Duration::from_millis(100);

    pub fn new(now: Instant, limit: Duration) -> Deadline {
        Deadline { until: now + limit, limit }
    }

    /// The whole limit.
    pub fn limit(&self) -> Duration {
        self.limit
    }

    /// What is left of it at `now`.
    pub fn left(&self, now: Instant) -> Duration {
        self.until.saturating_duration_since(now)
    }

    /// The deadline for a first part of the wait: half of what is left at `now`, so a recorded
    /// server that never answers leaves the rest for starting one.
    pub fn share(&self, now: Instant) -> Deadline {
        let half = self.left(now) / 2;
        Deadline { until: now + half, limit: half }
    }

    /// How long a handshake made at `now` may take: `most`, or what is left if less.
    pub fn bound(&self, now: Instant, most: Duration) -> Duration {
        self.left(now).min(most)
    }

    /// How long to wait before poll number `attempt` (from 0); `None` once the limit has passed.
    pub fn next_wait(&self, now: Instant, attempt: u32) -> Option<Duration> {
        let left = self.left(now);
        if left.is_zero() {
            return None;
        }
        let step = Deadline::FIRST.saturating_mul(1 << attempt.min(16)).min(Deadline::MOST);
        Some(step.min(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_follows_the_log_directory() {
        let dir = Path::new("/s/serve");
        assert_eq!(log_file(dir, None), Path::new("/s/serve/serve.log"));
        assert_eq!(log_file(dir, Some(Path::new(""))), Path::new("/s/serve/serve.log"));
        assert_eq!(log_file(dir, Some(Path::new("/var/log/simee"))), Path::new("/var/log/simee/serve.log"));
    }

    #[test]
    fn auto_start_is_off_unless_asked_and_in_process_overrules_it() {
        assert!(!wanted(false, false, false), "off by default");
        assert!(wanted(false, true, false));
        assert!(wanted(false, false, true));
        assert!(!wanted(true, true, true), "--in-process wins");
    }

    #[test]
    fn records_round_trip_and_garbage_is_stale() {
        let r = Record { pid: 4242, socket: PathBuf::from("/tmp/simee.sock") };
        assert_eq!(Record::parse(&r.to_text()), Some(r.clone()));
        assert_eq!(Record::of_socket(Some(&r), Path::new("/tmp/simee.sock")), Some(&r));
        assert_eq!(Record::of_socket(Some(&r), Path::new("/tmp/other.sock")), None);
        for bad in ["", "pid=12\n", "socket=/s\n", "pid=x\nsocket=/s\n", "pid=0\nsocket=/s\n", "pid=1\nsocket=\n"] {
            assert_eq!(Record::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_simee_serve_on_the_socket_is_the_recorded_server() {
        let sock = Path::new("/tmp/a b/simee.sock");
        assert!(is_serve_of("/opt/simee/bin/simee serve --socket /tmp/a b/simee.sock\n", sock));
        assert!(!is_serve_of("/usr/bin/vim notes.txt", sock), "a reused PID");
        assert!(!is_serve_of("/opt/simee serve --socket /tmp/other.sock", sock), "another socket");
        assert!(!is_serve_of("", sock), "gone");
    }

    #[test]
    fn the_plan_starts_only_when_nothing_answers_and_no_live_server_was_started() {
        let sock = Path::new("/tmp/simee.sock");
        let rec = Record { pid: 7, socket: sock.to_owned() };
        let absent = || Probe::Absent("no simee server at /tmp/simee.sock".into());
        assert_eq!(plan(Probe::Ready, Some(&rec), sock, |_| true), Plan::Use);
        assert_eq!(plan(Probe::Refused("another build".into()), None, sock, |_| false), Plan::Refuse("another build".into()));
        assert_eq!(plan(absent(), None, sock, |_| true), Plan::Start);
        assert_eq!(plan(absent(), Some(&rec), sock, |_| true), Plan::Wait(7), "still starting");
        assert_eq!(plan(absent(), Some(&rec), sock, |_| false), Plan::Start, "a dead or reused PID is stale");
        let other = Record { pid: 7, socket: PathBuf::from("/tmp/other.sock") };
        assert_eq!(plan(absent(), Some(&other), sock, |_| true), Plan::Start, "another socket's record");
    }

    #[test]
    fn the_deadline_polls_quickly_then_backs_off_and_ends() {
        let t0 = Instant::now();
        let d = Deadline::new(t0, Duration::from_millis(250));
        let waits: Vec<_> = (0..7).map(|i| d.next_wait(t0, i).expect("before the limit").as_millis()).collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 100, 100]);
        assert_eq!(d.next_wait(t0 + Duration::from_millis(240), 9), Some(Duration::from_millis(10)), "never past the limit");
        assert_eq!(d.next_wait(t0 + Duration::from_millis(250), 0), None);
        assert_eq!(d.next_wait(t0 + Duration::from_secs(9), u32::MAX), None);
        // A handshake never runs past it.
        assert_eq!(d.bound(t0, Duration::from_secs(1)), Duration::from_millis(250));
        assert_eq!(d.bound(t0 + Duration::from_millis(300), Duration::from_secs(1)), Duration::ZERO);
        // A share is half of what is left and ends inside it.
        let share = d.share(t0 + Duration::from_millis(50));
        assert_eq!(share.limit(), Duration::from_millis(100));
        assert_eq!(share.left(t0 + Duration::from_millis(50)), Duration::from_millis(100));
    }
}
