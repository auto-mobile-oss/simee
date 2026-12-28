//! Reading the guest's `CLOCK_MONOTONIC` over adb, for the recording clock's guest pair
//! (`sim_core::clock`): [`DEFAULT_GUEST_READS`] reads, each bracketed by the host's monotonic clock, in
//! one persistent `adb shell` so a read costs milliseconds and not an adb process (about 3 ms
//! against 17 ms measured on an API 35 guest). The shell is behind [`ShellRunner`], so tests
//! answer without a device.
//!
//! The command that prints the guest's clock is the caller's: [`TIMER_LIST_COMMAND`] works on a
//! rooted guest, a pushed one-shot that calls `clock_gettime` works for any adb user.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use sim_core::clock::{ClockEvent, DEFAULT_GUEST_READS, GuestClock, GuestRead, MonotonicPair};

use crate::apps::Adb;

/// `ktime_get()` in nanoseconds from the kernel's timer list: the guest's `CLOCK_MONOTONIC`.
/// Needs root (the shell user can't read `/proc/timer_list`).
pub const TIMER_LIST_COMMAND: &str = "sed -n 's/^now at \\([0-9]*\\) nsecs.*/\\1/p' /proc/timer_list | head -n 1";

/// Runs one command in a shell that stays up between calls.
pub trait ShellRunner {
    /// The command's output, trimmed of the sentinel the runner adds.
    fn run(&mut self, command: &str) -> Result<String, String>;
}

/// The guest's clock in nanoseconds out of a command's output: the first line that is a number.
pub fn parse_guest_ns(output: &str) -> Option<u64> {
    output.lines().find_map(|l| l.trim().parse().ok())
}

/// One bracketed read: `mono` before, the guest's value, `mono` after.
pub fn read_guest(shell: &mut dyn ShellRunner, command: &str, mono: &dyn Fn() -> u64) -> Result<GuestRead, String> {
    let before_mono_ns = mono();
    let out = shell.run(command)?;
    let after_mono_ns = mono();
    let guest_ns = parse_guest_ns(&out).ok_or_else(|| format!("the guest clock command printed no number: {:?}", out.trim()))?;
    Ok(GuestRead { before_mono_ns, guest_ns, after_mono_ns })
}

/// Takes `reads` reads (at least 1; [`DEFAULT_GUEST_READS`] is the usual) and returns all of them.
/// A read that fails stops the run: the reads taken so far are not returned, the error is.
pub fn read_guest_clock(shell: &mut dyn ShellRunner, command: &str, reads: u32, mono: &dyn Fn() -> u64) -> Result<Vec<GuestRead>, String> {
    (0..reads.max(1)).map(|_| read_guest(shell, command, mono)).collect()
}

/// A calibrated pair: `reads` reads, the tightest bracket kept, reads a clock control event
/// outdates dropped. `events` are the `clock` changes since the take began; with every read
/// stale the error says to read again.
pub fn calibrate(
    shell: &mut dyn ShellRunner,
    command: &str,
    reads: u32,
    events: &[ClockEvent],
    mono: &dyn Fn() -> u64,
) -> Result<MonotonicPair, String> {
    let taken = read_guest_clock(shell, command, reads, mono)?;
    GuestClock::calibrate_fresh(&taken, events).ok_or_else(|| "a clock change landed during every guest clock read; read again".to_string())
}

/// [`calibrate`] with the default read count.
pub fn calibrate_default(
    shell: &mut dyn ShellRunner,
    command: &str,
    events: &[ClockEvent],
    mono: &dyn Fn() -> u64,
) -> Result<MonotonicPair, String> {
    calibrate(shell, command, DEFAULT_GUEST_READS, events, mono)
}

/// What runs a [`PersistentShell`], ended when it drops: `adb shell`, or the connection simee's own
/// client holds to the guest's.
enum Runs {
    Child(Child),
    Stream(TcpStream),
}

/// An `adb shell` kept open: commands go to its input, each followed by an `echo` of a sentinel
/// the output is read up to.
pub struct PersistentShell {
    runs: Runs,
    stdin: Box<dyn Write + Send>,
    lines: Receiver<String>,
    limit: Duration,
    seq: u64,
}

