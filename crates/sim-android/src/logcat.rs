//! A device's logcat as a live stream: `adb logcat` for one serial, its output handed to the
//! caller to read, and a way to stop it. The stream is the API's `logs {stream}` for Android
//! (`sim-api`'s `android_logs.rs` keeps each device's lines); it works for any device adb can
//! reach, not only one booted from here.
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use crate::LOGCAT_FILTER;
use crate::apps::Adb;

/// The lines logcat prints at once when a stream starts: the end of the device's own buffers, so
/// a reader that comes late still finds what just happened.
pub const LOGCAT_BACKLOG: u32 = 500;

/// A running `adb logcat`: its output, and the handle that stops it.
pub struct LogcatStream {
    pub reader: ChildStdout,
    pub handle: LogcatHandle,
}

/// The `adb logcat` process of a [`LogcatStream`]. Cloneable so the thread reading the output can
/// reap the process once the output closes, while another stops it.
#[derive(Clone)]
pub struct LogcatHandle {
    child: Arc<Mutex<Reaped>>,
}

/// The child, killed and reaped when the last handle drops (a panic unwinding, an owner that
/// forgot [`LogcatHandle::stop`]), so no `adb logcat` outlives what owned it.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl LogcatHandle {
    /// Stops the process (nothing to signal once it has exited) and reaps it.
    pub fn stop(&self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = child.0.kill();
        let _ = child.0.wait();
    }
}

impl Adb {
    /// Starts `adb logcat` on the device: `threadtime` lines of [`LOGCAT_FILTER`] and up, the last
    /// [`LOGCAT_BACKLOG`] first, then each new line as it is logged. The caller reads
    /// [`LogcatStream::reader`] (a guest's log may hold invalid UTF-8: read bytes) and calls
    /// [`LogcatHandle::stop`] when done.
    pub fn logcat_stream(&self) -> Result<LogcatStream, String> {
        let mut child = Command::new(self.binary()?)
            .args(["-s", &self.serial, "logcat", "-v", "threadtime", "-T", &LOGCAT_BACKLOG.to_string(), LOGCAT_FILTER])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't run {}: {e}", self.adb.display()))?;
        let reader = child.stdout.take().ok_or("adb logcat has no output to read")?;
        Ok(LogcatStream { reader, handle: LogcatHandle { child: Arc::new(Mutex::new(Reaped(child))) } })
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
        (child.id(), LogcatHandle { child: Arc::new(Mutex::new(Reaped(child))) })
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
