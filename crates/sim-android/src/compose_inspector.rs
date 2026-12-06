//! Per-composable recomposition and skip counts from a running app, through simee's own agent
//! attached to the app's ART runtime (`native/compose_inspector.c`; docs/research/compose-inspector.md).
//!
//! The agent is built on this host, once per source version, and cached: its source is compiled
//! in (`SOURCE`), it is freestanding C (no libc, no NDK sysroot), so it needs only a clang that
//! can emit Android ELF objects (Xcode's, an NDK's, any LLVM clang) and an `ld.lld` (the Android
//! SDK's build-tools ship one as `lld`). It is pushed to `/data/local/tmp`, copied into the app's
//! own `code_cache/simee/` (an app may not load code from `/data/local/tmp`), and attached with
//! `cmd activity attach-agent`. One window is: `start` (zero the counts), wait, `stop` (read them
//! and remove the hooks).
//!
//! Which apps take an agent: debuggable ones, and on a userdebug or eng image any app once the
//! framework has started with `persist.debug.dalvik.vm.jdwp.enabled=1`. Attaching to a process
//! that doesn't allow it makes ART throw in the app's main thread and the app dies, so the gate
//! here is what the process shows before anything is attached: its `ADB-JDWP Connec` thread,
//! which ART starts exactly when it allows debugging.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use sim_core::compose_inspector::{self as report, Report, RuntimeNames};

use crate::apps::{Adb, package_name, shell_quote};

/// The agent's C source, compiled on demand.
pub const SOURCE: &str = include_str!("../native/compose_inspector.c");

/// Where the agent's file lands on the device before it is copied into the app.
const DEVICE_TMP: &str = "/data/local/tmp";
const POLL: Duration = Duration::from_millis(100);

/// A guest ABI the agent builds for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    Arm64,
    X86_64,
}

impl Abi {
    /// From `ro.product.cpu.abi`.
    pub fn parse(abi: &str) -> Result<Abi, String> {
        match abi.trim() {
            "arm64-v8a" => Ok(Abi::Arm64),
            "x86_64" => Ok(Abi::X86_64),
            other => Err(format!("the inspector agent builds for arm64-v8a and x86_64 guests; this one is `{other}`")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Abi::Arm64 => "arm64",
            Abi::X86_64 => "x86_64",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Abi::Arm64 => "aarch64-linux-android29",
            Abi::X86_64 => "x86_64-linux-android29",
        }
    }
}

pub(crate) fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// The agent's file name for `abi`: it changes with the source, so a device never runs a stale one.
pub fn agent_name(abi: Abi) -> String {
    format!("simee-compose-inspector-{}-{:016x}.so", abi.name(), fnv1a(SOURCE))
}

/// Where built agents are kept on the host.
pub fn cache_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(std::env::temp_dir, PathBuf::from);
    home.join("Library/Caches/simee/compose-inspector")
}

/// The compiler and linker the agent is built with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub clang: PathBuf,
    pub lld: PathBuf,
}

/// The newest entry of `dir` (by name, which is how the SDK versions its directories).
fn newest(dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
    entries.sort();
    entries.pop()
}

fn runs(program: &Path, arg: &str) -> bool {
    Command::new(program).arg(arg).output().is_ok_and(|o| o.status.success())
}

