//! One host ART process: started as a child in a group of its own with its PID reported, waited
//! for until a deadline, and killed (the child and what it started, nothing else) when the
//! deadline passes or the caller cancels. Its output is read as it comes and only the last
//! [`Request::output_limit`] bytes are kept.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sim_core::child_wait::Pace;
use sim_core::host_art::{self, Framework, Input};
use sim_core::host_test::Ending;
use sim_core::hostfs::CommandExt as _;
use sim_core::spans::span;

use crate::runtime::Runtime;
use crate::{Error, Result, runner};

/// How often the wait looks at the child, the clock and the caller's cancel, at the least.
const POLL: Duration = Duration::from_millis(20);

/// What makes of a command the one that is started in its place.
pub type Confine<'a> = dyn Fn(&Command) -> Result<Confined<'a>> + 'a;

/// A test that runs beside the process, on a thread of its own. It is given what says that the run was canceled.
pub type Beside<'a> = Box<dyn FnOnce(&(dyn Fn() -> bool + Sync)) -> Result<()> + Send + 'a>;

/// The command to start, and what is still to be seen to hold for it.
pub struct Confined<'a> {
    pub command: Command,
    /// Runs while the process starts. When it fails the process is killed, and its error is the run's. What starts has
    /// to wait for it by itself ([`crate::app`] has a file for that).
    pub test: Option<Beside<'a>>,
}

/// One process to run.
pub struct Request<'a> {
    pub runtime: &'a Runtime,
    /// A scratch directory for this process: `ANDROID_DATA` (`data/`), the runner dex, and the
    /// results file. Made if missing; one directory per process.
    pub work: &'a Path,
    /// The tests' and the app's dex, jar or APK files; the runner's dex goes first.
    pub classpath: &'a [PathBuf],
    pub framework: Option<&'a Framework>,
    /// The runner's arguments, without `--results`.
    pub runner_args: &'a [String],
    /// A directory of libraries the process finds by name, after the runtime's own.
    pub libraries: Option<&'a Path>,
    /// The boot image it starts from, if one was made here ([`crate::image`]).
    pub image: Option<&'a Path>,
    /// More of the runtime's own options.
    pub options: &'a [std::ffi::OsString],
    /// Variables of its own, over the runtime's.
    pub env: &'a [(std::ffi::OsString, std::ffi::OsString)],
    /// The directory the process runs in (a module's own, as Gradle runs its tests).
    pub cwd: Option<&'a Path>,
    /// Makes of the command the one that is started, or stops the run ([`crate::sandbox`]).
    pub confine: Option<&'a Confine<'a>>,
    /// What the process reads as its standard input, a socket for both ways; nothing without one.
    pub stdin: Option<&'a std::fs::File>,
    pub timeout: Duration,
    /// The most output bytes kept, from the end.
    pub output_limit: usize,
    /// Called once with the child's PID, as soon as it started.
    pub on_start: &'a (dyn Fn(u32) + Sync),
    /// Asked while waiting: true kills the child and ends the wait.
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// How the process ended and what it left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ending: Ending,
    /// The runner's results file ([`sim_core::host_test::parse`] reads it).
    pub results: String,
    /// The last bytes of the process's stdout and stderr.
    pub output: Vec<u8>,
    /// Whether earlier output was dropped to stay within the limit.
    pub truncated: bool,
    pub pid: u32,
    pub elapsed: Duration,
    /// The caller canceled: the process was killed and `ending` is a [`Ending::Crashed`] of SIGKILL.
    pub canceled: bool,
}

/// The last `cap` bytes written to it.
#[derive(Debug)]
struct Tail {
    buf: VecDeque<u8>,
    cap: usize,
    dropped: bool,
}

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend(bytes);
        if self.buf.len() > self.cap {
            let over = self.buf.len() - self.cap;
            self.buf.drain(..over);
            self.dropped = true;
        }
    }
}

/// Reads `stream` into `tail` until it ends.
fn drain(mut stream: impl Read + Send + 'static, tail: Arc<Mutex<Tail>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            tail.lock().unwrap_or_else(|p| p.into_inner()).push(&chunk[..n]);
        }
    })
}

