//! `doctor`'s findings (#2382): what a host's facts say about each part of the setup, as
//! `{area, id, status, finding, fix}` rows, pure over [`Facts`] so every host (a Mac, Linux with or
//! without KVM, Windows) is tested with a fake. The facts are read by `sim-api`'s `doctor`; the
//! support matrix's verdict per feature is [`support::evaluate`]. A `warn` or `fail` always carries
//! a fix: a command to run, an API method with its parameters, or a doc to read.

use std::cmp::Ordering;

use serde::Serialize;
use serde_json::{Value, json};

use crate::platform::Platform;
use crate::support::{self, Host, HostOs};

/// How bad a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Works.
    Ok,
    /// A fact worth knowing; nothing to do.
    Info,
    /// Works now, but something will go wrong (low disk, no matching image).
    Warn,
    /// A feature can't work until this is fixed.
    Fail,
}

/// One way to fix a finding.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Fix {
    /// A command line for a person to run (it may need `sudo` or a restart).
    Command { command: String },
    /// An API method to call (the front end adds `confirm` where the method asks for it).
    Method { method: &'static str, params: Value },
    /// A document that says what to do.
    Doc { doc: String },
}

fn command(c: impl Into<String>) -> Option<Fix> {
    Some(Fix::Command { command: c.into() })
}

fn doc(d: &str) -> Option<Fix> {
    Some(Fix::Doc { doc: d.to_owned() })
}

fn method(method: &'static str, params: Value) -> Option<Fix> {
    Some(Fix::Method { method, params })
}

/// One row of the report.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub area: &'static str,
    pub id: &'static str,
    pub status: Level,
    pub finding: String,
    pub fix: Option<Fix>,
}

fn row(area: &'static str, id: &'static str, status: Level, finding: impl Into<String>, fix: Option<Fix>) -> Finding {
    Finding { area, id, status, finding: finding.into(), fix }
}

/// A tool found on the host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tool {
    pub path: String,
    /// What it printed for its version; `None`: it didn't answer.
    pub version: Option<String>,
}

/// An installed system image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub id: String,
    pub abi: String,
}

/// The renderer an emulator would use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renderer {
    /// Where it comes from (`simee's, revision 2`, `SIMEE_RENDERER`, `the SDK's emulator/lib64`).
    pub source: Option<String>,
    /// Why none can be chosen.
    pub problem: Option<String>,
    /// `problem` is a bad `SIMEE_RENDERER` (the fix is to unset or correct it, not to install one).
    pub bad_override: bool,
    /// The SDK's own `emulator/lib64` is the renderer in use although simee's renderer is
    /// installed: `(the SDK's lib64, simee's lib64)`.
    pub sdk_over_simee: Option<(String, String)>,
}

/// The `emu` binary: the one configured and the one a launch runs (they differ when a launch
/// stages a copy beside it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Emu {
    pub chosen: String,
    pub launches: String,
}

/// Android's setup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Android {
    pub sdk_root: Option<String>,
    /// What chose the SDK root (`ANDROID_HOME`, `ANDROID_SDK_ROOT`, `the standard location`).
    pub sdk_source: String,
    pub sdk_warnings: Vec<String>,
    pub avd_home: String,
    pub avd_home_exists: bool,
    /// The usual AVD directory and how many it has, when simee looks in another.
    pub avds_left: Option<(String, usize)>,
    pub adb: Option<Tool>,
    /// An adb server answers on its port; `None`: not asked.
    pub adb_server: Option<bool>,
    pub renderer: Renderer,
    pub images: Vec<Image>,
    pub emu: Option<Emu>,
    /// The command that signs `emu` for Hypervisor.framework (macOS), from `emu_help::sign_hint`.
    pub sign_hint: Option<String>,
    /// `None`: not asked (no SDK, or simee carries its on-device programs built, #6012).
    pub jdk: Option<JdkReport>,
}

/// The JDK simee builds its on-device programs with (#5575), when their sources changed since its own dexes were built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JdkReport {
    /// The one in use (`Java 21.0.13 at /jdk/bin/java, from JAVA_HOME`).
    pub used: Option<String>,
    /// What is wrong with those tried before it: what named each, and the problem.
    pub rejected: Vec<(String, String)>,
    /// The `java` a shell runs instead: its version and path, or what is wrong with it.
    pub other_on_path: Option<String>,
}