impl Toolchain {
    /// Finds a clang and an lld: `$SIMEE_ANDROID_CLANG` and `$SIMEE_ANDROID_LLD` when set, then
    /// the SDK's newest NDK, then the SDK's newest build-tools (`lld`) and the PATH (`clang`,
    /// `ld.lld`). The error names what is missing and where it was looked for.
    pub fn find(sdk_root: Option<&Path>) -> Result<Toolchain, String> {
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_file());
        let ndk_bin = sdk_root
            .and_then(|sdk| newest(&sdk.join("ndk")))
            .and_then(|ndk| newest(&ndk.join("toolchains/llvm/prebuilt")))
            .map(|p| p.join("bin"));
        let in_ndk = |name: &str| ndk_bin.as_ref().map(|bin| bin.join(name)).filter(|p| p.is_file());
        let on_path = |name: &str, probe: &str| Some(PathBuf::from(name)).filter(|p| runs(p, probe));
        let clang = env("SIMEE_ANDROID_CLANG").or_else(|| in_ndk("clang")).or_else(|| on_path("clang", "--version")).ok_or(
            "the Compose inspector's agent is compiled on this host and found no clang: install Xcode's command line tools or an NDK, or set SIMEE_ANDROID_CLANG",
        )?;
        let sdk_lld = || sdk_root.and_then(|sdk| newest(&sdk.join("build-tools"))).map(|dir| dir.join("lld")).filter(|p| p.is_file());
        let lld = env("SIMEE_ANDROID_LLD").or_else(|| in_ndk("ld.lld")).or_else(sdk_lld).or_else(|| on_path("ld.lld", "--version")).ok_or(
            "the Compose inspector's agent is linked on this host and found no lld: install the Android SDK's build-tools (they ship `lld`) or an NDK, or set SIMEE_ANDROID_LLD",
        )?;
        Ok(Toolchain { clang, lld })
    }

    /// Compiles and links `source` for `abi` into `out`.
    fn build(&self, abi: Abi, source: &Path, out: &Path) -> Result<(), String> {
        let object = out.with_extension("o");
        let mut compile = Command::new(&self.clang);
        compile.args(["-target", abi.target(), "-ffreestanding", "-fno-builtin", "-nostdlib", "-fPIC", "-O2"]);
        compile.args(["-fno-stack-protector", "-fvisibility=hidden", "-Wall", "-Wextra"]);
        if abi == Abi::Arm64 {
            // Without it clang calls libgcc's atomics helpers, and there is no libgcc here.
            compile.arg("-mno-outline-atomics");
        }
        run(compile.arg("-c").arg(source).arg("-o").arg(&object))?;
        // 16 KiB pages: what API 35+ guests may run with, and fine on 4 KiB ones.
        let linked = run(Command::new(&self.lld)
            .args(["-flavor", "gnu", "-shared", "-z", "max-page-size=16384", "--build-id=none"])
            .args(["-soname", "libsimee-compose-inspector.so", "-o"])
            .arg(out)
            .arg(&object));
        let _ = std::fs::remove_file(&object);
        linked
    }
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("{cmd:?} failed: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

/// Builds (or reuses) the agent for `abi` and returns its path on the host.
pub fn agent(sdk_root: Option<&Path>, abi: Abi) -> Result<PathBuf, String> {
    agent_in(&cache_dir(), sdk_root, abi)
}

fn agent_in(dir: &Path, sdk_root: Option<&Path>, abi: Abi) -> Result<PathBuf, String> {
    let out = dir.join(agent_name(abi));
    if out.is_file() {
        return Ok(out);
    }
    let tools = Toolchain::find(sdk_root)?;
    build_cached(dir, &tools, abi)
}

/// Builds in this process so far: with the process id, what makes each build's files unique.
static BUILDS: AtomicU64 = AtomicU64::new(0);

/// How old a build's leftover file must be before a later build removes it: far longer than any
/// build takes, so a build in progress is never swept.
const STALE: Duration = Duration::from_secs(60 * 60);

/// Builds the agent for `abi` into `dir` and renames it into place. Every build (any process,
/// any thread, either ABI) works on files of its own, named for the ABI, the process and a
/// per-process count, and removes them however it ends. A build that fails while another put
/// the agent in place returns that agent.
fn build_cached(dir: &Path, tools: &Toolchain, abi: Abi) -> Result<PathBuf, String> {
    let out = dir.join(agent_name(abi));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    sweep_leftovers(dir, SystemTime::now());
    let tag = format!("{}.{}.{}", abi.name(), std::process::id(), BUILDS.fetch_add(1, Ordering::Relaxed));
    let source = dir.join(format!("compose_inspector.{tag}.c"));
    let building = dir.join(format!("{}.{tag}.building", agent_name(abi)));
    let built = std::fs::write(&source, SOURCE)
        .map_err(|e| format!("{}: {e}", source.display()))
        .and_then(|()| tools.build(abi, &source, &building))
        .and_then(|()| std::fs::rename(&building, &out).map_err(|e| format!("{}: {e}", out.display())));
    for file in [&source, &building, &building.with_extension("o")] {
        let _ = std::fs::remove_file(file);
    }
    match built {
        Ok(()) => Ok(out),
        Err(_) if out.is_file() => Ok(out),
        Err(e) => Err(e),
    }
}

/// Whether `name` is a build's temporary file: its source, its object or its unrenamed output.
fn is_build_leftover(name: &str) -> bool {
    let source = name.starts_with("compose_inspector.") && name.ends_with(".c");
    let output = name.starts_with("simee-compose-inspector-") && (name.ends_with(".building") || name.ends_with(".o"));
    source || output
}

/// Removes the temporary files of builds that ended without cleaning up (a crashed or killed
/// process) once they are older than `STALE` at `now`.
fn sweep_leftovers(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_build_leftover) {
            continue;
        }
        let modified = entry.metadata().and_then(|m| m.modified());
        if modified.is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > STALE)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// How the host reaches the app's private directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    /// `run-as <package>`: a debuggable app.
    RunAs,
    /// `su 0`: a userdebug or eng image.
    Su,
}

/// What the device said about the app before anything was attached.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Probe {
    abi: String,
    /// `ro.debuggable` is 1: a userdebug or eng image.
    debuggable_image: bool,
    /// The app's processes that allow an agent (pid, name), and those that don't.
    open: Vec<(u32, String)>,
    closed: Vec<(u32, String)>,
    /// The app's data directory as `run-as` sees it; `None`: not a debuggable app.
    run_as: Option<String>,
    /// The app's data directory as the package manager records it.
    data_dir: Option<String>,
    /// The agent files already in `/data/local/tmp`.
    pushed: Vec<String>,
}

/// The app's processes in `ps -A -o PID,USER,NAME`: `package` itself and its `package:name`
/// processes, and whether any of them runs as the system user.
fn app_processes(ps: &str, package: &str) -> (Vec<(u32, String)>, bool) {
    let prefix = format!("{package}:");
    let mut system = false;
    let processes = ps
        .lines()
        .filter_map(|l| {
            let mut fields = l.split_whitespace();
            let (pid, user, name) = (fields.next()?, fields.next()?, fields.next()?);
            if name != package && !name.starts_with(&prefix) {
                return None;
            }
            system |= user == "system";
            Some((pid.parse().ok()?, name.to_owned()))
        })
        .collect();
    (processes, system)
}

/// A path the device reported, if it is safe to put in a shell line unquoted.
fn plain_path(path: &str) -> Option<String> {
    let ok = path.starts_with('/') && path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    ok.then(|| path.to_owned())
}

