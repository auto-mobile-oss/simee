//! `host_app` for iOS (experimental, docs/design/host-app-ios.md): which iOS versions it was walked on, whether an app is one
//! it can run, what the run's three processes may do, and what the app's process wrote.
//!
//! `sim-hostapp` starts the processes; its native half does the steps ([`crate::host_app::Step`]) and appends one JSON object
//! per line to a results file. The launcher, which the app can't touch, says how the run ended in a file of its own ([`End`]).

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::host_app::{Step, StoodIn};
use crate::host_test::Ending;
use sim_core::a11y::{A11yNode, FlatNode, Role, ios_ax};
use sim_core::apple_runtime::Runtime;
use sim_core::platform::AppleOs;

/// The iOS versions that `host_app` was walked on, screen by screen beside a simulator, as (version, build). The one list:
/// the check, the messages and the docs read it.
pub const WALKED: &[(&str, &str)] = &[("27.2", "24B8117"), ("26.5", "23F77")];

/// The one device so far: an iPhone 17 Pro's screen in pixels, and its pixels per point (`native/steps.m` has the same).
pub const SCREEN: ios_ax::Screen = ios_ax::Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
pub const MODEL: &str = "iPhone 17 Pro";

/// The walked versions, for a message: `27.2 (24B8117) and 26.5 (23F77)`.
pub fn walked() -> String {
    WALKED.iter().map(|(v, b)| format!("{v} ({b})")).collect::<Vec<_>>().join(" and ")
}

fn is_walked(r: &Runtime) -> bool {
    WALKED.contains(&(r.version.as_str(), r.build.as_str()))
}

/// The runtime of a run, from the installed ones: the newest of `wanted`'s version (or build), else the newest walked one.
/// One that wasn't walked is refused unless `force`, which lifts this check and nothing else.
pub fn choose<'a>(installed: &'a [Runtime], wanted: Option<&str>, force: bool) -> Result<&'a Runtime, String> {
    let ios = || installed.iter().filter(|r| r.os == Some(AppleOs::Ios) && r.state == "Ready" && !r.device_specific());
    let have = || match ios().map(Runtime::label).collect::<Vec<_>>() {
        all if all.is_empty() => "no iOS simulator runtime is installed".to_owned(),
        all => format!("installed: {}", all.join(", ")),
    };
    let wanted = wanted.map(|w| w.trim().trim_start_matches("iOS").trim());
    // `installed` is in order of version and build: the last is the newest.
    let found = match wanted {
        Some(w) => ios().rfind(|r| r.version == w || r.build == w),
        None => ios().rfind(|r| is_walked(r)).or_else(|| ios().next_back().filter(|_| force)),
    };
    match (found, wanted) {
        (Some(r), _) if force || is_walked(r) => Ok(r),
        (Some(r), _) => Err(format!(
            "host_app hasn't been walked on {}, only on iOS {}: use one of those, or `force: true` (--force) to try, where screens may be wrong or missing. {}",
            r.label(),
            walked(),
            have()
        )),
        (None, Some(w)) => Err(format!("iOS {w} isn't installed; {}", have())),
        (None, None) => {
            Err(format!("host_app was walked on iOS {}, and none of these is installed; {}. `host_app_setup` gets one", walked(), have()))
        }
    }
}

/// What an app's `Info.plist` says that a run needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub id: String,
    /// The program's file name in the bundle.
    pub executable: String,
}

/// Reads an `Info.plist` (as JSON) for a run on iOS `version`.
pub fn bundle(info: &Value, version: &str) -> Result<Bundle, String> {
    let text = |k: &str| info[k].as_str().filter(|s| !s.is_empty());
    let id = text("CFBundleIdentifier").ok_or("its Info.plist has no CFBundleIdentifier")?;
    let executable = text("CFBundleExecutable").ok_or("its Info.plist has no CFBundleExecutable")?;
    if executable.contains('/') || executable.starts_with('.') {
        return Err(format!("its Info.plist names `{executable}` as its program, which isn't a file name"));
    }
    let of = sim_core::apple_runtime::version_of;
    if let Some(least) = text("MinimumOSVersion")
        && let (Some(a), Some(b)) = (of(least), of(version))
        && a > b
    {
        return Err(format!("it needs iOS {least} or newer, and this run is on iOS {version}"));
    }
    Ok(Bundle { id: id.to_owned(), executable: executable.to_owned() })
}

