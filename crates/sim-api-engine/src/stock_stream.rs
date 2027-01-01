//! A stock tool's long-running child whose stdout is a stream (`xcrun simctl spawn <udid> log
//! stream ...`), as a [`LogStream`]: the child is always reaped, by the stream's stop (SIGINT,
//! bounded by a drain, then a kill) or when the guard drops because the stream ended on its own,
//! so a long-running server keeps no zombie. The one guard of every stock path that reads an
//! in-device `log stream`: `signposts` (#3305) and `ui_updates source=uikit` (#741).

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::ui_trace::LogStream;

/// The child behind a stock stream. Reaped by [`StockChild::stop`], or on drop.
pub struct StockChild(Option<Child>);

impl StockChild {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }

    /// Sends SIGINT (`simctl spawn` passes it on to the device's program) and waits up to `drain`
    /// for the child to exit; one still running then is killed. Either way it is reaped.
    pub fn stop(mut self, drain: Duration) {
        let Some(mut child) = self.0.take() else { return };
        // Not reaped yet, so the pid is still this child's (a zombie at worst).
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
        }
        let deadline = Instant::now() + drain;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Ok(None) | Err(_) => break,
            }
        }
        reap(child);
    }
}

impl Drop for StockChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            reap(child);
        }
    }
}

/// Kills `child` (a no-op once it has exited) and waits for it.
fn reap(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Starts `cmd` with its stdout as the stream (stdin and stderr closed); `what` names it in errors.
/// The stream's stop is [`StockChild::stop`] with `drain`.
pub fn spawn(cmd: Command, what: &str, drain: Duration) -> Result<LogStream, String> {
    spawn_pid(cmd, what, drain).map(|(_, stream)| stream)
}

/// [`spawn`], with the child's pid (tests check it was reaped).
pub fn spawn_pid(mut cmd: Command, what: &str, drain: Duration) -> Result<(u32, LogStream), String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("can't run {what}: {e}"))?;
    let pid = child.id();
    let reader = child.stdout.take();
    let child = StockChild::new(child);
    let reader = reader.ok_or_else(|| format!("{what} has no output"))?;
    Ok((pid, LogStream { reader: Box::new(reader), stop: Box::new(move || child.stop(drain)) }))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn exists(pid: u32) -> bool {
        rustix::process::Pid::from_raw(pid as i32).is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }

    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    #[test]
    fn a_stream_reads_the_output_of_its_child_and_its_stop_reaps_it() {
        let mut s = spawn(sh("echo one; echo two"), "sh", Duration::from_secs(5)).expect("spawned");
        let mut out = String::new();
        s.reader.read_to_string(&mut out).expect("read");
        assert_eq!(out, "one\ntwo\n");
        (s.stop)();
    }

    #[test]
    fn a_stop_is_bounded_by_the_drain_then_kills() {
        // A child that ignores SIGINT (a wedged simctl): the stop gives up after `drain`, kills
        // and reaps it.
        let mut child = sh("trap '' INT; echo ready; exec sleep 30").stdout(Stdio::piped()).spawn().expect("spawned");
        let pid = child.id();
        // The trap is set once it has printed.
        let mut ready = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().expect("stdout")), &mut ready).expect("ready");
        assert_eq!(ready, "ready\n");
        let started = Instant::now();
        StockChild::new(child).stop(Duration::from_millis(200));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(5), "{took:?}");
        assert!(!exists(pid), "pid {pid} was left running or a zombie");
        // One that honors SIGINT exits well before the drain. Children inherit an ignored SIGINT,
        // which is what a script's `&` starts the tests with (#4740): none here would honor it then.
        let ignored = sh("kill -INT $$; echo ignored").output().expect("sh").stdout;
        if !ignored.is_empty() {
            eprintln!("SKIP: this process was started with SIGINT ignored");
            return;
        }
        let child = sh("exec sleep 30").spawn().expect("spawned");
        let pid = child.id();
        let started = Instant::now();
        StockChild::new(child).stop(Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(!exists(pid));
    }

    #[test]
    fn a_dropped_guard_reaps_its_child() {
        // `exec`: a shell that forks `sleep` (dash) would leave it running past the kill, holding
        // the test's output pipes (nextest's leak check); the guard reaps its child, not grandchildren.
        let child = sh("exec sleep 30").stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("spawned");
        let pid = child.id();
        drop(StockChild::new(child));
        assert!(!exists(pid), "{pid} is reaped");
    }

    #[test]
    fn a_program_that_cant_start_says_so() {
        let e = spawn(Command::new("/nonexistent/simee-no-such-tool"), "the tool", Duration::ZERO).err().expect("refused");
        assert!(e.starts_with("can't run the tool:"), "{e}");
    }
}
