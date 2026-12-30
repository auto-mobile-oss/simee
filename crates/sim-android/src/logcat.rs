//! A device's logcat as a live stream: over simee's own adb client on a device simee's emu runs,
//! else `adb logcat` for its serial; the output handed to the caller to read, and a way to stop it. The stream is the API's `logs {stream}` for Android
//! (`sim-api`'s `android_logs.rs` keeps each device's lines); it works for any device adb can
//! reach, not only one booted from here.
use std::io::Read;
use std::net::{Shutdown, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use crate::LOGCAT_FILTER;
use crate::apps::{Adb, shell_quote};

/// The lines logcat prints at once when a stream starts: the end of the device's own buffers, so
/// a reader that comes late still finds what just happened.
pub const LOGCAT_BACKLOG: u32 = 500;

/// A running logcat: its output, and the handle that stops it.
pub struct LogcatStream {
    pub reader: Box<dyn Read + Send>,
    pub handle: LogcatHandle,
}

/// What runs a [`LogcatStream`]: the `adb logcat` process, or the connection to the guest's.
/// Cloneable so the thread reading the output can reap the process once the output closes, while
/// another stops it.
#[derive(Clone)]
pub struct LogcatHandle {
    child: Arc<Mutex<Reaped>>,
}

/// The child, killed and reaped when the last handle drops (a panic unwinding, an owner that
/// forgot [`LogcatHandle::stop`]), so no `adb logcat` outlives what owned it.
enum Reaped {
    Child(Child),
    /// Closing it ends the guest's logcat.
    Stream(TcpStream),
}

impl Reaped {
    fn end(&mut self) {
        match self {
            Reaped::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Reaped::Stream(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        self.end();
    }
}

impl LogcatHandle {
    /// Stops the process (nothing to signal once it has exited) and reaps it.
    pub fn stop(&self) {
        self.child.lock().unwrap_or_else(PoisonError::into_inner).end();
    }

    fn new(run: Reaped) -> LogcatHandle {
        LogcatHandle { child: Arc::new(Mutex::new(run)) }
    }
}

impl Adb {
    /// Starts logcat on the device: `threadtime` lines of [`LOGCAT_FILTER`] and up, the last
    /// [`LOGCAT_BACKLOG`] first, then each new line as it is logged. The caller reads
    /// [`LogcatStream::reader`] (a guest's log may hold invalid UTF-8: read bytes) and calls
    /// [`LogcatHandle::stop`] when done.
    pub fn logcat_stream(&self) -> Result<LogcatStream, String> {
        let args = ["logcat", "-v", "threadtime", "-T", &LOGCAT_BACKLOG.to_string(), LOGCAT_FILTER];
        self.follow(&args, &[])
    }

    /// The kernel's input events of every node as they happen, by name and with their times (`getevent -lt`,
    /// which the shell user may read).
    pub fn input_stream(&self) -> Result<LogcatStream, String> {
        self.follow(&["getevent", "-lt"], &["exec-out"])
    }

    /// One line of shell run in the guest, its output read as it comes (`am instrument`). Stopping it
    /// ends the host's side: what the line started in the guest is the caller's to stop.
    pub fn shell_stream(&self, line: &str) -> Result<LogcatStream, String> {
        self.follow_line(line.split(' ').next().unwrap_or_default(), &format!("exec:{line}"), &["exec-out", line])
    }

    /// `args` run in the guest until stopped; `exec` comes before them for the adb binary.
    fn follow(&self, args: &[&str], exec: &[&str]) -> Result<LogcatStream, String> {
        let words: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
        let binary: Vec<&str> = exec.iter().chain(args).copied().collect();
        self.follow_line(args.first().copied().unwrap_or_default(), &format!("exec:{}", words.join(" ")), &binary)
    }

    /// adbd's `service` over simee's own client, or `args` through the adb binary.
    fn follow_line(&self, name: &str, service: &str, args: &[&str]) -> Result<LogcatStream, String> {
        if let Some(stream) = self.native_stream(service)? {
            let reader = stream.try_clone().map_err(|e| format!("{name}: {e}"))?;
            return Ok(LogcatStream { reader: Box::new(reader), handle: LogcatHandle::new(Reaped::Stream(stream)) });
        }
        let mut child = Command::new(self.binary()?)
            .args(["-s", &self.serial])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't run {}: {e}", self.adb.display()))?;
        let reader = child.stdout.take().ok_or_else(|| format!("adb {name} has no output to read"))?;
        Ok(LogcatStream { reader: Box::new(reader), handle: LogcatHandle::new(Reaped::Child(child)) })
    }

    /// `args` (`logcat` first) run in the guest over simee's own client, its output the stream's;
    /// shutting that down ends it. `None` where the binary runs it ([`Adb::native_stream`]).
    pub fn native_logcat(&self, args: &[&str]) -> Result<Option<TcpStream>, String> {
        let words: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
        self.native_stream(&format!("exec:{}", words.join(" ")))
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn alive(pid: u32) -> bool {
        Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    fn stand_in() -> (u32, LogcatHandle) {
        let child = Command::new("sh").args(["-c", "exec sleep 600"]).stdout(Stdio::piped()).spawn().unwrap();
        (child.id(), LogcatHandle::new(Reaped::Child(child)))
    }

    #[test]
    fn dropping_the_last_handle_kills_and_reaps_the_child() {
        let (pid, handle) = stand_in();
        let other = handle.clone();
        assert!(alive(pid));
        drop(handle);
        assert!(alive(pid), "a clone still owns it");
        drop(other);
        assert!(!alive(pid), "reaped: not even a zombie remains");
    }

    #[test]
    fn a_panic_unwinding_kills_the_child() {
        let (pid, handle) = stand_in();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _owned = handle;
            panic!("boom");
        }));
        assert!(r.is_err());
        assert!(!alive(pid));
    }

    #[test]
    fn stop_kills_and_reaps() {
        let (pid, handle) = stand_in();
        handle.stop();
        assert!(!alive(pid));
    }
}