const ARM64: u32 = 0x0100_000c;
const LC_BUILD_VERSION: u32 = 0x32;
const IOS: u32 = 2;
const IOS_SIMULATOR: u32 = 7;

/// Whether `program`, the start of a Mach-O file (its headers; 1 MiB is plenty), is built for the simulator on Apple silicon.
/// Only that can run here, so no app from the App Store or for a phone does.
pub fn built_for_simulator(program: &[u8]) -> Result<(), String> {
    let word = |at: usize, big: bool| {
        let b: [u8; 4] = program.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    };
    let slice = match word(0, true) {
        // Several architectures: a big-endian table of (type, subtype, offset, size, alignment).
        Some(0xcafe_babe) => {
            let count = word(4, true).unwrap_or(0).min(64) as usize;
            (0..count)
                .find(|i| word(8 + i * 20, true) == Some(ARM64))
                .and_then(|i| word(8 + i * 20 + 8, true))
                .ok_or("it isn't built for Apple silicon (arm64)")? as usize
        }
        _ => 0,
    };
    let at = |offset: usize| word(slice.checked_add(offset)?, false);
    if at(0) != Some(0xfeed_facf) {
        return Err("its program isn't a 64-bit Mach-O file".into());
    }
    if at(4) != Some(ARM64) {
        return Err("it isn't built for Apple silicon (arm64)".into());
    }
    let mut command = 32;
    for _ in 0..at(16).unwrap_or(0).min(10_000) {
        let (Some(kind), Some(size)) = (at(command), at(command + 4)) else { break };
        if kind == LC_BUILD_VERSION {
            return match at(command + 8) {
                Some(IOS_SIMULATOR) => Ok(()),
                Some(IOS) => Err("it is built for a device: build it for the simulator (-sdk iphonesimulator)".into()),
                other => Err(format!("it is built for another platform ({}), not for the iOS simulator", other.unwrap_or(0))),
            };
        }
        // A command is at least its two words; less would never move on.
        command += (size as usize).max(8);
    }
    Err("its program doesn't say what platform it is built for, as one for a simulator on Apple silicon does".into())
}

/// The paths a run's processes get. All are absolute and have no links in them: the kernel compares them as they are.
#[derive(Clone, Copy, Debug)]
pub struct Paths<'a> {
    /// The runtime's `RuntimeRoot`.
    pub runtime: &'a Path,
    /// The directory of its shared library cache.
    pub shared_cache: &'a Path,
    /// The device types' directory, for the model's description.
    pub device_types: &'a Path,
    /// The `.app`.
    pub app: &'a Path,
    /// Its program.
    pub program: &'a Path,
    /// The library put into the app, and the one put into the shader compiler.
    pub library: &'a Path,
    pub compiler_library: &'a Path,
    /// The library put into the runtime's trustd, and trustd's own folder.
    pub trust_library: &'a Path,
    pub trust_home: &'a Path,
    /// The run's folder, the app's home: the only place it writes.
    pub run: &'a Path,
    /// The shader compiler's own folder.
    pub compiler_tmp: &'a Path,
    /// Where the GPU service keeps its compiled shaders.
    pub shader_cache: &'a Path,
}

/// `rest` in `dir`, with the Mac's separator whatever this is built for: the paths are for programs on a Mac.
fn under(dir: &Path, rest: &str) -> std::path::PathBuf {
    format!("{}/{rest}", dir.display()).into()
}

impl Paths<'_> {
    /// The runtime's certificate checker.
    pub fn trustd(&self) -> std::path::PathBuf {
        under(self.runtime, "usr/libexec/trustd")
    }

    /// The runtime's shader compiler.
    pub fn compiler(&self) -> std::path::PathBuf {
        under(self.runtime, "System/Library/Frameworks/Metal.framework/XPCServices/MTLCompilerService.xpc/MTLCompilerService")
    }
}

/// What each of a run's processes may do, in `sandbox_init`'s language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profiles {
    pub app: String,
    pub compiler: String,
    pub trustd: String,
    pub gpu: String,
}

