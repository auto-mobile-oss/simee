//! An ART method trace of a running app, captured over adb for a short window
//! (docs/research/compose-method-trace.md): `am profile start --streaming`, wait, `am profile
//! stop`, pull the file. `sim_core::method_trace` reads it.
//!
//! Streaming on purpose: without it ART keeps the records in a buffer and writes them at `stop`,
//! and on an API 36 guest that buffer held about 175,000 records (three taps of a small app) and
//! then silently stopped taking more, with `data-file-overflow=false` in the result.
//!
//! Which apps: any app on a userdebug or eng image; on a user image the activity manager wants
//! the app debuggable or profileable by the shell and refuses the rest, which is reported as it
//! says it.

use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::apps::{Adb, failure, package_name};

/// Where the app writes the trace on the device: the shell opens the file and hands it over, so
/// it has to be somewhere the shell can write.
const DEVICE_DIR: &str = "/data/local/tmp";
/// How long the file may keep growing after `am profile stop` (the app flushes it from its own
/// threads), and how often it is looked at.
const SETTLE: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(200);

/// One captured trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Traced {
    /// The app's process that was traced.
    pub pid: u32,
    /// The trace file's size.
    pub bytes: u64,
    /// Frames the app drew in the window (`dumpsys gfxinfo`), when it said.
    pub frames: Option<u32>,
    /// From sending `start` to sending `stop`.
    pub window: Duration,
}

/// Why `am profile start` did not start, from what it printed; `None` when it did.
fn refusal(package: &str, out: &str) -> Option<String> {
    // `am` prints "Exception occurred while executing 'profile':" and then the exception itself.
    let lines = || out.lines().map(str::trim);
    let line = lines().find(|l| l.contains("Exception: ")).or_else(|| lines().find(|l| l.starts_with("Error") || l.contains("Exception")))?;
    let why = line.split_once("Exception: ").map_or(line, |(_, why)| why);
    Some(if why.contains("not debuggable") {
        format!("{package} can't be method-traced on this image: it is neither debuggable nor profileable by the shell (any app can be on a userdebug image)")
    } else {
        format!("{package} can't be method-traced: {why}")
    })
}

/// The sum of `Total frames rendered: N` lines (one per process of the package).
fn frames_rendered(out: &str) -> Option<u32> {
    let counts: Vec<u32> = out.lines().filter_map(|l| l.split_once("Total frames rendered:")?.1.trim().parse().ok()).collect();
    (!counts.is_empty()).then(|| counts.iter().sum())
}

impl Adb {
    /// Traces every method call of `package`'s main process for `window` and writes the trace to
    /// `to` on the host. The app runs several times slower while it is traced.
    pub fn method_trace(&self, package: &str, window: Duration, to: &Path) -> Result<Traced, String> {
        let package = package_name(package)?;
        let query = self.deadlines.query;
        let pid: u32 = self
            .shell(&format!("pidof {package}; true"), query)?
            .split_whitespace()
            .next()
            .and_then(|pid| pid.parse().ok())
            .ok_or_else(|| format!("{package} is not running: start it, then measure"))?;
        let file = format!("{DEVICE_DIR}/simee-method-trace-{pid}.trace");
        let started = self.shell(
            &format!("rm -f {file}; am profile start --streaming {package} {file} 2>&1; dumpsys gfxinfo {package} reset >/dev/null 2>&1; true"),
            self.deadlines.start,
        )?;
        if let Some(why) = refusal(package, &started) {
            return Err(why);
        }
        let sent = Instant::now();
        sleep(window);
        let window = sent.elapsed();
        let stopped =
            self.shell(&format!("am profile stop {package} 2>&1; dumpsys gfxinfo {package} | grep 'Total frames rendered'; true"), self.deadlines.start)?;
        // The app writes what it still holds after `stop` returns: wait until the file stops growing.
        let deadline = Instant::now() + SETTLE;
        let mut last = None;
        let bytes = loop {
            let now: Option<u64> = self.shell(&format!("stat -c %s {file} 2>/dev/null; true"), query)?.trim().parse().ok();
            if last == Some(now) || Instant::now() >= deadline {
                break now.unwrap_or(0);
            }
            last = Some(now);
            sleep(POLL);
        };
        if bytes == 0 {
            let _ = self.shell(&format!("rm -f {file}"), query);
            return Err(refusal(package, &stopped).unwrap_or_else(|| format!("{package} wrote no trace (did it exit during the window?)")));
        }
        let pulled = self.run(&["pull", &file, &to.to_string_lossy()], self.deadlines.install);
        let _ = self.shell(&format!("rm -f {file}"), query);
        match pulled? {
            (true, _) => Ok(Traced { pid, bytes, frames: frames_rendered(&stopped), window }),
            (false, text) => Err(failure("adb pull", &text)),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{AdbRig, write_script};

    /// A guest for method traces: `am profile start` makes the trace file, `stop` lets it reach
    /// its size, `pull` copies it. Flags beside the script: `refused` (a user image and an app
    /// that isn't debuggable), `absent` (the app isn't running), `empty` (nothing is written).
    const GUEST: &str = r#"here="$(dirname "$0")"
echo "$*" >> "$here/adb.log"
[ "$1" = "-s" ] && shift 2
flag() { [ -e "$here/$1" ]; }
case "$1 $2" in
  "shell pidof "*) flag absent || echo 4321; exit 0;;
  "shell rm -f "*"am profile start --streaming "*)
    if flag refused; then
      echo "Exception occurred while executing 'profile':"
      echo "java.lang.SecurityException: Process not debuggable, and not profileable by shell: ProcessRecord{1 4321:com.example.app/u0a190}"
    fi
    exit 0;;
  "shell am profile stop "*) echo "Total frames rendered: 77"; exit 0;;
  "shell stat -c %s "*) flag empty || flag refused || echo 14; exit 0;;
  "shell rm -f "*) exit 0;;
  "pull "*) printf 'SLOW-fake-trace' > "$3"; echo "1 file pulled"; exit 0;;
