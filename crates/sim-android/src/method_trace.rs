//! A short window of ART's method tracing on one app (`am profile start --streaming`, then `stop`):
//! every method entry and exit, so call counts are exact and each method has a wall time
//! (docs/research/compose-method-trace.md). The file is written on the device, read back over one
//! `adb exec-out cat` into memory (never kept on the host) and removed from the device whatever
//! happens. `sim_trace::art_trace` reads it.
//!
//! The app must be debuggable or profileable by the shell: on any other app `am profile` writes a
//! header-sized file of nothing and says nothing, so an empty trace is how that is told.
//! A window writes about 25 to 30 MB a second, which is why it is short and the read is capped.

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::Duration;

use sim_core::perf::store::wall_ms;
use sim_trace::art_trace::{self, Profile};

use crate::apps::{Adb, capture, failure, package_name, shell_quote};
use crate::files::{END_MARK, whole_output};

/// The most trace bytes read back: 256 MiB, about nine seconds of a busy app.
pub const MAX_TRACE: usize = 256 << 20;
/// The most records read: the byte cap over a record's size.
const MAX_RECORDS: u64 = (MAX_TRACE / 14) as u64;
/// What the read may take beyond the window: the transfer and the stop.
const SLACK: Duration = Duration::from_secs(60);

/// A measured window.
#[derive(Debug)]
pub struct Captured {
    /// The app's process.
    pub pid: u32,
    pub profile: Profile,
    /// The trace's size on the device.
    pub bytes: u64,
    /// When tracing was started, in Unix ms on the host's clock.
    pub started_ms: i64,
    /// The read hit [`MAX_TRACE`]: the window's end is missing.
    pub cut: bool,
}

impl Adb {
    /// Traces `package` for `window`; the caller drives the app meanwhile. The app must be running.
    pub fn method_trace(&self, package: &str, window: Duration) -> Result<Captured, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let package = package_name(package)?;
        let pid = self.pid(package)?.ok_or_else(|| format!("{package} isn't running: launch it, then trace"))?;
        let file = format!("/data/local/tmp/simee-method-trace-{}-{}.trace", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let started_ms = wall_ms();
        let started = self.shell(&format!("am profile start --streaming {package} {}", shell_quote(&file)), self.deadlines.start);
        // Whatever happens next, tracing is stopped and the device's copy is removed.
        let read = started.and_then(|said| {
            if let Some(error) = profile_error(&said) {
                return Err(format!("am profile start: {error}"));
            }
            sleep(window);
            self.shell(&format!("am profile stop {package}"), self.deadlines.start).map(|_| ())?;
            self.read_trace(&file, window)
        });
        if read.is_err() {
            let _ = self.shell(&format!("am profile stop {package}"), self.deadlines.query);
        }
        let _ = self.shell(&format!("rm -f {}", shell_quote(&file)), self.deadlines.query);
        let (bytes, cut) = read?;
        let profile = match art_trace::read(bytes.as_slice(), MAX_RECORDS) {
            Ok(p) if p.entries > 0 => p,
            Ok(_) | Err(art_trace::Error::NotATrace) => return Err(nothing_recorded(package)),
            Err(e) => return Err(format!("{package}'s method trace: {e}")),
        };
        Ok(Captured { pid, profile, bytes: bytes.len() as u64, started_ms, cut })
    }

    /// The trace file as the device holds it: its bytes, and whether the read stopped at the cap.
    fn read_trace(&self, file: &str, window: Duration) -> Result<(Vec<u8>, bool), String> {
        let what = format!("adb -s {} exec-out cat", self.serial);
        let limit = window.checked_add(SLACK).ok_or("the window is too long")?;
        let ran = capture(
            Command::new(self.binary()?).args(["-s", &self.serial, "exec-out", &format!("cat {}{END_MARK}", shell_quote(file))]),
            None,
            limit,
            [MAX_TRACE, 1 << 16],
            &what,
        )?;
        if ran.timed_out {
            return Err(format!("`{what}` ran {limit:?} without finishing; stopped it"));
        }
        if ran.stdout.is_empty() && !ran.stderr.is_empty() {
            return Err(failure("reading the trace", &String::from_utf8_lossy(&ran.stderr)));
        }
        if ran.truncated {
            return Ok((ran.stdout, true));
        }
        Ok((whole_output(ran.stdout, &what)?, false))
    }
}

/// What `am profile start` says when it refused, `None` when it said nothing or only noise.
fn profile_error(said: &str) -> Option<String> {
    let line = said.lines().map(str::trim).find(|l| l.starts_with("Error") || l.contains("Exception") || l.contains("Unknown"))?;
    Some(line.to_owned())
}

/// Why a trace with no method entries is what it is.
fn nothing_recorded(package: &str) -> String {
    format!(
        "{package}'s method trace holds no method entries: ART records only a debuggable app or one with \
         <profileable android:shell=\"true\"/> in its manifest (any other app writes an empty file and no error), and an app \
         that did nothing in the window has none either"
    )
}

#[cfg(all(test, unix))]
mod tests;
