//! `doctor` (#2382): this host against the support matrix and the setup both platforms need, as
//! one API method so the CLI, MCP and the desktop show the same thing. The facts are read here
//! (sysctls, version files, `/dev/kvm`, the SDK's folders, `adb version`, two `xcodebuild`
//! checks on a Mac, free space, two local ports); nothing touches the network, and nothing is
//! changed. What they mean is `sim_core::doctor` (pure, tested on fake hosts); each finding
//! carries a fix: a command, an API method with its parameters, or a doc.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::doctor::{self as core, Facts};
use sim_core::support::{self, Host, HostOs, Kvm, Version};
use sim_core::volume::{Use, Volume};

use crate::bounded;

/// The developer directory and who chose it (`sim_apple_tooling::xcode_host`: `DEVELOPER_DIR`, the selection
/// link, `xcode-select -p`, else the newest installed Xcode with SimulatorKit), with the reason and
/// what was tried.
fn developer_dir() -> (Option<(String, &'static str)>, Option<String>, Vec<Value>) {
    if !cfg!(target_os = "macos") && std::env::var_os("DEVELOPER_DIR").is_none() {
        return (None, None, Vec::new());
    }
    let r = sim_apple_tooling::xcode_host::resolve();
    let tried = r
        .tried
        .iter()
        .map(|c| json!({"developer_dir": c.dir, "source": c.source.label(), "exists": c.exists, "simulator_kit": c.simulator_kit, "version": c.version}))
        .collect();
    match r.chosen {
        Ok(c) => (Some((c.dir, c.source.label())), Some(c.reason), tried),
        // Never an explicit DEVELOPER_DIR (that is always accepted): the message says what was tried.
        Err(e) => (None, Some(e).filter(|e| !e.is_empty()), tried),
    }
}

/// The newest installed Xcode app with SimulatorKit (`/Applications/Xcode-27.2.0.app`).
fn installed_xcode() -> Option<String> {
    let installed = sim_apple_tooling::xcode_host::installed();
    let best = sim_apple_tooling::xcode::newest_installed(&installed, true)?;
    support::xcode_app(&best.dir).map(str::to_owned)
}

/// The selected Xcode: its version and build, read from `Contents/version.plist`.
pub fn xcode(dir: &str) -> Option<(Version, Option<String>)> {
    let app = support::xcode_app(dir)?;
    support::xcode_version(&std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok()?)
}

/// The CoreSimulator version the Xcode at `dir` installs, from its `XcodeSystemResources.pkg`
/// (#3169: no Xcode since at least 26 ships the framework inside the app).
fn xcode_core_simulator(dir: &str) -> Option<String> {
    sim_apple_tooling::xcode_pkg::core_simulator(Path::new(support::xcode_app(dir)?)).ok()
}

/// Whether `emu` carries the hypervisor entitlement (`codesign -d --entitlements`); `None` when
/// codesign can't tell (not macOS, not signed at all reads as `false`).
fn entitled(emu: &Path) -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut cmd = Command::new("/usr/bin/codesign");
    cmd.args(["-d", "--entitlements", "-", "--xml"]).arg(emu);
    Some(has_hypervisor_entitlement(&bounded::stdout(cmd, bounded::PROBE)?))
}

/// Whether an entitlements plist (as `codesign -d --entitlements - --xml` prints it) grants
/// `com.apple.security.hypervisor`.
pub fn has_hypervisor_entitlement(xml: &str) -> bool {
    xml.split_once("<key>com.apple.security.hypervisor</key>").is_some_and(|(_, rest)| rest.trim_start().starts_with("<true/>"))
}

/// `/dev/kvm` on Linux: whether it is there and this user can open it.
fn kvm() -> Option<Kvm> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let node = Path::new("/dev/kvm");
    let accessible = std::fs::OpenOptions::new().read(true).write(true).open(node).is_ok();
    Some(Kvm { present: node.exists(), accessible })
}

/// Windows: the Hypervisor Platform's state from `emu-whpx`'s probe (#3671); `None` off Windows.
pub fn whpx_report() -> Option<sim_core::whpx::Report> {
    crate::tooling::whpx_report()
}

