//! `SIMEE_AUTOSTART` (#116): starting `simee serve` when a command finds no server, and the file
//! I/O around it. The decisions are `sim_core::autostart`'s: `imp::ensure` holds the lock in
//! `<state dir>/serve/`, asks the socket again, starts a server unless the record names one still
//! starting, records its PID, and waits for its answer, all within one deadline. The lock is held
//! only around the start and the wait. Nothing is ever stopped by name.

use std::path::Path;

/// Why no server answers after an auto-start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A server answers that can't be used (another build or environment, a wedged one): the
    /// command runs as it would have without auto-start. Only the unix starter refuses.
    #[cfg_attr(windows, allow(dead_code))]
    Refused(String),
    /// The start failed or the deadline passed: the reason, naming the files to look at.
    Failed(String),
}

/// How a command starts a server when none answers: [`Autostart`], or a test's fake.
pub(crate) trait Start {
    /// Makes sure a matching server answers on `socket`, starting one if none does.
    fn start(&mut self, socket: &Path) -> Result<sim_api::Client, Failure>;
    /// What to tell the user, once, when the server on `socket` can't be used (`why`).
    fn refused_hint(&self, socket: &Path, why: &str) -> String;
}

/// The real thing: this executable's `simee serve`, recorded in the state directory.
pub(crate) struct Autostart {
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) verbose: bool,
    /// `--log-dir`: before `SIMEE_LOG_DIR`.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) log_dir: Option<std::path::PathBuf>,
}

#[cfg(not(windows))]
fn dir() -> Option<std::path::PathBuf> {
    sim_api::state_dir().map(|d| d.join("serve"))
}

impl Start for Autostart {
    #[cfg(not(windows))]
    fn start(&mut self, socket: &Path) -> Result<sim_api::Client, Failure> {
        let dir =
            dir().ok_or_else(|| Failure::Failed("no state directory to record the server in (set SIMEE_STATE_DIR or HOME)".into()))?;
        let exe = std::env::current_exe().map_err(|e| Failure::Failed(format!("this executable's path is unknown: {e}")))?;
        let mut launcher = imp::ServeLauncher::new(exe, socket, imp::Log::at(&dir, self.log_dir.as_deref()));
        let spawned = imp::ensure(&dir, socket, &mut launcher, sim_core::autostart::START_TIMEOUT)?;
        if self.verbose
            && let Some(pid) = spawned
        {
            eprintln!("simee: started `simee serve` (pid {pid}) on {}; stop it with `kill -INT {pid}`", socket.display());
        }
        launcher.client.take().ok_or_else(|| Failure::Failed("the server answered, then its connection was lost".into()))
    }

    /// Windows: a detached `simee serve` there has no orderly shutdown yet (no signals, console
    /// events unwatched, #245), so nothing starts one behind the user's back.
    #[cfg(windows)]
    fn start(&mut self, _socket: &Path) -> Result<sim_api::Client, Failure> {
        Err(Failure::Failed(format!(
            "{} (auto-start) is unsupported on Windows: a detached `simee serve` there can't be stopped in order yet (#245); start `simee serve` yourself",
            sim_core::autostart::ENV
        )))
    }

    fn refused_hint(&self, socket: &Path, why: &str) -> String {
        #[cfg(not(windows))]
        if let Some(dir) = dir()
            && let Some(pid) = imp::recorded_server(&dir, socket)
        {
            return format!(
                "simee: the server auto-start left on {} (pid {pid}) can't be used ({why}); stop it with `kill -INT {pid}` and the next command starts this build",
                socket.display()
            );
        }
        format!(
            "simee: the server on {} can't be used ({why}); stop that `simee serve` and the next command starts this build",
            socket.display()
        )
    }
}

/// How long one handshake may take while starting.
#[cfg(not(windows))]
const HANDSHAKE: std::time::Duration = sim_api::HANDSHAKE_TIMEOUT;

#[cfg(not(windows))]
mod imp {
    use std::fs::{File, OpenOptions, TryLockError};
    use std::io::{self, Write as _};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use sim_core::autostart::{Deadline, LOCK_FILE, Plan, Probe, RECORD_FILE, Record, plan};
    use sim_core::hostfs::{OpenOptionsExt as _, PermissionsExt as _};

    use super::{Failure, HANDSHAKE};

    /// Where the started server logs (#4242).
    pub(crate) struct Log {
        /// `--log-dir`, else `SIMEE_LOG_DIR`, made absolute: the server runs in `/`.
        dir: Option<PathBuf>,
        /// Its stderr: `serve.log` in `dir`, else beside the record.
        file: PathBuf,
    }

