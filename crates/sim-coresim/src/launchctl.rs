//! The in-device `launchctl` helper's transport (#2740).
//!
//! [`LAUNCHCTL_SOURCE`] (`native/launchctl.c`, built by the caller for the device's simulator SDK,
//! as the accessibility helper is) makes the launchd routine calls the device's `launchctl` makes
//! for the subcommands `sim_core::launchctl_helper::served` names, in well under a millisecond
//! where a `launchctl` spawn costs about 200 ms. [`LaunchctlHelper::start`] spawns it with
//! [`Device::exec_piped`] and waits for its hello; [`LaunchctlHelper::run`] sends one request on its
//! stdin and reads the answer from its stdout. The helper exits at its stdin's EOF: when the helper
//! is dropped, or when this process exits. The framing is sim-core's; this is only the transport.
//!
//! A request whose answer doesn't arrive whole breaks the helper (it is killed): a late answer
//! would otherwise be read as the next request's. Start a new one.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use sim_core::launchctl_helper::{self as wire, Answer};

use crate::{Device, Error, Result};

/// The in-device program's source.
pub const LAUNCHCTL_SOURCE: &str = include_str!("../native/launchctl.c");

/// How long the helper may take to say it is ready.
const READY_WITHIN: Duration = Duration::from_secs(10);
/// How long a stopped helper gets to exit at its stdin's EOF before it is killed.
const END_WITHIN: Duration = Duration::from_secs(1);

/// A running helper in one device.
pub struct LaunchctlHelper {
    /// The helper's pid; `None` for a test's stand-in, which nothing may signal.
    pid: Option<i32>,
    stdin: Option<std::io::PipeWriter>,
    /// Each answer's body as the reader thread reads it; an error (EOF included) ends it.
    answers: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    /// Why the helper can't be asked anything more.
    broken: Option<String>,
    /// Whether the break was a request that went unanswered in time (the helper may be wedged),
    /// not an exit.
    timed_out: bool,
}

