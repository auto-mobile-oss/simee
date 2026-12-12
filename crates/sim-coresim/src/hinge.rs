//! The iPhone Duo's hinge at any angle, continuously (#887; docs/research/duo-continuous-hinge.md).
//!
//! The HID channel can't carry a hinge angle (the guest drops an Indigo message of the hinge-angle
//! event type), so this goes the way Xcode 27.2's hinge slider does: through the Duo runtime's
//! device-state relay in `locationd`, fed by vendor-defined HID events. A small in-device program
//! ([`RELAY_SOURCE`], built by the caller for the device's simulator SDK with
//! [`RELAY_ENTITLEMENTS`] linked into `__TEXT,__entitlements`) owns the virtual HID service those
//! events come from; [`HingeRelay::set`] writes it one payload per angle
//! ([`sim_core::hinge_relay`]). The relay moves its hinge to each value over 0.3 s and SpringBoard's
//! continuous fold follows, so a caller sends values as a slider moves (every
//! [`sim_core::hinge_relay::SEND_EVERY`] or so).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::hinge_relay;

use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const RELAY_SOURCE: &str = include_str!("../native/hingerelay.m");
pub const RELAY_ENTITLEMENTS: &str = include_str!("../native/hingerelay.entitlements");

/// How long the program may take to make its HID service and say `ready`.
const READY_WITHIN: Duration = Duration::from_secs(10);
/// How long one angle may take to reach the program's stdin: a line is a few hundred bytes, so
/// only a program that stopped reading takes longer.
const WRITE_WITHIN: Duration = Duration::from_secs(2);
/// How long dropping a relay waits for its last line to be written before it kills the program.
const END_WITHIN: Duration = Duration::from_millis(500);

/// A running hinge relay program on one iPhone Duo. Its stdin is written by a thread of its own,
/// so a program that stops reading fails [`HingeRelay::set`] in `WRITE_WITHIN` instead of
/// blocking the caller. Dropping it closes the program's stdin, and the program exits at EOF; one
/// that isn't reading is killed.
pub struct HingeRelay {
    pid: i32,
    /// Lines for the writer thread; `None` once dropped.
    lines: Option<mpsc::SyncSender<String>>,
    /// The writer's answer for each line (closed when the writer has ended).
    written: mpsc::Receiver<std::io::Result<()>>,
    /// The program's answer for each line it read (closed when it has exited).
    answers: mpsc::Receiver<std::io::Result<String>>,
    /// Lines written whose answer hasn't been read: a program that took a line and hung in
    /// dispatch leaves one, and must not outlive the relay.
    unanswered: AtomicUsize,
}