/// The first line `adb version` prints, as its version (`1.0.41`).
fn adb_tool(path: &Path) -> core::Tool {
    let mut cmd = Command::new(path);
    cmd.arg("version");
    let version = bounded::stdout(cmd, bounded::PROBE).and_then(|text| {
        let line = text.lines().find(|l| l.contains("version"))?;
        Some(line.rsplit(' ').next().unwrap_or(line).trim().to_owned())
    });
    core::Tool { path: path.display().to_string(), version }
}

/// Installed system images: `<sdk>/system-images/<api>/<tag>/<abi>/` holding a `system.img` or
/// a `source.properties`.
pub fn images(sdk: &Path) -> Vec<core::Image> {
    let dirs = |p: &Path| -> Vec<(String, PathBuf)> {
        let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| Some((e.file_name().to_str()?.to_owned(), e.path())))
            .collect();
        v.sort();
        v
    };
    let mut out = Vec::new();
    for (api, a) in dirs(&sdk.join("system-images")) {
        for (tag, t) in dirs(&a) {
            for (abi, dir) in dirs(&t) {
                if dir.join("system.img").is_file() || dir.join("source.properties").is_file() {
                    out.push(core::Image { id: format!("system-images;{api};{tag};{abi}"), abi });
                }
            }
        }
    }
    out
}

/// The renderer an emulator would use for `sdk`, and whether it is the SDK's own `emulator/lib64`
/// chosen over a renderer simee has installed.
pub fn renderer(sdk: &Path) -> core::Renderer {
    let over = std::env::var_os(emu_sdk::renderer::OVERRIDE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    renderer_with(sdk, over.as_deref())
}

/// [`renderer`] with `over` as `SIMEE_RENDERER`. The strict choice, never the lenient one: a bad
/// override is reported (with where it came from), not hidden by a fall back.
pub fn renderer_with(sdk: &Path, over: Option<&Path>) -> core::Renderer {
    use emu_sdk::renderer::{self, Source};
    let named = over.map(|d| (d.to_path_buf(), renderer::OVERRIDE_ENV));
    match renderer::choose_named(sdk, named) {
        Ok(Some(c)) => core::Renderer {
            // With what was passed over: Google's runs where simee's own is the default and isn't installed.
            source: Some(format!("{} ({})", c.lib64.display(), [vec![c.reason], c.skipped].concat().join("; "))),
            problem: None,
            bad_override: false,
            sdk_over_simee: (c.source == Source::SdkPackage)
                .then(|| renderer::installed(sdk).into_iter().next())
                .flatten()
                .map(|i| (c.lib64.display().to_string(), i.lib64().display().to_string())),
        },
        Ok(None) => core::Renderer {
            problem: Some("the SDK has no emulator/lib64 and simee's renderer isn't installed".to_owned()),
            ..core::Renderer::default()
        },
        Err(e) => core::Renderer { problem: Some(e), bad_override: over.is_some(), ..core::Renderer::default() },
    }
}

fn busy(port: u16) -> bool {
    TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).is_err()
}

fn android_facts(emu_entitled: Option<bool>) -> (core::Android, Option<PathBuf>) {
    let choice = emu_avd::SdkChoice::from_env();
    let env = emu_avd::Env::from_env();
    let root = choice.root.clone();
    let adb = sim_android::Android::from_env().adb();
    let launches = sim_android::emu_launch_preview();
    let chosen = sim_android::emu_binary();
    let sign_hint = launches
        .as_deref()
        .filter(|_| emu_entitled == Some(false))
        .map(|p| sim_core::emu_help::sign_hint(sim_core::state_dir::state_dir().as_deref(), p));
    let facts = core::Android {
        sdk_root: root.as_ref().map(|p| p.display().to_string()),
        sdk_source: choice.source.label().to_owned(),
        sdk_warnings: choice.warnings,
        avd_home: env.avd_home.display().to_string(),
        avd_home_exists: env.avd_home.is_dir(),
        avds_left: avds_left(&env.avd_home, &emu_avd::Env::usual_avd_home()),
        adb: adb.as_deref().map(adb_tool),
        adb_server: Some(TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], 5037)), Duration::from_millis(250)).is_ok()),
        renderer: root.as_deref().map(renderer).unwrap_or_default(),
        images: root.as_deref().map(images).unwrap_or_default(),
        emu: launches.as_ref().map(|l| core::Emu { chosen: chosen.display().to_string(), launches: l.display().to_string() }),
        sign_hint,
        jdk: (root.is_some() && sim_android::jdk::needed()).then(jdk),
    };
    (facts, launches)
}