    impl Log {
        pub(crate) fn at(serve_dir: &Path, flag: Option<&Path>) -> Log {
            Log::from(serve_dir, flag, std::env::var_os(sim_core::serve_log::DIR_ENV).map(PathBuf::from))
        }

        fn from(serve_dir: &Path, flag: Option<&Path>, env: Option<PathBuf>) -> Log {
            let given = flag.map(Path::to_owned).or(env).filter(|d| !d.as_os_str().is_empty());
            let dir = given.map(|d| std::path::absolute(&d).unwrap_or(d));
            Log { file: sim_core::autostart::log_file(serve_dir, dir.as_deref()), dir }
        }
    }

    /// The host, as auto-start uses it.
    pub(crate) trait Launcher {
        /// A handshake with the server on the socket, taking at most `timeout`.
        fn probe(&mut self, timeout: Duration) -> Probe;
        /// Starts `simee serve` on the socket, detached; its PID.
        fn spawn(&mut self) -> io::Result<u32>;
        /// Whether the server this launcher started has exited, and how (`exit status: 1`).
        fn exited(&mut self) -> Option<String>;
        /// Whether process `pid` runs and is `simee serve` on this socket (not a reused PID).
        fn is_server(&self, pid: u32) -> bool;
        /// Where the server's stderr goes, for the errors that name it.
        fn log(&self) -> &Path;
        fn now(&self) -> Instant;
        fn sleep(&mut self, d: Duration);
    }

    /// The PID the record in `dir` names for `socket`, when that process is still the server.
    pub(crate) fn recorded_server(dir: &Path, socket: &Path) -> Option<u32> {
        let record = read_record(dir)?;
        let pid = Record::of_socket(Some(&record), socket)?.pid;
        is_serve_process(pid, socket).then_some(pid)
    }

    fn read_record(dir: &Path) -> Option<Record> {
        std::fs::read_to_string(dir.join(RECORD_FILE)).ok().and_then(|t| Record::parse(&t))
    }

    /// `ps`'s arguments for process `pid`'s whole command line: `-ww` so no `ps` cuts it at the
    /// terminal's width (a long socket path would never match).
    fn ps_args(pid: u32) -> [String; 5] {
        ["-ww".into(), "-o".into(), "args=".into(), "-p".into(), pid.to_string()]
    }

    /// Whether `pid` runs `simee serve --socket <socket>`: its command line, as `ps` prints it.
    fn is_serve_process(pid: u32, socket: &Path) -> bool {
        sim_api::process_alive(pid)
            && std::process::Command::new("ps")
                .args(ps_args(pid))
                .stderr(std::process::Stdio::null())
                .output()
                .is_ok_and(|out| out.status.success() && sim_core::autostart::is_serve_of(&String::from_utf8_lossy(&out.stdout), socket))
    }

    /// Makes sure a matching server answers on `socket`, starting one when none does; the PID
    /// when this call started it.
    pub(crate) fn ensure(dir: &Path, socket: &Path, launcher: &mut dyn Launcher, timeout: Duration) -> Result<Option<u32>, Failure> {
        let deadline = Deadline::new(launcher.now(), timeout);
        let failed = |what: &str, e: io::Error| Failure::Failed(format!("{what} {}: {e}", dir.display()));
        make_private_dir(dir).map_err(|e| failed("can't make", e))?;
        let lock_path = dir.join(LOCK_FILE);
        let lock = private_file(&lock_path, false).map_err(|e| failed("can't open the lock in", e))?;
        take_lock(&lock, &lock_path, &deadline, launcher)?;
        let started = start_or_wait(dir, socket, launcher, &deadline);
        drop(lock);
        started
    }

    /// Takes `lock`, polling until `deadline`.
    fn take_lock(lock: &File, path: &Path, deadline: &Deadline, launcher: &mut dyn Launcher) -> Result<(), Failure> {
        for attempt in 0.. {
            match lock.try_lock() {
                Ok(()) => return Ok(()),
                Err(TryLockError::WouldBlock) => match deadline.next_wait(launcher.now(), attempt) {
                    Some(wait) => launcher.sleep(wait),
                    None => {
                        return Err(Failure::Failed(format!(
                            "another simee command held {} for {} s while starting `simee serve`",
                            path.display(),
                            deadline.limit().as_secs()
                        )));
                    }
                },
                Err(TryLockError::Error(e)) => return Err(Failure::Failed(format!("can't lock {}: {e}", path.display()))),
            }
        }
        unreachable!("the loop returns")
    }