/// Xcode's first-run state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Apple {
    pub license_accepted: Option<bool>,
    pub first_launch_done: Option<bool>,
    /// The CoreSimulator the system has installed (`1174.21`), when it could be read.
    pub core_simulator: Option<String>,
    /// The CoreSimulator the selected Xcode ships, when it could be read.
    pub xcode_core_simulator: Option<String>,
    /// How many simulator helpers came with simee already built (#3666).
    pub prebuilt_helpers: usize,
}

/// The permission an iOS audio capture needs (#4103).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioPermission {
    /// The app holds Screen & System Audio Recording, which covers audio taps.
    pub screen_access: bool,
    /// The app macOS holds responsible for simee (`Terminal (com.apple.Terminal)`), when known.
    pub app: Option<String>,
}

/// Free space on the volume holding something simee writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub what: &'static str,
    pub path: String,
    pub free_bytes: Option<u64>,
}

/// An emulator console port and whether something listens on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Port {
    pub port: u16,
    pub busy: bool,
}

/// Everything `doctor` read from the host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub host: Host,
    /// `std::env::consts::ARCH` (`aarch64`, `x86_64`).
    pub arch: String,
    pub android: Android,
    /// Xcode's state; `None` off a Mac or with no Xcode selected.
    pub apple: Option<Apple>,
    /// `None` off a Mac, or when it can't be read.
    pub audio: Option<AudioPermission>,
    pub disk: Vec<Disk>,
    pub ports: Vec<Port>,
}

const GIB: u64 = 1 << 30;
/// Below this a system image and an AVD's disks may not fit.
pub const DISK_WARN: u64 = 10 * GIB;
/// Below this a boot is likely to fail for want of space.
pub const DISK_FAIL: u64 = 2 * GIB;