/// What becomes of the processes a command started and left in its group when it ends by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leftovers {
    /// Killed: nothing a test started outlives its run.
    Kill,
    /// Left alone: Gradle keeps a daemon for the next build.
    Keep,
    /// Left alone, and the command is asked to end before it is killed: the tests are children of a
    /// server (Bazel's), which ends them when its client says so and not when the client dies.
    KeepServer,
}

/// How long a [`Leftovers::KeepServer`] command gets to end its server's work: Bazel gives a test 15 s.
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(30);

/// Asks the child's process group to end with SIGTERM and says whether the child did, and was reaped.
/// The group, since `bazel` may be Bazelisk or its npm wrapper, which don't pass the signal on to the
/// client they started; the server has a group of its own. Windows has no such request.
fn stop(child: &mut Child) -> bool {
    #[cfg(unix)]
    if let Some(pid) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw)
        && rustix::process::kill_process_group(pid, rustix::process::Signal::TERM).is_ok()
    {
        let until = Instant::now() + STOP_GRACE;
        while Instant::now() < until {
            if !matches!(child.try_wait(), Ok(None)) {
                return true;
            }
            std::thread::sleep(POLL);
        }
    }
    let _ = child;
    false
}

/// The child's exit status once it ended. With [`Leftovers::Kill`] its group is killed before the
/// child is reaped: until then its PID, which is the group's ID, can't be another process's.
fn ended(child: &mut Child, leftovers: Leftovers) -> std::io::Result<Option<ExitStatus>> {
    #[cfg(unix)]
    if leftovers == Leftovers::Kill
        && let Some(pid) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw)
    {
        use rustix::process::{WaitId, WaitIdOptions, waitid};
        if waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT)?.is_none() {
            return Ok(None);
        }
        kill_group(pid);
        return child.wait().map(Some);
    }
    let _ = leftovers;
    child.try_wait()
}

/// SIGKILLs everything in `group`, whose leader is a child that hasn't been reaped, so its ID is nobody else's.
///
/// macOS signals who is in the group at that moment, and misses a child that is being forked (`sim-api-core`'s `procgroup`,
/// #5639): the group is signaled until nobody alive is in it. On Linux once is enough, and there a zombie counts as in it.
#[cfg(unix)]
fn kill_group(group: rustix::process::Pid) {
    let until = Instant::now() + Duration::from_secs(5);
    while rustix::process::kill_process_group(group, rustix::process::Signal::KILL).is_ok()
        && cfg!(target_os = "macos")
        && Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Kills the child's whole process group on unix (the child led it when it started), and the child itself, which may have
/// joined another. The child must not have been reaped.
pub(crate) fn kill(child: &mut Child) {
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
        kill_group(group);
    }
    let _ = child.kill();
}

#[cfg(unix)]
fn signal_of(status: &ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

#[cfg(not(unix))]
fn signal_of(_: &ExitStatus) -> Option<i32> {
    None
}

/// How long the readers get to reach the end of the pipes once the child is gone: a pipe stays open
/// as long as anything that inherited it lives, and a process that left the child's group (a
/// daemon a test started) would otherwise hold the run past its deadline.
const READERS_GRACE: Duration = Duration::from_secs(2);

fn join_readers(readers: Vec<std::thread::JoinHandle<()>>) {
    let until = Instant::now() + READERS_GRACE;
    let pace = Pace::new(Duration::from_millis(5));
    for r in readers {
        while !r.is_finished() && Instant::now() < until {
            pace.rest();
        }
        // A reader still blocked is left behind with what it read so far; it ends with the pipe.
        if r.is_finished() {
            let _ = r.join();
        }
    }
}

/// What [`supervise`] saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supervised {
    pub ending: Ending,
    /// The last bytes of the process's stdout and stderr.
    pub output: Vec<u8>,
    /// Whether earlier output was dropped to stay within the limit.
    pub truncated: bool,
    pub pid: u32,
    pub elapsed: Duration,
    /// The caller canceled: the process was killed.
    pub canceled: bool,
}