/// What all three get: the system's own files, and nothing of the user's. Each stays in the run's process group, which is how a run
/// is ended.
///
/// The list of the Mac's other processes is refused. What they were started with isn't: macOS has no rule for it (docs/host-app.md,
/// "The sandbox on iOS").
const BASE: &str = r#"(version 1)
(deny default)
(import "system.sb")
(deny network*)
(deny syscall-unix (syscall-number SYS_setpgid SYS_setsid))
(allow signal (target self))
(deny process-info*)
(allow process-info* (target self))
(allow sysctl-read)
(deny sysctl-read (sysctl-name-prefix "kern.proc.all") (sysctl-name-prefix "kern.proc.uid") (sysctl-name-prefix "kern.proc.ruid"))
(allow file-read* (literal "/") (literal "/private/etc/localtime") (subpath "/usr/lib") (subpath "/usr/share") (subpath "/System/Library"))
(allow file-read-metadata)
(allow file-write* (literal "/dev/null"))
"#;

/// What `network: true` adds: connections, names looked up over them, and an app's own local server. No services of the Mac.
const NETWORK: &str = "(system-network)\n(allow necp-client-open)\n(allow system-necp-client-action)\n(allow network* (remote ip) (local ip))\n(allow file-read* (literal \"/private/etc/hosts\") (literal \"/private/etc/resolv.conf\") (subpath \"/private/etc/ssl\"))\n(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n";

fn quoted(path: &Path) -> Result<String, String> {
    let text = path.to_str().filter(|t| !t.chars().any(char::is_control));
    let text = text.ok_or_else(|| format!("the app can't be confined: its profile can't name {}", path.display()))?;
    Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// What an unconfined run without the network is held by: nothing else.
pub const OFFLINE: &str = "(version 1)\n(allow default)\n(deny network*)\n";

/// The launcher's MODE: how much of the sandbox a run has.
pub fn launch_mode(sandbox: bool, network: bool) -> &'static str {
    match (sandbox, network) {
        (true, false) => "0",
        (true, true) => "1",
        (false, true) => "open",
        (false, false) => "offline",
    }
}

/// The sandbox's profiles. A run without one is its caller's choice ([`launch_mode`]).
pub fn profiles(p: &Paths<'_>, network: bool) -> Result<Profiles, String> {
    let runtime = format!("(allow file-read* (subpath {}) (subpath {}))\n", quoted(p.runtime)?, quoted(p.shared_cache)?);
    let becomes = |program: &Path| Ok::<_, String>(format!("(allow process-exec (literal {}))\n", quoted(program)?));
    let reads = |file: &Path| Ok::<_, String>(format!("(allow file-read* (literal {}))\n", quoted(file)?));
    let owns = |dir: &Path| Ok::<_, String>(format!("(allow file-read* file-write* (subpath {}))\n", quoted(dir)?));
    let app = [
        BASE.to_owned(),
        runtime.clone(),
        becomes(p.program)?,
        reads(p.library)?,
        format!("(allow file-read* (subpath {}) (subpath {}))\n", quoted(p.app)?, quoted(p.device_types)?),
        owns(p.run)?,
        if network { NETWORK.to_owned() } else { String::new() },
    ]
    .concat();
    // It asks which app a question comes from, and what device it runs on.
    let trustd = [
        BASE.to_owned(),
        runtime.clone(),
        becomes(&p.trustd())?,
        reads(p.trust_library)?,
        owns(p.trust_home)?,
        "(allow process-info-pidinfo)\n".to_owned(),
        format!("(allow file-read* (subpath {}) (subpath {}))\n", quoted(p.device_types)?, quoted(p.app)?),
        if network { NETWORK.to_owned() } else { String::new() },
    ]
    .concat();
    let compiler = [BASE.to_owned(), runtime, becomes(&p.compiler())?, reads(p.compiler_library)?, owns(p.compiler_tmp)?].concat();
    let gpu = [BASE, "(allow signal (target children))\n", &owns(p.shader_cache)?].concat();
    Ok(Profiles { app, compiler, trustd, gpu })
}

