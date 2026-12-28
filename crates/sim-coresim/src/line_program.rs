//! A program in the device that takes lines on its stdin and answers each once it has acted on it:
//! the iPhone Duo's hinge relay (`hinge.rs`) and the Apple Pencil (`pencil.rs`), which each own a
//! virtual HID service. It says `ready` first (or why not), then `ok` or `error: <why>` per line,
//! and exits at EOF.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::hinge_relay;

use crate::{Device, Error, Result};

/// How long the program may take to make its HID service and say `ready`.
const READY_WITHIN: Duration = Duration::from_secs(10);
/// How long one line may take to reach the program's stdin: a line is a few hundred bytes, so
/// only a program that stopped reading takes longer.
const WRITE_WITHIN: Duration = Duration::from_secs(2);
/// How long dropping a program waits for its last line to be written before it kills the program.
const END_WITHIN: Duration = Duration::from_millis(500);

/// A running program. Its stdin is written by a thread of its own, so a program that stops reading
/// fails [`LineProgram::send`] in `WRITE_WITHIN` instead of blocking the caller. Dropping it closes
/// the program's stdin, and the program exits at EOF; one that isn't reading is killed.
pub struct LineProgram {
    name: &'static str,
    pid: i32,
    /// Lines for the writer thread; `None` once dropped.
    lines: Option<mpsc::SyncSender<String>>,
    /// The writer's answer for each line (closed when the writer has ended).
    written: mpsc::Receiver<std::io::Result<()>>,
    /// The program's answer for each line it read (closed when it has exited).
    answers: mpsc::Receiver<std::io::Result<String>>,
    /// Lines written whose answer hasn't been read: a program that took a line and hung in
    /// dispatch leaves one, and must not outlive this.
    unanswered: AtomicUsize,
}

impl LineProgram {
    /// Starts `program` on `device` and waits until its HID service exists. `name` is what errors
    /// call it.
    pub fn start(name: &'static str, device: &Device, program: &Path) -> Result<Self> {
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let (pid, input, output) = device.exec_piped(path, &[], &[])?;
        Self::from_parts(name, pid, input, output)
    }

    /// Around an already started program: its pid and its stdin and stdout. The seam
    /// `start` goes through, so a test drives a fake program the same way.
    pub fn from_parts(
        name: &'static str,
        pid: i32,
        input: impl Write + Send + 'static,
        output: impl std::io::Read + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        // The first line says whether the program is ready; each later one answers a line it was
        // written ("ok" or "error: ..."). All are read, wanted or not, so the program never blocks
        // on a full pipe.
        std::thread::Builder::new()
            .name(format!("{name}-out"))
            .spawn(move || {
                let mut reader = BufReader::new(output);
                let mut first = String::new();
                let read = reader.read_line(&mut first).map(|_| first);
                drop(tx.send(read));
                for line in reader.lines() {
                    drop(tx.send(line));
                }
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        let unready = |message: String| {
            crate::procs::signal(pid, libc::SIGKILL).ok();
            Err(Error::Service { op: name, message: format!("the {name} program {message}") })
        };
        match rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(line)) if line.trim() == "ready" => {}
            Ok(Ok(line)) if line.is_empty() => return unready("exited before it was ready".into()),
            Ok(Ok(line)) => return unready(format!("says {}", line.trim())),
            Ok(Err(e)) => return unready(format!("couldn't be read: {e}")),
            Err(_) => return unready(format!("wasn't ready in {}s", READY_WITHIN.as_secs())),
        }
        let (lines, queued) = mpsc::sync_channel::<String>(1);
        let (answer, written) = mpsc::channel();
        let writer = std::thread::Builder::new().name(format!("{name}-in")).spawn(move || {
            let mut input = input;
            for line in queued {
                let wrote = input.write_all(line.as_bytes());
                let failed = wrote.is_err();
                if answer.send(wrote).is_err() || failed {
                    break;
                }
            }
            // `input` drops here: the program sees EOF.
        });
        if let Err(e) = writer {
            return unready(format!("got no thread: {e}"));
        }
        Ok(Self { name, pid, lines: Some(lines), written, answers: rx, unanswered: AtomicUsize::new(0) })
    }