/// The system image ABI this host's `emu` runs: arm64 on an arm64 Mac or Linux host, x86_64 on
/// an x86_64 Linux one, none elsewhere (`sim-android`'s boot rules).
pub fn image_abi(os: HostOs, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        (HostOs::MacOs | HostOs::Linux, "aarch64") => Some("arm64-v8a"),
        (HostOs::Linux, "x86_64") => Some("x86_64"),
        _ => None,
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

/// Every finding for `facts`, in the order a person reads them: the host's hypervisor and
/// features, then Android's setup, Xcode's, the disk and the ports.
pub fn findings(facts: &Facts) -> Vec<Finding> {
    let mut out = features(facts);
    android(facts, &mut out);
    apple(facts, &mut out);
    audio(facts, &mut out);
    disk(facts, &mut out);
    ports(facts, &mut out);
    out
}

/// The platform a finding is about; `None`: the host itself (its drives, volumes and free space), which
/// counts for both. A feature's row is its feature's, though its area is `host`.
pub fn platform(f: &Finding) -> Option<Platform> {
    match f.area {
        "android" | "ports" => Some(Platform::Android),
        "xcode" => Some(Platform::Ios),
        "host" if f.id == "audio_permission" => Some(Platform::Ios),
        "host" => support::floor(f.id).and_then(|floor| Platform::parse(floor.platform)),
        _ => None,
    }
}

/// Whether the directory `doctor` lists as `name` counts for `scope`: a drive that only the other
/// platform's devices use doesn't. simee's own directories count for both.
pub fn directory_counts(name: &str, scope: Option<Platform>) -> bool {
    let of = match name {
        "avd" | "android_sdk" => Platform::Android,
        "ios_device_set" | "xcode" => Platform::Ios,
        _ => return true,
    };
    scope.is_none_or(|s| s == of)
}

/// [`directory_counts`] for what a volume is used for.
pub fn use_counts(what: crate::volume::Use, scope: Option<Platform>) -> bool {
    use crate::volume::Use;
    match what {
        Use::Avd | Use::Sdk => scope.is_none_or(|s| s == Platform::Android),
        Use::State | Use::Cache => true,
    }
}

/// `findings` for a host that is to run only `scope`'s devices: the other platform's are left out.
/// Asked for iOS, a host that can't run it isn't ready: off a Mac that row is an `info` otherwise.
pub fn scoped(findings: Vec<Finding>, scope: Platform) -> Vec<Finding> {
    findings
        .into_iter()
        .filter(|f| platform(f).is_none_or(|p| p == scope))
        .map(|f| match (f.id, f.status) {
            ("ios", Level::Info) => Finding { status: Level::Fail, fix: doc("docs/development.md#support-matrix"), ..f },
            _ => f,
        })
        .collect()
}

/// A count of findings by level, whether the host is `ready` (no finding is a `fail`), and which
/// `platform` that judges: `android`, `ios`, or `all`.
pub fn summary(findings: &[Finding], scope: Option<Platform>) -> Value {
    let n = |l: Level| findings.iter().filter(|f| f.status == l).count();
    json!({"ok": n(Level::Ok), "info": n(Level::Info), "warn": n(Level::Warn), "fail": n(Level::Fail), "ready": n(Level::Fail) == 0,
        "platform": scope.map_or("all", Platform::as_str)})
}

/// The support matrix's verdict on each feature, with the fix for each that is off.
fn features(facts: &Facts) -> Vec<Finding> {
    let host = &facts.host;
    let os = host.os.unwrap_or(HostOs::MacOs);
    support::evaluate(host)
        .into_iter()
        .map(|s| {
            let id = s.id;
            let finding = format!("{}: {}", s.name, s.reason);
            if s.on && id == "android" && support::no_kvm(host.kvm).is_some() {
                return row("host", id, Level::Warn, finding, feature_fix(id, os, facts));
            }
            if s.on {
                return row("host", id, Level::Ok, finding, None);
            }
            // Off a Mac only Android can fail: the rest are Macs' own (iOS, its audio, the 4 KiB granule).
            if os != HostOs::MacOs && id != "android" {
                return row("host", id, Level::Info, finding, None);
            }
            row("host", id, Level::Fail, finding, feature_fix(id, os, facts))
        })
        .collect()
}

fn feature_fix(id: &str, os: HostOs, facts: &Facts) -> Option<Fix> {
    let host = &facts.host;
    match (os, id) {
        (HostOs::Linux, "android") => match host.kvm {
            Some(k) if !k.present => command("sudo modprobe kvm_intel   # or kvm_amd; enable virtualization in the firmware first"),
            Some(_) => command("sudo usermod -aG kvm $USER   # then log out and in again"),
            None => doc("docs/android.md#linux-hosts-with-kvm"),
        },
        (HostOs::Windows, "android") => match host.whpx_state.as_ref().map(|r| r.state) {
            Some(crate::whpx::State::RestartPending) => {
                command("Restart-Computer   # when you're ready, then run `simee tooling setup --platform android` again")
            }
            Some(crate::whpx::State::FirmwareOff) => doc("docs/install.md#windows-the-hypervisor"),
            // One elevated step (one UAC prompt), planned and run by setup.
            _ => command(
                "simee tooling setup --platform android   # one UAC prompt turns on the Windows Hypervisor Platform (HypervisorPlatform), then restart",
            ),
        },
        (HostOs::MacOs, "ios") if host.xcode.is_none() => match &host.installed_xcode {
            Some(app) => command(format!("simee tooling xcode {app}")),
            None => command("simee tooling setup"),
        },
        (HostOs::MacOs, "android") if host.emu_entitled == Some(false) => facts
            .android
            .sign_hint
            .as_deref()
            .map(|c| Fix::Command { command: c.to_owned() })
            .or_else(|| command("brew reinstall kaeawc/tap/simee")),
        (HostOs::MacOs, "android") if host.emu_entitled.is_none() && host.hv_support != Some(false) => {
            command("brew reinstall kaeawc/tap/simee")
        }
        _ => doc("docs/development.md#support-matrix"),
    }
}

fn jdk(j: &JdkReport, os: HostOs, out: &mut Vec<Finding>) {
    let install = match os {
        HostOs::MacOs => "brew install --cask temurin@21",
        HostOs::Windows => "winget install EclipseAdoptium.Temurin.21.JDK",
        HostOs::Linux => "sudo apt-get install -y openjdk-21-jdk-headless   # Debian, Ubuntu",
    };
    let problems = |of: &[(String, String)]| of.iter().map(|(from, why)| format!("{from}: {why}")).collect::<Vec<_>>().join("; ");
    let Some(used) = &j.used else {
        let why = if j.rejected.is_empty() { "JAVA_HOME is unset and the PATH has no java".to_owned() } else { problems(&j.rejected) };
        let finding =
            format!("no working JDK, 11 or later ({why}): simee can't build what `observe` and settings changes run on the device");
        out.push(row("android", "jdk", Level::Warn, finding, command(install)));
        return;
    };
    out.push(row("android", "jdk", Level::Ok, used.clone(), None));
    if !j.rejected.is_empty() {
        let finding = format!("{}. simee uses {used}, other tools may fail", problems(&j.rejected));
        out.push(row(
            "android",
            "jdk_skipped",
            Level::Warn,
            finding,
            command("export JAVA_HOME=<a JDK>   # 11 or later, in your shell's profile"),
        ));
    }
    if let Some(other) = &j.other_on_path {
        let finding = format!("a shell runs another java ({other}): tools that ignore JAVA_HOME use that one");
        out.push(row("android", "jdk_path", Level::Info, finding, None));
    }
}

fn android(facts: &Facts, out: &mut Vec<Finding>) {
    let a = &facts.android;
    let os = facts.host.os.unwrap_or(HostOs::MacOs);
    let install = |items: Value| method("tooling_install", json!({"platform": "android", "items": items}));

    match &a.sdk_root {
        Some(root) => out.push(row("android", "sdk", Level::Ok, format!("Android SDK at {root} (chosen by {})", a.sdk_source), None)),
        None => out.push(row(
            "android",
            "sdk",
            Level::Fail,
            "no Android SDK: ANDROID_HOME and ANDROID_SDK_ROOT are unset, no SDK location is saved and none is at the standard location",
            install(json!(["platform-tools", "simee-renderer"])),
        )),
    }
    for w in &a.sdk_warnings {
        out.push(row("android", "sdk_warning", Level::Warn, w.clone(), doc("docs/android.md#quick-start")));
    }
    if a.avd_home_exists {
        out.push(row("android", "avd_home", Level::Ok, format!("AVD home {}", a.avd_home), None));
    } else {
        out.push(row(
            "android",
            "avd_home",
            Level::Info,
            format!("AVD home {} doesn't exist yet: the first `simee create` makes it", a.avd_home),
            None,
        ));
    }

    if let Some((usual, n)) = &a.avds_left {
        let avds = if *n == 1 { "1 AVD".to_owned() } else { format!("{n} AVDs") };
        out.push(row(
            "android",
            "avds_elsewhere",
            Level::Info,
            format!("{avds} in {usual} aren't used, because the AVD home is {}: changing it moves no device", a.avd_home),
            None,
        ));
    }

    if let Some(j) = &a.jdk {
        jdk(j, os, out);
    }
    match &a.adb {
        None => out.push(row(
            "android",
            "adb",
            Level::Fail,
            "no adb: the SDK has no platform-tools and none is on the PATH",
            install(json!(["platform-tools"])),
        )),
        Some(Tool { path, version: None }) => out.push(row(
            "android",
            "adb",
            Level::Warn,
            format!("adb at {path} didn't answer `adb version`"),
            install(json!(["platform-tools"])),
        )),
        Some(Tool { path, version: Some(v) }) => out.push(row("android", "adb", Level::Ok, format!("adb {v} at {path}"), None)),
    }
    match a.adb_server {
        Some(true) => out.push(row("android", "adb_server", Level::Ok, "the adb server answers on port 5037", None)),
        Some(false) => out.push(row(
            "android",
            "adb_server",
            Level::Info,
            "no adb server is running: it starts on first use (`adb start-server`)",
            None,
        )),
        None => {}
    }

    match (&a.renderer.problem, &a.renderer.source) {
        (Some(why), _) if a.renderer.bad_override => out.push(row(
            "android",
            "renderer",
            Level::Fail,
            format!("no renderer: {why}"),
            command("unset SIMEE_RENDERER   # or point it at a directory holding a valid renderer's lib64"),
        )),
        (Some(why), _) => {
            out.push(row("android", "renderer", Level::Fail, format!("no renderer: {why}"), command("emu -provision-renderer")))
        }
        (None, Some(source)) => out.push(row("android", "renderer", Level::Ok, format!("renderer: {source}"), None)),
        (None, None) => {}
    }
    if let Some((sdk, simee)) = &a.renderer.sdk_over_simee {
        out.push(row(
            "android",
            "renderer_sdk",
            Level::Warn,
            format!("the SDK's renderer {sdk} is used although simee's renderer is installed at {simee}"),
            command(format!("emu -renderer {simee}   # or set SIMEE_RENDERER={simee}")),
        ));
    }

    let abi = image_abi(os, &facts.arch);
    if a.images.is_empty() {
        let params = json!({"platform": "android", "api": 36, "items": ["system-image"]});
        out.push(row("android", "images", Level::Fail, "no system image is installed", method("tooling_install", params)));
    } else if let Some(abi) = abi {
        let fits = a.images.iter().filter(|i| i.abi == abi).count();
        if fits == 0 {
            let have: Vec<&str> = a.images.iter().map(|i| i.id.as_str()).collect();
            out.push(row(
                "android",
                "images",
                Level::Warn,
                format!("{} system image(s) installed, none with ABI {abi}, the one this host runs: {}", a.images.len(), have.join(", ")),
                method("tooling_install", json!({"platform": "android", "api": 36, "abi": abi, "items": ["system-image"]})),
            ));
        } else {
            out.push(row("android", "images", Level::Ok, format!("{fits} of {} system images run here ({abi})", a.images.len()), None));
        }
    } else {
        out.push(row(
            "android",
            "images",
            Level::Info,
            format!("{} system image(s) installed; this host can't run them yet", a.images.len()),
            None,
        ));
    }

    match &a.emu {
        Some(e) if e.chosen == e.launches => out.push(row("android", "emu", Level::Ok, format!("emu: {}", e.launches), None)),
        Some(e) => {
            out.push(row("android", "emu", Level::Ok, format!("emu: a launch runs {} (staged from {})", e.launches, e.chosen), None))
        }
        None => out.push(row(
            "android",
            "emu",
            Level::Fail,
            "no emu binary found",
            command(if os == HostOs::MacOs {
                "brew reinstall kaeawc/tap/simee"
            } else {
                "cargo build --release -p simee-emu   # or install simee from its release"
            }),
        )),
    }
}

fn apple(facts: &Facts, out: &mut Vec<Finding>) {
    let Some(a) = &facts.apple else { return };
    match a.license_accepted {
        Some(true) => out.push(row("xcode", "license", Level::Ok, "the Xcode license is accepted", None)),
        Some(false) => out.push(row(
            "xcode",
            "license",
            Level::Fail,
            "the Xcode license isn't accepted: simulators won't start",
            command("sudo xcodebuild -license accept"),
        )),
        None => {}
    }
    match a.first_launch_done {
        Some(true) => out.push(row("xcode", "first_launch", Level::Ok, "Xcode's first launch is done", None)),
        Some(false) => out.push(row(
            "xcode",
            "first_launch",
            Level::Fail,
            "Xcode's first-launch components aren't installed: CoreSimulator can be missing or out of date",
            command("sudo xcodebuild -runFirstLaunch"),
        )),
        None => {}
    }
    // The Xcode side comes from its XcodeSystemResources.pkg (#3169). A side that can't be read
    // is an info row naming that side, never silence.
    let unread = |finding: String| row("xcode", "core_simulator", Level::Info, finding, None);
    match (&a.core_simulator, &a.xcode_core_simulator) {
        (Some(sys), None) => out.push(unread(format!(
            "CoreSimulator {sys} is installed; the selected Xcode's required version can't be read, so the two aren't compared"
        ))),
        (None, Some(xc)) => out.push(unread(format!(
            "The selected Xcode installs CoreSimulator {xc}; the installed CoreSimulator's version can't be read, so the two aren't compared"
        ))),
        (None, None) => out.push(unread(
            "Neither the installed CoreSimulator's version nor the selected Xcode's required one can be read, so the two aren't compared".into(),
        )),
        (Some(sys), Some(xc)) => match compare_versions(sys, xc) {
            Some(Ordering::Less) => out.push(row(
                "xcode",
                "core_simulator",
                Level::Warn,
                format!("CoreSimulator {sys} is installed but the selected Xcode needs {xc}: simulators may not start or lack APIs"),
                command("sudo xcodebuild -runFirstLaunch"),
            )),
            // Newer is normal with several Xcodes installed: the newest one's first launch put it there.
            Some(Ordering::Greater) => out.push(row(
                "xcode",
                "core_simulator",
                Level::Info,
                format!("CoreSimulator {sys} is newer than the {xc} the selected Xcode needs, which is fine"),
                None,
            )),
            Some(Ordering::Equal) => {
                out.push(row("xcode", "core_simulator", Level::Ok, format!("CoreSimulator {sys} matches Xcode's"), None))
            }
            None => out.push(unread(format!("CoreSimulator {sys} and the selected Xcode's {xc} can't be compared"))),
        },
    }
    let helpers = match a.prebuilt_helpers {
        0 => "simee builds its simulator helpers on first use, with this Xcode's compilers and simulator SDKs".to_owned(),
        n => format!("{n} simulator helpers came with simee already built"),
    };
    out.push(row("xcode", "ios_helpers", Level::Info, helpers, None));
}

/// Whether an iOS audio capture will hear anything. An app allowed System Audio Recording Only reads
/// the same as one allowed nothing (macOS has no public call for it), so that is never a warning.
fn audio(facts: &Facts, out: &mut Vec<Finding>) {
    let Some(a) = &facts.audio else { return };
    let app = a.app.as_deref().unwrap_or("the app that started simee");
    out.push(if a.screen_access {
        row("host", "audio_permission", Level::Ok, format!("iOS audio capture: {app} has Screen & System Audio Recording"), None)
    } else {
        row(
            "host",
            "audio_permission",
            Level::Info,
            format!(
                "iOS audio capture needs System Audio Recording for {app}. Whether it has it can't be told here: macOS has no public way to \
                 read it, and without it a capture is silent. audio_capture_start says so when a playing device sounds silent"
            ),
            doc("docs/ios.md#audio-capture-on-a-headless-mac"),
        )
    });
}

/// Whether this build can encode H.264 (`simee_encode::available()`), and what a person does when
/// it can't (#3657): `{h264, encoder, reason}`. macOS always has VideoToolbox; Linux has OpenH264
/// when built with the `openh264` feature; Windows builds the encoder but has no frame source yet.
pub fn encoder_report(os: HostOs, available: bool) -> Value {
    let (encoder, reason) = match (os, available) {
        (HostOs::MacOs, _) => (Some("VideoToolbox"), None),
        (HostOs::Linux, true) => (Some("OpenH264"), None),
        (HostOs::Linux, false) => (None, Some("this build has no H.264 encoder; rebuild with --features openh264")),
        (HostOs::Windows, _) => (None, Some("H.264 encoding on Windows waits for the Android frame source (#250)")),
    };
    json!({"h264": available, "encoder": encoder, "reason": reason})
}

/// Dotted versions compared number by number (`1200.10` is newer than `1200.9`); `None` when
/// either has a part that isn't a number.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let parts = |v: &str| v.trim().split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    let (mut x, mut y) = (parts(a)?, parts(b)?);
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    Some(x.cmp(&y))
}

