//! Running `xctrace` (Instruments' command line) with a deadline: a recording on one process of
//! one device, and the export of its tables. `sim_trace::xctrace` has the arguments, the pairs it
//! refuses and the parser; this file only starts the tool and reads what it wrote.
//!
//! Every run has a deadline, because a recording that never finishes saving is a known failure
//! (Xcode 26.6 on an iOS 26.5 simulator; and one of three host recordings with Xcode 27.2 was still
//! "Stopping recording" after 170 s). Past it the tool's process group is killed and the call
//! fails saying so. `ui_updates`' source `instruments` records with [`Xctrace::record`]; an
//! on-demand trace (#668, `trace.rs`) is a [`Recording`], which its caller ends.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sim_trace::agtrace::Summary;
use sim_trace::xctrace::{self, SWIFTUI_GROUPS, SWIFTUI_TEMPLATE, SWIFTUI_UPDATES, Version};

use crate::memtools;
use crate::perf::RawTrace;

/// How long `xctrace version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a recording may take to stop and save after its time limit. Saving took 55 to 65 s for
/// a host-wide 5 s recording on a loaded host; one process of a simulator is far less.
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long one table's export may take (2 to 3 s for a 186 MB trace).
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);

/// What an Instruments recording can't see.
pub const LIMITS: &[&str] = &[
    "skips: SwiftUI doesn't count the bodies it decided not to evaluate",
    "frames: the recording has update groups, not the frames the app drew",
    "a view made before the recording began is named from its graph node, without its module",
    "no source locations: the export has type names only",
];

/// How `xctrace` is started: the program and the arguments before its subcommand
/// (`/usr/bin/xcrun xctrace`; a test's stand-in).
#[derive(Clone, Debug)]
pub struct Xctrace {
    pub program: String,
    pub prefix: Vec<String>,
}

impl Default for Xctrace {
    fn default() -> Self {
        Self { program: sim_apple_tooling::xcode_host::xcrun_program().to_string_lossy().into_owned(), prefix: vec!["xctrace".into()] }
    }
}

impl Xctrace {
    fn run(&self, args: &[String], deadline: Duration) -> Result<memtools::Output, String> {
        let all: Vec<String> = self.prefix.iter().chain(args).cloned().collect();
        memtools::run(&self.program, &all, deadline)
            .map_err(|e| e.replace(&self.program, "xctrace").replace(" (give a longer timeout_s)", ""))
    }

    /// The selected Xcode's version; `None` when the tool can't say (no Xcode, a license prompt).
    pub fn version(&self) -> Option<Version> {
        let out = self.run(&["version".to_owned()], VERSION_TIMEOUT).ok()?;
        xctrace::version(&out.stdout).or_else(|| xctrace::version(&out.stderr))
    }

    /// Records `template` on `pid` of the device `udid` for `seconds` into `output`.
    pub fn record(&self, template: &str, udid: &str, pid: i32, seconds: u64, output: &Path) -> Result<(), String> {
        let args = xctrace::record_args(template, udid, pid, seconds, &output.display().to_string());
        let out = self.run(&args, Duration::from_secs(seconds) + SAVE_TIMEOUT).map_err(|e| {
            if e.contains("didn't finish within") {
                format!(
                    "xctrace didn't finish saving the recording within {} s of its {seconds} s time limit and was stopped: \
                     this Xcode can't record this device (source `trace` doesn't use xctrace)",
                    SAVE_TIMEOUT.as_secs()
                )
            } else {
                e
            }
        })?;
        if out.code != Some(0) || !output.exists() {
            return Err(format!("xctrace record failed ({}): {}", code(out.code), said(&out)));
        }
        Ok(())
    }

    /// Whether `error` is [`Xctrace::export_bounded`]'s refusal of an export over its cap.
    pub fn is_over_cap(error: &str) -> bool {
        error.contains(OVER_CAP)
    }

    /// Exports the table `schema` of `trace` and returns the XML.
    pub fn export(&self, trace: &Path, schema: &str) -> Result<String, String> {
        self.export_bounded(trace, schema, u64::MAX)
    }

    /// [`Xctrace::export`], refusing an export over `max_bytes` before it is read into memory.
    pub fn export_bounded(&self, trace: &Path, schema: &str, max_bytes: u64) -> Result<String, String> {
        self.export_to(trace, schema, |xml| {
            let len = std::fs::metadata(xml).map_err(|e| e.to_string())?.len();
            if len > max_bytes {
                return Err(format!("xctrace's export of `{schema}` is {} MiB, over the {} MiB {OVER_CAP}", len >> 20, max_bytes >> 20));
            }
            std::fs::read_to_string(xml).map_err(|e| format!("xctrace's export of `{schema}`: {e}"))
        })
    }

