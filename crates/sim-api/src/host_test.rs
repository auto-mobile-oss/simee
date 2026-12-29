//! `host_test` (#4486): an Android module's JUnit tests run with no emulator and no KVM, and the
//! answer in the shape of an instrumentation run (`sim_core::host_test`).
//!
//! Two paths behind one method (`backend: auto|native|stock`, `backend.rs`):
//!
//! - **native**: host ART (docs/research/host-art.md). The tests are dex, jar or APK files that
//!   already exist (`tests` holds the test classes, `classpath` the app, its libraries and JUnit);
//!   with only `project` and `module`, the module's Bazel build makes them first (its `:tests_dex`), or
//!   `emu_hostart::prepare` with Gradle for a module that has none. `emu-hostart` starts
//!   the pinned runtime over them as a child with a recorded PID, a timeout and bounded output. `framework: true` puts an API 35 system image's `android.*` on the boot
//!   classpath, with layoutlib's natives. The runtime is fetched through `emu-sdk` on the first
//!   call that says `install: true`, checked against its pin, and kept. Linux x86_64 has R8's Android 15
//!   build, an Apple silicon Mac simee's own Android 16 one (#5102), without `framework` so far.
//! - **stock**: the project's own build tool (`project`, `module`). A module with a Bazel package runs
//!   its `:tests` target (#4692) on a plain JVM, Robolectric included, and answers from the records its
//!   runner writes (`sim_core::bazel_test`). Any other, or a call that names a Gradle `task`, runs its
//!   Gradle unit test task, whose JUnit XML reports are read into the same records.
//!
//! `auto` runs native when the host and runtime allow it, and stock otherwise when `project` and
//! `module` are given; the answer's `backend_used` says which ran and `fallback_reason` why not the
//! first choice. A Bazel module whose test sources use Robolectric goes to stock before anything is
//! built; for the others making the dex is part of native's check, so a module that doesn't build for it, or
//! whose tests need Robolectric (#4692) or hold a class D8 refuses, goes to stock whole. A run whose tests fail answers with
//! `passed: false` (and the `failure` the envelope carries); only a run that couldn't start is an
//! error.

use std::path::{Path, PathBuf};
use std::time::Duration;

use emu_hostart::run::{self, Job};
use emu_hostart::{launch, runtime::Runtime};
use emu_sdk::hostart::{self as provision, Pinned};
use serde_json::{Value, json};
use sim_core::host_art::{self, ApiProfile, Build, Framework};
use sim_core::host_test::{self, Ending, Run, Status, Test};
use sim_core::platform::Platform;
use sim_core::{bazel_test, gradle_test, junit_xml};

use crate::params::{opt_bool, opt_u64, str_param};

pub(crate) const METHODS: &[&str] = &["host_test"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The platform Gradle's test classes are dexed against (`platforms;android-35`) unless `api` names one.
const GRADLE_API: u32 = 35;

/// The most a run may take, whatever `timeout_s` says.
const MAX_TIMEOUT_S: u64 = 4 * 3600;
/// A run's default deadline, per process.
const DEFAULT_TIMEOUT_S: u64 = 900;
/// The most processes one run may start.
const MAX_JOBS: u64 = 16;
/// The bytes of a process's output kept while it runs, and the part of them the answer carries.
pub(crate) const OUTPUT_KEPT: usize = 64 << 10;
/// What is read of a Bazel query: a suite of many targets is some KB for each.
const QUERY_KEPT: usize = 8 << 20;
pub(crate) const OUTPUT_SHOWN: usize = 16 << 10;

/// What the call asked for, checked.
#[derive(Debug)]
struct Request {
    tests: Vec<PathBuf>,
    classpath: Vec<PathBuf>,
    filter: Option<String>,
    timeout: Duration,
    /// `None`: [`Request::jobs`] picks.
    jobs: Option<usize>,
    /// `None`: on for an Android module whose dex this makes, else off.
    framework: Option<bool>,
    /// The runtime's own when not given.
    api: Option<u32>,
    system_image: Option<PathBuf>,
    install: bool,
    project: Option<PathBuf>,
    module: Option<String>,
    task: Option<String>,
    cwd: Option<PathBuf>,
}

/// A path list: one string, or an array of them.
fn paths(p: &Value, key: &str) -> Result<Vec<PathBuf>, String> {
    let one = |v: &Value| -> Result<PathBuf, String> {
        let s = v.as_str().filter(|s| !s.is_empty()).ok_or_else(|| format!("`{key}` holds paths (strings), not {v}"))?;
        std::path::absolute(s).map_err(|e| format!("{s}: {e}"))
    };
    match p.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a.iter().map(one).collect(),
        Some(v) => Ok(vec![one(v)?]),
    }
}

