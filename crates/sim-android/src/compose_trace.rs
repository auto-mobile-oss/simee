//! A window of a running Compose app's own trace sections, captured with the device's `perfetto`
//! and summarized by `sim_trace::compose_trace`: recomposition passes, per-frame work and, when the
//! app bundles `runtime-tracing`, per-composable counts. Nothing is installed in the app or on the
//! device (docs/research/compose-trace.md).
//!
//! The capture is one `adb exec-out` whose stdout is the trace: no file is left on the device.
//! Per-composable names come one of two ways, tried in this order:
//! - Compose 1.13's runtime-tracing writes a trace of its own (androidx.tracing 2): three
//!   broadcasts start it, flush it to a directory the shell can read, and stop it. The app keeps
//!   one file for its whole life and appends to it, so only what the window added is read.
//! - Compose up to 1.12's runtime-tracing loads the Perfetto SDK on a broadcast and its events land
//!   in the capture itself. An app that bundles the library without its native half needs
//!   `libtracing_perfetto.so` pushed first ([`Request::tracing_lib`]).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sim_core::perf::store::wall_ms;
use sim_trace::compose_trace::{self as sections, SdkHandshake, Summary};
use sim_trace::perfetto;

use crate::apps::{Adb, capture, failure, package_name, shell_quote};
use crate::files::{END_MARK, whole_output};

/// The most a capture may be: 1 MB/s of buffer at most 128 MB (`sections::config`), twice over.
const MAX_TRACE: usize = 256 << 20;
/// What the capture may run past its window: `perfetto` starting, flushing and adb's transfer.
const SLACK: Duration = Duration::from_secs(30);

/// What to measure.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub package: &'a str,
    /// The window.
    pub duration: Duration,
    /// The most nodes to keep.
    pub top: usize,
    /// `libtracing_perfetto.so`, or a directory with one per ABI (`arm64-v8a/libtracing_perfetto.so`,
    /// as in `androidx.tracing:tracing-perfetto-binary`'s `jni/`): pushed when the app bundles
    /// runtime-tracing (Compose up to 1.12) without it.
    pub tracing_lib: Option<&'a Path>,
    /// Where `emu -provision-tracing` keeps the library, one `<version>/<abi>/` directory each:
    /// the version the app asks for is looked up here when `tracing_lib` is not given.
    pub tracing_root: Option<&'a Path>,
}

/// A measured window.
#[derive(Clone, Debug)]
pub struct Captured {
    /// The app's process.
    pub pid: u32,
    pub summary: Summary,
    /// When `perfetto` was started, in Unix ms on the host's clock: the window opens here, after
    /// the app's tracer was turned on (and any library pushed).
    pub started_ms: i64,
    /// The capture, as `perfetto` wrote it: opens in ui.perfetto.dev.
    pub trace: Vec<u8>,
    /// The trace the app wrote itself, when it has one.
    pub in_process: Option<Vec<u8>>,
}

/// Where per-composable names come from on this app.
#[derive(Debug, PartialEq, Eq)]
enum Names {
    /// The app's own trace (androidx.tracing 2): its files and their sizes before the window.
    InProcess { before: Vec<(String, u64)> },
    /// Track events in the capture (the Perfetto SDK).
    Sdk,
    /// Nowhere, and why.
    None(String),
}