    /// Exports the table `schema` of `trace` to a file, hands it to `read` and removes it. The file
    /// has a name of its own, so two reads of one recording don't share it.
    pub fn export_to<T>(&self, trace: &Path, schema: &str, read: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let xml = trace.with_extension(format!("{schema}.{}-{n}.xml", std::process::id()));
        let args = xctrace::export_args(&trace.display().to_string(), schema, &xml.display().to_string());
        let answer = self.run(&args, EXPORT_TIMEOUT).and_then(|out| match out.code {
            Some(0) if xml.is_file() => read(&xml),
            _ => Err(format!("xctrace export of `{schema}` failed ({}): {}", code(out.code), said(&out))),
        });
        let _ = std::fs::remove_file(&xml);
        answer
    }

    /// Starts a recording with `args` ([`xctrace::template_record_args`]) that ends by itself after
    /// `limit`, and returns once `xctrace` says it records. What it prints goes to `log`.
    /// `canceled` is asked while it starts: a canceled or failed start leaves no `xctrace`.
    pub fn start(&self, args: &[String], limit: Duration, log: &Path, canceled: &dyn Fn() -> bool) -> Result<Recording, String> {
        let file = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
        let errors = file.try_clone().map_err(|e| format!("{}: {e}", log.display()))?;
        let mut command = Command::new(&self.program);
        command.args(&self.prefix).args(args).stdin(Stdio::null()).stdout(file).stderr(errors);
        let (child, group) = crate::procgroup::spawn(&mut command).map_err(|e| format!("starting xctrace: {e}"))?;
        let mut recording = Recording { child, group, log: log.to_owned(), ends: Instant::now() + limit, exited: None };
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let printed = recording.printed();
            if ["Ctrl-C to stop", "Starting recording"].iter().any(|t| printed.contains(t)) {
                recording.ends = Instant::now() + limit;
                return Ok(recording);
            }
            if let Some(status) = recording.poll()? {
                return Err(format!("xctrace record failed ({}): {}", code(status.code()), last_line(&printed)));
            }
            if canceled() {
                return Err("the trace was canceled while xctrace was starting".into());
            }
            if Instant::now() > deadline {
                return Err(format!("xctrace didn't start recording within {} s: {}", START_TIMEOUT.as_secs(), last_line(&printed)));
            }
            sleep(POLL);
        }
    }
}

/// How long `xctrace` may take from its start to recording: AutoMobile's.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);

/// A recording under way. Dropping it kills `xctrace` (its own process group, by the id it was
/// started with) and waits for it, so none is left whichever way a trace ends.
#[derive(Debug)]
pub struct Recording {
    child: Child,
    group: crate::procgroup::Group,
    log: PathBuf,
    /// When its own time limit ends it.
    ends: Instant,
    exited: Option<std::process::ExitStatus>,
}

impl Recording {
    fn poll(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        if self.exited.is_none() {
            self.exited = self.child.try_wait().map_err(|e| format!("waiting for xctrace: {e}"))?;
        }
        Ok(self.exited)
    }

    fn printed(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(&self.log).unwrap_or_default()).into_owned()
    }

    /// Ends the recording, waits until it is saved as `output`, and answers what `xctrace`
    /// complained of when it saved a trace and still exited with an error.
    pub fn finish(mut self, output: &Path, canceled: &dyn Fn() -> bool) -> Result<Option<String>, String> {
        // One about to end by itself isn't interrupted: a second stop while it saves would lose it.
        if self.poll()?.is_none() && Instant::now() + Duration::from_secs(1) < self.ends {
            self.group.interrupt();
        }
        let deadline = Instant::now().max(self.ends) + SAVE_TIMEOUT;
        let status = loop {
            if let Some(status) = self.poll()? {
                break status;
            }
            if canceled() {
                return Err("the trace was canceled while xctrace was saving it".into());
            }
            if Instant::now() > deadline {
                return Err(format!("xctrace didn't finish saving the trace within {} s and was stopped", SAVE_TIMEOUT.as_secs()));
            }
            sleep(POLL);
        };
        let printed = self.printed();
        match (status.success(), output.exists()) {
            (true, true) => Ok(None),
            (false, true) => Ok(Some(format!("xctrace ended with an error ({}): {}", code(status.code()), last_line(&printed)))),
            (_, false) => Err(format!("xctrace saved no trace ({}): {}", code(status.code()), last_line(&printed))),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // A reaped leader's id may be another group's by now.
        if self.exited.is_none() {
            self.group.kill();
            let _ = self.child.wait();
        }
    }
}