pub(crate) fn optional_path(p: &Value, key: &str) -> Result<Option<PathBuf>, String> {
    match str_param(p, key) {
        None => Ok(None),
        Some("") => Err(format!("`{key}` is empty")),
        Some(s) => std::path::absolute(s).map(Some).map_err(|e| format!("{s}: {e}")),
    }
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let timeout_s = match p.get("timeout_s").filter(|v| !v.is_null()) {
            None => DEFAULT_TIMEOUT_S,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=MAX_TIMEOUT_S).contains(n))
                .ok_or_else(|| format!("`timeout_s` is whole seconds from 1 to {MAX_TIMEOUT_S}, not {v}"))?,
        };
        let jobs = match p.get("jobs").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .filter(|n| (1..=MAX_JOBS).contains(n))
                    .ok_or_else(|| format!("`jobs` is a whole number from 1 to {MAX_JOBS}, not {v}"))? as usize,
            ),
        };
        let api = match opt_u64(p, "api") {
            None => None,
            Some(n) => u32::try_from(n).map(Some).map_err(|_| format!("`api` {n} is not an API level"))?,
        };
        let filter = match str_param(p, "filter") {
            None => None,
            Some(f) => {
                host_test::check_filter(f)?;
                Some(f.to_owned())
            }
        };
        let module = str_param(p, "module").map(str::to_owned);
        if let Some(m) = &module {
            gradle_test::module_path(m)?;
        }
        let task = str_param(p, "task").map(str::to_owned);
        if let Some(t) = &task {
            gradle_test::check_task(t)?;
        }
        Ok(Request {
            tests: paths(p, "tests")?,
            classpath: paths(p, "classpath")?,
            filter,
            timeout: Duration::from_secs(timeout_s),
            jobs,
            framework: opt_bool(p, "framework")?,
            api,
            system_image: optional_path(p, "system_image")?,
            install: opt_bool(p, "install")?.unwrap_or(false),
            project: optional_path(p, "project")?,
            module,
            task,
            cwd: optional_path(p, "cwd")?,
        })
    }
}

impl Request {
    /// The processes to use: the number asked for, one for a filter that names one class (nothing to
    /// split, and no listing process to pay for), else the host's physical cores.
    fn jobs(&self) -> usize {
        let one_class = self.filter.as_deref().is_some_and(|f| !host_test::split_filter(f).0.contains('*'));
        self.jobs.unwrap_or_else(|| if one_class { 1 } else { run::default_jobs().min(MAX_JOBS as usize) })
    }
}

/// A Gradle build's failure, with why Bazel, which a Bazel package asks first, didn't build the tests: without it the
/// error blames a Gradle build the package may not have.
pub(crate) fn after_bazel(error: String, bazel: Option<&str>) -> String {
    match bazel {
        Some(why) => format!("{error} (Bazel was tried first: {why})"),
        None => error,
    }
}

/// The numbers a call's defaults decide, as (the deadline in seconds, the API level):
/// what `schema.rs` checks the advertised defaults against.
#[cfg(test)]
pub(crate) fn options(p: &Value) -> Result<(u64, u32), String> {
    Request::parse(p).map(|r| (r.timeout.as_secs(), r.api.unwrap_or(host_art::LINUX_X86_64.profile.api)))
}

/// Where things are on this host; a test points them at fakes.
pub(crate) struct Host {
    pub(crate) sdk_root: PathBuf,
    pub(crate) runtime: Pinned,
    pub(crate) layoutlib: Pinned,
    /// The directory a run's scratch files go in.
    pub(crate) work_root: PathBuf,
    /// `python3`; found on the PATH unless a test names one.
    pub(crate) python: Option<PathBuf>,
    /// `bazel`; the same.
    pub(crate) bazel: Option<PathBuf>,
    /// `os` and `arch` as host ART's gate sees them; real unless a test says otherwise.
    pub(crate) gate: Option<(String, String)>,
}

impl Host {
    pub(crate) fn real() -> Host {
        Host {
            sdk_root: emu_avd::Env::from_env().sdk_or_default(),
            runtime: *emu_hostart::support().map_or(&provision::RUNTIME, provision::runtime_pin),
            layoutlib: *emu_hostart::support().map_or(&provision::LAYOUTLIB, |b| provision::layoutlib_pin(b.profile)),
            work_root: std::env::temp_dir(),
            python: None,
            bazel: None,
            gate: None,
        }
    }