impl PersistentShell {
    pub fn start(adb: &Adb) -> Result<PersistentShell, String> {
        // `exec:`: no pty, so nothing is echoed back.
        if let Some(stream) = adb.native_stream("exec:sh")? {
            let end = || stream.try_clone().map_err(|e| format!("the guest's shell: {e}"));
            let (stdin, stdout) = (end()?, end()?);
            return Ok(PersistentShell::over(Runs::Stream(stream), Box::new(stdin), stdout, adb.deadlines.query));
        }
        let mut child = Command::new(adb.binary()?)
            .args(["-s", &adb.serial, "shell"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't start adb shell: {e}"))?;
        let stdin = child.stdin.take().ok_or("adb shell has no input")?;
        let stdout = child.stdout.take().ok_or("adb shell has no output")?;
        Ok(PersistentShell::over(Runs::Child(child), Box::new(stdin), stdout, adb.deadlines.query))
    }

    fn over(runs: Runs, stdin: Box<dyn Write + Send>, stdout: impl Read + Send + 'static, limit: Duration) -> PersistentShell {
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        PersistentShell { runs, stdin, lines, limit, seq: 0 }
    }
}

impl ShellRunner for PersistentShell {
    fn run(&mut self, command: &str) -> Result<String, String> {
        self.seq += 1;
        let sentinel = format!("@@simee-end-{}-{}", std::process::id(), self.seq);
        writeln!(self.stdin, "{command}\necho {sentinel}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("adb shell closed: {e}"))?;
        let mut out = String::new();
        loop {
            match self.lines.recv_timeout(self.limit) {
                Ok(line) if line.trim_end_matches('\r') == sentinel => return Ok(out),
                Ok(line) => {
                    out.push_str(&line);
                    out.push('\n');
                }
                Err(RecvTimeoutError::Timeout) => return Err(format!("adb shell didn't answer within {:?}", self.limit)),
                Err(RecvTimeoutError::Disconnected) => return Err("adb shell ended".to_string()),
            }
        }
    }
}

impl Drop for PersistentShell {
    fn drop(&mut self) {
        match &mut self.runs {
            Runs::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            // The reader too, though the guest may never answer the close.
            Runs::Stream(stream) => crate::end_connection(stream),
        }
    }
}

impl Adb {
    /// The guest pair over one persistent shell: [`calibrate`] with `command` (see
    /// [`TIMER_LIST_COMMAND`]) and the host clock `mono`.
    pub fn guest_pair(&self, command: &str, reads: u32, events: &[ClockEvent], mono: &dyn Fn() -> u64) -> Result<MonotonicPair, String> {
        calibrate(&mut PersistentShell::start(self)?, command, reads, events, mono)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::cell::Cell;
    use std::collections::VecDeque;

    use sim_core::clock::ClockControl;

    use super::*;

    /// Answers each command from a queue; the host clock advances by a scripted amount per call.
    struct Fake {
        answers: VecDeque<Result<String, String>>,
        commands: Vec<String>,
    }

    impl ShellRunner for Fake {
        fn run(&mut self, command: &str) -> Result<String, String> {
            self.commands.push(command.to_string());
            self.answers.pop_front().unwrap_or_else(|| Err("no more answers".into()))
        }
    }

    fn fake(answers: &[&str]) -> Fake {
        Fake { answers: answers.iter().map(|a| Ok((*a).to_string())).collect(), commands: Vec::new() }
    }

    /// A clock that reads `steps` in turn, so each read's bracket is set by the test.
    fn clock(steps: &[u64]) -> impl Fn() -> u64 {
        let i = Cell::new(0);
        let steps = steps.to_vec();
        move || {
            let v = steps[i.get()];
            i.set(i.get() + 1);
            v
        }
    }

    /// The shell's output, which says when the thread reading it let it go.
    struct Output(TcpStream, mpsc::Sender<()>);

    impl Read for Output {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            let _ = self.1.send(());
        }
    }

    /// Dropping a shell ends the thread reading it, though its guest hangs: connected and silent (#5061).
    #[test]
    fn dropping_a_shell_ends_its_reader_when_the_guest_hangs() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_guest, _) = listener.accept().unwrap();
        let (tx, ended) = mpsc::channel();
        let (stdin, stdout) = (stream.try_clone().unwrap(), Output(stream.try_clone().unwrap(), tx));
        let mut shell = PersistentShell::over(Runs::Stream(stream), Box::new(stdin), stdout, Duration::from_millis(200));
        assert!(shell.run("true").unwrap_err().contains("didn't answer"));
        assert_eq!(ended.try_recv(), Err(mpsc::TryRecvError::Empty), "the reader waits while the shell is kept");
        drop(shell);
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok(()), "the reader outlives the shell");
    }

    #[test]
    fn the_guest_value_is_the_first_number() {
        assert_eq!(parse_guest_ns("junk\n 12345 \n99\n"), Some(12345));
        assert_eq!(parse_guest_ns(""), None);
        assert_eq!(parse_guest_ns("Permission denied\n"), None);
    }