/// The end of the message that refuses an export over the cap.
const OVER_CAP: &str = "a query reads";

fn code(code: Option<i32>) -> String {
    code.map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}"))
}

fn last_line(text: &str) -> &str {
    text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no output")
}

/// The tool's last line of complaint.
fn said(out: &memtools::Output) -> &str {
    last_line(if out.stderr.trim().is_empty() { &out.stdout } else { &out.stderr })
}

/// Where a recording is kept while it is read: a new directory under the host's temporary one.
pub fn scratch(pid: i32) -> Result<PathBuf, String> {
    let mut nonce = [0u8; 4];
    sim_core::entropy::fill(&mut nonce).map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir().join(format!("simee-xctrace-{pid}-{:08x}", u32::from_le_bytes(nonce)));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Records the SwiftUI template on `pid` for `seconds` and sums its view body evaluations. The
/// recording is removed afterwards or, with `keep`, handed back (with its scratch directory) to be
/// kept with the window's record.
pub fn swiftui(tool: &Xctrace, udid: &str, pid: i32, seconds: u64, keep: bool) -> Result<(Summary, Option<RawTrace>), String> {
    let dir = scratch(pid)?;
    let trace = dir.join("swiftui.trace");
    // Removes the scratch directory on every path, unless handed back.
    let raw = RawTrace::new(trace.clone(), dir);
    let read = (|| {
        tool.record(SWIFTUI_TEMPLATE, udid, pid, seconds, &trace)?;
        let updates = xctrace::table(&tool.export(&trace, SWIFTUI_UPDATES)?, SWIFTUI_UPDATES)?;
        // The groups only make the passes; a trace without them still has its updates.
        let groups = tool.export(&trace, SWIFTUI_GROUPS).ok().and_then(|xml| xctrace::table(&xml, SWIFTUI_GROUPS).ok());
        xctrace::swiftui_summary(&updates, groups.as_ref(), Some(i64::from(pid)))
    })()?;
    Ok((read, keep.then_some(raw)))
}

#[cfg(all(test, unix))]
mod tests {
    use sim_android::testing::write_script;

    use super::*;

    const UPDATES: &str = include_str!("../../sim-trace/testdata/xctrace-swiftui-updates-xcode27.2.xml");
    const GROUPS: &str = include_str!("../../sim-trace/testdata/xctrace-swiftui-update-groups-xcode27.2.xml");

    /// A stand-in `xctrace`: a shell script that answers `version`, `record` and `export` as
    /// `behavior` says, and logs its arguments.
    struct Fake {
        dir: sim_core::scratch::Scratch,
    }

    impl Fake {
        fn new(name: &str, behavior: &str) -> Self {
            let dir = sim_core::scratch::Scratch::new(&format!("simee-fake-xctrace-{name}"));
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join("updates.xml"), UPDATES).expect("fixture");
            std::fs::write(dir.join("groups.xml"), GROUPS).expect("fixture");
            let script = format!(
                r#"here="{here}"
echo "$*" >> "$here/calls.log"
out=""; schema=""; prev=""
for a in "$@"; do
  case "$prev" in --output) out="$a" ;; --xpath) schema="$a" ;; esac
  prev="$a"
done
case "$1" in
  version) echo "xctrace version 27.2 (27B52)" ;;
  record)
    {behavior}
    mkdir -p "$out"; echo "Output file saved as: $out" ;;
  export)
    case "$schema" in
      *swiftui-updates*) cp "$here/updates.xml" "$out" ;;
      *swiftui-update-groups*) cp "$here/groups.xml" "$out" ;;
      *) echo "no such table" >&2; exit 2 ;;
    esac ;;
