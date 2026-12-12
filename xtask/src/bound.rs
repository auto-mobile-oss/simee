//! A time budget for each step of `cargo xtask check` (#2921): a step that runs past it is killed
//! with everything it started, so a hung step fails the run in minutes, not at the CI job's limit.
//!
//! The budgets are pure data ([`budget`], [`parse_override`]); [`run_bounded`] runs any
//! [`Command`] under one, so tests drive it with a sleeping stand-in.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The environment variable that replaces every step's budget, in whole seconds.
pub const OVERRIDE_VAR: &str = "SIMEE_CHECK_STEP_TIMEOUT";

/// How long a step may run: the tests (and the desktop's) take the longest on a hosted Windows
/// runner (about 29 min for the desktop's alone on 2026-12-05), the cargo linters next, the light
/// steps the least. The `release` steps are a cold release build (30 min, a guess: not measured). `override_secs` is [`OVERRIDE_VAR`]'s value, if set.
pub fn budget(label: &str, override_secs: Option<&str>) -> Duration {
    if let Some(d) = override_secs.and_then(parse_override) {
        return d;
    }
    let minutes = if label == "tests" || label.starts_with("desktop") {
        45
    } else if label.contains("clippy") || label.contains("rustdoc") || label.starts_with("release") {
        30
    } else {
        15
    };
    Duration::from_secs(minutes * 60)
}

/// `SIMEE_CHECK_STEP_TIMEOUT`'s value: whole seconds, at least 1. `None` for anything else, which
/// leaves the default budget.
pub fn parse_override(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().filter(|s| *s > 0).map(Duration::from_secs)
}

/// The warning for an [`OVERRIDE_VAR`] value that can't be used (it is then ignored).
pub fn override_warning(value: &str) -> Option<String> {
    parse_override(value).is_none().then(|| {
        format!("xtask: warning: {OVERRIDE_VAR}={value:?} is not a whole number of seconds above 0; using each step's default budget")
    })
}

/// How a bounded run ended.
#[derive(Debug)]
pub enum Ended {
    /// The step exited by itself; `output` is `None` when it streamed.
    Exited { status: ExitStatus, output: Option<Output> },
    /// The budget ran out: the step and its children were killed.
    TimedOut,
}

/// Runs `command` for at most `budget`. With `stream` its output goes to this process's; without,
/// it is captured (read as it is written, so a full pipe can't stall the child). On a timeout the
/// child's whole process tree is killed and reaped before this returns.
pub fn run_bounded(command: &mut Command, budget: Duration, stream: bool) -> std::io::Result<Ended> {
    run_bounded_with_grace(command, budget, stream, LEAK_GRACE)
}

/// [`run_bounded`] with the leaked-pipe grace named, so a test of that path doesn't wait out the
/// real one.
fn run_bounded_with_grace(command: &mut Command, budget: Duration, stream: bool, leak_grace: Duration) -> std::io::Result<Ended> {
    if !stream {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let (mut child, group) = spawn_grouped(command)?;
    let readers = (!stream).then(|| (Drain::start(child.stdout.take()), Drain::start(child.stderr.take())));
    let deadline = Instant::now() + budget;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if status.is_none() {
        group.kill(&child);
        group.release();
        let _ = child.wait();
    } else {
        group.release();
    }
    // The pipes close once the group is gone. A descendant that outlives the step (a daemon a test
    // started, holding the inherited pipe) would keep a plain `output()` blocked forever, the
    // likeliest cause of #2921's hang, so the readers get a short grace and are then abandoned.
    let output = readers.map(|(out, err)| {
        let grace = Instant::now() + if status.is_some() { leak_grace } else { Duration::ZERO };
        let (stdout, out_cut) = out.collect(grace);
        let (mut stderr, err_cut) = err.collect(grace);
        if out_cut || err_cut {
            stderr.extend_from_slice(
                format!(
                    "\nxtask: output cut off: a process the step started still holds its pipe open {:.0} s after the step ended\n",
                    leak_grace.as_secs_f32()
                )
                .as_bytes(),
            );
        }
        (stdout, stderr)
    });
    Ok(match status {
        Some(status) => Ended::Exited { status, output: output.map(|(stdout, stderr)| Output { status, stdout, stderr }) },
        None => Ended::TimedOut,
    })
}

/// How long a step's output may stay open after the step itself exited.
const LEAK_GRACE: Duration = Duration::from_secs(10);

/// A pipe read on a thread of its own into a buffer shared with it, so what was read survives a
/// reader that never sees the end of the pipe.
struct Drain {
    bytes: Arc<Mutex<Vec<u8>>>,
    thread: std::thread::JoinHandle<()>,
}

impl Drain {
    fn start(pipe: Option<impl Read + Send + 'static>) -> Drain {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&bytes);
        let thread = std::thread::spawn(move || {
            let Some(mut pipe) = pipe else { return };
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(&chunk[..n]);
            }
        });
        Drain { bytes, thread }
    }

    /// What was read, and whether the pipe was still open when `grace` passed (the reader thread
    /// is then left behind).
    fn collect(self, grace: Instant) -> (Vec<u8>, bool) {
        while !self.thread.is_finished() && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(10));
        }
        let cut = !self.thread.is_finished();
        let bytes = std::mem::take(&mut *self.bytes.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        (bytes, cut)
    }
}