esac
echo "fake guest: unhandled: $*" >&2
exit 2
"#;

    fn guest(tag: &str, flags: &[&str]) -> (AdbRig, Adb) {
        let rig = AdbRig::new(tag);
        let dir = rig.root.join("sdk/platform-tools");
        write_script(&dir.join("adb"), GUEST);
        for flag in flags {
            std::fs::write(dir.join(flag), b"").expect("flag");
        }
        let adb = rig.adb("emulator-5720");
        (rig, adb)
    }

    #[test]
    fn a_window_starts_a_streaming_trace_stops_it_and_pulls_the_settled_file() {
        let (rig, adb) = guest("mt-ok", &[]);
        let to = rig.root.join("out.trace");
        let traced = adb.method_trace("com.example.app", Duration::ZERO, &to).expect("trace");
        assert_eq!((traced.pid, traced.bytes, traced.frames), (4321, 14, Some(77)));
        assert_eq!(std::fs::read(&to).expect("pulled"), b"SLOW-fake-trace");
        let file = "/data/local/tmp/simee-method-trace-4321.trace";
        assert_eq!(
            rig.fake.calls(),
            [
                "shell pidof com.example.app; true".to_owned(),
                format!("shell rm -f {file}; am profile start --streaming com.example.app {file} 2>&1; dumpsys gfxinfo com.example.app reset >/dev/null 2>&1; true"),
                "shell am profile stop com.example.app 2>&1; dumpsys gfxinfo com.example.app | grep 'Total frames rendered'; true".to_owned(),
                // Twice the same size: the app has finished writing.
                format!("shell stat -c %s {file} 2>/dev/null; true"),
                format!("shell stat -c %s {file} 2>/dev/null; true"),
                format!("pull {file} {}", to.display()),
                format!("shell rm -f {file}"),
            ]
        );
    }

    #[test]
    fn an_app_the_image_wont_profile_is_refused_with_the_reason_and_never_waited_on() {
        let (rig, adb) = guest("mt-refused", &["refused"]);
        let err = adb.method_trace("com.example.app", Duration::from_secs(3600), &rig.root.join("out.trace")).expect_err("an error");
        assert_eq!(
            err,
            "com.example.app can't be method-traced on this image: it is neither debuggable nor profileable by the shell (any app can be on a userdebug image)"
        );
        assert_eq!(rig.fake.calls().len(), 2);
    }

    #[test]
    fn an_app_that_is_not_running_is_an_error() {
        let (rig, adb) = guest("mt-absent", &["absent"]);
        let err = adb.method_trace("com.example.app", Duration::ZERO, &rig.root.join("out.trace")).expect_err("an error");
        assert_eq!(err, "com.example.app is not running: start it, then measure");
        assert!(adb.method_trace("com.example.app; reboot", Duration::ZERO, &rig.root.join("out.trace")).is_err());
        assert_eq!(rig.fake.calls().len(), 1, "an unsafe name reaches no shell");
    }

    #[test]
    fn an_app_that_wrote_no_trace_is_an_error() {
        let (rig, adb) = guest("mt-empty", &["empty"]);
        let err = adb.method_trace("com.example.app", Duration::ZERO, &rig.root.join("out.trace")).expect_err("an error");
        assert_eq!(err, "com.example.app wrote no trace (did it exit during the window?)");
        assert!(!rig.fake.calls().iter().any(|c| c.starts_with("pull ")));
    }

    #[test]
    fn other_refusals_pass_the_activity_managers_words_on() {
        assert_eq!(refusal("a.b", "Starting profiler\n"), None);
        assert_eq!(refusal("a.b", "Error: Unknown process: a.b\n").as_deref(), Some("a.b can't be method-traced: Error: Unknown process: a.b"));
        assert_eq!(
            refusal("a.b", "java.lang.IllegalStateException: profiler already running\n").as_deref(),
            Some("a.b can't be method-traced: profiler already running")
        );
        assert_eq!(frames_rendered("Total frames rendered: 7\n  Total frames rendered: 5\n"), Some(12));
        assert_eq!(frames_rendered(""), None);
    }
}