/// The JDK the on-device programs are built with, in a checkout whose sources changed since simee's own dexes were built.
fn jdk() -> core::JdkReport {
    let places = sim_android::jdk::Places::from_env();
    let survey = places.survey();
    core::JdkReport {
        other_on_path: survey.used.as_ref().and_then(|j| places.other_on_path(j)),
        used: survey.used.as_ref().map(sim_android::jdk::Jdk::describe),
        rejected: survey.rejected.into_iter().map(|r| (r.from.to_owned(), r.problem)).collect(),
    }
}

/// The feature matrix's rows, of one platform when `scope` names it.
pub fn features(host: &support::Host, scope: Option<sim_core::platform::Platform>) -> Vec<support::Status> {
    support::evaluate(host).into_iter().filter(|f| scope.is_none_or(|s| s.as_str() == f.platform)).collect()
}

/// Everything `doctor` returns. `platform` judges the host for that platform's devices alone (#6024).
pub fn call(s: &mut crate::session::Session, p: &Value) -> Result<Value, String> {
    let scope = crate::params::opt_platform(p)?;
    let recommend = crate::params::opt_bool(p, "recommend")?.unwrap_or(false);
    if recommend && scope == Some(sim_core::platform::Platform::Ios) {
        return Err("recommend is about Android devices: leave platform out, or use android".into());
    }
    if !recommend && p.get("project_file").is_some_and(|v| !v.is_null()) {
        return Err("project_file goes with recommend: true".into());
    }
    // A mistake in the project file is a finding: the rest of the report is still wanted.
    let (pinned, bad_project) = match if recommend { crate::recommend::pinned(p)? } else { Ok(None) } {
        Ok(pinned) => (pinned, None),
        Err(why) => (None, Some(why)),
    };
    let m = sim_host::machine();
    let (dev, reason, tried) = developer_dir();
    let xc = dev.as_ref().and_then(|(d, _)| xcode(d));
    let os = HostOs::HOST;
    let emu_probe = sim_android::emu_launch_preview();
    let emu_entitled = emu_probe.as_deref().and_then(entitled);
    let (android, emu) = android_facts(emu_entitled);
    let whpx = whpx_report();
    let host = Host {
        os: Some(os),
        kvm: kvm(),
        own_cpu: cfg!(all(target_os = "linux", target_arch = "x86_64")),
        whpx: whpx.as_ref().map(|r| r.state == sim_core::whpx::State::Enabled),
        whpx_state: whpx,
        chip: m.chip,
        macos: m.macos,
        xcode: xc.as_ref().map(|x| x.0),
        // Looked for only when no Xcode is in use (the fix names it).
        installed_xcode: if xc.is_none() && os == HostOs::MacOs { installed_xcode() } else { None },
        developer_dir_env: std::env::var_os("DEVELOPER_DIR").is_some_and(|v| !v.is_empty()),
        hv_support: m.hv_support,
        // An emu codesign couldn't read counts as unsigned: it can't be shown to be entitled.
        emu_entitled: emu.as_ref().map(|_| emu_entitled.unwrap_or(false)),
    };
    // Each installed Xcode asked once, all at the same time; none for Android's devices alone.
    let first_runs = (scope != Some(sim_core::platform::Platform::Android))
        .then(|| crate::tooling::apple::first_runs(dev.as_ref().map(|(d, _)| d.as_str())));
    let first_run = |dir: &str| first_runs.iter().flatten().find(|x| x.dir == dir);
    let apple = match (&dev, os) {
        (Some((dir, _)), HostOs::MacOs) if xc.is_some() => Some(core::Apple {
            license_accepted: first_run(dir).and_then(|x| x.license_accepted),
            first_launch_done: first_run(dir).and_then(|x| x.first_launch_done),
            core_simulator: sim_apple_tooling::xcode_host::api_host().core_simulator,
            xcode_core_simulator: xcode_core_simulator(dir),
            prebuilt_helpers: sim_apple_tooling::prebuilt::count(),
        }),
        _ => None,
    };
    let state = sim_core::state_dir::state_dir();
    let avd_home = emu_avd::Env::from_env().avd_home;
    let disk = [("AVDs and their disks", Some(avd_home)), ("simee's state", state)]
        .into_iter()
        .filter_map(|(what, p)| {
            let p = p?;
            Some(core::Disk { what, free_bytes: crate::tooling::change::free_bytes(&p), path: p.display().to_string() })
        })
        .collect();
    let facts = Facts {
        host: host.clone(),
        arch: std::env::consts::ARCH.to_owned(),
        android,
        apple,
        audio: sim_camera::tcc::screen_capture_access()
            .map(|screen_access| core::AudioPermission { screen_access, app: crate::audio_permission::app() }),
        disk,
        ports: [5554, 5555].into_iter().map(|port| core::Port { port, busy: busy(port) }).collect(),
    };
    let directories = directories();
    // What `findings` says of a directory that isn't there is wrong when its whole drive is away.
    let away: Vec<_> =
        directories.iter().filter_map(|r| Some((r.name, sim_core::mounts::missing(Path::new(r.path.as_deref()?))?))).collect();
    let mut findings = core::findings(&facts);
    findings.retain(|f| !away.iter().any(|(_, m)| f.finding.contains(&m.dir.display().to_string())));
    findings
        .extend(away.iter().filter(|(name, _)| core::directory_counts(name, scope)).map(|(name, m)| sim_core::mounts::finding(name, m)));
    let mut volumes = volumes();
    for (_, v) in volumes.iter_mut().filter(|(uses, v)| uses.contains(&Use::Avd) && v.clones == Some(false)) {
        v.largest_device = emu_avd::volume::largest_device(&emu_avd::Env::from_env().avd_home);
    }
    findings.extend(
        volumes
            .iter()
            .flat_map(|(uses, v)| uses.iter().filter(|u| core::use_counts(**u, scope)).flat_map(|u| sim_core::volume::findings(*u, v))),
    );
    if let Some(scope) = scope {
        findings = core::scoped(findings, scope);
    }
    findings.extend(bad_project.map(|why| core::Finding {
        area: "android",
        id: "project_file",
        status: core::Level::Fail,
        finding: format!("the project file can't be used, so a boot with it stops, and its pins aren't judged: {why}"),
        fix: Some(core::Fix::Doc { doc: sim_core::android_pins::DOC.to_owned() }),
    }));
    let recommended = recommend
        .then(|| {
            let known = crate::recommend::Known {
                sdk: facts.android.sdk_root.as_deref().map(Path::new),
                images: &facts.android.images,
                emu: emu.as_deref(),
                kvm: host.kvm,
                whpx: host.whpx_state.as_ref(),
                cpus: std::thread::available_parallelism().ok().and_then(|n| u32::try_from(n.get()).ok()),
                pinned: pinned.clone(),
            };
            crate::recommend::here(s, &known)
        })
        .transpose()?;
    let health = sim_host::global().report(sim_host::Thresholds::default());
    let health = serde_json::to_value(health).ok();
    let mut report = json!({
        "os": os,
        "arch": facts.arch,
        "chip": {"family": m.chip, "cpu": m.cpu, "model": m.model, "translated": m.translated},
        "macos": {"version": m.macos, "build": m.macos_build},
        "xcode": {
            "version": xc.as_ref().map(|x| x.0),
            "build": xc.as_ref().and_then(|x| x.1.clone()),
            "developer_dir": dev.as_ref().map(|d| &d.0),
            "selected_by": dev.as_ref().map(|d| d.1),
            "reason": reason,
            "tried": tried,
            "installed": first_runs.map(|r| r.iter().map(crate::tooling::apple::FirstRun::json).collect::<Vec<_>>()),
        },
        "hypervisor": {
            "hv_support": m.hv_support,
            "kvm": host.kvm.map(|k| json!({"present": k.present, "accessible": k.accessible})),
            "whpx": host.whpx,
            "whpx_state": host.whpx_state.as_ref().map(|r| r.state),
            "whpx_reason": host.whpx_state.as_ref().map(|r| &r.reason),
            "emu": emu.as_ref().map(|p| p.display().to_string()),
            "emu_entitled": emu_entitled,
        },
        "health": health.as_ref().map(|h| json!({
            "thermal_state": h["thermal_state"],
            "power": h["snapshot"]["power"]["summary"],
            "verdict": h["verdict"]["verdict"],
            "reason": h["verdict"]["reason"],
        })),
        "encoder": core::encoder_report(os, sim_encode::available()),
        "features": features(&host, scope),
        "floors": support::FLOORS,
        "directories": directories,
        "volumes": volumes.iter().map(|(uses, v)| {
            let mut row = serde_json::to_value(v).unwrap_or_default();
            row["uses"] = json!(uses);
            row
        }).collect::<Vec<_>>(),
        "findings": findings,
        "summary": core::summary(&findings, scope),
    });
    if let Some(r) = recommended {
        report["recommended"] = r;
    }
    Ok(report)
}