/// Starts `command` in a process group of its own (stdin closed, stdout and stderr piped), reports
/// its PID, and waits until it ends, `timeout` passes or `canceled` says so; the last two kill the
/// child and what it started, nothing else; `leftovers` says what happens to those when the child
/// ends by itself. Output is read as it comes and only the last
/// `output_limit` bytes are kept. The runner and the stock tools (Bazel, Gradle) all go through this.
pub fn supervise(
    command: &mut Command,
    leftovers: Leftovers,
    timeout: Duration,
    output_limit: usize,
    on_start: &(dyn Fn(u32) + Sync),
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Supervised> {
    supervise_with(command, None, leftovers, timeout, output_limit, on_start, canceled)
}

/// [`supervise`], with `input` as the process's standard input.
pub fn supervise_with(
    command: &mut Command,
    input: Option<&std::fs::File>,
    leftovers: Leftovers,
    timeout: Duration,
    output_limit: usize,
    on_start: &(dyn Fn(u32) + Sync),
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Supervised> {
    command.stdin(match input {
        Some(file) => Stdio::from(file.try_clone().map_err(Error::io(command.get_program()))?),
        None => Stdio::null(),
    });
    supervise_reading(command, leftovers, timeout, output_limit, on_start, canceled)
}

/// [`supervise`], with the standard input `command` was given.
fn supervise_reading(
    command: &mut Command,
    leftovers: Leftovers,
    timeout: Duration,
    output_limit: usize,
    on_start: &(dyn Fn(u32) + Sync),
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Supervised> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.process_group(0);
    let program = PathBuf::from(command.get_program());
    let started = Instant::now();
    let mut child = span("spawn", || {
        // On a Mac a pipe is made and then marked as not for children: another start in between would give its process
        // this one's output, which ends only once both have closed it.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        command.spawn()
    })
    .map_err(Error::io(&program))?;
    let pid = child.id();
    on_start(pid);
    let tail = Arc::new(Mutex::new(Tail { buf: VecDeque::new(), cap: output_limit, dropped: false }));
    let readers: Vec<_> = [child.stdout.take().map(|s| drain(s, tail.clone())), child.stderr.take().map(|s| drain(s, tail.clone()))]
        .into_iter()
        .flatten()
        .collect();

    let deadline = started + timeout;
    let mut timed_out = false;
    let mut was_canceled = false;
    let pace = Pace::new(POLL);
    let status = loop {
        match ended(&mut child, leftovers) {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => return Err(Error::Io { path: program, source: e }),
        }
        if canceled() {
            was_canceled = true;
        } else if Instant::now() >= deadline {
            timed_out = true;
        }
        if was_canceled || timed_out {
            if leftovers != Leftovers::KeepServer || !stop(&mut child) {
                kill(&mut child);
                let _ = child.wait();
            }
            break None;
        }
        pace.rest();
    };
    join_readers(readers);
    let ending = match status {
        _ if timed_out => Ending::TimedOut { secs: timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0) },
        _ if was_canceled => Ending::Crashed { signal: 9 },
        Some(s) => match (s.code(), signal_of(&s)) {
            (Some(0), _) => Ending::Completed,
            (Some(code), _) => Ending::Exited { code },
            (None, Some(signal)) => Ending::Crashed { signal },
            (None, None) => Ending::Exited { code: -1 },
        },
        None => Ending::Exited { code: -1 },
    };
    let tail = tail.lock().unwrap_or_else(|p| p.into_inner());
    Ok(Supervised {
        ending,
        output: tail.buf.iter().copied().collect(),
        truncated: tail.dropped,
        pid,
        elapsed: started.elapsed(),
        canceled: was_canceled,
    })
}

/// Runs one host ART process to its end, its timeout or a cancel. The host must support host ART
/// ([`crate::support`]); this doesn't check, so tests can run it against a fake `dalvikvm64`.
pub fn run(req: &Request<'_>) -> Result<Outcome> {
    let data = req.work.join("data");
    std::fs::create_dir_all(&data).map_err(Error::io(&data))?;
    let results = req.work.join("results.jsonl");
    let _ = std::fs::remove_file(&results);
    let dex = runner::write(req.work)?;
    let mut classpath = vec![dex];
    classpath.extend(req.classpath.iter().cloned());
    let mut runner_args = vec!["--results".to_owned(), results.display().to_string()];
    runner_args.extend(req.runner_args.iter().cloned());
    let launch = host_art::launch(&Input {
        runtime: req.runtime.root(),
        build: req.runtime.build(),
        boot_dir: req.runtime.boot_dir(),
        image: req.image,
        options: req.options,
        data_dir: &data,
        classpath: &classpath,
        framework: req.framework,
        runner_args: &runner_args,
    });
    let mut command = Command::new(&launch.program);
    command.args(&launch.args).envs(launch.env.iter().map(|(k, v)| (k, v)));
    if let Some(dir) = req.libraries {
        let name = if cfg!(target_os = "macos") { "DYLD_LIBRARY_PATH" } else { "LD_LIBRARY_PATH" };
        let own = launch.env.iter().find(|(k, _)| k == name).map(|(_, v)| PathBuf::from(v));
        let path =
            std::env::join_paths(own.into_iter().chain([dir.to_owned()])).map_err(|e| Error::Setup(format!("{}: {e}", dir.display())))?;
        command.env(name, path);
    }
    command.envs(req.env.iter().map(|(k, v)| (k, v)));
    if let Some(cwd) = req.cwd {
        command.current_dir(cwd);
    }
    let mut test = None;
    if let Some(confine) = req.confine {
        Confined { command, test } = span("start.sandbox", || confine(&command))?;
    }
    command.stdin(match req.stdin {
        Some(socket) => Stdio::from(socket.try_clone().map_err(Error::io(req.work))?),
        None => Stdio::null(),
    });
    let mut supervised = |canceled: &(dyn Fn() -> bool + Sync)| {
        span("process", || supervise_reading(&mut command, Leftovers::Kill, req.timeout, req.output_limit, req.on_start, canceled))
    };
    let seen = match test {
        None => supervised(req.canceled)?,
        Some(test) => {
            let failed = AtomicBool::new(false);
            let (seen, tested) = at_once(
                |canceled| supervised(&|| failed.load(Ordering::Relaxed) || canceled()),
                |canceled| {
                    // Also when it panics.
                    let mut unless = OnDrop(&failed, true);
                    let tested = test(canceled);
                    unless.1 = tested.is_err();
                    tested
                },
                req.canceled,
            );
            // A cancel ends the test too, which then says that it failed.
            if !(req.canceled)() {
                tested?;
            }
            seen?
        }
    };
    Ok(Outcome {
        ending: seen.ending,
        results: read_text(&results, MAX_RESULTS)?,
        output: seen.output,
        truncated: seen.truncated,
        pid: seen.pid,
        elapsed: seen.elapsed,
        canceled: seen.canceled,
    })
}

/// Sets the flag to what it holds when it goes.
struct OnDrop<'a>(&'a AtomicBool, bool);

