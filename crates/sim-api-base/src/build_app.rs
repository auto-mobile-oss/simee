//! `build_app` (#4784): builds a project's app with its own build tool and answers the artifact, for
//! `install`. Xcode builds a scheme for a simulator, Gradle assembles a module's variant, Bazel builds
//! one target; `sim_core::build_app` holds the command lines and reads what they left.
//!
//! The build runs in a process group of its own with a deadline, and a canceled call ends it. One build
//! of a project runs at a time. A build that fails answers normally with `built: false`, its first
//! errors and the end of its output (and the `failure` the envelope carries); a call that couldn't
//! start one is an error.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use emu_hostart::launch::{self, Leftovers};
use serde_json::{Value, json};
use sim_apple_tooling::xcode_host;
use sim_core::build_app::{self as core, Target, Tool, Xcodebuild};
use sim_core::host_test::Ending;
use sim_core::{bazel_test, gradle_test};

use crate::params::{opt_u64, str_param};

const DEFAULT_TIMEOUT_S: u64 = 1200;
const MAX_TIMEOUT_S: u64 = 4 * 3600;
/// The output kept while a build runs: its errors are looked for in this much of its end.
const OUTPUT_KEPT: usize = 16 << 20;
/// The part of it an answer carries.
const OUTPUT_SHOWN: usize = 8 << 10;
/// Reading a scheme's settings or a module's properties, after the build.
const QUESTION: Duration = Duration::from_secs(120);

/// What the call asked for, checked.
#[derive(Debug)]
struct Request {
    project: PathBuf,
    tool: Option<Tool>,
    os: Option<Target>,
    scheme: Option<String>,
    configuration: Option<String>,
    derived_data: Option<PathBuf>,
    simulator: Option<String>,
    module: Option<String>,
    variant: Option<String>,
    target: Option<String>,
    timeout: Duration,
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let path = |key: &str| {
            let given = str_param(p, key).map(|s| if s.is_empty() { Err(format!("`{key}` is empty")) } else { Ok(s) }).transpose()?;
            given.map(|s| std::path::absolute(s).map_err(|e| format!("{s}: {e}"))).transpose()
        };
        let argument = |key: &str| str_param(p, key).map(|s| core::argument(key, s)).transpose();
        let timeout_s = match p.get("timeout_s").filter(|v| !v.is_null()) {
            None => DEFAULT_TIMEOUT_S,
            Some(v) => opt_u64(p, "timeout_s")
                .filter(|n| (1..=MAX_TIMEOUT_S).contains(n))
                .ok_or_else(|| format!("`timeout_s` is whole seconds from 1 to {MAX_TIMEOUT_S}, not {v}"))?,
        };
        let req = Request {
            project: path("project")?.ok_or("missing `project`: the project's directory, or its .xcodeproj or .xcworkspace")?,
            tool: str_param(p, "tool").filter(|t| *t != "auto").map(Tool::parse).transpose()?,
            os: str_param(p, "target_os").map(Target::parse).transpose()?,
            scheme: argument("scheme")?,
            configuration: argument("configuration")?,
            derived_data: path("derived_data")?,
            simulator: argument("simulator")?,
            module: argument("module")?,
            variant: argument("variant")?,
            target: str_param(p, "target").map(core::bazel_label).transpose()?,
            timeout: Duration::from_secs(timeout_s),
        };
        if let Some(s) = req.simulator.as_deref()
            && !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(format!("`simulator` is a simulator's UDID, not `{s}`"));
        }
        if let Some(m) = &req.module {
            gradle_test::module_path(m)?;
        }
        if let Some(v) = &req.variant {
            core::gradle_args("", v)?;
        }
        req.one_tools_options()?;
        Ok(req)
    }

    /// The options each tool reads, as given: (tool, name).
    fn options(&self) -> Vec<(Tool, &'static str)> {
        [
            (Tool::Xcode, "scheme", self.scheme.is_some()),
            (Tool::Xcode, "derived_data", self.derived_data.is_some()),
            (Tool::Xcode, "simulator", self.simulator.is_some()),
            (Tool::Gradle, "module", self.module.is_some()),
            (Tool::Gradle, "variant", self.variant.is_some()),
            (Tool::Bazel, "target", self.target.is_some()),
        ]
        .into_iter()
        .filter_map(|(t, name, given)| given.then_some((t, name)))
        .collect()
    }

    /// Options of two tools in one call would leave one unread.
    fn one_tools_options(&self) -> Result<(), String> {
        let given = self.options();
        let tool = self.tool.or(given.first().map(|(t, _)| *t));
        match given.iter().find(|(t, _)| Some(*t) != tool) {
            None => Ok(()),
            Some((other, name)) => {
                Err(format!("`{name}` is an option of {}, and this call is for {}", other.name(), tool.map_or("another tool", Tool::name)))
            }
        }
    }

    /// The tool to build with: the one named, the one an option or the system belongs to, else the only
    /// one the project's directory shows.
    fn tool(&self) -> Result<Tool, String> {
        if let Some(t) = self.tool.or(self.options().first().map(|(t, _)| *t)) {
            return Ok(t);
        }
        if is_xcode(&self.project) {
            return Ok(Tool::Xcode);
        }
        let mut found = core::tools_of(&names(&self.project)?);
        match self.os {
            Some(Target::Android) => found.retain(|t| *t != Tool::Xcode),
            Some(_) => found.retain(|t| *t != Tool::Gradle),
            None => {}
        }
        match found[..] {
            [one] => Ok(one),
            [] => Err(format!(
                "nothing in {} says how to build it: no .xcworkspace, .xcodeproj, gradlew or MODULE.bazel (`tool` names one of xcode, gradle, bazel)",
                self.project.display()
            )),
            _ => Err(format!(
                "{} builds with {}: say which with `tool`",
                self.project.display(),
                found.iter().map(|t| t.name()).collect::<Vec<_>>().join(" and ")
            )),
        }
    }
}