impl Adb {
    /// Measures `request.package`'s Compose updates over `request.duration`. The app must be
    /// running; the caller drives it meanwhile.
    pub fn compose_trace(&self, request: &Request) -> Result<Captured, String> {
        let package = package_name(request.package)?;
        let pid = self.pid(package)?.ok_or_else(|| format!("{package} isn't running: launch it, then measure"))?;
        let duration_ms = u64::try_from(request.duration.as_millis()).map_err(|_| "the window is too long")?.max(1);
        let names = self.start_names(package, request.tracing_lib, request.tracing_root);
        let config = sections::config(package, duration_ms, names == Names::Sdk);
        let started_ms = wall_ms();
        let trace = self.perfetto(&config, request.duration);
        // Whatever the capture did, the app's own tracer is stopped and its copy removed.
        let in_process = match &names {
            Names::InProcess { before } => Some(self.finish_in_process(package, before)),
            _ => None,
        };
        let trace = trace?;
        let system = perfetto::read(&trace).map_err(|e| format!("perfetto's output: {e}"))?;
        let (in_process, in_process_error) = match in_process {
            Some(Ok(bytes)) => (Some(bytes), None),
            Some(Err(e)) => (None, Some(e)),
            None => (None, None),
        };
        let app_trace = in_process.as_deref().map(perfetto::read).transpose().map_err(|e| format!("the app's own trace: {e}"))?;
        let mut summary = sections::summarize(&system, app_trace.as_ref(), pid, duration_ms, request.top);
        if summary.compose_sections == 0 {
            summary.limits.push(match summary.frames {
                0 => "the app drew no frame in the window: nothing says whether it draws with Compose".into(),
                frames => self.no_sections(frames),
            });
        }
        match names {
            Names::None(why) => summary.limits.push(why),
            Names::InProcess { .. } if in_process_error.is_some() => {
                summary.limits.push(format!("no per-composable names: {}", in_process_error.unwrap_or_default()));
            }
            _ => {}
        }
        Ok(Captured { pid, summary, started_ms, trace, in_process })
    }

    /// What it means that an app drew `frames` frames and wrote no Compose section: a limit, not a
    /// refusal, because a Compose app that only redraws (a ripple, on a runtime too old to write
    /// `AndroidOwner:draw`) looks the same. From Android 12 the system records every app's sections
    /// unless its manifest opts out (measured on an API 36 `user` image: a minified release
    /// build's are there). Before that a `user` image records only a debuggable app's, or one
    /// profileable by the shell (how we read AOSP's `ActivityThread`; not measured, #731).
    fn no_sections(&self, frames: u32) -> String {
        let prop =
            |name: &str| self.shell(&format!("getprop {name}"), self.deadlines.query).map(|v| v.trim().to_owned()).unwrap_or_default();
        let old_user_build = prop("ro.debuggable") != "1" && prop("ro.build.version.sdk").parse::<u32>().is_ok_and(|sdk| sdk < 31);
        let dropped = if old_user_build {
            ", or it is a release build whose sections this user image (older than Android 12) drops: they are recorded for a \
             debuggable build and for one with <profileable android:shell=\"true\"/>"
        } else {
            ""
        };
        format!(
            "the app drew {frames} frames and wrote no Compose trace section: it doesn't draw with Compose, or nothing in its \
             Compose UI changed in the window{dropped}"
        )
    }

    /// `am broadcast` of `action` to `package`'s `receiver`, with `extras` (already quoted).
    fn tracer_broadcast(&self, action: &str, package: &str, receiver: &str, extras: &str) -> Result<String, String> {
        self.shell(&format!("am broadcast -a {action}{extras} -n {package}/{receiver}"), self.deadlines.start)
    }