fn parse_probe(out: &str, processes: &[(u32, String)]) -> Probe {
    let mut probe = Probe {
        abi: String::new(),
        debuggable_image: false,
        open: Vec::new(),
        closed: Vec::new(),
        run_as: None,
        data_dir: None,
        pushed: Vec::new(),
    };
    for line in out.lines() {
        let (key, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        let rest = rest.trim();
        match key {
            "abi" => rest.clone_into(&mut probe.abi),
            "debuggable" => probe.debuggable_image = rest == "1",
            "threads" => {
                let Some((pid, count)) = rest.split_once(' ') else { continue };
                let Some(process) = pid.parse().ok().and_then(|pid: u32| processes.iter().find(|(p, _)| *p == pid)) else { continue };
                if count.trim().parse::<u32>().is_ok_and(|n| n > 0) {
                    probe.open.push(process.clone())
                } else {
                    probe.closed.push(process.clone())
                }
            }
            "runas" => probe.run_as = plain_path(rest),
            "data" => probe.data_dir = rest.split_once("dataDir=").and_then(|(_, dir)| plain_path(dir.trim())),
            "pushed" => probe.pushed.push(rest.rsplit('/').next().unwrap_or(rest).to_owned()),
            _ => {}
        }
    }
    probe
}

/// Why `package` can't take an agent, in terms of what would let it.
fn refusal(package: &str, probe: &Probe) -> String {
    let fix = if probe.debuggable_image {
        "this image is userdebug, so any app takes one after `adb shell setprop persist.debug.dalvik.vm.jdwp.enabled 1` and a framework \
         restart (`adb shell stop; adb shell start`), which stops every app"
    } else {
        "on a user image only a debuggable build of the app does (a userdebug image, like the SDK's google_apis ones, can open every app)"
    };
    format!("{package} doesn't take an agent: it isn't debuggable and its runtime has debugging off; {fix}")
}

/// One window's counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// Every counted process's report, summed.
    pub report: Report,
    /// The processes counted, by name.
    pub processes: Vec<String>,
    /// Frames the app drew in the window (`dumpsys gfxinfo`), when it said.
    pub frames: Option<u32>,
    /// From sending `start` to every process having answered.
    pub attach: Duration,
    /// What was not seen, in plain words: processes that didn't answer or don't take an agent.
    pub notes: Vec<String>,
}

impl Adb {
    /// Counts `package`'s composables for `window`: attaches the agent to each of the app's
    /// processes that allows it, zeroes the counts, waits, reads them and removes the hooks.
    /// `agent` gives the agent's file on the host for the guest's ABI ([`agent`]).
    pub fn compose_inspect(
        &self,
        package: &str,
        window: Duration,
        agent: &mut dyn FnMut(Abi) -> Result<PathBuf, String>,
    ) -> Result<Capture, String> {
        self.compose_inspect_with(package, window, None, agent)
    }