    /// Writes one line and waits for the program's answer (`WRITE_WITHIN` each).
    pub fn send(&self, line: String) -> Result<()> {
        self.take_late_answers();
        if self.unanswered.load(Ordering::Acquire) > 0 {
            return Err(self.stopped("it hasn't answered an earlier line"));
        }
        let lines = self.lines.as_ref().ok_or_else(|| self.stopped("ended"))?;
        lines.try_send(line).map_err(|e| match e {
            // A line is still waiting: the program isn't reading.
            mpsc::TrySendError::Full(_) => self.stopped("it isn't reading its input"),
            mpsc::TrySendError::Disconnected(_) => self.stopped("its input is closed"),
        })?;
        match self.written.recv_timeout(WRITE_WITHIN) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(self.stopped(&e.to_string())),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(self.stopped(&format!("a line wasn't taken in {}s; it isn't reading its input", WRITE_WITHIN.as_secs())));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.stopped("its input is closed")),
        }
        self.unanswered.fetch_add(1, Ordering::AcqRel);
        // Answered once its event is dispatched: a caller that exits right after (an in-process
        // CLI command) never takes the program down before the line has gone.
        let answer = self.answers.recv_timeout(WRITE_WITHIN);
        if !matches!(answer, Err(mpsc::RecvTimeoutError::Timeout)) {
            self.unanswered.store(0, Ordering::Release);
        }
        match answer {
            Ok(Ok(line)) => answered(self.name, &line),
            Ok(Err(e)) => Err(self.stopped(&format!("reading it: {e}"))),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(self.stopped(&format!("a line wasn't answered in {}s", WRITE_WITHIN.as_secs()))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(self.stopped("it exited")),
        }
    }

    fn stopped(&self, why: &str) -> Error {
        Error::Service { op: self.name, message: format!("the {} program stopped: {why}", self.name) }
    }

    /// One line's answer has arrived.
    fn settle_one(&self) {
        self.unanswered.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).ok();
    }

    /// Reads the answers that arrived after their `send` gave up: each settles a line.
    fn take_late_answers(&self) {
        while self.answers.try_recv().is_ok() {
            self.settle_one();
        }
    }

    /// The program's pid inside the device.
    pub fn pid(&self) -> i32 {
        self.pid
    }
}

/// What the program's answer to one line says: `ok` once its event is dispatched, else why not.
fn answered(name: &'static str, line: &str) -> Result<()> {
    match line.trim() {
        "ok" => Ok(()),
        other => Err(Error::Service { op: name, message: other.strip_prefix("error: ").unwrap_or(other).to_string() }),
    }
}

impl Drop for LineProgram {
    /// Closes the program's stdin once its last line is written, so it exits at EOF. A program
    /// with a line it never answered is killed at once (it is stuck, and would keep its virtual
    /// HID service and dispatch a stale line if it woke); otherwise it gets `END_WITHIN` to end
    /// the writer and close its output, and is killed if it doesn't
    /// ([`hinge_relay::drop_action`]).
    fn drop(&mut self) {
        drop(self.lines.take());
        let deadline = std::time::Instant::now() + END_WITHIN;
        let (mut writer_ended, mut answers_closed) = (false, false);
        loop {
            if !writer_ended {
                match self.written.recv_timeout(Duration::from_millis(10)) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => writer_ended = true,
                    Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
            loop {
                match self.answers.try_recv() {
                    Ok(_) => self.settle_one(),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        answers_closed = true;
                        break;
                    }
                }
            }
            let unanswered = self.unanswered.load(Ordering::Acquire) > 0;
            let waited = std::time::Instant::now() >= deadline;
            match hinge_relay::drop_action(unanswered, writer_ended, answers_closed, waited) {
                hinge_relay::DropAction::Done => return,
                hinge_relay::DropAction::Wait => {}
                hinge_relay::DropAction::Kill => break,
            }
        }
        crate::procs::signal(self.pid, libc::SIGKILL).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_is_answered_ok_or_with_why_not() {
        assert!(answered("pencil", "ok\n").is_ok());
        match answered("pencil", "error: not dispatched") {
            Err(Error::Service { op: "pencil", message }) => assert_eq!(message, "not dispatched"),
            other => panic!("{other:?}"),
        }
        assert!(answered("pencil", "").is_err(), "no answer is no dispatch");
    }

    /// A fake program: `script` run by `sh`, with its stdin and stdout piped.
    fn fake(script: &str) -> (std::process::Child, LineProgram) {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh").args(["-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("sh");
        let (input, output) = (child.stdin.take().expect("stdin"), child.stdout.take().expect("stdout"));
        let relay = LineProgram::from_parts("fake", i32::try_from(child.id()).expect("pid"), input, output).expect("ready");
        (child, relay)
    }

    #[test]
    fn a_program_that_never_answers_is_killed_on_drop() {
        let (mut child, relay) = fake("echo ready; read l; exec sleep 600");
        assert!(relay.send("90\n".into()).is_err(), "no answer");
        let start = std::time::Instant::now();
        drop(relay);
        let status = child.wait().expect("wait");
        assert!(start.elapsed() < Duration::from_secs(3), "killed promptly");
        assert!(!status.success(), "killed, not exited");
        assert!(status.code().is_none(), "by a signal");
    }

    #[test]
    fn a_program_that_answers_exits_at_eof_unkilled() {
        let (mut child, relay) = fake("echo ready; while read l; do echo ok; done");
        relay.send("90\n".into()).expect("set");
        relay.send("10\n".into()).expect("set");
        drop(relay);
        assert_eq!(child.wait().expect("wait").code(), Some(0), "exited at EOF");
    }

    #[test]
    fn a_late_answer_settles_its_line_not_the_next() {
        let (mut child, relay) = fake("echo ready; read a; sleep 2.5; echo ok; read b; echo ok; read c");
        assert!(relay.send("90\n".into()).is_err());
        assert!(relay.send("80\n".into()).is_err(), "refused while a line is unanswered");
        std::thread::sleep(Duration::from_millis(1500));
        relay.send("70\n".into()).expect("answered");
        drop(relay);
        child.wait().expect("wait");
    }
}