    /// How a wait for a server ended.
    enum Waited {
        Ready,
        Refused(String),
        /// The deadline passed with no answer.
        Timeout,
        /// The server started here exited: how.
        Exited(String),
        /// The recorded server waited for is gone (or its PID is another program's now).
        Gone,
    }

    /// Polls the socket until it answers or `deadline`; each handshake bounded by what is left.
    fn wait(launcher: &mut dyn Launcher, deadline: &Deadline, pid: u32, ours: bool) -> Waited {
        for attempt in 0.. {
            let Some(pause) = deadline.next_wait(launcher.now(), attempt) else { return Waited::Timeout };
            launcher.sleep(pause);
            let bound = deadline.bound(launcher.now(), HANDSHAKE);
            if bound.is_zero() {
                return Waited::Timeout;
            }
            // The socket first: a server started here that lost the bind to the recorded one
            // exits, and the recorded one's answer is what counts.
            match launcher.probe(bound) {
                Probe::Ready => return Waited::Ready,
                Probe::Refused(why) => return Waited::Refused(why),
                Probe::Absent(_) => {}
            }
            if ours {
                if let Some(status) = launcher.exited() {
                    return Waited::Exited(status);
                }
            } else if !launcher.is_server(pid) {
                return Waited::Gone;
            }
        }
        unreachable!("the loop returns")
    }

    fn start_or_wait(dir: &Path, socket: &Path, launcher: &mut dyn Launcher, deadline: &Deadline) -> Result<Option<u32>, Failure> {
        let record_path = dir.join(RECORD_FILE);
        let log = launcher.log().to_owned();
        let record = read_record(dir);
        let probe = launcher.probe(deadline.bound(launcher.now(), HANDSHAKE));
        let decided = plan(probe, record.as_ref(), socket, |p| launcher.is_server(p));
        let now = launcher.now();
        // The recorded server waited for, if any: the one that answers when it wins the bind
        // after its record was dropped.
        let mut waited_for = None;
        match decided {
            Plan::Use => return Ok(None),
            Plan::Refuse(why) => return Err(Failure::Refused(why)),
            // The recorded server gets half of what is left. One that never answers (its socket
            // file deleted under it, a wedged one) or goes away loses its record, and the rest of
            // the deadline goes to starting a server here.
            Plan::Wait(pid) => match wait(launcher, &deadline.share(now), pid, false) {
                Waited::Ready => return Ok(None),
                Waited::Refused(why) => return Err(Failure::Refused(why)),
                Waited::Timeout | Waited::Gone | Waited::Exited(_) => {
                    std::fs::remove_file(&record_path).ok();
                    waited_for = Some(pid);
                }
            },
            Plan::Start => {}
        }
        let pid = spawn(launcher, socket, &record_path, &log)?;
        match wait(launcher, deadline, pid, true) {
            // The server started here lost the bind (to a slow recorded one that came up after
            // all) and exits: the record must not name it. The handshake doesn't say who answered
            // (and no safe call reads a Unix socket's peer PID on macOS), so ours gets a short
            // window to exit when it could have lost: always when it has already exited, and
            // when a recorded server was waited for (under the lock, the only one that can race
            // it to the bind; a fresh start pays nothing). The answering server is the one waited
            // for when that is still the server; otherwise its PID is unknown and nothing is
            // recorded.
            Waited::Ready if lost_bind(launcher, deadline, waited_for.is_some()) => {
                match waited_for.filter(|p| launcher.is_server(*p)) {
                    Some(answering) => {
                        // A record that can't be rewritten goes: it names our exited server.
                        if write_record(&record_path, &Record { pid: answering, socket: socket.to_owned() }).is_err() {
                            std::fs::remove_file(&record_path).ok();
                        }
                    }
                    None => {
                        std::fs::remove_file(&record_path).ok();
                    }
                }
                Ok(None)
            }
            Waited::Ready => Ok(Some(pid)),
            Waited::Refused(why) => Err(Failure::Refused(why)),
            Waited::Exited(status) => {
                std::fs::remove_file(&record_path).ok();
                Err(Failure::Failed(format!(
                    "`simee serve` exited ({status}) before answering on {}; its log is {}",
                    socket.display(),
                    log.display()
                )))
            }
            // Ours and alive: its record stays, so the next command waits for it (for a share
            // of its deadline) rather than starting a second at once.
            Waited::Timeout | Waited::Gone => Err(Failure::Failed(format!(
                "`simee serve` (pid {pid}) didn't answer on {} within {} s; its log is {}, its record {}",
                socket.display(),
                deadline.limit().as_secs(),
                log.display(),
                record_path.display()
            ))),
        }
    }