    /// [`Adb::compose_inspect`] for an app whose Compose runtime R8 renamed: `runtime` gives the
    /// composer and its two methods under the app's names (from its mapping file,
    /// [`report::runtime_names`]), and the agent hooks exactly that class. The report keeps the
    /// app's names; [`report::retrace`] gives the source ones back.
    pub fn compose_inspect_with(
        &self,
        package: &str,
        window: Duration,
        runtime: Option<&RuntimeNames>,
        agent: &mut dyn FnMut(Abi) -> Result<PathBuf, String>,
    ) -> Result<Capture, String> {
        let package = package_name(package)?;
        // Checked before anything reaches the device.
        let runtime_fields = runtime.map(RuntimeNames::agent_fields).transpose()?.unwrap_or_default();
        let query = self.deadlines.query;
        let (processes, system) = app_processes(&self.shell("ps -A -o PID,USER,NAME", query)?, package);
        if processes.is_empty() {
            return Err(format!("{package} is not running: start it, then measure"));
        }
        if system {
            // Measured on API 36: `avc: denied { execute }` for system_app on system_app_data_file.
            return Err(format!(
                "{package} runs as the system user, and SELinux lets a system app load no code from its data directory, so no agent can be loaded into it"
            ));
        }
        let pids = |list: &[(u32, String)]| list.iter().map(|(pid, _)| pid.to_string()).collect::<Vec<_>>().join(" ");
        let probe = parse_probe(
            &self.shell(
                &format!(
                    "echo abi $(getprop ro.product.cpu.abi); echo debuggable $(getprop ro.debuggable); \
                     for p in {}; do echo threads $p $(ps -T -p $p -o CMD | grep -c ADB-JDWP); done; \
                     run-as {package} sh -c 'echo runas $PWD' 2>/dev/null; echo data $(dumpsys package {package} | grep -m1 dataDir=); \
                     for f in {DEVICE_TMP}/simee-compose-inspector-*.so; do echo pushed $f; done",
                    pids(&processes)
                ),
                query,
            )?,
            &processes,
        );
        if probe.open.is_empty() {
            return Err(refusal(package, &probe));
        }
        let (access, data) = match (&probe.run_as, &probe.data_dir) {
            (Some(dir), _) => (Access::RunAs, dir.clone()),
            (None, Some(dir)) if probe.debuggable_image => (Access::Su, dir.clone()),
            _ => return Err(format!("can't reach {package}'s data directory: `run-as` refused and the image has no `su`")),
        };
        let abi = Abi::parse(&probe.abi)?;
        let name = agent_name(abi);
        if !probe.pushed.contains(&name) {
            let local = agent(abi)?;
            // Agents of other source versions are of no use any more.
            let _ = self.shell(&format!("rm -f {DEVICE_TMP}/simee-compose-inspector-*.so"), query);
            let (ok, text) = self.run(&["push", &local.to_string_lossy(), &format!("{DEVICE_TMP}/{name}")], self.deadlines.start)?;
            if !ok {
                return Err(crate::apps::failure("adb push", &text));
            }
        }
        let dir = format!("{data}/code_cache/simee");
        // In the app's directory, as the app (or as root, then handed to the app): the agent's
        // file, and no report left from an earlier window.
        let place = format!(
            "mkdir -p {dir} && cd {dir} && rm -f *.txt *.tmp && {{ [ -f {name} ] || {{ rm -f simee-compose-inspector-*.so; cp {DEVICE_TMP}/{name} {name}; }}; }}"
        );
        let in_app = |script: &str| match access {
            Access::RunAs => format!("run-as {package} sh -c {}", shell_quote(script)),
            Access::Su => format!("su 0 sh -c {} 2>/dev/null", shell_quote(script)),
        };
        let place = match access {
            Access::RunAs => in_app(&place),
            Access::Su => in_app(&format!("{place} && chown -R $(stat -c %u:%g {data}) {dir} && restorecon -R {dir}")),
        };
        let attach = |command: &str, to: &[(u32, String)]| {
            let option = shell_quote(&format!("{dir}/{name}={command},{dir}/{command}-"));
            // `start` names a renamed runtime after its file: `start,<file>,<class>,<start>,<skip>`.
            let extra = if command == "start" && !runtime_fields.is_empty() { shell_quote(&runtime_fields) } else { String::new() };
            format!("for p in {}; do cmd activity attach-agent $p {option}$p.txt{extra}; done", pids(to))
        };
        let read = |command: &str, from: &[(u32, String)]| {
            in_app(&format!("cd {dir} && for p in {}; do echo == $p; cat {command}-$p.txt 2>/dev/null; done; true", pids(from)))
        };

        let sent = Instant::now();
        let placed = self.shell(
            &format!(
                "{place} && {{ echo placed; {}; }}; dumpsys gfxinfo {package} reset >/dev/null 2>&1; true",
                attach("start", &probe.open)
            ),
            self.deadlines.start,
        )?;
        if !placed.lines().any(|l| l.trim() == "placed") {
            return Err(crate::apps::failure(&format!("copying the agent into {package}'s code_cache"), &placed));
        }
        let started = self.answers(&read("start", &probe.open), &probe.open)?;
        let attach_time = sent.elapsed();
        let mut notes: Vec<String> =
            probe.closed.iter().map(|(_, process)| format!("{process} doesn't take an agent and was not counted")).collect();
        let mut counted = Vec::new();
        let mut errors = Vec::new();
        for ((pid, process), answer) in probe.open.iter().zip(started) {
            match answer {
                Some(Ok(_)) => counted.push((*pid, process.clone())),
                Some(Err(why)) => errors.push(format!("{process}: {why}")),
                None => errors.push(format!(
                    "{process}: no answer in {:?} (its main thread is busy, the process is stopped in the background, or it could not load the agent: see `logcat`)",
                    self.deadlines.answer
                )),
            }
        }
        if counted.is_empty() {
            let _ = self.shell(&in_app(&format!("rm -f {dir}/*.txt {dir}/*.tmp")), query);
            let hint = if !errors.iter().any(|e| e.contains("no Compose runtime found")) {
                ""
            } else if runtime.is_some() {
                " (the app has composed nothing yet, or the mapping file is not this build's: the composer it names is not loaded)"
            } else {
                " (the app has composed nothing yet, isn't a Compose app, or is minified: R8 renames the runtime, and reading such an app needs its mapping file, the `mapping` parameter)"
            };
            return Err(format!("the agent could not count in {package}: {}{hint}", errors.join("; ")));
        }
        notes.extend(errors.into_iter().map(|e| format!("not counted: {e}")));

        sleep(window);

        let frames = self.shell(
            &format!("{}; dumpsys gfxinfo {package} | grep 'Total frames rendered'; true", attach("stop", &counted)),
            self.deadlines.start,
        )?;
        let stopped = self.answers(&read("stop", &counted), &counted)?;
        let _ = self.shell(&in_app(&format!("rm -f {dir}/*.txt {dir}/*.tmp")), query);
        let mut reports = Vec::new();
        let mut names = Vec::new();
        for ((_, process), answer) in counted.iter().zip(stopped) {
            match answer {
                Some(Ok(r)) => {
                    reports.push(r);
                    names.push(process.clone());
                }
                Some(Err(why)) => notes.push(format!("not counted: {process}: {why}")),
                None => notes.push(format!("not counted: {process} stopped answering (it may have exited during the window)")),
            }
        }
        if reports.is_empty() {
            return Err(format!("{package} gave no counts: {}", notes.join("; ")));
        }
        Ok(Capture { report: report::merge(&reports), processes: names, frames: frames_rendered(&frames), attach: attach_time, notes })
    }

    /// Polls `read` (which prints `== <pid>` and then that process's report file) until every
    /// process of `from` has a whole report or `deadlines.answer` has passed: each one's report, its
    /// error, or `None` for no answer.
    fn answers(&self, read: &str, from: &[(u32, String)]) -> Result<Vec<Option<Result<Report, String>>>, String> {
        let deadline = Instant::now() + self.deadlines.answer;
        loop {
            let out = self.shell(read, self.deadlines.query)?;
            let texts = split_answers(&out, from);
            if texts.iter().all(Option::is_some) || Instant::now() >= deadline {
                return Ok(texts.into_iter().map(|t| t.map(|t| report::parse(&t))).collect());
            }
            sleep(POLL);
        }
    }
}