/// The deadline in seconds a call's parameters mean: what `schema.rs` checks the advertised default against.
#[cfg(any(test, feature = "testing"))]
pub fn options(p: &Value) -> Result<u64, String> {
    Request::parse(p).map(|r| r.timeout.as_secs())
}

fn is_xcode(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "xcodeproj" || e == "xcworkspace")
}

/// The names in a directory.
fn names(dir: &Path) -> Result<Vec<String>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("project {}: {e}", dir.display()))?;
    Ok(entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}

/// The programs of this host; a test points them at fakes.
#[derive(Default)]
struct Host {
    xcrun: Option<PathBuf>,
    bazel: Option<PathBuf>,
    /// Whether this host has Xcode's simulators, unless a test says so.
    macos: Option<bool>,
    /// Where the locks are, the temp directory unless a test says so: a lock is never removed, since
    /// another call may hold it.
    locks: Option<PathBuf>,
}

/// A build ready to start.
struct Plan {
    tool: Tool,
    os: Option<Target>,
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    leftovers: Leftovers,
    find: Find,
}

/// Where a build's artifacts are named.
enum Find {
    Xcode(Xcodebuild),
    Gradle { module: String, variant: String },
    Bazel { label: String, events: Events },
}

/// Bazel's build events file, removed when the call ends.
struct Events(PathBuf);