impl HingeRelay {
    /// Starts `program` (the built [`RELAY_SOURCE`]) on `device`, an iPhone Duo of a verified
    /// runtime, and waits until its HID service exists. A runtime the relay wasn't verified on is
    /// [`Error::Unsupported`].
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let info = device.info();
        if !sim_core::duo::folds(&info.device_type_id) {
            return Err(Error::Invalid(format!("{} is not an iPhone Duo: only a Duo has a hinge", info.name)));
        }
        if let Some(why) = hinge_relay::refusal(&info.runtime_id) {
            return Err(Error::Unsupported(why));
        }
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let (pid, input, output) = device.exec_piped(path, &[], &[])?;
        Self::from_parts(pid, input, output)
    }

    /// The relay around an already started program: its pid and its stdin and stdout. The seam
    /// `start` goes through, so a test drives a fake program the same way.
    fn from_parts(pid: i32, input: impl Write + Send + 'static, output: impl std::io::Read + Send + 'static) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        // The first line says whether the program is ready; each later one answers a line it was
        // written ("ok" or "error: ..."). All are read, wanted or not, so the program never blocks
        // on a full pipe.
        std::thread::Builder::new()
            .name("hinge-relay-out".into())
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
            Err(Error::Service { op: "hinge relay", message })
        };
        match rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(line)) if line.trim() == "ready" => {}
            Ok(Ok(line)) if line.is_empty() => return unready("the relay program exited before it was ready".into()),
            Ok(Ok(line)) => return unready(line.trim().to_string()),
            Ok(Err(e)) => return unready(format!("reading the relay program: {e}")),
            Err(_) => return unready(format!("the relay program wasn't ready in {}s", READY_WITHIN.as_secs())),
        }
        let (lines, queued) = mpsc::sync_channel::<String>(1);
        let (answer, written) = mpsc::channel();
        let writer = std::thread::Builder::new().name("hinge-relay-in".into()).spawn(move || {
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
            return unready(format!("thread: {e}"));
        }
        Ok(Self { pid, lines: Some(lines), written, answers: rx, unanswered: AtomicUsize::new(0) })
    }

    /// Moves the hinge to `angle` degrees (rounded, and clamped to closed..flat); returns the
    /// whole degrees sent, once they are written to the program (within `WRITE_WITHIN`).
    pub fn set(&self, angle: f64) -> Result<u32> {
        let degrees = hinge_relay::degrees(angle).map_err(Error::Invalid)?;
        let line = hinge_relay::line(f64::from(degrees)).map_err(Error::Invalid)?;
        self.send(line).map(|()| degrees)
    }

    /// Sets the device's orientation through the relay's orientation picker
    /// ([`hinge_relay::orientation_line`], #3055), once it is written and dispatched. One the relay
    /// has no name for (upside-down) is [`Error::Invalid`].
    pub fn orient(&self, orientation: sim_core::hid::Orientation) -> Result<()> {
        let line = hinge_relay::orientation_line(orientation).map_err(Error::Invalid)?;
        self.send(line)
    }

    /// Writes one payload line and waits for the program's answer (`WRITE_WITHIN` each).
    fn send(&self, line: String) -> Result<()> {
        self.take_late_answers();
        if self.unanswered.load(Ordering::Acquire) > 0 {
            return Err(Error::Service { op: "hinge", message: "the relay program stopped: it hasn't answered an earlier angle".into() });
        }
        let stopped = |why: String| Error::Service { op: "hinge", message: format!("the relay program stopped: {why}") };
        let lines = self.lines.as_ref().ok_or_else(|| stopped("ended".into()))?;
        lines.try_send(line).map_err(|e| match e {
            // A line is still waiting: the program isn't reading.
            mpsc::TrySendError::Full(_) => stopped("it isn't reading its input".into()),
            mpsc::TrySendError::Disconnected(_) => stopped("its input is closed".into()),
        })?;
        match self.written.recv_timeout(WRITE_WITHIN) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(stopped(e.to_string())),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(stopped(format!("an angle wasn't taken in {}s; it isn't reading its input", WRITE_WITHIN.as_secs())));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(stopped("its input is closed".into())),
        }
        self.unanswered.fetch_add(1, Ordering::AcqRel);
        // Answered once its event is dispatched: a caller that exits right after (an in-process
        // CLI command) never takes the program down before the angle has gone.
        let answer = self.answers.recv_timeout(WRITE_WITHIN);
        if !matches!(answer, Err(mpsc::RecvTimeoutError::Timeout)) {
            self.unanswered.store(0, Ordering::Release);
        }
        match answer {
            Ok(Ok(line)) => answered(&line),
            Ok(Err(e)) => Err(stopped(format!("reading it: {e}"))),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(stopped(format!("an angle wasn't answered in {}s", WRITE_WITHIN.as_secs()))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(stopped("it exited".into())),
        }
    }

    /// One line's answer has arrived.
    fn settle_one(&self) {
        self.unanswered.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).ok();
    }

    /// Reads the answers that arrived after their `set` gave up: each settles a line.
    fn take_late_answers(&self) {
        while self.answers.try_recv().is_ok() {
            self.settle_one();
        }
    }

    /// The relay program's pid inside the device.
    pub fn pid(&self) -> i32 {
        self.pid
    }
}

/// What the program's answer to one line says: `ok` once its event is dispatched, else why not.
fn answered(line: &str) -> Result<()> {
    match line.trim() {
        "ok" => Ok(()),
        other => Err(Error::Service { op: "hinge", message: other.strip_prefix("error: ").unwrap_or(other).to_string() }),
    }
}

impl Drop for HingeRelay {
    /// Closes the program's stdin once its last line is written, so it exits at EOF. A program
    /// with a line it never answered is killed at once (it is stuck, and would keep its virtual
    /// HID service and dispatch a stale angle if it woke); otherwise it gets `END_WITHIN` to end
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
    fn the_program_checks_every_symbol_and_reads_the_payload_format() {
        let symbols = [
            "IOHIDEventSystemClientCreateWithType",
            "IOHIDEventSystemClientSetDispatchQueue",
            "IOHIDEventSystemClientActivate",
            "IOHIDVirtualServiceClientCreateWithCallbacks",
            "IOHIDVirtualServiceClientDispatchEvent",
            "IOHIDEventCreateVendorDefinedEvent",
        ];
        for symbol in symbols {
            assert!(RELAY_SOURCE.contains(&format!(", \"{symbol}\");")), "{symbol} is looked up by name");
        }
        // Every symbol the program looks up is one of these: none goes unchecked.
        assert_eq!(RELAY_SOURCE.matches("        LOOKUP(").count(), symbols.len(), "one LOOKUP per symbol");
        assert!(RELAY_SOURCE.contains(&format!(
            "USAGE_PAGE = {:#x}, USAGE = {:#x}, MAX_PAYLOAD = {}",
            hinge_relay::USAGE_PAGE,
            hinge_relay::USAGE,
            hinge_relay::MAX_PAYLOAD
        )));
        assert!(RELAY_ENTITLEMENTS.contains("com.apple.private.hid.client.admin"));
        for unneeded in ["com.apple.private.hid.client.event-dispatch", "com.apple.private.hid.client.service-protected"] {
            assert!(!RELAY_ENTITLEMENTS.contains(unneeded), "{unneeded}: a virtual service needs only the admin client");
        }
    }