    /// How long a server started here gets to exit after the socket answers, when it may have
    /// lost the bind: it exits as soon as its bind fails.
    const SETTLE: Duration = Duration::from_millis(300);
    /// How often that window looks.
    const SETTLE_POLL: Duration = Duration::from_millis(10);

    /// Whether the server started here exited once the socket answered (it lost the bind): at
    /// once, or with `may_race`, within [`SETTLE`] (bounded by `deadline`).
    fn lost_bind(launcher: &mut dyn Launcher, deadline: &Deadline, may_race: bool) -> bool {
        let start = launcher.now();
        let window = if may_race { deadline.bound(start, SETTLE) } else { Duration::ZERO };
        loop {
            if launcher.exited().is_some() {
                return true;
            }
            let waited = launcher.now().saturating_duration_since(start);
            if waited >= window {
                return false;
            }
            launcher.sleep(SETTLE_POLL.min(window - waited));
        }
    }

    /// Starts the server and records it.
    fn spawn(launcher: &mut dyn Launcher, socket: &Path, record_path: &Path, log: &Path) -> Result<u32, Failure> {
        let pid = launcher.spawn().map_err(|e| {
            Failure::Failed(format!("can't start `simee serve` on {}: {e} (its log is {})", socket.display(), log.display()))
        })?;
        write_record(record_path, &Record { pid, socket: socket.to_owned() }).map_err(|e| {
            Failure::Failed(format!("started `simee serve` (pid {pid}) but can't record it in {}: {e}", record_path.display()))
        })?;
        Ok(pid)
    }

    /// Writes `record` whole (0600), then renames it into place: a reader never sees half a record.
    fn write_record(record_path: &Path, record: &Record) -> io::Result<()> {
        let tmp = record_path.with_extension("pid.tmp");
        std::fs::remove_file(&tmp).ok();
        private_file(&tmp, true)
            .and_then(|mut f| f.write_all(record.to_text().as_bytes()))
            .and_then(|()| std::fs::rename(&tmp, record_path))
    }

    /// `dir` and its parents, `dir` itself only this user's (0700), even if it was there before.
    fn make_private_dir(dir: &Path) -> io::Result<()> {
        use sim_core::hostfs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let mut perms = std::fs::metadata(dir)?.permissions();
        if perms.mode() & 0o777 != 0o700 {
            perms.set_mode(0o700);
            std::fs::set_permissions(dir, perms)?;
        }
        Ok(())
    }

    /// A file only this user can read (0600 when it is made): appended to, or (`create_new`)
    /// made fresh.
    fn private_file(path: &Path, create_new: bool) -> io::Result<File> {
        if let Some(parent) = path.parent().filter(|p| !create_new && !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.mode(0o600);
        if create_new { options.write(true).create_new(true) } else { options.append(true).create(true) }.open(path)
    }

    /// The host: handshakes on the socket, and this executable's `serve`.
    pub(crate) struct ServeLauncher {
        exe: PathBuf,
        socket: PathBuf,
        log: Log,
        child: Option<std::process::Child>,
        /// The client of the handshake that found the server ready.
        pub(crate) client: Option<sim_api::Client>,
    }

    impl ServeLauncher {
        pub(crate) fn new(exe: PathBuf, socket: &Path, log: Log) -> ServeLauncher {
            ServeLauncher { exe, socket: socket.to_owned(), log, child: None, client: None }
        }
    }

    impl Launcher for ServeLauncher {
        fn probe(&mut self, timeout: Duration) -> Probe {
            match sim_api::Client::handshake(&self.socket, timeout) {
                Ok(client) => {
                    self.client = Some(client);
                    Probe::Ready
                }
                Err(e) if e.starts_with(sim_api::NO_SERVER) => Probe::Absent(e),
                Err(e) => Probe::Refused(e),
            }
        }

        fn spawn(&mut self) -> io::Result<u32> {
            use sim_core::hostfs::CommandExt as _;
            use std::process::Stdio;
            let mut command = std::process::Command::new(&self.exe);
            if let Some(dir) = &self.log.dir {
                command.env(sim_core::serve_log::DIR_ENV, dir);
            }
            let child = command
                .arg("serve")
                .arg("--socket")
                .arg(&self.socket)
                // Not the script's directory: the server must not keep it busy (an unmount, a
                // removed temp dir). Paths reach it absolute.
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(private_file(&self.log.file, false)?)
                // Its own process group: a Ctrl-C that ends the script doesn't end the server.
                .process_group(0)
                .spawn()?;
            let pid = child.id();
            self.child = Some(child);
            Ok(pid)
        }

        fn exited(&mut self) -> Option<String> {
            self.child.as_mut().and_then(|c| c.try_wait().ok().flatten()).map(|status| status.to_string())
        }

        fn is_server(&self, pid: u32) -> bool {
            is_serve_process(pid, &self.socket)
        }

        fn log(&self) -> &Path {
            &self.log.file
        }

        fn now(&self) -> Instant {
            Instant::now()
        }

        fn sleep(&mut self, d: Duration) {
            std::thread::sleep(d);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use sim_core::autostart::LOG_FILE;
        use sim_core::autostart::START_TIMEOUT;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "simee-autostart-{tag}-{}-{}",
                std::process::id(),
                sim_core::entropy::hex(4).expect("random")
            ));
            std::fs::create_dir_all(&dir).expect("dir");
            dir
        }