    pub(crate) fn support(&self) -> Result<&'static Build, String> {
        match &self.gate {
            None => emu_hostart::support().map_err(|e| e.to_string()),
            Some((os, arch)) => host_art::build_for(os, arch).map_err(|why| format!("unsupported: {why}")),
        }
    }

    fn sdk(&self) -> emu_sdk::Sdk {
        self.quiet(emu_sdk::Sdk::at(&self.sdk_root))
    }

    /// The SDK to install into; its progress goes to the call, never to stdout.
    fn install_into(&self) -> Result<emu_sdk::Sdk, String> {
        emu_sdk::Sdk::new(&self.sdk_root).map(|s| self.quiet(s)).map_err(|e| e.to_string())
    }

    fn quiet(&self, mut sdk: emu_sdk::Sdk) -> emu_sdk::Sdk {
        sdk.quiet = true;
        sdk.hooks.progress = Some(std::sync::Arc::new(|m: &str| crate::progress::call_progress(m)));
        sdk.hooks.canceled = Some(std::sync::Arc::new(crate::progress::call_canceled));
        sdk
    }

    /// The runtime's directory when it is installed; `None` is one [`Host::open_runtime`] may fetch.
    pub(crate) fn installed_runtime(&self, build: &'static Build, install: bool) -> Result<Option<PathBuf>, String> {
        let runtime = self.sdk().installed_host_art(build);
        if runtime.is_none() && !install {
            return Err(format!(
                "host ART isn't installed under {}: pass `install: true` to fetch the pinned runtime (a {} download, {} installed), checked against its pin",
                self.sdk_root.display(),
                emu_sdk::format_size(self.runtime.size),
                build.installed
            ));
        }
        Ok(runtime)
    }

    /// The system image to read the framework out of, once layoutlib is there or may be fetched.
    pub(crate) fn image(&self, profile: &ApiProfile, named: Option<&Path>, install: bool) -> Result<PathBuf, String> {
        if self.sdk().installed_layoutlib(profile).is_none() && !install {
            return Err(format!(
                "layoutlib's native runtime isn't installed under {}: pass `install: true` to fetch it ({} download, checked against its pin)",
                self.sdk_root.display(),
                emu_sdk::format_size(self.layoutlib.size)
            ));
        }
        match named {
            Some(img) if img.is_file() => Ok(img.to_owned()),
            Some(img) => Err(format!("system_image {} isn't a file", img.display())),
            None => find_image(&self.sdk_root, profile).ok_or_else(|| {
                format!(
                    "no API {} {} system image under {}: install one (`emu -provision {} -tag default -abi {}`) or name `system_image`",
                    profile.api,
                    profile.image_abi,
                    self.sdk_root.display(),
                    profile.api,
                    profile.image_abi
                )
            }),
        }
    }

    pub(crate) fn open_runtime(&self, build: &'static Build, installed: Option<PathBuf>) -> Result<Runtime, String> {
        let dir = match installed {
            Some(d) => d,
            None => {
                crate::progress::call_progress("installing the pinned host ART runtime");
                self.install_into()?.install_host_art(&self.runtime, build).map_err(|e| e.to_string())?
            }
        };
        let runtime = Runtime::at(dir, build).map_err(|e| e.to_string())?;
        Ok(runtime.with_mapped_boot_jars(&self.sdk_root.join("simee/host-art/boot"), &crate::progress::call_canceled))
    }

    /// Where what is read out of system images is kept.
    pub(crate) fn framework_cache(&self) -> PathBuf {
        self.sdk_root.join("simee/host-art/framework")
    }

    pub(crate) fn open_framework(&self, image: &Path, profile: &ApiProfile) -> Result<Framework, String> {
        let layoutlib = match self.sdk().installed_layoutlib(profile) {
            Some(d) => d,
            None => {
                crate::progress::call_progress("installing layoutlib's native runtime");
                self.install_into()?.install_layoutlib(&self.layoutlib, profile).map_err(|e| e.to_string())?
            }
        };
        crate::progress::call_progress("reading the framework out of the system image");
        let cache = self.framework_cache();
        std::fs::create_dir_all(&cache).map_err(|e| format!("{}: {e}", cache.display()))?;
        emu_hostart::framework::prepare(image, &layoutlib, &cache, profile, &crate::progress::call_canceled).map_err(|e| e.to_string())
    }
}

pub(crate) fn call(_s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "host_test" {
        return Err(format!("`{method}` is not a host_test method"));
    }
    run_with(&Host::real(), p)
}

fn run_with(host: &Host, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    if req.tests.is_empty() && req.project.is_none() {
        return Err("host_test needs `project` and `module` (a Bazel or Gradle project: either path) or `tests` (dex, jar or APK files holding the tests: the native path)".into());
    }
    let auto = matches!(str_param(p, "backend"), None | Some("auto"));
    let mut ctx = Ctx { host, req: &req, stock_can: auto && req.project.is_some() && req.module.is_some() };
    crate::backend::run(
        "host_test",
        Platform::Android,
        p,
        &mut ctx,
        |_| None,
        (|c: &mut Ctx| c.native_check(), |c: &mut Ctx, found| c.native_act(found)),
        (|c: &mut Ctx| c.stock_check(), |c: &mut Ctx, found| c.stock_act(found)),
    )
}

struct Ctx<'a> {
    host: &'a Host,
    req: &'a Request,
    /// `auto` with a module named, so stock can run what host ART can't.
    stock_can: bool,
}

/// What the native check found.
struct NativeFound {
    build: &'static Build,
    runtime: Option<PathBuf>,
    /// The system image and the profile it is read for, for the framework.
    image: Option<(PathBuf, &'static ApiProfile)>,
    work: WorkDir,
    tests: Vec<PathBuf>,
    classpath: Vec<PathBuf>,
    /// The dex this call made, if it did.
    made: Option<MadeDex>,
}

/// A module's tests as dex, in the call's scratch directory.
struct MadeDex {
    tests: PathBuf,
    classpath: Vec<PathBuf>,
    /// `bazel` or `gradle`.
    with: &'static str,
    /// Why Gradle did it for a module that is Bazel's too.
    note: Option<String>,
    elapsed: Duration,
}

/// A scratch directory of one call, removed with everything in it when the call ends.
pub(crate) struct WorkDir(pub(crate) PathBuf);

impl WorkDir {
    /// A new one under `root`, for this user alone, with a name nobody can know before.
    pub(crate) fn new(root: &Path) -> Result<WorkDir, String> {
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let part = sim_core::entropy::hex(8).map_err(|e| e.to_string())?;
        WorkDir::at(root.join(format!("simee-host-test-{}-{part}", std::process::id())))
    }

    /// The directory `dir`, made here: one that is there already is somebody else's, and an error.
    fn at(dir: PathBuf) -> Result<WorkDir, String> {
        #[cfg(unix)]
        let made = std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir);
        // Windows gives a new folder its parent's access list, and the user's own temporary folder is closed to others.
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&dir);
        made.map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(WorkDir(dir))
    }

    /// Whether `dir` is named as one that the process `pid` made.
    pub(crate) fn is_of(dir: &Path, pid: u32) -> bool {
        dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("simee-host-test-{pid}-")))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The module a call names, checked against the project.
struct Module {
    project: PathBuf,
    path: String,
    dir: PathBuf,
    /// The unit test task: the one named, else its plugins' default.
    task: String,
    android: bool,
}

/// What the stock check found: the build tool that runs the module's tests.
enum StockFound {
    /// `runs`: how many test processes it may start.
    Bazel {
        bazel: PathBuf,
        target: BazelTarget,
        runs: usize,
    },
    Gradle {
        module: Module,
        gradle: PathBuf,
        note: Option<String>,
    },
}