impl Drop for OnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(self.1, Ordering::Relaxed);
    }
}

/// Both answers, the second made on another thread. `canceled` is only asked on this one, as a call's cancel is known only
/// on its own thread; each is told what it said.
pub(crate) fn at_once<A, B: Send>(
    here: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> A,
    there: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> B + Send,
    canceled: &(dyn Fn() -> bool + Sync),
) -> (A, B) {
    let told = AtomicBool::new(false);
    let ask = || {
        if canceled() {
            told.store(true, Ordering::Relaxed);
        }
        told.load(Ordering::Relaxed)
    };
    std::thread::scope(|s| {
        let there = s.spawn(|| there(&|| told.load(Ordering::Relaxed)));
        let here = here(&ask);
        let pace = Pace::new(Duration::from_millis(5));
        while !there.is_finished() {
            ask();
            pace.rest();
        }
        (here, there.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

/// The most of a results file read: a run of 100,000 failing tests with full stacks is under it.
const MAX_RESULTS: u64 = 1 << 30;

/// Opens a file the process left in its folder, which may have put anything there under that name: a link would have
/// this process read what the other may not, and a pipe would hold it. It is opened first and looked at afterwards, so what
/// was looked at is what is read.
pub fn open_plain(path: &Path) -> std::io::Result<std::fs::File> {
    let odd = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the run left a link or another odd file here, and it isn't read");
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file: std::fs::File = match rustix::fs::open(path, flags, Mode::empty()) {
            Ok(f) => f.into(),
            // A link, and on macOS a socket.
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NXIO) => return Err(odd()),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if meta.is_file() && std::os::unix::fs::MetadataExt::nlink(&meta) == 1 { Ok(file) } else { Err(odd()) }
    }
    #[cfg(not(unix))]
    {
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(odd());
        }
        std::fs::File::open(path)
    }
}

/// The first `most` bytes of a file the process wrote, as text. A process that never wrote it left none, and a line torn inside a
/// character by a kill costs that line, not the file.
pub fn read_text(path: &Path, most: u64) -> Result<String> {
    let file = match open_plain(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(Error::io(path)(e)),
    };
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes).map_err(Error::io(path))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::AtomicU32;

    use sim_core::host_test::{self, Status};

    use super::*;
    use crate::runtime::tests::fake_runtime;

    /// A runtime whose `dalvikvm64` is `script`: a shell script that finds `--results FILE` in its
    /// arguments, as the real runner's command line has it.
    fn runtime_running(script: &str) -> (Runtime, sim_core::scratch::Scratch) {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-launch");
        fake_runtime(&dir);
        let body = format!("while [ $# -gt 0 ]; do [ \"$1\" = --results ] && R=$2; shift; done\n{script}\n");
        let bin = dir.join("bin/dalvikvm64");
        sim_core::script::write_script(&bin, &body);
        (Runtime::at(&*dir, &host_art::LINUX_X86_64).expect("runtime"), dir)
    }

    fn go(rt: &Runtime, dir: &Path, timeout: Duration, limit: usize) -> Outcome {
        let work = dir.join("work");
        run(&Request {
            runtime: rt,
            work: &work,
            classpath: &[],
            framework: None,
            runner_args: &[],
            libraries: None,
            image: None,
            options: &[],
            env: &[],
            cwd: None,
            confine: None,
            stdin: None,
            timeout,
            output_limit: limit,
            on_start: &|_| {},
            canceled: &|| false,
        })
        .expect("runs")
    }

    const PASSING: &str = r#"
echo '{"event":"started","class":"A","test":"t"}' >> $R
echo '{"event":"finished","class":"A","test":"t","status":"ok","ms":1}' >> $R
echo '{"event":"done","engines":["platform"]}' >> $R
echo hello from a test
"#;

    /// Whether a process runs. A killed one that nobody has reaped yet (init or a subreaper takes its
    /// time) is a zombie, which `kill -0` still finds.
    fn alive(pid: &str) -> bool {
        let out = Command::new("ps").args(["-o", "stat=", "-p", pid.trim()]).output().expect("ps");
        let state = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        !state.is_empty() && !state.starts_with('Z')
    }

    /// Whether a process that was killed is gone, given a few seconds to go.
    fn gone(pid: &str) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while alive(pid) {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(POLL);
        }
        true
    }

    #[test]
    fn a_run_that_finishes_leaves_its_results_and_output() {
        let (rt, dir) = runtime_running(PASSING);
        let out = go(&rt, &dir, Duration::from_secs(20), 1 << 16);
        assert_eq!(out.ending, Ending::Completed);
        let run = host_test::build(host_test::parse(&out.results), out.ending.clone());
        assert!(run.passed(), "{run:?}");
        assert_eq!(String::from_utf8_lossy(&out.output).trim(), "hello from a test");
        assert!(!out.truncated && out.pid > 1);
        assert!(dir.join("work/SimeeRunner.dex").is_file(), "the runner's dex is written for the run");
    }

    #[test]
    fn the_command_line_names_the_results_file_and_the_runner_and_the_pid_is_reported() {
        let (rt, dir) = runtime_running(r#"echo "$R" > "$(dirname "$R")/seen-results"; echo "$$" > "$(dirname "$R")/seen-pid""#);
        let pid = AtomicU32::new(0);
        let work = dir.join("work");
        let out = run(&Request {
            runtime: &rt,
            work: &work,
            classpath: &[PathBuf::from("/x/tests.jar")],
            framework: None,
            runner_args: &["--filter".into(), "A#b".into()],
            libraries: None,
            image: None,
            options: &[],
            env: &[],
            cwd: Some(&dir),
            confine: None,
            stdin: None,
            timeout: Duration::from_secs(20),
            output_limit: 1024,
            on_start: &|p| pid.store(p, Ordering::SeqCst),
            canceled: &|| false,
        })
        .expect("runs");
        assert_eq!(pid.load(Ordering::SeqCst), out.pid, "on_start got the child's pid");
        assert_eq!(
            std::fs::read_to_string(work.join("seen-pid")).expect("pid").trim(),
            out.pid.to_string(),
            "and it is the process that ran"
        );
        assert_eq!(
            std::fs::read_to_string(work.join("seen-results")).expect("results").trim(),
            work.join("results.jsonl").display().to_string()
        );
    }

    #[test]
    fn a_hang_is_killed_at_the_timeout_with_what_it_started_and_nothing_else() {
        // A bystander in another process group must survive; the hung child's own grandchild must not.
        let mut bystander = Command::new("sleep").arg("30").spawn().expect("bystander");
        let (rt, dir) = runtime_running(
            "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"spins\"}' >> $R\nsleep 60 &\necho $! > \"$(dirname \"$R\")/grandchild\"\nwait",
        );
        let out = go(&rt, &dir, Duration::from_millis(800), 1024);
        assert_eq!(out.ending, Ending::TimedOut { secs: 1 }, "an 800 ms deadline is said as 1 s, not 0");
        assert!(out.elapsed < Duration::from_secs(10), "{:?}", out.elapsed);
        let run = host_test::build(host_test::parse(&out.results), out.ending.clone());
        assert_eq!(run.status(), "timeout");
        assert_eq!(run.tests[0].test, "spins");
        let grandchild = std::fs::read_to_string(dir.join("work/grandchild")).expect("pid");
        assert!(gone(&grandchild), "the child's own subprocess was killed with it");
        assert!(alive(&bystander.id().to_string()), "an unrelated process was not");
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    /// The child joins this process's group and leaves its own child in the one it led: both end.
    #[test]
    fn a_child_that_left_its_group_ends_at_the_deadline_with_what_is_in_it() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-group");
        let mut c = Command::new("perl");
        let leaves = "my $k = fork(); if (!$k) { sleep 60; exit } setpgrp(0, getpgrp(getppid())) or die; open(F, '>left'); print F $k; close F; sleep 60";
        c.args(["-e", leaves]).current_dir(&*dir);
        let seen = supervise(&mut c, Leftovers::Kill, Duration::from_secs(3), 1024, &|_| {}, &|| false).expect("runs");
        assert_eq!(seen.ending, Ending::TimedOut { secs: 3 }, "{seen:?}");
        assert!(seen.elapsed < Duration::from_secs(20), "{:?}", seen.elapsed);
        assert!(gone(&std::fs::read_to_string(dir.join("left")).expect("it left")));
    }

    /// Killed at any moment, so also while it forks: on macOS one signal misses about one child in 60 (#5639).
    #[test]
    fn a_child_being_forked_ends_with_its_group() {
        std::thread::scope(|scope| {
            for worker in 0..8u64 {
                scope.spawn(move || {
                    for round in 0..40 {
                        let mut c = Command::new("sh");
                        c.args(["-c", "sleep 60 & sleep 60 & wait"]).process_group(0).stdout(Stdio::piped());
                        let mut child = c.spawn().expect("sh");
                        let mut out = child.stdout.take().expect("stdout");
                        std::thread::sleep(Duration::from_micros((round * 8 + worker) * 50));
                        kill(&mut child);
                        let (tx, rx) = std::sync::mpsc::channel();
                        // The pipe ends when the last of them does.
                        std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
                        let all = rx.recv_timeout(Duration::from_secs(10));
                        kill(&mut child);
                        child.wait().expect("reaped");
                        assert_eq!(all, Ok(true), "round {round}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_pipe_in_place_of_a_file_is_not_waited_for() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-pipe");
        let pipe = dir.join("results.jsonl");
        assert!(Command::new("mkfifo").arg(&pipe).status().expect("mkfifo").success());
        assert!(open_plain(&pipe).expect_err("a pipe").to_string().contains("isn't read"));
        assert!(open_plain(&dir).is_err(), "a folder");
        assert_eq!(open_plain(&dir.join("none")).expect_err("nothing").kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn what_a_test_left_running_ends_with_the_run_and_a_build_tools_daemon_does_not() {
        let pid = |dir: &Path| std::fs::read_to_string(dir.join("left")).expect("pid");
        for end in ["exit 0", "exit 3", "kill -KILL $$"] {
            let (rt, dir) = runtime_running(&format!("sleep 60 > /dev/null 2>&1 &\necho $! > \"$(dirname \"$R\")/left\"\n{end}"));
            go(&rt, &dir, Duration::from_secs(20), 1024);
            assert!(gone(&pid(&dir.join("work"))), "{end}");
        }
        let dir = sim_core::scratch::Scratch::new("emu-hostart-daemon");
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 60 > /dev/null 2>&1 &\necho $! > left"]).current_dir(&*dir);
        let seen = supervise(&mut c, Leftovers::Keep, Duration::from_secs(20), 1024, &|_| {}, &|| false).expect("runs");
        assert_eq!(seen.ending, Ending::Completed);
        assert!(alive(&pid(&dir)));
        let _ = Command::new("kill").arg(pid(&dir).trim()).status();
    }

    #[test]
    fn a_build_servers_client_is_asked_to_end_so_the_server_ends_the_tests() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-server");
        let mut c = Command::new("sh");
        // A wrapper that keeps the signal to itself, as Bazelisk does, over the client that must hear it.
        // The shell waits for its child, not the signal, so the trap runs once `sleep` ends.
        let client = "trap 'echo told > told; exit 8' TERM; touch ready; while :; do sleep 0.1; done";
        c.args(["-c", "trap : TERM\nsh -c \"$1\" &\nwhile [ ! -f told ]; do wait; done", "sh", client]).current_dir(&*dir);
        let ready = dir.join("ready");
        let seen = supervise(&mut c, Leftovers::KeepServer, Duration::from_secs(20), 1024, &|_| {}, &|| ready.exists()).expect("runs");
        assert!(seen.canceled && seen.elapsed < Duration::from_secs(15) && dir.join("told").is_file(), "{seen:?}");
    }

    #[test]
    fn a_cancel_kills_the_child_and_says_so() {
        let (rt, dir) = runtime_running("sleep 60");
        let work = dir.join("work");
        let asked = AtomicU32::new(0);
        let out = run(&Request {
            runtime: &rt,
            work: &work,
            classpath: &[],
            framework: None,
            runner_args: &[],
            libraries: None,
            image: None,
            options: &[],
            env: &[],
            cwd: None,
            confine: None,
            stdin: None,
            timeout: Duration::from_secs(60),
            output_limit: 1024,
            on_start: &|_| {},
            canceled: &|| asked.fetch_add(1, Ordering::SeqCst) >= 3,
        })
        .expect("runs");
        assert!(out.canceled && out.elapsed < Duration::from_secs(10), "{out:?}");
    }

    #[test]
    fn a_test_that_calls_system_exit_is_an_exit_with_its_code_and_never_a_pass() {
        let (rt, dir) = runtime_running("echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"quits\"}' >> $R\nexit 0");
        let out = go(&rt, &dir, Duration::from_secs(20), 1024);
        let run = host_test::build(host_test::parse(&out.results), out.ending);
        assert_eq!(run.status(), "exit", "an exit 0 with no `done` is not completed");
        assert!(!run.passed());
        assert_eq!(run.tests[0].status, Status::Error);
        let (rt, dir) = runtime_running("echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"quits\"}' >> $R\nexit 3");
        let out = go(&rt, &dir, Duration::from_secs(20), 1024);
        assert_eq!(out.ending, Ending::Exited { code: 3 });
    }

    #[test]
    fn a_runtime_that_dies_of_a_signal_is_a_crash() {
        let (rt, dir) = runtime_running("echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"segv\"}' >> $R\nkill -SEGV $$");
        let out = go(&rt, &dir, Duration::from_secs(20), 1024);
        assert_eq!(out.ending, Ending::Crashed { signal: 11 });
        let run = host_test::build(host_test::parse(&out.results), out.ending);
        assert_eq!((run.status(), run.passed()), ("crash", false));
    }

    #[test]
    fn a_process_that_left_the_group_and_kept_the_pipe_does_not_hold_the_run() {
        // `setsid` puts the sleeper in a session of its own: neither the group kill nor the exit reaches it.
        let (rt, dir) = runtime_running("echo '{\"event\":\"done\",\"engines\":[]}' >> $R\nsetsid sleep 8 &\necho started");
        let out = go(&rt, &dir, Duration::from_secs(30), 1024);
        assert_eq!(out.ending, Ending::Completed);
        assert!(out.elapsed < Duration::from_secs(6), "the run ended with its child, not with the daemon's pipe: {:?}", out.elapsed);
        assert!(String::from_utf8_lossy(&out.output).contains("started"));
    }

    #[test]
    fn output_is_bounded_to_its_last_bytes() {
        let (rt, dir) = runtime_running("i=0; while [ $i -lt 20000 ]; do echo \"line $i of noise\"; i=$((i+1)); done; echo THE-END");
        let out = go(&rt, &dir, Duration::from_secs(30), 4096);
        assert!(out.truncated && out.output.len() <= 4096, "{}", out.output.len());
        assert!(String::from_utf8_lossy(&out.output).trim_end().ends_with("THE-END"), "the end is what stays");
    }

    #[test]
    fn a_line_torn_inside_a_character_costs_that_line_only() {
        let (rt, dir) = runtime_running(
            "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"t\"}' >> $R\nprintf '{\"event\":\"finished\",\"class\":\"\\303' >> $R\nkill -KILL $$",
        );
        let out = go(&rt, &dir, Duration::from_secs(20), 1024);
        let events = host_test::parse(&out.results);
        assert_eq!((events.unfinished.len(), events.unreadable), (1, 1), "{}", out.results);
    }

    #[test]
    fn a_link_in_place_of_the_results_is_not_followed() {
        let (rt, dir) = runtime_running("rm -f \"$R\"; $LINK \"$(dirname \"$R\")/../secret\" \"$R\"");
        let secret = dir.join("secret");
        std::fs::write(&secret, PASSING).expect("file");
        for link in ["ln -s", "ln"] {
            let bin = dir.join("bin/dalvikvm64");
            let body = std::fs::read_to_string(&bin).expect("script").replace("$LINK", link);
            sim_core::script::write_script(&bin, body.split_once('\n').expect("a #! line").1);
            let work = dir.join("work");
            let _ = std::fs::remove_dir_all(&work);
            let e = run(&Request {
                runtime: &rt,
                work: &work,
                classpath: &[],
                framework: None,
                runner_args: &[],
                libraries: None,
                image: None,
                options: &[],
                env: &[],
                cwd: None,
                confine: None,
                stdin: None,
                timeout: Duration::from_secs(20),
                output_limit: 1024,
                on_start: &|_| {},
                canceled: &|| false,
            })
            .expect_err("not read");
            assert!(e.to_string().contains("isn't read"), "{link}: {e}");
            sim_core::script::write_script(&bin, &body.split_once('\n').expect("a #! line").1.replace(link, "$LINK"));
        }
    }

    #[test]
    fn a_missing_binary_is_an_error_naming_it() {
        let (rt, dir) = runtime_running("true");
        std::fs::remove_file(dir.join("bin/dalvikvm64")).expect("remove");
        let work = dir.join("work");
        let e = run(&Request {
            runtime: &rt,
            work: &work,
            classpath: &[],
            framework: None,
            runner_args: &[],
            libraries: None,
            image: None,
            options: &[],
            env: &[],
            cwd: None,
            confine: None,
            stdin: None,
            timeout: Duration::from_secs(5),
            output_limit: 10,
            on_start: &|_| {},
            canceled: &|| false,
        })
        .expect_err("no binary");
        assert!(e.to_string().contains("dalvikvm64"), "{e}");
    }
}
