//! A time budget for each step of `cargo xtask check` (#2921): a step that runs past it is killed
//! with everything it started, so a hung step fails the run in minutes, not at the CI job's limit.
//!
//! The budgets are pure data ([`budget`], [`parse_override`]); [`run_bounded`] runs any
//! [`Command`] under one, so tests drive it with a sleeping stand-in.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// The environment variable that replaces every step's budget, in whole seconds.
pub const OVERRIDE_VAR: &str = "SIMEE_CHECK_STEP_TIMEOUT";

/// How long a step may run: the tests (and the desktop's) take the longest on a hosted Windows
/// runner (about 29 min for the desktop's alone on 2026-12-05), the cargo linters next, the light
/// steps the least. `override_secs` is [`OVERRIDE_VAR`]'s value, if set.
pub fn budget(label: &str, override_secs: Option<&str>) -> Duration {
    if let Some(d) = override_secs.and_then(parse_override) {
        return d;
    }
    let minutes = if label == "tests" || label.starts_with("desktop") {
        45
    } else if label.contains("clippy") || label.contains("rustdoc") {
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
    if !stream {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let (mut child, group) = spawn_grouped(command)?;
    let readers = (!stream).then(|| (drain(child.stdout.take()), drain(child.stderr.take())));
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
        let _ = child.wait();
    }
    // The pipes close once the group is gone. A descendant that outlives the step (a daemon a test
    // started, holding the inherited pipe) would keep a plain `output()` blocked forever, the
    // likeliest cause of #2921's hang, so the readers get a short grace and are then abandoned.
    let output = readers.map(|(out, err)| {
        let grace = Instant::now() + if status.is_some() { LEAK_GRACE } else { Duration::ZERO };
        (collect(out, grace), collect(err, grace))
    });
    Ok(match status {
        Some(status) => Ended::Exited { status, output: output.map(|(stdout, stderr)| Output { status, stdout, stderr }) },
        None => Ended::TimedOut,
    })
}

/// How long a step's output may stay open after the step itself exited.
const LEAK_GRACE: Duration = Duration::from_secs(10);

/// What `reader` read, or what it has when `grace` passes (the reader thread is then left behind).
fn collect(reader: std::thread::JoinHandle<Vec<u8>>, grace: Instant) -> Vec<u8> {
    while !reader.is_finished() && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(10));
    }
    if reader.is_finished() { reader.join().unwrap_or_default() } else { Vec::new() }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// What kills a child's whole tree: its unix process group, or its Windows Job Object.
struct Group {
    #[cfg(windows)]
    job: sim_winpipe::Job,
}

impl Group {
    fn kill(&self, child: &Child) {
        #[cfg(unix)]
        {
            let pid = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw);
            if let Some(pid) = pid {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
        }
        #[cfg(windows)]
        {
            let _ = child;
            let _ = self.job.terminate();
        }
    }
}

fn spawn_grouped(command: &mut Command) -> std::io::Result<(Child, Group)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        Ok((command.process_group(0).spawn()?, Group {}))
    }
    #[cfg(windows)]
    {
        let (child, job) = sim_winpipe::Job::spawn(command)?;
        Ok((child, Group { job }))
    }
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

    #[cfg(unix)]
    #[test]
    fn a_step_that_sleeps_past_its_budget_is_killed_with_its_children() {
        // The shell's child shares its stdout: the run returning at all shows the tree died.
        let start = Instant::now();
        let ended = run_bounded(&mut sh("sleep 60 & sleep 60"), Duration::from_millis(200), false).expect("spawn");
        assert!(matches!(ended, Ended::TimedOut), "{ended:?}");
        assert!(start.elapsed() < Duration::from_secs(20));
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
        let ended = run_bounded(&mut sh("sleep 60 & echo done"), Duration::from_secs(60), false).expect("spawn");
        let Ended::Exited { status, .. } = ended else { panic!("{ended:?}") };
        assert!(status.success());
        assert!(start.elapsed() < Duration::from_secs(30), "waited for the leaked pipe");
    }

    #[test]
    fn a_missing_program_is_an_error_not_a_timeout() {
        let error = run_bounded(&mut Command::new("simee-xtask-no-such-program"), Duration::from_secs(1), false).expect_err("no program");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}