/// Every directory of this process and what set it: simee's own, then where devices, the SDK and,
/// on a Mac, simulators and Xcodes are (#5612). `identity` has them as they were at its start.
pub fn directories() -> Vec<sim_core::dirs::Row> {
    use sim_core::dirs::{Row, SDK_ENV, XCODE_ENV};
    let mut rows = sim_core::dirs::report();
    let path = |p: &Path| Some(p.display().to_string());
    let avd = emu_avd::Env::from_env().avd_home;
    rows.push(Row { name: "avd", path: path(&avd), set_by: emu_avd::Env::avd_home_set_by().unwrap_or("default") });
    let sdk = emu_avd::SdkChoice::from_env();
    let set_by = match sdk.source {
        emu_avd::SdkSource::Default | emu_avd::SdkSource::None => "default",
        emu_avd::SdkSource::Simee => SDK_ENV,
        other => other.label(),
    };
    rows.push(Row { name: "android_sdk", path: sdk.root.as_deref().and_then(path), set_by });
    if cfg!(target_os = "macos") {
        let env = std::env::var_os(sim_core::device::DEVICE_SET_ENV).is_some_and(|v| !v.is_empty());
        let set = crate::default_device_set().ok().flatten();
        // The desktop's own option is `SIMEE_SET` (`use_device_set`).
        let set_by = if set.is_none() {
            "default"
        } else if env {
            sim_core::device::DEVICE_SET_ENV
        } else {
            "SIMEE_SET"
        };
        rows.push(Row { name: "ios_device_set", path: set, set_by });
        let set_by = if sim_core::dirs::xcode_dir().is_some() { XCODE_ENV } else { "default" };
        rows.push(Row { name: "xcode", path: Some(sim_apple_tooling::apple_setup::xcode_dir()), set_by });
    }
    rows
}