    /// Turns on whichever per-composable tracer the app has.
    fn start_names(&self, package: &str, tracing_lib: Option<&Path>, tracing_root: Option<&Path>) -> Names {
        // A copy an earlier run left would be read as this run's.
        let _ = self.shell(&format!("rm -rf {}", in_process_dir(package)), self.deadlines.query);
        match self.tracer_broadcast(sections::WIRE_START, package, sections::WIRE_RECEIVER, "").map(|out| sections::parse_broadcast(&out)) {
            Ok(Some(b)) if b.result == 1 => {
                // State reads and writes, for `causes`. Without them the nodes still come, with no cause.
                let _ = self.tracer_broadcast(sections::CAUSES_START, package, sections::CAUSES_RECEIVER, "");
                // What the app's trace already holds (earlier windows of this process) is skipped on the read.
                let _ = self.tracer_broadcast(sections::WIRE_FLUSH, package, sections::WIRE_RECEIVER, "");
                let before = self.own_trace_sizes(package);
                let _ = self.shell(&format!("rm -rf {}", in_process_dir(package)), self.deadlines.query);
                return Names::InProcess { before };
            }
            Ok(Some(b)) if b.result != 0 => {
                return Names::None(format!(
                    "no per-composable names: the app's tracer answered {} to the start request (it starts with the app: \
                     relaunch it and measure again)",
                    b.result
                ));
            }
            _ => {}
        }
        let handshake = |extras: &str| match self.tracer_broadcast(sections::SDK_ENABLE, package, sections::SDK_RECEIVER, extras) {
            Ok(out) => sections::sdk_handshake(&out),
            Err(e) => SdkHandshake::Failed(e),
        };
        match handshake("") {
            SdkHandshake::Enabled => Names::Sdk,
            SdkHandshake::NotBundled => Names::None(
                "no per-composable names: the app doesn't bundle androidx.compose.runtime:runtime-tracing (updates counts \
                 recomposed compositions)"
                    .into(),
            ),
            SdkHandshake::BinaryMissing { version } => match self.push_tracing_lib(package, tracing_lib, tracing_root, &version) {
                Ok(path) => match handshake(&format!(" --es path {}", shell_quote(&path))) {
                    SdkHandshake::Enabled => Names::Sdk,
                    other => Names::None(format!(
                        "no per-composable names: the pushed libtracing_perfetto.so wasn't accepted ({other:?}); the app needs version {version}"
                    )),
                },
                Err(why) => Names::None(format!(
                    "no per-composable names: the app bundles runtime-tracing without its native library, and {why}. Fetch \
                     libtracing_perfetto.so {version} with `emu -provision-tracing {version}`, or give it \
                     (androidx.tracing:tracing-perfetto-binary's jni/<abi>/) in SIMEE_TRACING_PERFETTO"
                )),
            },
            SdkHandshake::Failed(why) => Names::None(format!("no per-composable names: the app's tracing handshake failed ({why})")),
        }
    }

    /// Pushes the tracing library for the device's ABI where the app may read it; its device path.
    fn push_tracing_lib(
        &self,
        package: &str,
        tracing_lib: Option<&Path>,
        tracing_root: Option<&Path>,
        version: &str,
    ) -> Result<String, String> {
        // The version is the app's answer: it names a directory only when it is a plain version.
        let kept = tracing_root.filter(|_| is_version(version)).map(|root| root.join(version)).filter(|dir| dir.is_dir());
        let given = tracing_lib.or(kept.as_deref()).ok_or("none was given and none was fetched")?;
        let file: PathBuf = if given.is_dir() {
            let abi = self
                .shell("getprop ro.product.cpu.abi", self.deadlines.query)
                .map_err(|e| format!("the device's ABI couldn't be read ({e})"))?;
            given.join(abi.trim()).join("libtracing_perfetto.so")
        } else {
            given.to_path_buf()
        };
        if !file.is_file() {
            return Err(format!("{} isn't a file", file.display()));
        }
        // The app's media directory: the shell may write it and the app may read it, on every build.
        let dir = format!("/sdcard/Android/media/{package}");
        let target = format!("{dir}/libtracing_perfetto.so");
        self.shell(&format!("mkdir -p {dir}"), self.deadlines.query).map_err(|e| format!("its directory couldn't be made ({e})"))?;
        match self.run(&["push", &file.to_string_lossy(), &target], self.deadlines.install) {
            Ok((true, _)) => Ok(target),
            Ok((false, text)) => Err(failure("pushing it", &text)),
            Err(e) => Err(e),
        }
    }