/// The process groups of the steps running now, and whether the run is being stopped by a signal.
/// The groups are their own, so the terminal's Ctrl-C never reaches them: [`stop_on_signals`] does.
#[cfg(unix)]
struct Live {
    groups: Vec<u32>,
    stopping: bool,
}

#[cfg(unix)]
static LIVE: Mutex<Live> = Mutex::new(Live { groups: Vec::new(), stopping: false });

#[cfg(unix)]
fn live() -> std::sync::MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// SIGKILLs the process group `pid` leads.
#[cfg(unix)]
fn kill_group(pid: u32) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// On SIGINT or SIGTERM: kills every running step's process group (so cargo, rustc and the tests
/// stop and let go of the build lock, as they do when they share xtask's group), refuses to start
/// another, and exits with `128 + signal`. Call it once, before the first step. Nothing to do on
/// Windows: a Ctrl+C reaches the steps in the console, and a Job Object kills what is left in it
/// when xtask exits.
pub fn stop_on_signals() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use signal_hook::consts::{SIGINT, SIGTERM};
        let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM])?;
        std::thread::Builder::new().name("xtask-signals".into()).spawn(move || {
            if let Some(sig) = signals.forever().next() {
                let mut live = live();
                live.stopping = true;
                for pid in live.groups.drain(..) {
                    kill_group(pid);
                }
                drop(live);
                eprintln!("xtask: signal {sig}: stopped the running steps");
                std::process::exit(128 + sig);
            }
        })?;
    }
    Ok(())
}

/// What kills a child's whole tree: its unix process group, or its Windows Job Object.
struct Group {
    #[cfg(unix)]
    id: u32,
    #[cfg(windows)]
    job: sim_winpipe::Job,
}

impl Group {
    fn kill(&self, _child: &Child) {
        #[cfg(unix)]
        kill_group(self.id);
        #[cfg(windows)]
        let _ = self.job.terminate();
    }

    /// The step ended: its group is no longer one a signal should kill.
    fn release(&self) {
        #[cfg(unix)]
        live().groups.retain(|g| *g != self.id);
    }
}

fn spawn_grouped(command: &mut Command) -> std::io::Result<(Child, Group)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Spawned and registered under one lock, so a signal can't land between the two.
        let mut live = live();
        if live.stopping {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped by a signal"));
        }
        let child = command.process_group(0).spawn()?;
        let id = child.id();
        live.groups.push(id);
        Ok((child, Group { id }))
    }
    #[cfg(windows)]
    {
        let (child, job) = sim_winpipe::Job::spawn(command)?;
        Ok((child, Group { job }))
    }
}