/// A module's `:tests` target in the Bazel workspace it is in.
struct BazelTarget {
    workspace: PathBuf,
    label: String,
    config: Option<&'static str>,
}

impl BazelTarget {
    /// The one a module with a Bazel package would have; only Bazel knows whether it does.
    fn of(dir: &Path) -> Option<BazelTarget> {
        // Without the `..` and links a label can't have, and with the workspace above a relative directory.
        let dir = &real_path(dir)?;
        let any = |dir: &Path, names: &[&str]| names.iter().any(|f| dir.join(f).is_file());
        let workspace = dir.ancestors().find(|d| any(d, &bazel_test::WORKSPACE_FILES)).filter(|_| any(dir, &bazel_test::PACKAGE_FILES))?;
        let rc = std::fs::read_to_string(workspace.join(".bazelrc")).unwrap_or_default();
        Some(BazelTarget { workspace: workspace.to_owned(), label: bazel_test::label(workspace, dir)?, config: bazel_test::config(&rc) })
    }
}

/// `path` with nothing relative or linked in it, in the form programs take: on Windows `canonicalize`
/// answers `\\?\C:\x`, which `cmd.exe` can't have as its working directory.
fn real_path(path: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    let drive = real.to_str().and_then(|p| p.strip_prefix(r"\\?\")).filter(|p| cfg!(windows) && !p.starts_with("UNC\\"));
    Some(drive.map(PathBuf::from).unwrap_or(real))
}

/// The Kotlin and Java sources under a module's test directories (`src/test`, `src/testDebug`, ...).
fn test_sources(module: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<_>>();
    let mut dirs: Vec<PathBuf> = entries(&module.join("src"))
        .into_iter()
        .filter(|e| e.file_name().to_string_lossy().starts_with("test"))
        .map(|e| e.path())
        .collect();
    while let Some(dir) = dirs.pop() {
        for e in entries(&dir) {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(e.path());
            } else if e.path().extension().is_some_and(|x| x == "kt" || x == "java") {
                found.extend(std::fs::read_to_string(e.path()).ok());
            }
        }
    }
    found
}

/// The first `system.img` of an installed image `profile` takes, `default` before the others.
fn find_image(sdk_root: &Path, profile: &ApiProfile) -> Option<PathBuf> {
    let base = sdk_root.join(format!("system-images/android-{}", profile.api));
    let mut tags: Vec<String> = std::fs::read_dir(&base).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    tags.sort_by_key(|t| (t != "default", t.clone()));
    tags.into_iter().map(|t| base.join(t).join(profile.image_abi).join("system.img")).find(|p| p.is_file())
}

impl Ctx<'_> {
    fn module(&self, backend: &str) -> Result<Module, String> {
        let req = self.req;
        let project = req.project.clone().ok_or_else(|| format!("{backend} needs `project`: the Gradle project's directory"))?;
        let module = req
            .module
            .as_deref()
            .ok_or_else(|| format!("{backend} needs `module`: the Gradle module's path (`:protocol`, `:playground:demos`)"))?;
        if !project.is_dir() {
            return Err(format!("project {} isn't a directory", project.display()));
        }
        let dir = project.join(gradle_test::module_dir(module));
        if !dir.is_dir() {
            return Err(format!("module {module} has no directory {} in the project", dir.display()));
        }
        let build = ["build.gradle.kts", "build.gradle"].iter().find_map(|f| std::fs::read_to_string(dir.join(f)).ok()).unwrap_or_default();
        let default = gradle_test::default_task(&build);
        Ok(Module {
            path: gradle_test::module_path(module)?,
            task: req.task.clone().unwrap_or_else(|| default.to_owned()),
            android: default != "test",
            project,
            dir,
        })
    }

    fn native_check(&mut self) -> Result<NativeFound, String> {
        let build = self.host.support()?;
        let req = self.req;
        if req.tests.is_empty() && self.stock_can {
            self.leave_robolectric_to_bazel()?;
        }
        // The dex is given, or made from the module below, once everything cheaper has been checked.
        let make = if req.tests.is_empty() {
            Some(self.module("native, with no `tests`,")?)
        } else {
            emu_hostart::inputs::check(&req.tests)
                .and_then(|()| emu_hostart::inputs::check_classpath(&req.classpath))
                .map_err(|e| e.to_string())?;
            None
        };
        let framework = req.framework.unwrap_or(make.as_ref().is_some_and(|m| m.android));
        let profile = if framework { Some(req.api.map_or(Ok(build.profile), |api| build.api_profile(api))?) } else { None };
        let runtime = self.host.installed_runtime(build, req.install)?;
        let image = match profile {
            Some(profile) => Some((self.host.image(profile, req.system_image.as_deref(), req.install)?, profile)),
            None => None,
        };
        let work = WorkDir::new(&self.host.work_root)?;
        let mut found = NativeFound { build, runtime, image, work, tests: req.tests.clone(), classpath: req.classpath.clone(), made: None };
        if let Some(module) = make {
            crate::progress::call_progress(&format!("building and dexing {}'s unit tests", module.path));
            let made = self.make_dex(&module, &found.work.0)?;
            // Made by this call in its own directory, so ART needn't check every byte of them at each start.
            for jar in std::iter::once(&made.tests).chain(&made.classpath) {
                emu_hostart::mapped::trust(jar).map_err(|e| e.to_string())?;
            }
            emu_hostart::inputs::check(std::slice::from_ref(&made.tests)).map_err(|e| e.to_string())?;
            found.tests = vec![made.tests.clone()];
            found.classpath.splice(0..0, made.classpath.iter().cloned());
            found.made = Some(made);
        }
        self.refuse_robolectric(&found.tests)?;
        if self.stock_can {
            self.leave_refused_to_stock(&found.tests)?;
        }
        Ok(found)
    }

    /// The module's tests as dex: from its Bazel build when it has one with a `tests` target, else from
    /// Gradle's classes. A Bazel build that fails is an error, never a reason to try Gradle.
    fn make_dex(&self, module: &Module, work: &Path) -> Result<MadeDex, String> {
        let note = match self.bazel(module) {
            Some(Ok((bazel, target))) => match self.dex_with_bazel(&bazel, &target, work)? {
                Some(made) => return Ok(made),
                None => Some(no_target(&target)),
            },
            Some(Err(no_bazel)) => Some(no_bazel),
            None => None,
        };
        let req = self.req;
        let python = self.host.python.clone().map_or_else(emu_hostart::prepare::find_python, Ok).map_err(|e| e.to_string())?;
        let made = emu_hostart::prepare::run(&emu_hostart::prepare::Prep {
            python: &python,
            project: &module.project,
            module: if module.path.is_empty() { ":" } else { &module.path },
            task: &module.task,
            api: req.api.unwrap_or(GRADLE_API),
            sdk_root: &self.host.sdk_root,
            cache: &self.host.sdk_root.join("simee/host-art/dex"),
            out: &work.join("dex"),
            timeout: req.timeout,
            on_start: &|_| {},
            canceled: &crate::progress::call_canceled,
        })
        .map_err(|e| after_bazel(e.to_string(), note.as_deref()))?;
        let note = note.map(|n| format!("Gradle built the tests: {n}"));
        Ok(MadeDex { tests: made.tests, classpath: vec![made.classpath], with: "gradle", note, elapsed: made.elapsed })
    }

    /// Builds the dex target beside the module's `tests` and copies what it made to `work`, since a
    /// later build replaces the files. `None` when the package has no `tests`.
    fn dex_with_bazel(&self, bazel: &Path, target: &BazelTarget, work: &Path) -> Result<Option<MadeDex>, String> {
        let _lock = self.lock_workspace(target)?;
        let events = work.join("events.json");
        let label = bazel_test::dex_label(&target.label);
        let args = bazel_test::dex_args(&label, target.config, &events);
        let seen = run_bazel(bazel, target, &args.iter().map(String::as_str).collect::<Vec<_>>(), self.req.timeout, OUTPUT_KEPT)?;
        let printed = tail_text(&seen.output);
        match seen.ending {
            Ending::Completed => {}
            Ending::TimedOut { secs } => return Err(format!("building {label} with Bazel hit the {secs} s timeout")),
            _ if printed.contains(&format!("no such target '{label}'")) => {
                return match self.test_runs(bazel, target)? {
                    None => Ok(None),
                    Some(_) => Err(format!("the project's Bazel build has {} and no {label}, which makes its dex", target.label)),
                };
            }
            _ => return Err(format!("Bazel couldn't build {label}: {}", last_lines(&printed, 20))),
        }
        let dir = work.join("dex");
        let copy = |from: PathBuf| {
            let to = dir.join(from.file_name().unwrap_or_default());
            std::fs::copy(&from, &to).map(|_| to).map_err(|e| format!("{}: {e}", from.display()))
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let jars = bazel_test::dex_jars(&std::fs::read_to_string(&events).unwrap_or_default(), &label)?;
        let mut jars = jars.into_iter().map(copy).collect::<Result<Vec<_>, _>>()?;
        let tests = jars.remove(0);
        Ok(Some(MadeDex { tests, classpath: jars, with: "bazel", note: None, elapsed: seen.elapsed }))
    }

    /// Bazel runs one command of a workspace at a time, but another call's run would replace this
    /// one's files between its end and the reading of them.
    fn lock_workspace(&self, target: &BazelTarget) -> Result<emu_hostart::lock::Lock, String> {
        let name = sim_core::desktop_fetch::sha256_hex(target.workspace.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        emu_hostart::lock::take(
            &self.host.work_root.join(format!("simee-host-test-bazel-{}.lock", &name[..16])),
            self.req.timeout,
            &|| crate::progress::call_progress("waiting for another host_test run in this Bazel workspace"),
            &crate::progress::call_canceled,
        )
        .map_err(|e| e.to_string())
    }

    /// The module's Bazel target and the `bazel` to run it with, or why there is none to run it with.
    /// `None` for a module that isn't a Bazel package, or when the call names a `task`, which is Gradle's.
    fn bazel(&self, module: &Module) -> Option<Result<(PathBuf, BazelTarget), String>> {
        let target = BazelTarget::of(&module.dir).filter(|_| self.req.task.is_none())?;
        let bazel = self.host.bazel.clone().or_else(|| ["bazel", "bazelisk"].iter().find_map(|b| sim_core::exe::find(b)));
        let why = || format!("{} is Bazel's too, but neither bazel nor bazelisk is on the PATH", module.path);
        Some(bazel.ok_or_else(why).map(|b| (b, target)))
    }

    /// Making the dex takes a build, so a module Bazel can test is asked first, by its
    /// sources, whether the tests this call would run need Robolectric (#4692).
    fn leave_robolectric_to_bazel(&self) -> Result<(), String> {
        let dir = self.module("native")?.dir;
        if self.req.task.is_some() || BazelTarget::of(&dir).is_none() {
            return Ok(());
        }
        let names = bazel_test::robolectric_classes(&test_sources(&dir), self.req.filter.as_deref());
        let Some(one) = names.first() else { return Ok(()) };
        Err(format!("{} test class(es) use Robolectric, such as {one}, which host ART doesn't support yet (issue 4692)", names.len()))
    }

    /// Test classes D8 refused run under the project's build tool, so a call that may use it does, whole; `native` runs
    /// the others and reports each of these as an error.
    fn leave_refused_to_stock(&self, tests: &[PathBuf]) -> Result<(), String> {
        let filter = self.req.filter.as_deref();
        let mut refused = emu_hostart::inputs::rejected(tests).map_err(|e| e.to_string())?;
        refused.retain(|r| r.test && host_test::selects_class(filter, &r.class));
        let Some(one) = refused.first() else { return Ok(()) };
        Err(format!(
            "D8 refused {} test class(es), such as {}: {}. `backend: native` runs the rest on host ART",
            refused.len(),
            one.class,
            one.reason
        ))
    }

    /// Host ART has no Robolectric (#4692): the tests this call would run that need it, named.
    fn refuse_robolectric(&self, tests: &[PathBuf]) -> Result<(), String> {
        let class = self.req.filter.as_deref().map(|f| host_test::split_filter(f).0);
        let mut names = emu_hostart::inputs::robolectric(tests).map_err(|e| e.to_string())?;
        names.retain(|n| class.is_none_or(|c| host_test::glob(c, n)));
        if names.is_empty() {
            return Ok(());
        }
        names.sort();
        let shown = names.iter().take(10).map(String::as_str).collect::<Vec<_>>().join(", ");
        Err(format!(
            "{} test class(es) run under Robolectric, which host ART doesn't support yet (issue 4692): {shown}{}. Use `backend: stock`, or a `filter` that leaves them out",
            names.len(),
            if names.len() > 10 { ", ..." } else { "" }
        ))
    }

    fn native_act(&mut self, found: NativeFound) -> Result<Value, String> {
        let req = self.req;
        let runtime = self.host.open_runtime(found.build, found.runtime)?;
        let framework = found.image.as_ref().map(|(image, profile)| self.host.open_framework(image, profile)).transpose()?;
        let dexed = [found.tests.as_slice(), &found.classpath].concat();
        let rejected = emu_hostart::inputs::rejected(&dexed).map_err(|e| e.to_string())?;
        let cwd = req.cwd.clone().or_else(|| module_dir(req.project.as_deref(), req.module.as_deref()));
        let jobs = req.jobs();
        let pids = std::sync::Mutex::new(Vec::new());
        crate::progress::call_progress("running the tests on host ART");
        let report = run::run(&Job {
            runtime: &runtime,
            work: &found.work.0,
            tests: &found.tests,
            classpath: &found.classpath,
            filter: req.filter.as_deref(),
            timeout: req.timeout,
            jobs,
            framework: framework.as_ref(),
            cwd: cwd.as_deref(),
            output_limit: OUTPUT_KEPT,
            on_start: &|pid| pids.lock().unwrap_or_else(|p| p.into_inner()).push(pid),
            canceled: &crate::progress::call_canceled,
        });
        let report = report.map_err(|e| e.to_string())?;
        if report.canceled {
            return Err("canceled: host_test was canceled and its processes were killed".into());
        }
        let mut run = host_test::with_rejected(report.run, &rejected, req.filter.as_deref());
        run.notes.extend(found.made.as_ref().and_then(|m| m.note.clone()));
        let mut v = run.to_json();
        if let Some(made) = found.made {
            v["prepare_ms"] = json!(made.elapsed.as_millis() as u64);
            v["prepared_with"] = json!(made.with);
        }
        v["runtime"] = json!({
            "release": runtime.build().release,
            "profile": if framework.is_some() { "framework" } else { "jvm" },
            "api": framework.as_ref().map(|f| f.profile.api),
            "path": runtime.root().display().to_string(),
        });
        v["pids"] = json!(report.pids);
        v["shards"] = json!(report.shards);
        v["jobs"] = json!(jobs);
        v["duration_ms"] = json!(report.elapsed.as_millis() as u64);
        v["output"] = json!(tail_text(&report.output));
        v["output_truncated"] = json!(report.output_truncated || report.output.len() > OUTPUT_SHOWN);
        v["timeout_s"] = json!(req.timeout.as_secs());
        Ok(v)
    }

    fn stock_check(&mut self) -> Result<StockFound, String> {
        let module = self.module("stock")?;
        let note = match self.bazel(&module) {
            Some(Ok((bazel, target))) => match self.test_runs(&bazel, &target)? {
                Some(runs) => return Ok(StockFound::Bazel { bazel, target, runs }),
                None => Some(no_target(&target)),
            },
            Some(Err(no_bazel)) => Some(no_bazel),
            None => None,
        };
        let wrapper = module.project.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" });
        let gradle = if wrapper.is_file() {
            wrapper
        } else {
            sim_core::exe::find("gradle").ok_or_else(|| {
                let bazel = note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default();
                format!("no gradlew in {} and no gradle on the PATH{bazel}", module.project.display())
            })?
        };
        Ok(StockFound::Gradle { module, gradle, note })
    }

    /// How many test processes the package's `tests` target may start; `None` with no such target. A package that can't be read is an error: Gradle
    /// running instead would hide it.
    fn test_runs(&self, bazel: &Path, target: &BazelTarget) -> Result<Option<usize>, String> {
        let mut args = vec!["query"];
        args.extend(target.config);
        let query = bazel_test::query(&target.label);
        args.extend(["--noshow_progress", "--color=no", &query[0], &query[1]]);
        crate::progress::call_progress(&format!("asking Bazel for {}", target.label));
        let seen = run_bazel(bazel, target, &args, self.req.timeout, QUERY_KEPT)?;
        let output = tail_text(&seen.output);
        match seen.ending {
            Ending::Completed => Ok(Some(bazel_test::test_runs(&String::from_utf8_lossy(&seen.output), self.req.jobs))),
            Ending::Exited { .. } if output.contains("no such target") => Ok(None),
            _ => Err(format!("Bazel can't read {}: {}", target.label, last_lines(&output, 12))),
        }
    }

    fn stock_act(&mut self, found: StockFound) -> Result<Value, String> {
        match found {
            StockFound::Bazel { bazel, target, runs } => self.run_with_bazel(&bazel, &target, runs),
            StockFound::Gradle { module, gradle, note } => self.run_with_gradle(module, &gradle, note),
        }
    }

    fn run_with_bazel(&self, bazel: &Path, target: &BazelTarget, runs: usize) -> Result<Value, String> {
        let req = self.req;
        let work = WorkDir::new(&self.host.work_root)?;
        let events = work.0.join("events.json");
        let _lock = self.lock_workspace(target)?;
        let timeout_s = req.timeout.as_secs();
        let args = bazel_test::args(&target.label, target.config, req.filter.as_deref(), timeout_s, req.jobs, &events);
        crate::progress::call_progress(&format!("building and running {} with Bazel", target.label));
        let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
        let seen = run_bazel(bazel, target, &args_ref, bazel_test::deadline(req.timeout, runs), OUTPUT_KEPT)?;
        let shards = bazel_test::shards(&std::fs::read_to_string(&events).unwrap_or_default());
        let printed = tail_text(&seen.output);
        // 0 and 3: every test passed, and some didn't. Anything else is no answer about the tests.
        let seen_failed = seen.ending == Ending::Exited { code: 3 };
        let ran = seen_failed || seen.ending == Ending::Completed;
        if !ran && !matches!(seen.ending, Ending::TimedOut { .. }) || ran && shards.is_empty() {
            return Err(format!("Bazel couldn't build or run {}: {}", target.label, last_lines(&printed, 20)));
        }
        let (mut results, mut output, mut truncated) = (Vec::new(), Vec::new(), false);
        for (i, shard) in shards.iter().enumerate() {
            results.push(shard_run(shard, timeout_s));
            if shards.len() > 1 {
                let of = if shard.label == target.label { String::new() } else { format!(" ({})", shard.label) };
                output.extend(format!("--- shard {}{of} ---\n", i + 1).bytes());
            }
            let log = shard.files.get("test.log").and_then(|f| std::fs::read(f).ok()).unwrap_or_default();
            truncated |= log.len() > OUTPUT_KEPT;
            output.extend(&log[log.len().saturating_sub(OUTPUT_KEPT)..]);
        }
        if !ran {
            let why = format!("Bazel was stopped after {} s: {}", seen.elapsed.as_secs(), last_lines(&printed, 12));
            results.push(Run::new(Vec::new(), seen.ending, None, vec![why]));
        }
        let mut run = host_test::merge(results);
        if seen_failed && run.ending == Ending::Completed && !run.tests.iter().any(|t| t.status.is_bad()) {
            run.notes.push(format!("Bazel says a test failed, and no result says which: {}", last_lines(&printed, 12)));
            run.ending = Ending::Exited { code: 3 };
        }
        let mut v = run.to_json();
        v["bazel"] = json!({
            "command": format!("{} {}", bazel.display(), args.join(" ")),
            "target": target.label,
            "test_ms": shards.iter().map(|s| s.duration_ms).max(),
        });
        v["shards"] = json!(shards.len());
        v["duration_ms"] = json!(seen.elapsed.as_millis() as u64);
        v["output"] = json!(tail_text(&output));
        v["output_truncated"] = json!(truncated || output.len() > OUTPUT_SHOWN);
        v["timeout_s"] = json!(timeout_s);
        Ok(v)
    }

    fn run_with_gradle(&self, module: Module, gradle: &Path, note: Option<String>) -> Result<Value, String> {
        let req = self.req;
        let Module { project, path, dir, task, .. } = module;
        let args = gradle_test::args(&path, &task, req.filter.as_deref())?;
        let results = dir.join(gradle_test::results_dir(&task));
        // One run of a module at a time, from here until its reports are read: another would remove them,
        // or read this one's. The lock is in the project's cache directory, which `clean` leaves alone.
        let name: String = path.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let _lock = emu_hostart::lock::take(
            &project.join(".gradle/simee").join(format!("host-test{name}.lock")),
            req.timeout,
            &|| crate::progress::call_progress(&format!("waiting for another host_test run of {path} in Gradle")),
            &crate::progress::call_canceled,
        )
        .map_err(|e| e.to_string())?;
        // Reports of an earlier run are not this run's, so none may be left: a class removed since,
        // or a build that fails before its tests, would still show them.
        match std::fs::remove_dir_all(&results) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: an earlier run's reports can't be removed, and would read as this run's: {e}", results.display()));
            }
            _ => {}
        }
        let mut command = std::process::Command::new(gradle);
        command.args(&args).current_dir(&project);
        crate::progress::call_progress(&format!("running Gradle's {path}:{task}"));
        let seen =
            launch::supervise(&mut command, launch::Leftovers::Keep, req.timeout, OUTPUT_KEPT, &|_| {}, &crate::progress::call_canceled)
                .map_err(|e| e.to_string())?;
        if seen.canceled {
            return Err("canceled: host_test was canceled and its processes were killed".into());
        }
        let mut tests = Vec::new();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&results)
            .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect())
            .unwrap_or_default();
        files.sort();
        for f in &files {
            match std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| junit_xml::parse(&t)) {
                Ok(t) => tests.extend(t),
                Err(e) => tests.push(unreadable_report(f, &e)),
            }
        }
        let output = tail_text(&seen.output);
        // A filter that matches nothing fails Gradle's task; it is `no_tests` here, as it is on host ART.
        let no_match = req.filter.is_some() && output.contains("No tests found for given includes");
        if tests.is_empty() && !no_match && !matches!(seen.ending, Ending::Completed | Ending::TimedOut { .. }) {
            return Err(format!(
                "Gradle ({}) wrote no test reports under {} (exit {}): {}",
                gradle.display(),
                results.display(),
                match &seen.ending {
                    Ending::Exited { code } => code.to_string(),
                    other => other.name().to_owned(),
                },
                last_lines(&output, 12)
            ));
        }
        // Gradle exits 1 when a test fails, and then the reports are the answer. With no failed test
        // in them, or with its test process dead, it failed for another reason and tests are missing.
        let died = output.contains("finished with non-zero exit value") && output.contains("Gradle Test Executor");
        let mut notes: Vec<String> = note.map(|n| format!("Gradle ran the tests: {n}")).into_iter().collect();
        let ending = match seen.ending {
            Ending::Completed => Ending::Completed,
            Ending::Exited { .. } if no_match && tests.is_empty() => Ending::Completed,
            Ending::Exited { code: 1 } if !died && tests.iter().any(|t| t.status.is_bad()) => Ending::Completed,
            other => {
                notes.push(format!("Gradle failed and not only because a test did, so tests may be missing: {}", last_lines(&output, 12)));
                other
            }
        };
        notes.push("stock: assumption failures are reported as ignored (Gradle writes both as skipped)".to_owned());
        let run = Run::new(tests, ending, None, notes);
        let mut v = run.to_json();
        v["gradle"] = json!({
            "command": format!("{} {}", gradle.display(), args.join(" ")),
            "task": format!("{path}:{task}"),
            "reports": files.len(),
        });
        v["duration_ms"] = json!(seen.elapsed.as_millis() as u64);
        v["output"] = json!(output);
        v["output_truncated"] = json!(seen.truncated || seen.output.len() > OUTPUT_SHOWN);
        v["timeout_s"] = json!(req.timeout.as_secs());
        Ok(v)
    }
}