/// The app's whole environment: what CoreSimulator sets for a program it starts, with no device behind it, and the library.
pub fn environment(p: &Paths<'_>, version: &str, build: &str) -> Vec<(String, String)> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let run = path(p.run);
    let capabilities = under(p.device_types, &format!("{MODEL}.simdevicetype/Contents/Resources/capabilities.plist"));
    let set: [(&str, String); 26] = [
        ("DYLD_ROOT_PATH", path(p.runtime)),
        ("DYLD_SHARED_CACHE_DIR", path(p.shared_cache)),
        ("DYLD_INSERT_LIBRARIES", path(p.library)),
        ("SIMULATOR_ROOT", path(p.runtime)),
        ("IPHONE_SIMULATOR_ROOT", path(p.runtime)),
        ("HOME", run.clone()),
        ("CFFIXED_USER_HOME", run.clone()),
        ("TMPDIR", path(&under(p.run, "tmp"))),
        ("PATH", "/usr/bin:/bin".into()),
        ("SIMULATOR_SHARED_RESOURCES_DIRECTORY", run.clone()),
        ("IPHONE_SHARED_RESOURCES_DIRECTORY", run),
        ("SIMULATOR_CAPABILITIES", path(&capabilities)),
        ("SIMULATOR_DEVICE_NAME", "host".into()),
        ("SIMULATOR_UDID", "00000000-0000-0000-0000-000000000001".into()),
        ("SIMULATOR_MODEL_IDENTIFIER", "iPhone18,1".into()),
        ("SIMULATOR_PRODUCT_CLASS", "V53".into()),
        ("SIMULATOR_ARCHS", "arm64".into()),
        ("SIMULATOR_MAINSCREEN_WIDTH", SCREEN.width_px.to_string()),
        ("SIMULATOR_MAINSCREEN_HEIGHT", SCREEN.height_px.to_string()),
        ("SIMULATOR_MAINSCREEN_SCALE", format!("{:.6}", SCREEN.scale)),
        ("SIMULATOR_MAINSCREEN_PITCH", "460.000000".into()),
        ("SIMULATOR_RUNTIME_VERSION", version.into()),
        ("SIMULATOR_RUNTIME_BUILD_VERSION", build.into()),
        // Neither daemon is there to ask.
        ("CFNETWORK_DISABLE_NSURLSTORAGED_CACHE", "1".into()),
        ("__CFPREFERENCES_AVOID_DAEMON", "1".into()),
        ("XPC_SERVICES_UNAVAILABLE", "1".into()),
    ];
    set.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// Checks the steps an iOS app can do.
pub fn check_steps(steps: &[Step]) -> Result<(), String> {
    if steps.contains(&Step::Back) {
        return Err("`back` is for Android: iOS has no back button. Tap the one on the screen, or swipe from the left edge".into());
    }
    if steps.iter().any(|s| matches!(s, Step::Network { .. })) {
        return Err("`network` is for an Android app: host_app doesn't shape an iOS app's network yet (issue 6178)".into());
    }
    Ok(())
}

/// How the launcher says the run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Exit(i32),
    Signal(i32),
    /// macOS has no such function, class or framework.
    Unavailable(String),
    /// The sandbox didn't load or didn't hold, so the app wasn't started.
    Unconfined(String),
    Failed(String),
}

/// Reads the launcher's file; `None` when it ended before it could say.
pub fn end(text: &str) -> Option<End> {
    let (kind, rest) = text.lines().next()?.split_once(' ')?;
    Some(match kind {
        "exit" => End::Exit(rest.parse().ok()?),
        "signal" => End::Signal(rest.parse().ok()?),
        "unavailable" => End::Unavailable(rest.to_owned()),
        "unconfined" => End::Unconfined(rest.to_owned()),
        "failed" => End::Failed(rest.to_owned()),
        _ => return None,
    })
}

/// How the app came up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Started {
    pub pid: u32,
    pub bundle_id: String,
    pub ms: u64,
    pub stood_in: Vec<StoodIn>,
}

/// What a step did.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StepResult {
    pub ok: bool,
    pub ms: u64,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub error: Option<String>,
    /// Whether the screen stood still when the step was over. False: something kept moving for 3 s, such as a spinner.
    pub settled: bool,
    pub texts: Vec<String>,
    /// For `observe`: the tree, as the simulator's accessibility helper writes it.
    pub tree: Option<Value>,
    pub stood_in: Vec<StoodIn>,
}