/// The file systems simee's directories are on, each tried once, and what each is used for.
fn volumes() -> Vec<(Vec<Use>, Volume)> {
    let dirs = [
        (Use::Avd, Some(emu_avd::Env::from_env().avd_home)),
        (Use::Sdk, emu_avd::SdkChoice::from_env().root),
        (Use::State, sim_core::state_dir::state_dir()),
        (Use::Cache, sim_core::dirs::cache_dir()),
    ];
    volumes_of(dirs.into_iter().filter_map(|(u, d)| Some((u, d?))).filter(|(_, d)| sim_core::mounts::missing(d).is_none()))
}

pub fn volumes_of(dirs: impl Iterator<Item = (Use, std::path::PathBuf)>) -> Vec<(Vec<Use>, Volume)> {
    let mut out: Vec<(Option<u64>, Vec<Use>, Volume)> = Vec::new();
    for (u, dir) in dirs {
        // One that isn't there yet will be on its parent's.
        let on = dir.ancestors().find_map(|p| std::fs::metadata(p).ok()).map(|m| sim_core::hostfs::MetadataExt::dev(&m));
        match out.iter_mut().find(|(d, _, v)| d.is_some() && *d == on && v.problem.is_none()) {
            Some((_, uses, _)) => uses.push(u),
            None => out.push((on, vec![u], emu_avd::volume::measure(&dir))),
        }
    }
    out.into_iter().map(|(_, uses, v)| (uses, v)).collect()
}

/// The directory AVDs are usually in and how many it has, when that isn't `home`, where simee
/// looks: changing the option moves none, so they seem gone.
pub fn avds_left(home: &Path, usual: &Path) -> Option<(String, usize)> {
    if home == usual {
        return None;
    }
    let ini = |e: &std::fs::DirEntry| e.path().extension().is_some_and(|x| x == "ini") && e.path().with_extension("avd").is_dir();
    let n = std::fs::read_dir(usual).into_iter().flatten().flatten().filter(ini).count();
    (n > 0).then(|| (usual.display().to_string(), n))
}