fn no_target(target: &BazelTarget) -> String {
    format!("the project's Bazel build has no {}", target.label)
}

/// One Bazel command in the target's workspace. A canceled one is an error.
fn run_bazel(bazel: &Path, target: &BazelTarget, args: &[&str], timeout: Duration, kept: usize) -> Result<launch::Supervised, String> {
    let mut command = std::process::Command::new(bazel);
    command.args(args).current_dir(&target.workspace);
    let seen = launch::supervise(&mut command, launch::Leftovers::KeepServer, timeout, kept, &|_| {}, &crate::progress::call_canceled)
        .map_err(|e| e.to_string())?;
    if seen.canceled { Err("canceled: host_test was canceled, and Bazel ends its test within seconds".into()) } else { Ok(seen) }
}

/// One shard's results: its runner's records, or the JUnit XML of a target with another runner.
fn shard_run(shard: &bazel_test::Shard, timeout_s: u64) -> Run {
    let read = |name: &str| shard.files.get(name).and_then(|f| std::fs::read(f).ok()).map(|b| String::from_utf8_lossy(&b).into_owned());
    if let Some(records) = read(&format!("test.outputs/{}", bazel_test::RESULTS)) {
        let events = host_test::parse(&records);
        let ending = shard.ending(events.done && events.tests.iter().any(|t| t.status.is_bad()), timeout_s);
        return host_test::build(events, ending);
    }
    let (tests, notes) = match read("test.xml").ok_or_else(|| "there is none".to_owned()).and_then(|xml| junit_xml::parse(&xml)) {
        Ok(tests) => (tests, Vec::new()),
        Err(e) => (Vec::new(), vec![format!("Bazel's test.xml can't be read: {e}")]),
    };
    let ending = shard.ending(tests.iter().any(|t| t.status.is_bad()), timeout_s);
    Run::new(tests, ending, None, notes)
}