impl Events {
    fn new() -> Events {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Events(std::env::temp_dir().join(format!("simee-build-app-{}-{n}.json", std::process::id())))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn call(p: &Value) -> Result<Value, String> {
    run_with(&Host::default(), p)
}

fn run_with(host: &Host, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    if !req.project.exists() {
        return Err(format!("project {} doesn't exist", req.project.display()));
    }
    let plan = match req.tool()? {
        Tool::Xcode => host.plan_xcode(&req)?,
        Tool::Gradle => plan_gradle(&req)?,
        Tool::Bazel => host.plan_bazel(&req)?,
    };
    let _lock = lock(host, &plan, req.timeout)?;
    let command_line = std::iter::once(plan.program.display().to_string()).chain(plan.args.iter().cloned()).collect::<Vec<_>>();
    crate::progress::call_progress(&format!("building with {}", plan.tool.name()));
    let mut command = host.command(&plan, &plan.args);
    let seen = launch::supervise(&mut command, plan.leftovers, req.timeout, OUTPUT_KEPT, &|_| {}, &crate::progress::call_canceled)
        .map_err(|e| e.to_string())?;
    if seen.canceled {
        return Err("canceled: build_app was canceled and its build was ended".into());
    }
    let output = String::from_utf8_lossy(&seen.output);
    let mut v = json!({
        "tool": plan.tool.name(),
        "command": command_line,
        "duration_ms": seen.elapsed.as_millis() as u64,
        "output": tail(&output),
        "output_truncated": seen.truncated || output.len() > OUTPUT_SHOWN,
    });
    let status = match seen.ending {
        Ending::Completed => {
            crate::progress::call_progress("looking for the app it built");
            let found = host.artifacts(&plan)?;
            let os = plan.os.or_else(|| {
                found.apps.first().map(|a| if a.extension().is_some_and(|e| e == "apk") { Target::Android } else { Target::Ios })
            });
            v["target_os"] = json!(os.map(Target::name));
            v["artifacts"] = json!(found.apps);
            match found.apps.first() {
                Some(app) => {
                    v["artifact"] = json!(app);
                    "built"
                }
                None => {
                    v["errors"] = json!([found.missing]);
                    "no_artifact"
                }
            }
        }
        ref ending => {
            v["target_os"] = json!(plan.os.map(Target::name));
            let mut errors = core::errors(&output);
            if plan.tool == Tool::Gradle
                && let Some(advice) = core::jdk_advice(&output, cfg!(windows), cfg!(target_os = "macos"))
            {
                errors.insert(0, advice);
            }
            v["errors"] = json!(errors);
            if let Ending::Exited { code, .. } = ending {
                v["exit_code"] = json!(code);
            }
            if matches!(ending, Ending::TimedOut { .. }) { "timeout" } else { "failed" }
        }
    };
    v["status"] = json!(status);
    v["built"] = json!(status == "built");
    Ok(v)
}

/// One build of a project at a time: two in one build directory fail on its lock or replace each
/// other's artifacts between the build and the answer.
fn lock(host: &Host, plan: &Plan, timeout: Duration) -> Result<emu_hostart::lock::Lock, String> {
    let name = sim_core::desktop_fetch::sha256_hex(plan.cwd.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    emu_hostart::lock::take(
        &host.locks.clone().unwrap_or_else(std::env::temp_dir).join(format!("simee-build-app-{}.lock", &name[..16])),
        timeout,
        &|| crate::progress::call_progress("waiting for another build_app of this project"),
        &crate::progress::call_canceled,
    )
    .map_err(|e| {
        if crate::progress::call_canceled() { "canceled: build_app was canceled while it waited".to_owned() } else { e.to_string() }
    })
}

fn tail(output: &str) -> &str {
    let mut from = output.len().saturating_sub(OUTPUT_SHOWN);
    while !output.is_char_boundary(from) {
        from += 1;
    }
    &output[from..]
}

/// The apps a build left, and what to say when there is none.
struct Found {
    apps: Vec<PathBuf>,
    missing: String,
}

impl Host {
    fn macos(&self) -> bool {
        self.macos.unwrap_or(cfg!(target_os = "macos"))
    }

    fn command(&self, plan: &Plan, args: &[String]) -> Command {
        let mut c = Command::new(&plan.program);
        c.args(args).current_dir(&plan.cwd);
        if self.macos() {
            // The Xcode simee uses, for Bazel's Apple rules and Gradle's too: the one the project being built names,
            // whichever directory this process runs in (a server's is not the caller's).
            xcode_host::apply_in(&mut c, &plan.cwd);
        }
        if plan.tool == Tool::Gradle && !["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().any(|v| std::env::var_os(v).is_some()) {
            let sdk = emu_avd::Env::from_env().sdk_or_default();
            if sdk.is_dir() && !plan.cwd.join("local.properties").exists() {
                c.env("ANDROID_HOME", sdk);
            }
        }
        c
    }

    fn plan_xcode(&self, req: &Request) -> Result<Plan, String> {
        if !self.macos() {
            return Err("unsupported: Xcode builds run on macOS".into());
        }
        let target = req.os.unwrap_or(Target::Ios);
        if target == Target::Android {
            return Err("Xcode builds for Apple simulators: `target_os` is ios, tvos, watchos or visionos".into());
        }
        let project = xcode_project(&req.project)?;
        let dir = project.parent().unwrap_or(Path::new("/")).to_owned();
        let scheme = req.scheme.clone().ok_or_else(|| format!("missing `scheme`: the scheme of {} to build", project.display()))?;
        let build = Xcodebuild {
            scheme,
            configuration: req.configuration.clone().unwrap_or_else(|| "Debug".into()),
            target,
            simulator: req.simulator.clone(),
            derived_data: req.derived_data.clone().unwrap_or_else(|| dir.join("build/SimeeDerivedData")),
            project,
        };
        let mut args = vec!["xcodebuild".to_owned()];
        args.extend(build.build()?);
        let program = self.xcrun.clone().unwrap_or_else(|| xcode_host::xcrun_program().into());
        Ok(Plan { tool: Tool::Xcode, os: Some(target), program, args, cwd: dir, leftovers: Leftovers::Keep, find: Find::Xcode(build) })
    }

    fn plan_bazel(&self, req: &Request) -> Result<Plan, String> {
        let label = req.target.clone().ok_or("missing `target`: the label of the app to build (`//app:app`)")?;
        let apple = match req.os {
            Some(Target::Android) => false,
            Some(_) if !self.macos() => return Err("unsupported: Bazel's Apple rules build on macOS".into()),
            Some(_) => true,
            None => false,
        };
        let bazel = self.bazel.clone().or_else(|| ["bazel", "bazelisk"].iter().find_map(|b| sim_core::exe::find(b)));
        let program = bazel.ok_or("neither bazel nor bazelisk is on the PATH")?;
        let rc = |dir: &Path| std::fs::read_to_string(dir.join(".bazelrc")).unwrap_or_default();
        let configs: Vec<String> = match &req.configuration {
            Some(c) => vec![c.clone()],
            // The configuration a workspace keeps its Android SDK behind, as `host_test` takes it.
            None if !apple => {
                let root = req.project.ancestors().find(|d| bazel_test::WORKSPACE_FILES.iter().any(|f| d.join(f).is_file()));
                bazel_test::config(&rc(root.unwrap_or(&req.project)))
                    .iter()
                    .filter_map(|c| c.strip_prefix("--config="))
                    .map(str::to_owned)
                    .collect()
            }
            None => Vec::new(),
        };
        let events = Events::new();
        let args = core::bazel_args(&label, &configs, apple, &events.0);
        Ok(Plan {
            tool: Tool::Bazel,
            os: req.os,
            program,
            args,
            cwd: req.project.clone(),
            leftovers: Leftovers::KeepServer,
            find: Find::Bazel { label, events },
        })
    }

    /// The apps the build left, the one to install first.
    fn artifacts(&self, plan: &Plan) -> Result<Found, String> {
        match &plan.find {
            Find::Xcode(build) => {
                let mut args = vec!["xcodebuild".to_owned()];
                args.extend(build.settings()?);
                let said = crate::memtools::run_command(self.command(plan, &args), "xcodebuild -showBuildSettings", QUESTION)?;
                let apps = core::xcode_apps(&said.stdout).into_iter().filter(|a| a.is_dir()).collect();
                let missing = format!("the build succeeded, and scheme {} names no .app in its settings that is there", build.scheme);
                Ok(Found { apps, missing })
            }
            Find::Gradle { module, variant } => {
                let usual = plan.cwd.join(gradle_test::module_dir(module)).join("build");
                let mut apps = variant_apks(&usual, variant);
                if apps.is_empty() {
                    // Settings can put a module or its build directory elsewhere: ask Gradle where.
                    let command = self.command(plan, &core::gradle_properties_args(module)?);
                    let said = crate::memtools::run_command(command, "gradle properties", QUESTION)?;
                    apps =
                        core::gradle_build_dir(&said.stdout).filter(|d| *d != usual).map(|d| variant_apks(&d, variant)).unwrap_or_default();
                }
                let missing = format!(
                    "the build succeeded, and there is no signed {variant} APK under {} (an `-unsigned.apk` needs a signingConfig before it installs)",
                    usual.join("outputs/apk").display()
                );
                Ok(Found { apps, missing })
            }
            Find::Bazel { label, events } => {
                let files = bazel_test::built_files(&std::fs::read_to_string(&events.0).unwrap_or_default());
                let (mut apps, ipas) = core::bazel_apps(&files);
                apps.retain(|a| a.exists());
                let missing = match ipas.first() {
                    Some(ipa) => format!(
                        "{label} made {}, which a simulator can't install: give `target_os` (ios) to build it as a .app",
                        ipa.display()
                    ),
                    None => format!("the build succeeded, and {label} made no .apk or .app"),
                };
                Ok(Found { apps, missing })
            }
        }
    }
}

fn xcode_project(path: &Path) -> Result<PathBuf, String> {
    if is_xcode(path) {
        return Ok(path.to_owned());
    }
    let found = core::xcode_projects(&names(path)?);
    match &found[..] {
        [one] => Ok(path.join(one)),
        [] => Err(format!("no .xcworkspace or .xcodeproj in {}", path.display())),
        _ => Err(format!("{} holds {}: give one as `project`", path.display(), found.join(", "))),
    }
}

fn plan_gradle(req: &Request) -> Result<Plan, String> {
    if req.os.is_some_and(|os| os != Target::Android) {
        return Err("Gradle builds Android apps: `target_os` is android".into());
    }
    if req.configuration.is_some() {
        return Err("`configuration` is Xcode's or Bazel's: Gradle's is `variant`".into());
    }
    let wrapper = req.project.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" });
    let program = if wrapper.is_file() {
        wrapper
    } else {
        sim_core::exe::find("gradle").ok_or_else(|| format!("no gradlew in {} and no gradle on the PATH", req.project.display()))?
    };
    let module = req.module.clone().unwrap_or_else(|| "app".into());
    let variant = req.variant.clone().unwrap_or_else(|| "debug".into());
    Ok(Plan {
        tool: Tool::Gradle,
        os: Some(Target::Android),
        program,
        args: core::gradle_args(&module, &variant)?,
        cwd: req.project.clone(),
        leftovers: Leftovers::Keep,
        find: Find::Gradle { module, variant },
    })
}

/// The variant's APKs under a module's build directory, newest first.
fn variant_apks(build: &Path, variant: &str) -> Vec<PathBuf> {
    let root = build.join("outputs/apk");
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut dirs = vec![(root.clone(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < core::APK_DEPTH {
                    dirs.push((path, depth + 1));
                }
            } else if path.strip_prefix(&root).is_ok_and(|p| core::is_variant_apk(p, variant)) {
                found.push((e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), path));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, p)| p).collect()
}

#[cfg(all(test, unix))]
#[path = "build_app_tests.rs"]
mod tests;