/// The report text of each process of `from` in a `read` answer, `None` while it has none.
fn split_answers(out: &str, from: &[(u32, String)]) -> Vec<Option<String>> {
    let mut texts: Vec<Option<String>> = vec![None; from.len()];
    let mut at = None;
    for line in out.lines() {
        if let Some(pid) = line.strip_prefix("== ") {
            at = pid.trim().parse().ok().and_then(|pid: u32| from.iter().position(|(p, _)| *p == pid));
        } else if let Some(i) = at {
            let text = texts[i].get_or_insert_with(String::new);
            text.push_str(line.trim_end());
            text.push('\n');
        }
    }
    texts
}

/// The sum of `Total frames rendered: N` lines (one per process of the package).
fn frames_rendered(out: &str) -> Option<u32> {
    let counts: Vec<u32> = out.lines().filter_map(|l| l.split_once("Total frames rendered:")?.1.trim().parse().ok()).collect();
    (!counts.is_empty()).then(|| counts.iter().sum())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{AdbRig, compose_guest};

    struct Guest {
        rig: AdbRig,
        dir: PathBuf,
        adb: Adb,
    }

    fn guest(tag: &str, flags: &[&str]) -> Guest {
        let rig = AdbRig::new(tag);
        let dir = rig.root.join("sdk/platform-tools");
        compose_guest(&dir, flags);
        let adb = rig.adb("emulator-5720");
        Guest { rig, dir, adb }
    }

    fn fake_agent(dir: &Path) -> impl FnMut(Abi) -> Result<PathBuf, String> + '_ {
        move |abi| {
            let path = dir.join(agent_name(abi));
            std::fs::write(&path, b"elf").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    #[test]
    fn a_window_pushes_the_agent_starts_every_process_and_sums_their_counts() {
        let g = guest("insp-ok", &[]);
        let capture = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect("capture");
        assert_eq!(capture.processes, ["com.example.app", "com.example.app:remote"]);
        assert_eq!(capture.frames, Some(123));
        assert!(capture.notes.is_empty(), "{:?}", capture.notes);
        assert_eq!(capture.report.nodes.len(), 1);
        let counter = &capture.report.nodes[0];
        // Both processes ran the same composable: one node, the counts added.
        assert_eq!((counter.name().as_str(), counter.starts, counter.skips), ("Counter", 10, 4));
        assert_eq!(capture.report.window_ns, 2_000_000_000);

        let calls = g.rig.fake.calls();
        let name = agent_name(Abi::Arm64);
        assert_eq!(calls[0], "shell ps -A -o PID,USER,NAME");
        assert!(calls[1].starts_with("shell echo abi $(getprop ro.product.cpu.abi);"), "{}", calls[1]);
        // `com.example.application` is another app: only this package's processes are asked about.
        assert!(calls[1].contains("for p in 4321 4400; do echo threads"), "{}", calls[1]);
        assert_eq!(calls[2], "shell rm -f /data/local/tmp/simee-compose-inspector-*.so");
        assert_eq!(calls[3], format!("push {} /data/local/tmp/{name}", g.dir.join(&name).display()));
        let dir = "/data/user/0/com.example.app/code_cache/simee";
        assert_eq!(
            calls[4],
            format!(
                "shell run-as com.example.app sh -c 'mkdir -p {dir} && cd {dir} && rm -f *.txt *.tmp && {{ [ -f {name} ] || {{ rm -f simee-compose-inspector-*.so; cp /data/local/tmp/{name} {name}; }}; }}' \
                 && {{ echo placed; for p in 4321 4400; do cmd activity attach-agent $p '{dir}/{name}=start,{dir}/start-'$p.txt; done; }}; \
                 dumpsys gfxinfo com.example.app reset >/dev/null 2>&1; true"
            )
        );
        assert_eq!(
            calls[5],
            format!(
                "shell run-as com.example.app sh -c 'cd {dir} && for p in 4321 4400; do echo == $p; cat start-$p.txt 2>/dev/null; done; true'"
            )
        );
        assert_eq!(
            calls[6],
            format!(
                "shell for p in 4321 4400; do cmd activity attach-agent $p '{dir}/{name}=stop,{dir}/stop-'$p.txt; done; dumpsys gfxinfo com.example.app | grep 'Total frames rendered'; true"
            )
        );
        assert!(calls[7].contains("cat stop-$p.txt"), "{}", calls[7]);
        assert_eq!(calls[8], format!("shell run-as com.example.app sh -c 'rm -f {dir}/*.txt {dir}/*.tmp'"));
        assert_eq!(calls.len(), 9);
    }

    #[test]
    fn an_agent_already_on_the_device_is_not_pushed_again() {
        let g = guest("insp-pushed", &["pushed"]);
        let mut built = 0;
        let mut agent = |abi| {
            built += 1;
            fake_agent(&g.dir)(abi)
        };
        g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut agent).expect("capture");
        assert_eq!(built, 0, "nothing to push, so nothing to build");
        assert!(!g.rig.fake.calls().iter().any(|c| c.starts_with("push ")));
    }

    #[test]
    fn a_non_debuggable_app_on_a_userdebug_image_is_reached_as_root() {
        let g = guest("insp-su", &["norunas"]);
        let capture = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect("capture");
        assert_eq!(capture.report.nodes[0].starts, 10);
        let calls = g.rig.fake.calls();
        let dir = "/data/user/0/com.example.app/code_cache/simee";
        let calls = &calls[1..];
        assert!(calls[3].starts_with("shell su 0 sh -c 'mkdir -p"), "{}", calls[3]);
        // Root's copy is handed to the app, with the app's SELinux label, or the app can't load it.
        assert!(
            calls[3].contains(&format!(
                "&& chown -R $(stat -c %u:%g /data/user/0/com.example.app) {dir} && restorecon -R {dir}' 2>/dev/null && {{ echo placed;"
            )),
            "{}",
            calls[3]
        );
        assert!(calls[4].starts_with("shell su 0 sh -c 'cd "), "{}", calls[4]);
    }

    #[test]
    fn an_app_that_takes_no_agent_is_refused_before_anything_is_attached() {
        // Attaching anyway would make ART throw in the app's main thread and kill it.
        let userdebug = guest("insp-closed", &["closed", "norunas"]);
        let err = userdebug.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&userdebug.dir)).expect_err("an error");
        assert!(err.starts_with("com.example.app doesn't take an agent: it isn't debuggable"), "{err}");
        assert!(err.contains("persist.debug.dalvik.vm.jdwp.enabled 1"), "{err}");
        assert_eq!(userdebug.rig.fake.calls().len(), 2, "ps and the probe, nothing else");

        let user = guest("insp-user", &["closed", "norunas", "user"]);
        let err = user.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&user.dir)).expect_err("an error");
        assert!(err.contains("on a user image only a debuggable build of the app does"), "{err}");
        assert!(!user.rig.fake.calls().iter().any(|c| c.contains("attach-agent")));
    }

    #[test]
    fn an_app_that_is_not_running_or_not_a_package_is_refused() {
        let g = guest("insp-absent", &[]);
        let err = g.adb.compose_inspect("com.example.other", Duration::ZERO, &mut fake_agent(&g.dir)).expect_err("an error");
        assert_eq!(err, "com.example.other is not running: start it, then measure");
        assert!(g.adb.compose_inspect("com.example.app; reboot", Duration::ZERO, &mut fake_agent(&g.dir)).is_err());
        assert_eq!(g.rig.fake.calls().len(), 1, "an unsafe name reaches no shell");
        let err = g.adb.compose_inspect("com.android.settings", Duration::ZERO, &mut fake_agent(&g.dir)).expect_err("an error");
        assert!(err.starts_with("com.android.settings runs as the system user"), "{err}");
        assert_eq!(g.rig.fake.calls().len(), 2, "refused from the process list alone");
    }

    #[test]
    fn an_app_without_a_compose_runtime_gets_the_agents_reason() {
        let g = guest("insp-nocompose", &["nocompose"]);
        let err = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect_err("an error");
        assert_eq!(
            err,
            "the agent could not count in com.example.app: com.example.app: no Compose runtime found; com.example.app:remote: no Compose runtime found \
             (the app has composed nothing yet, isn't a Compose app, or is minified: R8 renames the runtime, and reading such an app needs its mapping file, the `mapping` parameter)"
        );
        // The reports it left are removed.
        assert!(g.rig.fake.calls().last().is_some_and(|c| c.contains("rm -f")));
    }

    #[test]
    fn a_minified_apps_runtime_is_named_to_the_agent_on_start_only() {
        let g = guest("insp-r8", &["pushed"]);
        let names = RuntimeNames { class: "Luo;".into(), start: "U".into(), skip: "P".into() };
        g.adb.compose_inspect_with("com.example.app", Duration::ZERO, Some(&names), &mut fake_agent(&g.dir)).expect("capture");
        let calls = g.rig.fake.calls();
        let dir = "/data/user/0/com.example.app/code_cache/simee";
        let name = agent_name(Abi::Arm64);
        let start = calls.iter().find(|c| c.contains("=start,")).expect("start");
        assert!(
            start.contains(&format!("cmd activity attach-agent $p '{dir}/{name}=start,{dir}/start-'$p.txt',Luo;,U,P'; done")),
            "{start}"
        );
        let stop = calls.iter().find(|c| c.contains("=stop,")).expect("stop");
        assert!(stop.contains("stop-'$p.txt; done"), "{stop}");

        // With names given, a runtime the agent can't find points at the mapping.
        let g = guest("insp-r8-none", &["pushed", "nocompose"]);
        let err =
            g.adb.compose_inspect_with("com.example.app", Duration::ZERO, Some(&names), &mut fake_agent(&g.dir)).expect_err("an error");
        assert!(
            err.ends_with(
                "(the app has composed nothing yet, or the mapping file is not this build's: the composer it names is not loaded)"
            ),
            "{err}"
        );
        // A name the agent can't take is refused before the device is asked anything.
        let g = guest("insp-r8-bad", &[]);
        let bad = RuntimeNames { class: "La b;".into(), ..names };
        let err = g.adb.compose_inspect_with("com.example.app", Duration::ZERO, Some(&bad), &mut fake_agent(&g.dir)).expect_err("an error");
        assert_eq!(err, "the mapping's composer class name `La b;` can't be passed to the agent");
        assert!(g.rig.fake.calls().is_empty());
    }

    #[test]
    fn a_process_that_never_answers_is_named_and_the_rest_is_counted() {
        let mut g = guest("insp-silent", &["silent"]);
        g.adb.deadlines.answer = Duration::from_millis(300);
        let capture = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect("capture");
        assert_eq!(capture.processes, ["com.example.app"]);
        assert_eq!(capture.report.nodes[0].starts, 5);
        assert_eq!(capture.notes.len(), 1);
        assert!(capture.notes[0].starts_with("not counted: com.example.app:remote: no answer in 300ms"), "{:?}", capture.notes);
        // Only the process that started is stopped.
        assert!(
            g.rig
                .fake
                .calls()
                .iter()
                .any(|c| c.starts_with("shell for p in 4321; do cmd activity attach-agent $p") && c.contains("=stop,"))
        );
    }

    #[test]
    fn a_copy_that_fails_is_reported_before_any_wait() {
        let g = guest("insp-unplaced", &["unplaced"]);
        let err = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect_err("an error");
        assert_eq!(err, "copying the agent into com.example.app's code_cache failed: no output");
    }

    #[test]
    fn a_guest_of_another_abi_is_refused_with_the_reason() {
        let g = guest("insp-abi", &[]);
        std::fs::write(g.dir.join("abi"), "armeabi-v7a").expect("abi");
        let err = g.adb.compose_inspect("com.example.app", Duration::ZERO, &mut fake_agent(&g.dir)).expect_err("an error");
        assert_eq!(err, "the inspector agent builds for arm64-v8a and x86_64 guests; this one is `armeabi-v7a`");
    }

    #[test]
    fn probe_and_answers_parse() {
        let (processes, system) =
            app_processes("  PID USER NAME\n 12 u0_a1 com.a.b\n 13 u0_a1 com.a.b:x\n 14 system com.a.bc\n junk\n", "com.a.b");
        assert_eq!(processes, [(12, "com.a.b".to_owned()), (13, "com.a.b:x".to_owned())]);
        assert!(!system);
        assert!(app_processes(" 14 system com.a.bc\n", "com.a.bc").1);
        let probe = parse_probe(
            "abi x86_64\ndebuggable 1\nthreads 12 1\nthreads 13 0\nthreads 99 1\nrunas /data/user/0/com.a.b\ndata       dataDir=/data/user/0/com.a.b\npushed /data/local/tmp/simee-compose-inspector-x86_64-1.so\n",
            &processes,
        );
        assert_eq!(probe.abi, "x86_64");
        assert!(probe.debuggable_image);
        assert_eq!(probe.open, [(12, "com.a.b".to_owned())]);
        assert_eq!(probe.closed, [(13, "com.a.b:x".to_owned())]);
        assert_eq!(probe.run_as.as_deref(), Some("/data/user/0/com.a.b"));
        assert_eq!(probe.data_dir.as_deref(), Some("/data/user/0/com.a.b"));
        assert_eq!(probe.pushed, ["simee-compose-inspector-x86_64-1.so"]);
        // A directory with a shell character in it is not used.
        assert_eq!(parse_probe("runas /data/x;reboot\ndata dataDir=/data/$(id)\n", &processes).run_as, None);
        assert_eq!(parse_probe("data dataDir=/data/$(id)\n", &processes).data_dir, None);

        let texts = split_answers("== 12\na\nb\n== 13\n== 77\nz\n", &processes);
        assert_eq!(texts, [Some("a\nb\n".to_owned()), None]);
        assert_eq!(frames_rendered("Total frames rendered: 7\n  Total frames rendered: 5\n"), Some(12));
        assert_eq!(frames_rendered("nothing"), None);
    }

    #[test]
    fn the_agent_file_is_named_for_its_abi_and_source() {
        let arm = agent_name(Abi::Arm64);
        assert!(arm.starts_with("simee-compose-inspector-arm64-") && arm.ends_with(".so"), "{arm}");
        assert_ne!(arm, agent_name(Abi::X86_64));
        assert_eq!(Abi::parse("x86_64\n"), Ok(Abi::X86_64));
        // No initialized data: see the note at the top of the source.
        let initialized = |l: &&str| l.starts_with("static ") && l.split("//").next().is_some_and(|code| code.contains(" = "));
        assert_eq!(SOURCE.lines().find(initialized), None, "a global with an initializer");
    }

    #[test]
    fn a_missing_toolchain_says_what_to_install() {
        let empty = std::path::PathBuf::from("/tmp").join(format!("insp-tools-{}", std::process::id()));
        std::fs::create_dir_all(empty.join("build-tools/36.0.0")).expect("sdk");
        std::fs::write(empty.join("build-tools/36.0.0/lld"), b"").expect("lld");
        // The SDK's build-tools give the linker; the NDK, when there is one, both.
        match Toolchain::find(Some(&empty)) {
            Ok(tools) => assert_eq!(tools.lld, empty.join("build-tools/36.0.0/lld")),
            Err(e) => assert!(e.contains("found no clang"), "{e}"),
        }
        let bin = empty.join("ndk/27.0.1/toolchains/llvm/prebuilt/host/bin");
        std::fs::create_dir_all(&bin).expect("ndk");
        std::fs::write(bin.join("clang"), b"").expect("clang");
        std::fs::write(bin.join("ld.lld"), b"").expect("ld.lld");
        assert_eq!(Toolchain::find(Some(&empty)), Ok(Toolchain { clang: bin.join("clang"), lld: bin.join("ld.lld") }));
        std::fs::remove_dir_all(&empty).ok();
    }

    /// Builds the agent for both ABIs with this host's own tools, when it has them (a macOS host
    /// with Xcode and the Android SDK does; CI's Linux job may not): the source must compile
    /// without warnings and link with no imports.
    #[test]
    fn the_agent_builds_for_both_abis_where_the_host_has_the_tools() {
        let sdk = std::env::var_os("ANDROID_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")));
        if Toolchain::find(sdk.as_deref()).is_err() {
            println!("SKIPPED: no clang and lld on this host");
            return;
        }
        let dir = std::env::temp_dir().join(format!("simee-insp-build-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // The two builds are independent processes: run them side by side, so the test takes the
        // longer one's time, not the sum (the CPU-starved CI job is what stretched it past 30 s).
        let built: Vec<_> = std::thread::scope(|scope| {
            let jobs = [Abi::Arm64, Abi::X86_64].map(|abi| {
                let (dir, sdk) = (&dir, sdk.as_deref());
                scope.spawn(move || (abi, agent_in(dir, sdk, abi)))
            });
            jobs.into_iter().map(|job| job.join().expect("build thread")).collect()
        });
        for (abi, result) in built {
            let built = match result {
                Ok(path) => path,
                // A clang without that target (Apple's has both; some distro builds have one).
                Err(e) if e.contains("unknown target") || e.contains("No available targets") => {
                    println!("SKIPPED {abi:?}: {e}");
                    continue;
                }
                Err(e) => panic!("{abi:?}: {e}"),
            };
            let bytes = std::fs::read(&built).expect("agent");
            assert_eq!(&bytes[..4], b"\x7fELF");
            let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
            assert_eq!(machine, if abi == Abi::Arm64 { 183 } else { 62 }, "e_machine");
            let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
            assert!(has(b"Agent_OnAttach"));
            // Freestanding: nothing to resolve at load time.
            assert!(!has(b"libc.so"));
            // A second call reuses the file.
            assert_eq!(agent_in(&dir, None, abi), Ok(built));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A fake clang and lld (shell scripts) that write their `-o` file after a pause, so builds
    /// started together overlap; `lld_body` runs before the linker writes its output.
    #[cfg(unix)]
    fn fake_tools(root: &Path, lld_body: &str) -> Toolchain {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(root).expect("tools dir");
        let script = |name: &str, body: &str| {
            let path = root.join(name);
            let text = format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\nsleep 0.2\nprintf partial > \"$out\"\n{body}\nprintf done > \"$out\"\n"
            );
            std::fs::write(&path, text).expect("script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            path
        };
        Toolchain { clang: script("clang", ""), lld: script("lld", lld_body) }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn same_abi_builds_in_one_process_do_not_collide() {
        let root = std::env::temp_dir().join(format!("simee-insp-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tools = fake_tools(&root.join("tools"), "");
        let dir = root.join("cache");
        let results: Vec<_> = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..4).map(|_| scope.spawn(|| build_cached(&dir, &tools, Abi::Arm64))).collect();
            jobs.into_iter().map(|job| job.join().expect("build thread")).collect()
        });
        let out = dir.join(agent_name(Abi::Arm64));
        for result in results {
            assert_eq!(result, Ok(out.clone()));
        }
        assert_eq!(std::fs::read(&out).expect("agent"), b"done");
        assert_eq!(files_in(&dir), [agent_name(Abi::Arm64)], "no temporary file is left");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_link_leaves_nothing_behind() {
        let root = std::env::temp_dir().join(format!("simee-insp-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tools = fake_tools(&root.join("tools"), "echo 'lld: out of luck' >&2; exit 1");
        let dir = root.join("cache");
        let err = build_cached(&dir, &tools, Abi::X86_64).expect_err("the link fails");
        assert!(err.contains("out of luck"), "{err}");
        assert_eq!(files_in(&dir), Vec::<String>::new(), "the partial output and the source are removed");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_build_returns_the_agent_another_build_put_in_place() {
        let root = std::env::temp_dir().join(format!("simee-insp-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("cache");
        let out = dir.join(agent_name(Abi::Arm64));
        // Another build finishes while this one's link fails.
        let tools = fake_tools(&root.join("tools"), &format!("printf other > '{}'; exit 1", out.display()));
        assert_eq!(build_cached(&dir, &tools, Abi::Arm64), Ok(out.clone()));
        assert_eq!(std::fs::read(&out).expect("agent"), b"other");
        assert_eq!(files_in(&dir), [agent_name(Abi::Arm64)]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn old_leftovers_of_ended_builds_are_swept() {
        let dir = std::env::temp_dir().join(format!("simee-insp-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let agent = agent_name(Abi::Arm64);
        let leftovers =
            ["compose_inspector.arm64.4242.c".to_owned(), format!("{agent}.arm64.4242.0.building"), format!("{agent}.arm64.4242.0.o")];
        let kept = [agent.clone(), "notes.txt".to_owned(), "compose_inspector.h".to_owned()];
        for name in leftovers.iter().chain(&kept) {
            std::fs::write(dir.join(name), b"x").expect("file");
        }
        // A fresh leftover may belong to a build in progress: kept.
        sweep_leftovers(&dir, SystemTime::now());
        assert_eq!(files_in(&dir).len(), leftovers.len() + kept.len());
        sweep_leftovers(&dir, SystemTime::now() + STALE + Duration::from_secs(1));
        let mut expected = kept.to_vec();
        expected.sort();
        assert_eq!(files_in(&dir), expected);
        std::fs::remove_dir_all(&dir).ok();
    }
}