    /// Runs `perfetto` with `config` for `window`; its trace.
    fn perfetto(&self, config: &str, window: Duration) -> Result<Vec<u8>, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // perfetto's messages go to a file of this call's own: its stdout is the trace.
        let log = format!("/data/local/tmp/simee-compose-trace-{}-{}.log", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let script = format!("echo {} | perfetto -c - --txt -o - 2>{log}{END_MARK}", shell_quote(&config.replace('\n', " ")));
        let what = format!("adb -s {} exec-out perfetto", self.serial);
        let limit = window.checked_add(SLACK).ok_or("the window is too long")?;
        let ran =
            capture(Command::new(self.binary()?).args(["-s", &self.serial, "exec-out", &script]), None, limit, [MAX_TRACE, 1 << 16], &what);
        let said = self.shell(&format!("cat {log}; rm -f {log}"), self.deadlines.query).unwrap_or_default();
        let ran = ran?;
        if ran.timed_out {
            return Err(format!("`{what}` ran {limit:?} without finishing; stopped it"));
        }
        if ran.truncated {
            return Err(format!("the trace passed {} MB; measure a shorter window", MAX_TRACE >> 20));
        }
        let trace = whole_output(ran.stdout, &what)?;
        if trace.is_empty() {
            let why = [said.as_str(), &String::from_utf8_lossy(&ran.stderr)]
                .iter()
                .flat_map(|t| t.lines())
                .rfind(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("no output")
                .to_owned();
            return Err(format!("perfetto wrote no trace: {why}"));
        }
        Ok(trace)
    }

    /// The flushed copies of the app's own trace files: each one's name and size.
    fn own_trace_sizes(&self, package: &str) -> Vec<(String, u64)> {
        let listed = self.shell(&format!("stat -c '%n %s' {}/*.perfetto-trace", in_process_dir(package)), self.deadlines.query);
        parse_sizes(&listed.unwrap_or_default())
    }

    /// Flushes the app's own trace, reads what the copies gained since `before`, stops the tracer
    /// and removes the copies.
    fn finish_in_process(&self, package: &str, before: &[(String, u64)]) -> Result<Vec<u8>, String> {
        let flushed = self.tracer_broadcast(sections::WIRE_FLUSH, package, sections::WIRE_RECEIVER, "");
        let dir = in_process_dir(package);
        let what = format!("adb -s {} exec-out tail -c {dir}/*.perfetto-trace", self.serial);
        let read = flushed.and_then(|out| match sections::parse_broadcast(&out) {
            Some(b) if b.result == 2 => {
                // The files are traces of the same protobuf message, and a flush ends on a whole
                // packet: one file's tail after another's is one trace.
                let tails: Vec<String> = self
                    .own_trace_sizes(package)
                    .iter()
                    .map(|(name, size)| {
                        let skip = before.iter().find(|(n, _)| n == name).map_or(0, |(_, s)| *s);
                        format!("tail -c +{} {dir}/{name}", if skip <= *size { skip + 1 } else { 1 })
                    })
                    .collect();
                if tails.is_empty() {
                    return Err("the app's tracer flushed no trace".into());
                }
                capture(
                    Command::new(self.binary()?).args(["-s", &self.serial, "exec-out", &(tails.join("; ") + END_MARK)]),
                    None,
                    self.deadlines.install,
                    [MAX_TRACE, 1 << 16],
                    &what,
                )
            }
            Some(b) => Err(format!("the app's tracer answered {} to the flush request", b.result)),
            None => Err(failure("the flush broadcast", &out)),
        });
        let _ = self.tracer_broadcast(sections::WIRE_STOP, package, sections::WIRE_RECEIVER, "");
        let _ = self.tracer_broadcast(sections::CAUSES_STOP, package, sections::CAUSES_RECEIVER, "");
        let _ = self.shell(&format!("rm -rf {dir}"), self.deadlines.query);
        let read = read?;
        if read.timed_out || read.truncated {
            return Err("the app's own trace was too large to read".into());
        }
        let trace = whole_output(read.stdout, &what)?;
        if trace.is_empty() {
            return Err("the app's tracer wrote nothing in the window".into());
        }
        Ok(trace)
    }
}

/// `stat -c '%n %s'`'s lines as file names (without their directory) and sizes. A name with
/// anything but letters, digits, `.`, `_` and `-` is left out: it goes into a shell command.
fn parse_sizes(listed: &str) -> Vec<(String, u64)> {
    listed
        .lines()
        .filter_map(|line| {
            let (path, size) = line.trim().rsplit_once(' ')?;
            let name = path.rsplit('/').next()?;
            let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
            plain.then_some((name.to_owned(), size.parse().ok()?))
        })
        .collect()
}

/// Where androidx.tracing 2 copies an app's traces on a flush.
fn in_process_dir(package: &str) -> String {
    format!("/sdcard/Android/media/{package}/perfetto_traces")
}

#[cfg(all(test, unix))]
mod tests;

/// Whether `version` is a plain library version (`1.0.1`, `1.0.0-rc01`) and so safe to use as a
/// directory name.
fn is_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 32
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}