    #[test]
    fn each_line_is_answered_ok_or_with_why_not() {
        assert!(answered("ok\n").is_ok());
        assert!(RELAY_SOURCE.contains("printf(\"ok\\n\")"), "the program answers ok");
        match answered("error: not dispatched") {
            Err(Error::Service { op: "hinge", message }) => assert_eq!(message, "not dispatched"),
            other => panic!("{other:?}"),
        }
        assert!(answered("").is_err(), "no answer is no dispatch");
    }

    /// Against a booted iPhone Duo: `SIMEE_E2E_UDID=<duo> SIMEE_E2E_HINGE_RELAY=<built program>
    /// cargo test -p simee-coresim hinge -- --ignored`. Sweeps the hinge open and closed again.
    #[test]
    #[ignore = "needs a booted iPhone Duo and the built relay program"]
    fn sweeps_a_live_duo() {
        let (Ok(udid), Ok(program)) = (std::env::var("SIMEE_E2E_UDID"), std::env::var("SIMEE_E2E_HINGE_RELAY")) else {
            panic!("set SIMEE_E2E_UDID and SIMEE_E2E_HINGE_RELAY");
        };
        let context = crate::Context::new().expect("service");
        let device = context.device(&udid).expect("device");
        let relay = HingeRelay::start(&device, Path::new(&program)).expect("relay ready");
        let steps = 90;
        for i in 0..=steps {
            relay.set(150.0 * f64::from(i) / f64::from(steps)).expect("open");
            std::thread::sleep(Duration::from_secs_f64(hinge_relay::SEND_EVERY));
        }
        std::thread::sleep(Duration::from_secs(2));
        for i in (0..=steps).rev() {
            relay.set(150.0 * f64::from(i) / f64::from(steps)).expect("close");
            std::thread::sleep(Duration::from_secs_f64(hinge_relay::SEND_EVERY));
        }
        assert_eq!(relay.set(500.0).expect("clamped"), 180);
        assert_eq!(relay.set(-3.0).expect("clamped"), 0);
    }

    /// A fake relay program: `script` run by `sh`, with its stdin and stdout piped.
    fn fake(script: &str) -> (std::process::Child, HingeRelay) {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh").args(["-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("sh");
        let (input, output) = (child.stdin.take().expect("stdin"), child.stdout.take().expect("stdout"));
        let relay = HingeRelay::from_parts(i32::try_from(child.id()).expect("pid"), input, output).expect("ready");
        (child, relay)
    }

    #[test]
    fn a_relay_that_never_answers_is_killed_on_drop() {
        let (mut child, relay) = fake("echo ready; read l; exec sleep 600");
        assert!(relay.set(90.0).is_err(), "no answer");
        let start = std::time::Instant::now();
        drop(relay);
        let status = child.wait().expect("wait");
        assert!(start.elapsed() < Duration::from_secs(3), "killed promptly");
        assert!(!status.success(), "killed, not exited");
        assert!(status.code().is_none(), "by a signal");
    }

    #[test]
    fn a_relay_that_answers_exits_at_eof_unkilled() {
        let (mut child, relay) = fake("echo ready; while read l; do echo ok; done");
        assert_eq!(relay.set(90.0).expect("set"), 90);
        assert_eq!(relay.set(10.0).expect("set"), 10);
        drop(relay);
        assert_eq!(child.wait().expect("wait").code(), Some(0), "exited at EOF");
    }

    #[test]
    fn a_late_answer_settles_its_line_not_the_next() {
        let (mut child, relay) = fake("echo ready; read a; sleep 2.5; echo ok; read b; echo ok; read c");
        assert!(relay.set(90.0).is_err());
        assert!(relay.set(80.0).is_err(), "refused while an angle is unanswered");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(relay.set(70.0).expect("answered"), 70);
        drop(relay);
        child.wait().expect("wait");
    }
}