/// The module's directory in a project, when both are named.
fn module_dir(project: Option<&Path>, module: Option<&str>) -> Option<PathBuf> {
    Some(project?.join(gradle_test::module_dir(module?))).filter(|d| d.is_dir())
}

/// A report file Gradle wrote that can't be read, as an error of the class it is named for
/// (`TEST-<class>.xml`): its tests ran and nothing says how.
fn unreadable_report(file: &Path, why: &str) -> Test {
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Test {
        class: stem.strip_prefix("TEST-").unwrap_or(&stem).to_owned(),
        test: host_test::WHOLE_CLASS.to_owned(),
        status: Status::Error,
        duration_ms: 0,
        stack: Some(format!("{}: this report can't be read: {why}", file.display())),
    }
}

/// The last [`OUTPUT_SHOWN`] bytes of a process's output as text (the cut lands on a character).
pub(crate) fn tail_text(bytes: &[u8]) -> String {
    let from = bytes.len().saturating_sub(OUTPUT_SHOWN);
    String::from_utf8_lossy(&bytes[from..]).trim_start_matches('\u{fffd}').to_owned()
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

// Over a fake `dalvikvm64`, `gradlew` and `python3`, all shell scripts.
#[cfg(all(test, unix))]
#[path = "host_test_tests.rs"]
mod tests;