impl LaunchctlHelper {
    /// Starts `program` (the built [`LAUNCHCTL_SOURCE`]) in `device`, which must be booted, and
    /// waits for its hello. A helper that says a symbol it needs is missing is
    /// [`Error::Unavailable`].
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let (pid, input, output) = device.exec_piped(path, &[], &[])?;
        Self::from_parts(Some(pid), input, output, READY_WITHIN)
    }

    /// The helper around an already started program: its pid, stdin and stdout. The seam `start`
    /// goes through, so a test drives a stand-in.
    pub(crate) fn from_parts(
        pid: Option<i32>,
        input: std::io::PipeWriter,
        output: impl Read + Send + 'static,
        ready_within: Duration,
    ) -> Result<Self> {
        let (tx, answers) = mpsc::channel();
        std::thread::Builder::new()
            .name("launchctl-helper".into())
            .spawn(move || {
                let mut output = output;
                loop {
                    let frame = read_frame(&mut output);
                    let end = frame.is_err();
                    if tx.send(frame).is_err() || end {
                        return;
                    }
                }
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        let mut helper = LaunchctlHelper { pid, stdin: Some(input), answers, broken: None, timed_out: false };
        let hello = helper.answer(ready_within).map_err(|why| {
            helper.kill();
            Error::Service { op: "launchctl helper", message: why }
        })?;
        match hello {
            Answer::Hello(_) => Ok(helper),
            Answer::Unavailable(what) => {
                helper.kill();
                Err(Error::Unavailable(format!("launchctl helper: {what}")))
            }
            other => {
                helper.kill();
                Err(Error::Service { op: "launchctl helper", message: format!("the helper started with {other:?}, not its hello") })
            }
        }
    }

    /// Whether the helper broke because a request went unanswered in time, not because it exited.
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }

    /// The helper's pid (`None` for a stand-in).
    pub fn pid(&self) -> Option<i32> {
        self.pid
    }

    /// Whether the helper can still be asked: it hasn't exited (its stdout is open), no request
    /// broke it, and nothing it wasn't asked for waits on its stdout (that breaks it).
    pub fn alive(&mut self) -> bool {
        if self.broken.is_some() {
            return false;
        }
        match self.answers.try_recv() {
            Err(mpsc::TryRecvError::Empty) => true,
            _ => {
                self.broken = Some("the helper exited, or wrote what it wasn't asked for".into());
                self.kill();
                false
            }
        }
    }

    /// What the device's `launchctl` would print for `args` (stdout, stderr), within `within`;
    /// `Ok(None)` when the helper leaves the call to `launchctl` (an unserved command, or a reply
    /// it can't print as `launchctl` would). An error breaks the helper: every later call fails.
    pub fn run(&mut self, args: &[String], within: Duration) -> Result<Option<(String, String)>> {
        let service = |message: String| Error::Service { op: "launchctl helper", message };
        if let Some(why) = &self.broken {
            return Err(service(format!("the helper broke earlier ({why}); start a new one")));
        }
        let frame = wire::request(args).map_err(Error::Invalid)?;
        let sent = match self.stdin.as_mut() {
            Some(stdin) => stdin.write_all(&frame).and_then(|()| stdin.flush()).map_err(|e| format!("sending to the helper: {e}")),
            None => Err("the helper was stopped".into()),
        };
        let answer = sent.and_then(|()| self.answer(within)).inspect_err(|why| {
            self.broken = Some(why.clone());
            self.kill();
        });
        match answer.map_err(service)? {
            Answer::Ran { stdout, stderr } => Ok(Some((stdout, stderr))),
            Answer::Stock(_) => Ok(None),
            other => {
                let why = format!("the helper answered {other:?}");
                self.broken = Some(why.clone());
                self.kill();
                Err(service(why))
            }
        }
    }

    /// The next answer, within `within`.
    fn answer(&mut self, within: Duration) -> std::result::Result<Answer, String> {
        match self.answers.recv_timeout(within) {
            Ok(Ok(body)) => wire::parse_answer(&body),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err("the helper exited".into()),
            Ok(Err(e)) => Err(format!("reading the helper: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.timed_out = true;
                Err(format!("the helper didn't answer in {} ms", within.as_millis()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("the helper exited".into()),
        }
    }

    /// Closes the helper's stdin (it exits at EOF) and kills it if it hasn't gone within
    /// `END_WITHIN`.
    fn kill(&mut self) {
        drop(self.stdin.take());
        let gone = |rx: &mpsc::Receiver<std::io::Result<Vec<u8>>>| loop {
            match rx.recv_timeout(END_WITHIN) {
                Ok(Ok(_)) => {}
                Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break true,
                Err(mpsc::RecvTimeoutError::Timeout) => break false,
            }
        };
        if !gone(&self.answers)
            && let Some(pid) = self.pid.filter(|&p| p > 0)
        {
            crate::procs::signal(pid, libc::SIGKILL).ok();
        }
        self.broken.get_or_insert_with(|| "the helper was stopped".into());
    }
}

impl Drop for LaunchctlHelper {
    fn drop(&mut self) {
        if self.stdin.is_some() {
            self.kill();
        }
    }
}

/// One frame's body; a refused length is `InvalidData`, a closed stream `UnexpectedEof`.
fn read_frame(stream: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    stream.read_exact(&mut header)?;
    let len = wire::frame_len(header).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A stand-in helper: says `hello`, then answers each request with `answer` until its stdin
    /// closes. Returns the requests it read.
    fn stand_in(hello: Answer, answer: fn(&[String]) -> Option<Answer>) -> (LaunchctlHelper, std::thread::JoinHandle<Vec<Vec<String>>>) {
        let (in_r, in_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        let thread = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut in_r = in_r;
            out_w.write_all(&wire::frame(&wire::answer(&hello)).unwrap()).unwrap();
            while let Ok(body) = read_frame(&mut in_r) {
                let req = wire::parse_request(&body).unwrap();
                let reply = answer(&req);
                seen.push(req);
                // `None`: hang up without answering (a helper that died mid-call).
                let Some(reply) = reply else { break };
                if out_w.write_all(&wire::frame(&wire::answer(&reply)).unwrap()).is_err() {
                    break;
                }
            }
            seen
        });
        let helper = LaunchctlHelper::from_parts(None, in_w, out_r, Duration::from_secs(5)).unwrap();
        (helper, thread)
    }

    fn hello() -> Answer {
        Answer::Hello(wire::VERSION.into())
    }

    #[test]
    fn each_request_gets_its_own_answer_in_order() {
        let (mut helper, thread) =
            stand_in(hello(), |req| Some(Answer::Ran { stdout: format!("{}\n", req.join(" ")), stderr: String::new() }));
        assert!(helper.alive());
        let within = Duration::from_secs(5);
        assert_eq!(helper.run(&args(&["getenv", "A"]), within).unwrap(), Some(("getenv A\n".into(), String::new())));
        assert_eq!(helper.run(&args(&["list"]), within).unwrap(), Some(("list\n".into(), String::new())));
        drop(helper);
        assert_eq!(thread.join().unwrap(), vec![args(&["getenv", "A"]), args(&["list"])]);
    }

    #[test]
    fn a_call_the_helper_leaves_to_launchctl_is_none_and_keeps_the_helper() {
        let (mut helper, _thread) = stand_in(hello(), |req| {
            Some(if req[0] == "kickstart" {
                Answer::Stock("not served".into())
            } else {
                Answer::Ran { stdout: String::new(), stderr: String::new() }
            })
        });
        let within = Duration::from_secs(5);
        assert_eq!(helper.run(&args(&["kickstart", "-k", "system/x"]), within).unwrap(), None);
        assert!(helper.alive());
        assert!(helper.run(&args(&["unsetenv", "A"]), within).unwrap().is_some());
    }

    #[test]
    fn a_helper_that_dies_mid_call_is_an_error_and_stays_broken() {
        let (mut helper, thread) = stand_in(hello(), |_| None);
        let e = helper.run(&args(&["getenv", "A"]), Duration::from_secs(5)).unwrap_err();
        assert!(e.to_string().contains("exited"), "{e}");
        assert!(!helper.alive());
        let again = helper.run(&args(&["getenv", "A"]), Duration::from_secs(5)).unwrap_err();
        assert!(again.to_string().contains("broke earlier"), "{again}");
        assert_eq!(thread.join().unwrap().len(), 1, "nothing is sent to a broken helper");
    }

    #[test]
    fn an_unanswered_call_is_bounded_and_breaks_the_helper() {
        let (in_r, in_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(&wire::frame(&wire::answer(&hello())).unwrap()).unwrap();
        let mut helper = LaunchctlHelper::from_parts(None, in_w, out_r, Duration::from_secs(5)).unwrap();
        let started = std::time::Instant::now();
        let e = helper.run(&args(&["list"]), Duration::from_millis(100)).unwrap_err();
        assert!(e.to_string().contains("didn't answer"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(4), "bounded by the call's limit and END_WITHIN");
        assert!(!helper.alive());
        assert!(helper.timed_out(), "a timeout is told from an exit");
        drop((in_r, out_w));
    }

    #[test]
    fn a_helper_missing_a_symbol_is_unavailable() {
        let (in_r, in_w) = std::io::pipe().unwrap();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        out_w.write_all(&wire::frame(&wire::answer(&Answer::Unavailable("_xpc_pipe_interface_routine".into()))).unwrap()).unwrap();
        drop(out_w);
        let e = LaunchctlHelper::from_parts(None, in_w, out_r, Duration::from_secs(5)).err().unwrap();
        assert!(matches!(&e, Error::Unavailable(m) if m.contains("_xpc_pipe_interface_routine")), "{e}");
        drop(in_r);
    }

    #[test]
    fn a_helper_that_never_says_hello_is_a_service_error() {
        let (in_r, in_w) = std::io::pipe().unwrap();
        let (out_r, out_w) = std::io::pipe().unwrap();
        drop(out_w);
        let e = LaunchctlHelper::from_parts(None, in_w, out_r, Duration::from_secs(5)).err().unwrap();
        assert!(matches!(&e, Error::Service { message, .. } if message.contains("exited")), "{e}");
        drop(in_r);
    }

    #[test]
    fn the_helper_serves_what_sim_core_says_it_serves() {
        // Each served subcommand has its branch in the helper, and the routines it calls are the
        // ones launchctl calls (#2740).
        for needle in [
            "\"getenv\"",
            "\"setenv\"",
            "\"unsetenv\"",
            "\"list\"",
            "\"print-disabled\"",
            "\"disable\"",
            "\"enable\"",
            "\"bootout\"",
            "call(820",
            "call(819",
            "call(815",
            "call(828",
            "call(712",
            "number = 801",
            "808 : 809",
        ] {
            assert!(LAUNCHCTL_SOURCE.contains(needle), "{needle}");
        }
        assert!(LAUNCHCTL_SOURCE.contains("dlsym(RTLD_DEFAULT, \"_xpc_pipe_interface_routine\")"));
    }
}
