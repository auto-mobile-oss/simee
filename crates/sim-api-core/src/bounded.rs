//! Child processes with a time limit, for reads that must not hang a call: a tool that wedges
//! (a codesign on a stalled volume, an `adb` that waits on a dead server, an `xcodebuild` that
//! asks for a license) is killed at the limit and the answer is "couldn't ask".

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sim_core::child_wait::Pace;

/// How long `doctor`'s probes may take each.
pub const PROBE: Duration = Duration::from_secs(10);

/// The longest rest between two looks at the child.
const MOST: Duration = Duration::from_millis(20);

/// Whether `cmd` exits 0 within `limit`; `None` when it couldn't be asked (it didn't start or
/// ran past the limit, and was killed).
pub fn passes(mut cmd: Command, limit: Duration) -> Option<bool> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + limit;
    let pace = Pace::new(MOST);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if Instant::now() < deadline => pace.rest(),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// What `cmd` prints on stdout when it exits 0 within `limit`; `None` otherwise (stderr is dropped).
pub fn stdout(cmd: Command, limit: Duration) -> Option<String> {
    output(cmd, limit).filter(|(ok, _)| *ok).map(|(_, text)| text)
}

/// Whether `cmd` exits 0 and what it prints on stdout, when it ends within `limit` (stderr is dropped).
pub fn output(mut cmd: Command, limit: Duration) -> Option<(bool, String)> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + limit;
    let pace = Pace::new(MOST);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => pace.rest(),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                // Not joined: a grandchild (a daemon the tool started) may hold the pipe open;
                // the reader ends with it.
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    Some((status.success(), String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(script);
        c
    }

    #[test]
    fn answers_within_the_limit_and_gives_up_after_it() {
        let limit = Duration::from_millis(500);
        assert_eq!(passes(sh("exit 0"), limit), Some(true));
        assert_eq!(passes(sh("exit 3"), limit), Some(false));
        assert_eq!(stdout(sh("echo hi"), limit).as_deref(), Some("hi\n"));
        assert_eq!(stdout(sh("echo no; exit 1"), limit), None);
        assert_eq!(output(sh("echo no; exit 1"), limit), Some((false, "no\n".into())));
        // The hung tools wait out their whole limit, so it is short; the answering cases above keep
        // the long one so a slow fork on a loaded runner still answers.
        let hung = Duration::from_millis(100);
        let t = Instant::now();
        assert_eq!(passes(sh("sleep 30"), hung), None, "a hung tool is killed");
        assert_eq!(stdout(sh("echo started; sleep 30"), hung), None);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert_eq!(passes(Command::new("/no/such/tool"), limit), None);
    }
}