        fn record_in(dir: &Path) -> Option<Record> {
            read_record(dir)
        }

        /// A host on a virtual clock: a server started here answers `answers_after` later (or
        /// never); `servers` are the PIDs that are `simee serve` on the socket.
        struct Fake {
            now: Instant,
            started_at: Option<Instant>,
            spawns: u32,
            answers_after: Option<Duration>,
            exits: Option<&'static str>,
            /// When `exits` takes effect, after the spawn (at once when `None`).
            exits_after: Option<Duration>,
            /// Whether `exited` had said so when the socket last answered.
            exited_at_ready: Option<bool>,
            servers: Vec<u32>,
            refused: bool,
            /// The longest handshake asked for, and when the last one ended.
            longest_probe: Duration,
        }

        impl Fake {
            fn new(answers_after: Option<Duration>) -> Fake {
                Fake {
                    now: Instant::now(),
                    started_at: None,
                    spawns: 0,
                    answers_after,
                    exits: None,
                    exits_after: None,
                    exited_at_ready: None,
                    servers: Vec::new(),
                    refused: false,
                    longest_probe: Duration::ZERO,
                }
            }
        }

        impl Fake {
            fn has_exited(&self) -> bool {
                self.exits.is_some()
                    && match (self.started_at, self.exits_after) {
                        (Some(t), Some(after)) => self.now >= t + after,
                        (Some(_), None) => true,
                        (None, _) => false,
                    }
            }
        }

        impl Launcher for Fake {
            fn probe(&mut self, timeout: Duration) -> Probe {
                self.longest_probe = self.longest_probe.max(timeout);
                if self.refused {
                    return Probe::Refused("the server is another build or environment".into());
                }
                match (self.started_at, self.answers_after) {
                    (Some(t), Some(after)) if self.now >= t + after => {
                        self.exited_at_ready = Some(self.has_exited());
                        Probe::Ready
                    }
                    // A server that never answers: each handshake runs to its timeout.
                    (Some(_), None) => {
                        self.now += timeout;
                        Probe::Absent("no simee server".into())
                    }
                    _ => Probe::Absent("no simee server".into()),
                }
            }
            fn spawn(&mut self) -> io::Result<u32> {
                self.spawns += 1;
                self.started_at = Some(self.now);
                let pid = 1000 + self.spawns;
                self.servers.push(pid);
                Ok(pid)
            }
            fn exited(&mut self) -> Option<String> {
                self.exits.filter(|_| self.has_exited()).map(str::to_owned)
            }
            fn is_server(&self, pid: u32) -> bool {
                self.servers.contains(&pid)
            }
            fn log(&self) -> &Path {
                Path::new(LOG_FILE)
            }
            fn now(&self) -> Instant {
                self.now
            }
            fn sleep(&mut self, d: Duration) {
                self.now += d;
                // The clock is virtual but the lock file is real: a child another test forks holds
                // an inherited flock until its exec, so a lock retry must let real time pass or
                // the whole virtual deadline is spent before that child has exec'd (#1844).
                std::thread::sleep(d.min(Duration::from_millis(1)));
            }
        }