    #[test]
    fn eight_reads_keep_the_tightest_bracket_at_its_midpoint() {
        // Eight reads, brackets 30, 40, 5, 50, 60, 70, 80, 90 ms apart.
        let ms = 1_000_000u64;
        let widths = [30u64, 40, 5, 50, 60, 70, 80, 90];
        let mut steps = Vec::new();
        let mut t = 1_000 * ms;
        for w in widths {
            steps.extend([t, t + w * ms]);
            t += 1_000 * ms;
        }
        let mut sh = fake(&["100", "200", "300", "400", "500", "600", "700", "800"]);
        let p = calibrate_default(&mut sh, "cmd", &[], &clock(&steps)).unwrap();
        assert_eq!(sh.commands.len(), 8);
        assert_eq!(p.guest_ns, 300);
        assert_eq!(p.bracket_ns, 5 * ms);
        assert_eq!(p.host_mono_ns, 3_000 * ms + 5 * ms / 2);
        assert_eq!(p.reads, 8);
    }

    #[test]
    fn a_control_event_mid_run_drops_the_earlier_reads() {
        // Read 1 (tight) predates the step at 150; read 2 (wider) is after it.
        let steps = [100, 102, 200, 210];
        let mut sh = fake(&["1", "2"]);
        let step = ClockEvent { at_mono_ns: 150, control: ClockControl::Step };
        let p = calibrate(&mut sh, "cmd", 2, &[step], &clock(&steps)).unwrap();
        assert_eq!((p.guest_ns, p.bracket_ns, p.reads), (2, 10, 2));
        let mut sh = fake(&["1", "2"]);
        let err = calibrate(&mut sh, "cmd", 2, &[ClockEvent { at_mono_ns: 999, ..step }], &clock(&steps)).unwrap_err();
        assert!(err.contains("read again"), "{err}");
    }

    #[test]
    fn a_failed_or_unreadable_read_is_an_error() {
        let mut sh = Fake { answers: [Err("adb shell ended".to_string())].into(), commands: Vec::new() };
        assert_eq!(read_guest_clock(&mut sh, "c", 3, &clock(&[1, 2, 3, 4])).unwrap_err(), "adb shell ended");
        let mut sh = fake(&["Permission denied"]);
        assert!(read_guest(&mut sh, "c", &clock(&[1, 2])).unwrap_err().contains("no number"));
    }

    #[test]
    fn at_least_one_read_is_taken() {
        let mut sh = fake(&["5"]);
        assert_eq!(read_guest_clock(&mut sh, "c", 0, &clock(&[1, 2])).unwrap().len(), 1);
    }

    #[cfg(unix)]
    mod adb {
        use crate::testing::{AdbRig, write_script};

        use super::*;

        /// An adb whose `shell` is `sh` reading commands from stdin, and which counts its starts.
        fn rig(tag: &str) -> (AdbRig, Adb) {
            let rig = AdbRig::new(tag);
            let adb = rig.adb("emulator-5554");
            let log = rig.root.join("starts");
            write_script(&adb.adb, &format!("echo \"$@\" >> {}\n[ \"$3\" = shell ] && exec sh\nexit 1\n", log.display()));
            (rig, adb)
        }

        #[test]
        fn one_persistent_shell_serves_every_read() {
            let (rig, adb) = rig("guest-clock");
            let ticks = Cell::new(0u64);
            let mono = || {
                ticks.set(ticks.get() + 1000);
                ticks.get()
            };
            let p = adb.guest_pair("echo 424242", 8, &[], &mono).unwrap();
            assert_eq!((p.guest_ns, p.reads, p.bracket_ns), (424_242, 8, 1000));
            let starts = std::fs::read_to_string(rig.root.join("starts")).unwrap();
            assert_eq!(starts.lines().collect::<Vec<_>>(), ["-s emulator-5554 shell"]);
        }

        #[test]
        fn output_is_collected_up_to_the_sentinel() {
            let (_rig, adb) = rig("guest-sentinel");
            let mut sh = PersistentShell::start(&adb).unwrap();
            assert_eq!(sh.run("echo a; echo b").unwrap(), "a\nb\n");
            assert_eq!(sh.run("true").unwrap(), "");
            assert_eq!(sh.run("echo c").unwrap(), "c\n");
        }

        #[test]
        fn a_shell_that_ends_is_reported() {
            let (_rig, adb) = rig("guest-ends");
            let mut sh = PersistentShell::start(&adb).unwrap();
            assert!(sh.run("exit 0").unwrap_err().contains("ended"));
        }
    }
}