esac
"#,
                here = dir.display()
            );
            write_script(&dir.join("xctrace"), &script);
            Self { dir }
        }

        fn tool(&self) -> Xctrace {
            Xctrace { program: self.dir.join("xctrace").display().to_string(), prefix: Vec::new() }
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect()
        }
    }

    #[test]
    fn the_fake_is_written_by_write_script() {
        let fake = Fake::new("probe", "");
        let text = std::fs::read_to_string(fake.dir.join("xctrace")).expect("script");
        assert!(text.contains("SIMEE_FAKE_PROBE"), "no probe guard: {text}");
        assert_eq!(text.matches("#!/bin/sh").count(), 1, "one shebang: {text}");
    }

    #[test]
    fn records_exports_and_sums_then_removes_the_recording() {
        let fake = Fake::new("ok", "");
        let tool = fake.tool();
        assert_eq!(tool.version(), Some(Version { major: 27, minor: 2 }));
        // The fixture's process is pid 780.
        let (summary, raw) = swiftui(&tool, "UDID-1", 780, 2, false).expect("summary");
        assert!(raw.is_none());
        assert_eq!((summary.updates, summary.passes), (6, 1));
        assert_eq!(summary.views[0].name, "MainView");
        let calls = fake.calls();
        assert_eq!(calls[0], "version");
        assert!(calls[1].starts_with("record --template SwiftUI --device UDID-1 --attach 780 --time-limit 2s --output "), "{}", calls[1]);
        assert!(calls[1].ends_with("/swiftui.trace --no-prompt"), "{}", calls[1]);
        assert!(calls[2].contains("table[@schema=\"swiftui-updates\"]") && calls[3].contains("table[@schema=\"swiftui-update-groups\"]"));
        let trace = calls[1].split(' ').nth(10).expect("output path");
        assert!(!Path::new(trace).exists() && !Path::new(trace).parent().expect("dir").exists(), "{trace} is left");
    }

    /// With `keep`, the recording (a bundle) is handed back and kept with the window's record, and
    /// its scratch directory goes once it is.
    #[test]
    fn a_kept_recording_moves_into_the_record() {
        let fake = Fake::new("keep", "");
        let (summary, raw) = swiftui(&fake.tool(), "UDID-1", 780, 2, true).expect("summary");
        let calls = fake.calls();
        let record = calls.iter().find(|c| c.starts_with("record ")).expect("recorded");
        let trace = record.split(' ').nth(10).expect("output path").to_owned();
        let scratch = Path::new(&trace).parent().expect("dir").to_owned();
        assert!(Path::new(&trace).is_dir(), "{trace}");
        let root = sim_core::scratch::Scratch::new("simee-xctrace-keep-store");
        let store = sim_core::perf::store::Store::new(&root);
        let mut r = crate::ui_trace::result("instruments", "a", &summary, 2000.0, 3, LIMITS);
        let now = sim_core::perf::store::wall_ms();
        crate::ui_trace::keep(Ok(store.clone()), "UDID-1", "xctrace", (now - 3000, now), raw, &mut r);
        let kept = Path::new(r["trace_file"].as_str().expect("trace_file")).to_owned();
        assert!(kept.is_dir() && kept.ends_with("ui_updates.trace"), "{}", kept.display());
        assert!(!scratch.exists(), "{} is left", scratch.display());
        let m = store.records().get(r["record"].as_str().expect("record")).expect("index").expect("listed");
        assert_eq!(m.summary["trace_file"], serde_json::json!("ui_updates.trace"));
    }

    #[test]
    fn a_failed_recording_says_what_xctrace_said() {
        let fake = Fake::new("refused", "echo 'No devices found matching: UDID-1' >&2; exit 1");
        let e = swiftui(&fake.tool(), "UDID-1", 780, 1, true).expect_err("refused");
        assert_eq!(e, "xctrace record failed (exit 1): No devices found matching: UDID-1");
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn a_recording_that_never_saves_is_stopped_at_the_deadline() {
        // `exec`: the stand-in itself sleeps, so stopping it closes its pipes on a host where only
        // the child, not its process group, is killed (anything but macOS).
        let fake = Fake::new("hang", "exec sleep 30");
        let tool = fake.tool();
        // The deadline itself, without waiting three minutes for it.
        let args = xctrace::record_args(SWIFTUI_TEMPLATE, "UDID-1", 1, 1, "/nonexistent/x.trace");
        let began = std::time::Instant::now();
        let e = tool.run(&args, Duration::from_millis(200)).expect_err("deadline");
        assert!(e.contains("xctrace didn't finish within 0.2 s and was stopped"), "{e}");
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_missing_tool_has_no_version_and_a_missing_table_is_named() {
        let none = Xctrace { program: "/nonexistent/xcrun".into(), prefix: vec!["xctrace".into()] };
        assert_eq!(none.version(), None);
        let fake = Fake::new("table", "");
        let dir = scratch(1).expect("scratch");
        let e = fake.tool().export(&dir.join("x.trace"), "time-profile").expect_err("no table");
        assert_eq!(e, "xctrace export of `time-profile` failed (exit 2): no such table");
        let _ = std::fs::remove_dir_all(dir);
    }
}