        #[test]
        fn no_server_means_one_start_then_ready_and_a_private_record() {
            let dir = temp_dir("start");
            let sock = dir.join("s.sock");
            let serve = dir.join("serve");
            let mut fake = Fake::new(Some(Duration::from_millis(30)));
            assert_eq!(ensure(&serve, &sock, &mut fake, START_TIMEOUT), Ok(Some(1001)));
            assert_eq!(fake.spawns, 1);
            assert_eq!(record_in(&serve), Some(Record { pid: 1001, socket: sock.clone() }));
            let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&serve), 0o700);
            assert_eq!(mode(&serve.join(RECORD_FILE)), 0o600);
            assert_eq!(mode(&serve.join(LOCK_FILE)), 0o600);
            // The next command finds it answering: no start.
            assert_eq!(ensure(&serve, &sock, &mut fake, START_TIMEOUT), Ok(None));
            assert_eq!(fake.spawns, 1);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn an_existing_open_directory_is_made_private() {
            let dir = temp_dir("open");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            make_private_dir(&dir).expect("private");
            assert_eq!(std::fs::metadata(&dir).expect("meta").permissions().mode() & 0o777, 0o700);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_mismatched_server_is_refused_and_nothing_starts() {
            let dir = temp_dir("refused");
            let mut fake = Fake::new(Some(Duration::ZERO));
            fake.refused = true;
            let got = ensure(&dir, &dir.join("s.sock"), &mut fake, START_TIMEOUT);
            assert_eq!(got, Err(Failure::Refused("the server is another build or environment".into())));
            assert_eq!(fake.spawns, 0);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_dead_or_reused_pid_is_replaced_at_once() {
            let dir = temp_dir("stale");
            let sock = dir.join("s.sock");
            // Pid 99 is gone, or another program's now: `is_server` says no either way.
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 99, socket: sock.clone() }.to_text()).expect("record");
            let mut fake = Fake::new(Some(Duration::from_millis(10)));
            let start = fake.now;
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(Some(1001)));
            assert!(fake.now - start < Duration::from_millis(100), "not waited for: {:?}", fake.now - start);
            assert_eq!(record_in(&dir).map(|r| r.pid), Some(1001));
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_recorded_server_still_starting_is_waited_for_not_doubled() {
            let dir = temp_dir("starting");
            let sock = dir.join("s.sock");
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            let mut fake = Fake::new(Some(Duration::from_millis(40)));
            fake.servers.push(55);
            fake.started_at = Some(fake.now);
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(None));
            assert_eq!(fake.spawns, 0);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_live_server_whose_socket_was_deleted_is_replaced_after_its_share() {
            let dir = temp_dir("deleted");
            let sock = dir.join("s.sock");
            // Pid 55 is `simee serve` on the socket, but its file is gone: it never answers.
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            let mut fake = Fake::new(Some(Duration::from_millis(20)));
            fake.servers.push(55);
            let start = fake.now;
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(Some(1001)), "the command doesn't fail");
            assert_eq!(fake.spawns, 1);
            let took = fake.now - start;
            assert!(took >= START_TIMEOUT / 2 && took < START_TIMEOUT, "half the deadline, then a start: {took:?}");
            assert_eq!(record_in(&dir).map(|r| r.pid), Some(1001));
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_waited_for_server_that_goes_away_is_replaced() {
            let dir = temp_dir("goes");
            let sock = dir.join("s.sock");
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            struct Dying(Fake);
            impl Launcher for Dying {
                fn probe(&mut self, timeout: Duration) -> Probe {
                    // Gone after the first handshake.
                    let p = self.0.probe(timeout);
                    self.0.servers.retain(|p| *p != 55);
                    p
                }
                fn spawn(&mut self) -> io::Result<u32> {
                    self.0.spawn()
                }
                fn exited(&mut self) -> Option<String> {
                    self.0.exited()
                }
                fn is_server(&self, pid: u32) -> bool {
                    self.0.is_server(pid)
                }
                fn log(&self) -> &Path {
                    self.0.log()
                }
                fn now(&self) -> Instant {
                    self.0.now()
                }
                fn sleep(&mut self, d: Duration) {
                    self.0.sleep(d);
                }
            }
            let mut fake = Fake::new(Some(Duration::from_millis(20)));
            fake.servers.push(55);
            let mut dying = Dying(fake);
            assert_eq!(ensure(&dir, &sock, &mut dying, START_TIMEOUT), Ok(Some(1001)));
            assert_eq!(dying.0.spawns, 1);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn the_deadline_ends_the_wait_with_a_clear_error_and_bounds_every_handshake() {
            let dir = temp_dir("deadline");
            let sock = dir.join("s.sock");
            let mut fake = Fake::new(None);
            let start = fake.now;
            let Err(Failure::Failed(why)) = ensure(&dir, &sock, &mut fake, Duration::from_millis(2500)) else { panic!("never answers") };
            assert!(
                why.contains("pid 1001")
                    && why.contains("within 2 s")
                    && why.contains(LOG_FILE)
                    && why.contains(&sock.display().to_string()),
                "{why}"
            );
            assert_eq!(fake.now - start, Duration::from_millis(2500), "the whole wait, handshakes included, is the limit");
            assert_eq!(fake.longest_probe, HANDSHAKE);
            assert_eq!(fake.spawns, 1);
            assert_eq!(record_in(&dir).map(|r| r.pid), Some(1001), "ours and alive: kept");
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn the_log_goes_to_the_flag_then_the_environment_then_beside_the_record() {
            let serve = Path::new("/state/serve");
            let log = Log::from(serve, Some(Path::new("/flag")), Some("/env".into()));
            assert_eq!((log.file, log.dir), (PathBuf::from("/flag/serve.log"), Some("/flag".into())));
            assert_eq!(Log::from(serve, None, Some("/env".into())).file, Path::new("/env/serve.log"));
            let relative = Log::from(serve, Some(Path::new("logs")), None);
            assert_eq!(relative.dir, Some(std::env::current_dir().expect("cwd").join("logs")), "the server runs in `/`");
            let log = Log::from(serve, None, Some(PathBuf::new()));
            assert_eq!((log.file, log.dir), (serve.join(LOG_FILE), None));
        }

        #[test]
        fn a_server_that_exits_early_is_reported() {
            let dir = temp_dir("exits");
            let mut fake = Fake::new(None);
            fake.exits = Some("exit status: 1");
            let Err(Failure::Failed(why)) = ensure(&dir, &dir.join("s.sock"), &mut fake, START_TIMEOUT) else { panic!("exits") };
            assert!(why.contains("exited (exit status: 1)") && why.contains(LOG_FILE), "{why}");
            assert!(!dir.join(RECORD_FILE).exists());
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_recorded_server_that_wins_the_bind_after_its_share_is_recorded_not_ours() {
            let dir = temp_dir("lost-bind");
            let sock = dir.join("s.sock");
            // Pid 55, recorded and still `simee serve`, is too slow for its share; it then binds
            // first, so the server started here exits while the socket answers.
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            // The fake's socket answers from the spawn on: pid 55 bound it, and ours has exited.
            let mut fake = Fake::new(Some(Duration::ZERO));
            fake.servers.push(55);
            fake.exits = Some("exit status: 1");
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(None), "no hint names the exited pid");
            assert_eq!(fake.spawns, 1);
            assert_eq!(record_in(&dir), Some(Record { pid: 55, socket: sock.clone() }), "the answering server");
            assert_eq!(std::fs::metadata(dir.join(RECORD_FILE)).expect("meta").permissions().mode() & 0o777, 0o600);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn ours_exiting_just_after_the_recorded_server_answers_is_not_recorded() {
            let dir = temp_dir("lost-bind-late");
            let sock = dir.join("s.sock");
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            // The realistic order: pid 55 binds while ours is still starting, so the socket
            // answers with ours alive; ours exits a poll later, after its bind fails.
            let mut fake = Fake::new(Some(Duration::ZERO));
            fake.servers.push(55);
            fake.exits = Some("exit status: 1");
            fake.exits_after = Some(Duration::from_millis(40));
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(None), "no hint names the exiting pid");
            assert_eq!(fake.exited_at_ready, Some(false), "the socket answered while ours ran");
            assert_eq!(fake.spawns, 1);
            assert_eq!(record_in(&dir), Some(Record { pid: 55, socket: sock.clone() }), "the answering server");
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn ours_still_running_after_the_window_is_recorded() {
            let dir = temp_dir("won-bind");
            let sock = dir.join("s.sock");
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 55, socket: sock.clone() }.to_text()).expect("record");
            // Pid 55 never answers its share; ours answers and keeps running past the window.
            let mut fake = Fake::new(Some(Duration::from_millis(5)));
            fake.servers.push(55);
            fake.exits = Some("exit status: 0");
            fake.exits_after = Some(SETTLE * 10);
            // Pid 55's share passes with no answer (the fake answers only after a spawn).
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(Some(1001)));
            assert_eq!(record_in(&dir).map(|r| r.pid), Some(1001));
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn an_answer_after_ours_exited_from_an_unknown_server_drops_the_record() {
            let dir = temp_dir("unknown-answer");
            let sock = dir.join("s.sock");
            // Pid 99 isn't a server: nothing is waited for, and the PID of whoever answers once
            // ours exits can't be learned.
            std::fs::write(dir.join(RECORD_FILE), Record { pid: 99, socket: sock.clone() }.to_text()).expect("record");
            let mut fake = Fake::new(Some(Duration::ZERO));
            fake.exits = Some("exit status: 1");
            assert_eq!(ensure(&dir, &sock, &mut fake, START_TIMEOUT), Ok(None));
            assert_eq!(fake.spawns, 1);
            assert!(!dir.join(RECORD_FILE).exists(), "no record names a dead process");
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn ps_reads_the_whole_command_line() {
            assert_eq!(ps_args(42), ["-ww", "-o", "args=", "-p", "42"]);
        }

        /// A host on the real clock whose server comes up 50 ms after the first start, shared by
        /// several commands.
        struct Shared {
            spawns: Arc<AtomicUsize>,
            up_at: Arc<std::sync::Mutex<Option<Instant>>>,
            pid: Arc<AtomicU32>,
        }

        impl Launcher for Shared {
            fn probe(&mut self, _timeout: Duration) -> Probe {
                match *self.up_at.lock().expect("lock") {
                    Some(t) if Instant::now() >= t => Probe::Ready,
                    _ => Probe::Absent("no simee server".into()),
                }
            }
            fn spawn(&mut self) -> io::Result<u32> {
                self.spawns.fetch_add(1, Ordering::SeqCst);
                *self.up_at.lock().expect("lock") = Some(Instant::now() + Duration::from_millis(50));
                Ok(self.pid.fetch_add(1, Ordering::SeqCst))
            }
            fn exited(&mut self) -> Option<String> {
                None
            }
            fn is_server(&self, _pid: u32) -> bool {
                true
            }
            fn log(&self) -> &Path {
                Path::new(LOG_FILE)
            }
            fn now(&self) -> Instant {
                Instant::now()
            }
            fn sleep(&mut self, d: Duration) {
                std::thread::sleep(d);
            }
        }

        #[test]
        fn concurrent_commands_start_one_server() {
            let dir = temp_dir("race");
            let sock = dir.join("s.sock");
            let spawns = Arc::new(AtomicUsize::new(0));
            let up_at = Arc::new(std::sync::Mutex::new(None));
            let pid = Arc::new(AtomicU32::new(2000));
            let barrier = Arc::new(std::sync::Barrier::new(8));
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    let (dir, sock, barrier) = (dir.clone(), sock.clone(), Arc::clone(&barrier));
                    let mut host = Shared { spawns: Arc::clone(&spawns), up_at: Arc::clone(&up_at), pid: Arc::clone(&pid) };
                    std::thread::spawn(move || {
                        barrier.wait();
                        ensure(&dir, &sock, &mut host, START_TIMEOUT)
                    })
                })
                .collect();
            let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().expect("thread")).collect();
            assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
            assert_eq!(spawns.load(Ordering::SeqCst), 1, "one server for every command");
            assert_eq!(outcomes.iter().filter(|o| matches!(o, Ok(Some(_)))).count(), 1);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_held_lock_ends_at_the_deadline() {
            let dir = temp_dir("held");
            make_private_dir(&dir).expect("dir");
            let held = private_file(&dir.join(LOCK_FILE), false).expect("lock");
            held.lock().expect("hold it");
            let mut fake = Fake::new(Some(Duration::ZERO));
            let Err(Failure::Failed(why)) = ensure(&dir, &dir.join("s.sock"), &mut fake, Duration::from_millis(300)) else {
                panic!("held")
            };
            assert!(why.contains("another simee command held") && why.contains(LOCK_FILE), "{why}");
            assert_eq!(fake.spawns, 0);
            std::fs::remove_dir_all(dir).ok();
        }

        #[test]
        fn a_reused_pid_is_not_the_recorded_server() {
            // This test process is alive, but it isn't `simee serve` on the socket.
            let me = std::process::id();
            let sock = Path::new("/tmp/simee-autostart-none.sock");
            assert!(sim_api::process_alive(me));
            assert!(!is_serve_process(me, sock));
            let dir = temp_dir("reused");
            std::fs::write(dir.join(RECORD_FILE), Record { pid: me, socket: sock.to_owned() }.to_text()).expect("record");
            assert_eq!(recorded_server(&dir, sock), None);
            std::fs::remove_dir_all(dir).ok();
        }
    }
}