/// What a run's results file says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub started: Option<Started>,
    pub steps: Vec<StepResult>,
    /// A private name that this iOS hasn't got: nothing was changed and the app didn't start.
    pub unavailable: Option<String>,
    /// What the app threw and nobody caught, with its stack.
    pub threw: Option<(String, String)>,
    pub done: bool,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Started(Started),
    Step(StepResult),
    Unavailable { name: String },
    Threw { error: String, stack: String },
    Done,
}

/// Reads a results file. A line that is no record is passed over: a kill can tear the last one.
pub fn parse(results: &str) -> Report {
    let mut r = Report::default();
    for event in results.lines().filter_map(|l| serde_json::from_str::<Event>(l).ok()) {
        match event {
            Event::Started(s) => r.started = Some(s),
            Event::Step(s) => r.steps.push(s),
            Event::Unavailable { name } => r.unavailable = Some(name),
            Event::Threw { error, stack } => r.threw = Some((error, stack)),
            Event::Done => r.done = true,
        }
    }
    r
}

impl Report {
    /// How the run ended, in `host_app`'s words: `done`, `step_failed`, `crashed` (the app threw), `not_started`, or what ended
    /// the process: `timeout`, `exit`, `crash`. `launcher` is how the launcher's process ended, `end` what it said.
    pub fn status(&self, launcher: &Ending, end: Option<&End>, steps: usize) -> &'static str {
        if matches!(launcher, Ending::TimedOut { .. }) {
            return "timeout";
        }
        if self.threw.is_some() {
            return if self.started.is_some() { "crashed" } else { "not_started" };
        }
        if self.steps.iter().any(|s| !s.ok) {
            return "step_failed";
        }
        match end {
            Some(End::Exit(0)) if self.done && self.started.is_some() && self.steps.len() == steps => "done",
            Some(End::Exit(_)) => "exit",
            _ => "crash",
        }
    }

    /// Why the run isn't `done`, in a sentence.
    pub fn error(&self, launcher: &Ending, end: Option<&End>, steps: &[String]) -> Option<String> {
        let at = |i: usize| steps.get(i).map_or_else(|| "after the last step".to_owned(), |s| format!("in step {} (`{s}`)", i + 1));
        let reached = if self.started.is_none() { "while the app started".to_owned() } else { at(self.steps.len()) };
        Some(match self.status(launcher, end, steps.len()) {
            "done" => return None,
            "timeout" => format!("the run hit its deadline {reached}"),
            "crashed" | "not_started" => format!("the app threw {reached}: {}", self.threw.as_ref()?.0),
            "step_failed" => {
                let i = self.steps.iter().position(|s| !s.ok)?;
                format!("step {} (`{}`): {}", i + 1, steps.get(i)?, self.steps[i].error.as_deref().unwrap_or("it failed"))
            }
            "exit" => match end {
                Some(End::Exit(code)) => format!("the app ended itself with code {code} {reached}"),
                _ => return None,
            },
            _ => match end {
                Some(End::Signal(n)) => format!("the app was ended by signal {n} {reached}"),
                Some(End::Failed(why)) => format!("the run was ended {reached}: {why}"),
                _ => format!("the run's processes ended {reached}"),
            },
        })
    }
}

/// `observe`'s elements, through the reader that a simulator's go through.
pub fn elements(tree: &Value, pid: u32, bundle_id: &str) -> Result<Vec<FlatNode>, String> {
    let answer = json!({"t": "observe", "v": 1, "processes": [{"pid": pid, "bundle": bundle_id, "role": "app", "tree": tree}]});
    let ios_ax::Reply::Observation(seen) = ios_ax::parse(answer.to_string().as_bytes(), SCREEN)? else {
        return Err("the app's elements can't be read".into());
    };
    let mut root = A11yNode::new(Role::Application);
    root.children = seen.windows.into_iter().map(|w| w.root).collect();
    sim_core::a11y::finish(&mut root, false);
    Ok(sim_core::a11y::flatten(&root))
}

#[cfg(test)]
#[path = "host_app_ios_tests.rs"]
mod tests;