/// The fixes `doctor --fix` may run on its own: an Android `tooling_install`, which needs no sudo
/// or Apple ID and still answers to the tooling policy. Each is `{area, id, method, params}`,
/// the same call once however many findings name it.
pub fn unattended_fixes(report: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for f in report["findings"].as_array().into_iter().flatten() {
        let fix = &f["fix"];
        let runs = fix["kind"] == "method" && fix["method"] == "tooling_install" && fix["params"]["platform"] == "android";
        if !runs || !matches!(f["status"].as_str(), Some("warn" | "fail")) {
            continue;
        }
        let call = json!({"area": f["area"], "id": f["id"], "method": fix["method"], "params": fix["params"]});
        if !out.iter().any(|c| c["method"] == call["method"] && c["params"] == call["params"]) {
            out.push(call);
        }
    }
    out
}

fn disk(facts: &Facts, out: &mut Vec<Finding>) {
    for d in &facts.disk {
        let Some(free) = d.free_bytes else { continue };
        let (status, fix) = match free {
            f if f < DISK_FAIL => (Level::Fail, method("storage", json!({}))),
            f if f < DISK_WARN => (Level::Warn, method("storage", json!({}))),
            _ => (Level::Ok, None),
        };
        out.push(row("disk", "free_space", status, format!("{} free for {} ({})", gib(free), d.what, d.path), fix));
    }
}

fn ports(facts: &Facts, out: &mut Vec<Finding>) {
    let busy: Vec<String> = facts.ports.iter().filter(|p| p.busy).map(|p| p.port.to_string()).collect();
    if facts.ports.is_empty() {
        return;
    }
    if busy.is_empty() {
        out.push(row("ports", "console_ports", Level::Ok, "emulator ports 5554 and 5555 are free", None));
    } else {
        out.push(row(
            "ports",
            "console_ports",
            Level::Info,
            format!(
                "port {} is in use: an emulator is probably running, and the next one takes the next pair (5556 and 5557)",
                busy.join(" and ")
            ),
            None,
        ));
    }
}

#[cfg(test)]
mod tests;