/// What `cargo xtask bound-probe <pid-file>` runs (the signal test's step, not a user task): a
/// shell that starts a grandchild, writes its pid to `pid_file`, and waits on it, under the
/// signal handler and a long budget.
pub fn probe(pid_file: &str) -> std::io::Result<()> {
    stop_on_signals()?;
    let script = format!("sleep 300 & echo $! > '{pid_file}'; wait");
    let ended = run_bounded(Command::new("sh").args(["-c", &script]), Duration::from_secs(300), false)?;
    println!("{ended:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_follow_the_step_and_an_override_replaces_them() {
        assert_eq!(budget("tests", None), Duration::from_secs(45 * 60));
        assert_eq!(budget("desktop tests", None), Duration::from_secs(45 * 60));
        assert_eq!(budget("clippy", None), Duration::from_secs(30 * 60));
        assert_eq!(budget("fmt", None), Duration::from_secs(15 * 60));
        assert_eq!(budget("release imports", None), Duration::from_secs(30 * 60));
        assert_eq!(budget("tests", Some("90")), Duration::from_secs(90));
    }

    #[test]
    fn an_unusable_override_keeps_the_default() {
        for bad in ["", "0", "-5", "soon", "1.5"] {
            assert_eq!(parse_override(bad), None, "{bad:?}");
            assert_eq!(budget("fmt", Some(bad)), Duration::from_secs(15 * 60), "{bad:?}");
        }
        assert_eq!(parse_override(" 30 "), Some(Duration::from_secs(30)));
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    /// Whether process `pid` is gone: no such process, or a zombie nobody reaped yet.
    #[cfg(unix)]
    fn gone(pid: i32) -> bool {
        let out = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().expect("ps");
        let stat = String::from_utf8_lossy(&out.stdout);
        stat.trim().is_empty() || stat.trim().starts_with('Z')
    }

    #[cfg(unix)]
    #[test]
    fn a_step_that_sleeps_past_its_budget_is_killed_with_its_children() {
        let dir = std::env::temp_dir().join(format!("xtask-bound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let pid_file = dir.join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        let start = Instant::now();
        let ended = run_bounded(&mut sh(&script), Duration::from_millis(500), false).expect("spawn");
        assert!(matches!(ended, Ended::TimedOut), "{ended:?}");
        assert!(start.elapsed() < Duration::from_secs(20));
        let pid: i32 = std::fs::read_to_string(&pid_file).expect("pid file").trim().parse().expect("pid");
        std::thread::sleep(Duration::from_millis(200));
        assert!(gone(pid), "the grandchild {pid} outlived its step");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn output_read_before_a_leaked_pipe_closes_is_kept_with_a_note() {
        let ended = run_bounded_with_grace(&mut sh("sleep 60 & echo kept"), Duration::from_secs(60), false, Duration::from_millis(100))
            .expect("spawn");
        let Ended::Exited { output: Some(o), .. } = ended else { panic!("{ended:?}") };
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "kept");
        assert!(String::from_utf8_lossy(&o.stderr).contains("output cut off"));
    }

    #[test]
    fn a_bad_override_is_warned_about_and_a_good_one_is_not() {
        assert!(override_warning("soon").expect("warns").contains(OVERRIDE_VAR));
        assert_eq!(override_warning("90"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_step_that_finishes_in_time_keeps_its_status_and_output() {
        let ended = run_bounded(&mut sh("echo out; echo err >&2; exit 3"), Duration::from_secs(60), false).expect("spawn");
        let Ended::Exited { status, output: Some(o) } = ended else { panic!("{ended:?}") };
        assert_eq!(status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&o.stderr).trim(), "err");
    }

    #[cfg(unix)]
    #[test]
    fn output_larger_than_a_pipe_does_not_stall_the_step() {
        // 1 MiB, far past a pipe's buffer, written before the step exits.
        let ended = run_bounded(&mut sh("head -c 1048576 /dev/zero"), Duration::from_secs(60), false).expect("spawn");
        let Ended::Exited { output: Some(o), .. } = ended else { panic!("{ended:?}") };
        assert_eq!(o.stdout.len(), 1 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_the_output_open_does_not_hold_the_step() {
        // The shell exits at once; its background child keeps stdout open for a minute.
        let start = Instant::now();
        let ended = run_bounded_with_grace(&mut sh("sleep 60 & echo done"), Duration::from_secs(60), false, Duration::from_millis(100))
            .expect("spawn");
        let Ended::Exited { status, .. } = ended else { panic!("{ended:?}") };
        assert!(status.success());
        assert!(start.elapsed() < Duration::from_secs(30), "waited for the leaked pipe");
    }

    #[test]
    fn a_missing_program_is_an_error_not_a_timeout() {
        let error = run_bounded(&mut Command::new("simee-xtask-no-such-program"), Duration::from_secs(1), false).expect_err("no program");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    /// The child half of the SIGINT test: when the parent half re-runs this test binary with a pid
    /// file named, it runs [`probe`] and never returns (the signal handler exits it). In an
    /// ordinary run it does nothing. (An integration test on the `xtask` binary would make cargo
    /// relink `xtask.exe` while the Windows job's own `cargo xtask check` has it open.)
    #[cfg(unix)]
    #[test]
    fn sigint_probe_child() {
        if let Ok(pid_file) = std::env::var("XTASK_PROBE_PID_FILE") {
            probe(&pid_file).expect("probe");
        }
    }

    #[cfg(unix)]
    #[test]
    fn sigint_stops_the_process_and_the_running_steps_with_130() {
        let dir = std::env::temp_dir().join(format!("xtask-sigint-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let pid_file = dir.join("grandchild.pid");
        let mut child = Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", "bound::tests::sigint_probe_child", "--nocapture"])
            .env("XTASK_PROBE_PID_FILE", &pid_file)
            .spawn()
            .expect("spawn the probe");
        let deadline = Instant::now() + Duration::from_secs(30);
        let grandchild: i32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file).ok().and_then(|t| t.trim().parse().ok()) {
                break pid;
            }
            assert!(Instant::now() < deadline, "the step never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(!gone(grandchild), "the grandchild should be running");
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).expect("pid")).expect("pid");
        rustix::process::kill_process(pid, rustix::process::Signal::INT).expect("SIGINT");
        assert_eq!(child.wait().expect("exits").code(), Some(130));
        std::thread::sleep(Duration::from_millis(200));
        assert!(gone(grandchild), "the step's grandchild {grandchild} outlived its parent");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
